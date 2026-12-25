//! Screen picture codec.
//!
//! The screen is cut into 64-pixel tiles. Only tiles that changed since the
//! previous frame are sent, merged into rectangles. Flat areas (window
//! backgrounds, most of a desktop) go out losslessly with LZ4; busy areas go
//! out as JPEG and are re-sent sharp ("refined") once the screen is calm.
use crate::msg::{EncRect, CODEC_JPEG, CODEC_LZ4};
use crate::wire::bad;
use rayon::prelude::*;
use std::io;

pub const TILE: usize = 64;
/// Tallest rectangle encoded as one piece; taller areas are cut into bands so
/// that several processor cores can work on them at once.
const BAND: usize = 256;
/// Widest rectangle encoded as one piece, in tiles, for the same reason: a
/// screen-wide change becomes a few dozen pieces and not five.
const WIDE: usize = 8;
/// JPEG quality used when re-sending calm areas.
pub const REFINE_QUALITY: u8 = 92;
/// Lossless is chosen when it costs at most this many bits per pixel.
const LOSSLESS_MAX_BPP: f32 = 1.5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PxRect {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
}

pub struct Encoder {
    w: usize,
    h: usize,
    cols: usize,
    rows: usize,
    prev: Vec<u8>,
    lossy: Vec<bool>,
    fresh: bool,
}

impl Default for Encoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Encoder {
    pub fn new() -> Self {
        Encoder { w: 0, h: 0, cols: 0, rows: 0, prev: Vec::new(), lossy: Vec::new(), fresh: true }
    }

    /// The next `encode` sends the whole screen.
    pub fn force_full(&mut self) {
        self.fresh = true;
    }

    pub fn size(&self) -> (usize, usize) {
        (self.w, self.h)
    }

    /// True while some areas were sent in reduced quality and not yet refined.
    pub fn pending_refine(&self) -> bool {
        self.lossy.iter().any(|l| *l)
    }

    /// Encodes what changed in `frame` (BGRA, `w * 4` bytes per row) since the
    /// previous call. An empty result means nothing changed.
    pub fn encode(&mut self, frame: &[u8], w: usize, h: usize, quality: u8) -> Vec<EncRect> {
        assert!(frame.len() >= w * h * 4, "frame buffer too small");
        if w == 0 || h == 0 {
            return Vec::new();
        }
        if w != self.w || h != self.h {
            self.w = w;
            self.h = h;
            self.cols = w.div_ceil(TILE);
            self.rows = h.div_ceil(TILE);
            self.prev = vec![0; w * h * 4];
            self.lossy = vec![false; self.cols * self.rows];
            self.fresh = true;
        }
        let dirty = if self.fresh { vec![true; self.cols * self.rows] } else { self.diff(frame) };
        self.fresh = false;
        let rects = self.rects_from_grid(&dirty, usize::MAX);
        if rects.is_empty() {
            return Vec::new();
        }
        let out = encode_rects(frame, w, &rects, quality);
        // Remember what the viewer now has.
        let stride = w * 4;
        for r in &rects {
            for y in r.y..r.y + r.h {
                let a = y * stride + r.x * 4;
                let b = a + r.w * 4;
                self.prev[a..b].copy_from_slice(&frame[a..b]);
            }
        }
        self.mark(&rects, &out);
        out.into_iter().map(|(r, _)| r).collect()
    }

    /// Re-sends up to `max_pixels` of reduced-quality areas in sharp quality.
    pub fn refine(&mut self, max_pixels: usize) -> Vec<EncRect> {
        if !self.pending_refine() {
            return Vec::new();
        }
        let grid = self.lossy.clone();
        let rects = self.rects_from_grid(&grid, max_pixels.max(TILE * TILE));
        let out = encode_rects(&self.prev, self.w, &rects, REFINE_QUALITY);
        self.mark(&rects, &out);
        out.into_iter().map(|(r, _)| r).collect()
    }

    fn mark(&mut self, rects: &[PxRect], out: &[(EncRect, bool)]) {
        for (r, (_, lossy)) in rects.iter().zip(out) {
            for cy in r.y / TILE..(r.y + r.h).div_ceil(TILE) {
                for cx in r.x / TILE..(r.x + r.w).div_ceil(TILE) {
                    self.lossy[cy * self.cols + cx] = *lossy;
                }
            }
        }
    }

    fn diff(&self, frame: &[u8]) -> Vec<bool> {
        let stride = self.w * 4;
        let cols = self.cols;
        let (w, h) = (self.w, self.h);
        let prev = &self.prev;
        let mut dirty = vec![false; cols * self.rows];
        dirty.par_chunks_mut(cols).enumerate().for_each(|(cy, row)| {
            let y1 = ((cy + 1) * TILE).min(h);
            for y in cy * TILE..y1 {
                let a = y * stride;
                if frame[a..a + stride] == prev[a..a + stride] {
                    continue;
                }
                for (cx, d) in row.iter_mut().enumerate() {
                    if *d {
                        continue;
                    }
                    let x0 = a + cx * TILE * 4;
                    let x1 = a + ((cx + 1) * TILE).min(w) * 4;
                    if frame[x0..x1] != prev[x0..x1] {
                        *d = true;
                    }
                }
            }
        });
        dirty
    }

    /// Turns a grid of marked tiles into rectangles of at most `BAND` height
    /// and `WIDE` tiles width.
    fn rects_from_grid(&self, grid: &[bool], max_pixels: usize) -> Vec<PxRect> {
        let mut rects: Vec<PxRect> = Vec::new();
        let mut open: Vec<usize> = Vec::new(); // indexes of rects ending at the previous tile row
        let mut pixels = 0usize;
        'rows: for cy in 0..self.rows {
            let y0 = cy * TILE;
            let hh = ((cy + 1) * TILE).min(self.h) - y0;
            let mut next_open = Vec::new();
            let mut cx = 0;
            while cx < self.cols {
                if !grid[cy * self.cols + cx] {
                    cx += 1;
                    continue;
                }
                let start = cx;
                // Cut at fixed columns, so that the pieces of one row line
                // up with those of the next and grow into the same rectangles.
                let stop = (start / WIDE + 1) * WIDE;
                while cx < self.cols && cx < stop && grid[cy * self.cols + cx] {
                    cx += 1;
                }
                let x0 = start * TILE;
                let ww = (cx * TILE).min(self.w) - x0;
                if pixels >= max_pixels {
                    break 'rows;
                }
                pixels += ww * hh;
                let grown = open.iter().copied().find(|i| {
                    let r = rects[*i];
                    r.x == x0 && r.w == ww && r.y + r.h == y0 && r.h + hh <= BAND
                });
                match grown {
                    Some(i) => {
                        rects[i].h += hh;
                        next_open.push(i);
                    }
                    None => {
                        rects.push(PxRect { x: x0, y: y0, w: ww, h: hh });
                        next_open.push(rects.len() - 1);
                    }
                }
            }
            open = next_open;
        }
        rects
    }
}

/// Rough count of different colours in a rectangle, from a sparse sample.
fn looks_photographic(src: &[u8], stride: usize, r: &PxRect) -> bool {
    let mut seen = [0u32; 96];
    let mut n = 0usize;
    let step_y = (r.h / 12).max(1);
    let step_x = (r.w / 24).max(1);
    let mut samples = 0;
    let mut y = r.y;
    while y < r.y + r.h {
        let mut x = r.x;
        while x < r.x + r.w {
            let p = y * stride + x * 4;
            let c = u32::from_le_bytes([src[p], src[p + 1], src[p + 2], 0]);
            samples += 1;
            if !seen[..n].contains(&c) {
                if n == seen.len() {
                    return true;
                }
                seen[n] = c;
                n += 1;
            }
            x += step_x;
        }
        y += step_y;
    }
    samples >= 64 && n * 2 > samples
}

fn encode_rects(src: &[u8], width: usize, rects: &[PxRect], quality: u8) -> Vec<(EncRect, bool)> {
    let stride = width * 4;
    rects
        .par_iter()
        .map(|r| {
            let head = |codec: u8, data: Vec<u8>| EncRect { x: r.x as u16, y: r.y as u16, w: r.w as u16, h: r.h as u16, codec, data };
            if !looks_photographic(src, stride, r) {
                let mut bgr = Vec::with_capacity(r.w * r.h * 3);
                for y in r.y..r.y + r.h {
                    let row = &src[y * stride + r.x * 4..y * stride + (r.x + r.w) * 4];
                    for px in row.chunks_exact(4) {
                        bgr.extend_from_slice(&px[..3]);
                    }
                }
                let lz = lz4_flex::compress(&bgr);
                if (lz.len() * 8) as f32 <= (r.w * r.h) as f32 * LOSSLESS_MAX_BPP {
                    return (head(CODEC_LZ4, lz), false);
                }
            }
            let mut bgra = Vec::with_capacity(r.w * r.h * 4);
            for y in r.y..r.y + r.h {
                bgra.extend_from_slice(&src[y * stride + r.x * 4..y * stride + (r.x + r.w) * 4]);
            }
            let mut out = Vec::with_capacity(r.w * r.h / 4 + 1024);
            let mut enc = jpeg_encoder::Encoder::new(&mut out, quality.clamp(1, 100));
            enc.set_sampling_factor(if quality >= 85 { jpeg_encoder::SamplingFactor::R_4_4_4 } else { jpeg_encoder::SamplingFactor::R_4_2_0 });
            enc.encode(&bgra, r.w as u16, r.h as u16, jpeg_encoder::ColorType::Bgra).expect("JPEG encoding into memory cannot fail");
            (head(CODEC_JPEG, out), quality < REFINE_QUALITY)
        })
        .collect()
}

/// Decodes one rectangle into RGBA pixels (`w * h * 4` bytes).
pub fn decode_rect(r: &EncRect) -> io::Result<Vec<u8>> {
    let (w, h) = (r.w as usize, r.h as usize);
    if w == 0 || h == 0 {
        return Err(bad("empty rectangle"));
    }
    match r.codec {
        CODEC_LZ4 => {
            let bgr = lz4_flex::decompress(&r.data, w * h * 3).map_err(|_| bad("bad LZ4 data"))?;
            if bgr.len() != w * h * 3 {
                return Err(bad("LZ4 size mismatch"));
            }
            let mut out = Vec::with_capacity(w * h * 4);
            for px in bgr.chunks_exact(3) {
                out.extend_from_slice(&[px[2], px[1], px[0], 255]);
            }
            Ok(out)
        }
        CODEC_JPEG => {
            use zune_jpeg::zune_core::colorspace::ColorSpace;
            use zune_jpeg::zune_core::options::DecoderOptions;
            let opts = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA).set_max_width(w).set_max_height(h);
            let mut dec = zune_jpeg::JpegDecoder::new_with_options(&r.data[..], opts);
            let px = dec.decode().map_err(|_| bad("bad JPEG data"))?;
            let info = dec.info().ok_or(bad("JPEG without header"))?;
            if info.width as usize != w || info.height as usize != h || px.len() != w * h * 4 {
                return Err(bad("JPEG size mismatch"));
            }
            Ok(px)
        }
        _ => Err(bad("unknown codec")),
    }
}

/// Decodes many rectangles at once on all cores.
pub fn decode_rects(rects: &[EncRect]) -> io::Result<Vec<Vec<u8>>> {
    rects.par_iter().map(decode_rect).collect()
}

/// A small JPEG of an RGBA picture that fits into `max_w` by `max_h`, for the
/// list of recent computers. `None` for a picture that has no size.
pub fn thumbnail(rgba: &[u8], w: usize, h: usize, max_w: usize, max_h: usize) -> Option<Vec<u8>> {
    if w == 0 || h == 0 || max_w == 0 || max_h == 0 || rgba.len() < w * h * 4 {
        return None;
    }
    // Never enlarged; the sides keep their proportion.
    let (tw, th) = if w * max_h > h * max_w { (max_w.min(w), (h * max_w.min(w) / w).max(1)) } else { ((w * max_h.min(h) / h).max(1), max_h.min(h)) };
    let mut small = Vec::with_capacity(tw * th * 3);
    for ty in 0..th {
        let (y0, y1) = (ty * h / th, ((ty + 1) * h / th).max(ty * h / th + 1));
        for tx in 0..tw {
            let (x0, x1) = (tx * w / tw, ((tx + 1) * w / tw).max(tx * w / tw + 1));
            // The mean of the pixels that fall into this one. Every other
            // row and column is enough for a picture this small.
            let (mut r, mut g, mut b, mut n) = (0u32, 0u32, 0u32, 0u32);
            let step_y = ((y1 - y0) / 4).max(1);
            let step_x = ((x1 - x0) / 4).max(1);
            let mut y = y0;
            while y < y1 {
                let mut x = x0;
                while x < x1 {
                    let p = (y * w + x) * 4;
                    r += rgba[p] as u32;
                    g += rgba[p + 1] as u32;
                    b += rgba[p + 2] as u32;
                    n += 1;
                    x += step_x;
                }
                y += step_y;
            }
            small.extend_from_slice(&[(r / n) as u8, (g / n) as u8, (b / n) as u8]);
        }
    }
    let mut out = Vec::new();
    let enc = jpeg_encoder::Encoder::new(&mut out, 82);
    enc.encode(&small, tw as u16, th as u16, jpeg_encoder::ColorType::Rgb).ok()?;
    Some(out)
}

/// Reads a picture made by `thumbnail` back: RGBA pixels, width, height.
/// Anything larger than `limit` pixels a side is refused.
pub fn decode_thumbnail(jpeg: &[u8], limit: usize) -> Option<(Vec<u8>, usize, usize)> {
    use zune_jpeg::zune_core::colorspace::ColorSpace;
    use zune_jpeg::zune_core::options::DecoderOptions;
    let opts = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA).set_max_width(limit).set_max_height(limit);
    let mut dec = zune_jpeg::JpegDecoder::new_with_options(jpeg, opts);
    let px = dec.decode().ok()?;
    let info = dec.info()?;
    let (w, h) = (info.width as usize, info.height as usize);
    (w > 0 && h > 0 && w <= limit && h <= limit && px.len() == w * h * 4).then_some((px, w, h))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A desktop-like picture: flat background, a "photo", some "text".
    pub fn desktop(w: usize, h: usize, seed: u32) -> Vec<u8> {
        let mut f = vec![0u8; w * h * 4];
        let mut s = seed.wrapping_mul(2654435761).max(1);
        for y in 0..h {
            for x in 0..w {
                let p = (y * w + x) * 4;
                let (b, g, r) = if x > w / 2 && y > h / 2 {
                    // smooth "photo" with a little noise
                    s ^= s << 13;
                    s ^= s >> 17;
                    s ^= s << 5;
                    let n = (s & 15) as usize;
                    (((x * 255) / w + n) as u8, ((y * 255) / h + n) as u8, (((x + y) * 127) / (w + h) + n) as u8)
                } else if y % 20 < 12 && x < w / 2 && (x / 7 + y / 20) % 3 == 0 {
                    (30, 30, 30) // "text" strokes
                } else {
                    (240, 240, 244)
                };
                f[p] = b;
                f[p + 1] = g;
                f[p + 2] = r;
                f[p + 3] = 255;
            }
        }
        f
    }

    fn apply(canvas: &mut [u8], w: usize, rects: &[EncRect]) {
        for r in rects {
            let px = decode_rect(r).unwrap();
            for row in 0..r.h as usize {
                let dst = ((r.y as usize + row) * w + r.x as usize) * 4;
                let src = row * r.w as usize * 4;
                canvas[dst..dst + r.w as usize * 4].copy_from_slice(&px[src..src + r.w as usize * 4]);
            }
        }
    }

    /// Largest and mean channel difference between a BGRA frame and an RGBA canvas.
    fn error(frame: &[u8], canvas: &[u8]) -> (u8, f64) {
        let mut worst = 0u8;
        let mut sum = 0u64;
        for (f, c) in frame.chunks_exact(4).zip(canvas.chunks_exact(4)) {
            for (a, b) in [(f[2], c[0]), (f[1], c[1]), (f[0], c[2])] {
                let d = a.abs_diff(b);
                worst = worst.max(d);
                sum += d as u64;
            }
        }
        (worst, sum as f64 / (frame.len() as f64 * 0.75))
    }

    #[test]
    fn first_frame_then_nothing_then_small_change() {
        let (w, h) = (500, 300); // not a multiple of the tile size on purpose
        let mut enc = Encoder::new();
        let mut canvas = vec![0u8; w * h * 4];
        let f1 = desktop(w, h, 1);
        let rects = enc.encode(&f1, w, h, 60);
        assert!(!rects.is_empty());
        apply(&mut canvas, w, &rects);
        let (_, mean) = error(&f1, &canvas);
        assert!(mean < 8.0, "mean error {mean}"); // the test "photo" is mostly noise, the worst case for JPEG
                                                  // Every pixel must be covered exactly once.
        let area: usize = rects.iter().map(|r| r.w as usize * r.h as usize).sum();
        assert_eq!(area, w * h);

        assert!(enc.encode(&f1, w, h, 60).is_empty(), "an unchanged screen sends nothing");

        let mut f2 = f1.clone();
        let p = (10 * w + 10) * 4;
        f2[p] = 0;
        f2[p + 1] = 0;
        f2[p + 2] = 255;
        let rects = enc.encode(&f2, w, h, 60);
        assert_eq!(rects.len(), 1);
        assert_eq!((rects[0].x, rects[0].y, rects[0].w, rects[0].h), (0, 0, 64, 64));
        assert_eq!(rects[0].codec, CODEC_LZ4, "a flat tile goes out losslessly");
        apply(&mut canvas, w, &rects);
        assert_eq!(&canvas[p..p + 3], &[255, 0, 0]);
    }

    #[test]
    fn refine_makes_the_picture_sharp() {
        let (w, h) = (640, 480);
        let mut enc = Encoder::new();
        let mut canvas = vec![0u8; w * h * 4];
        let f = desktop(w, h, 2);
        apply(&mut canvas, w, &enc.encode(&f, w, h, 30));
        let (_, rough) = error(&f, &canvas);
        assert!(enc.pending_refine());
        let mut rounds = 0;
        while enc.pending_refine() {
            let rects = enc.refine(64 * 1024);
            assert!(!rects.is_empty());
            apply(&mut canvas, w, &rects);
            rounds += 1;
            assert!(rounds < 100);
        }
        assert!(rounds > 1, "the budget splits refinement into several steps");
        let (_, sharp) = error(&f, &canvas);
        assert!(sharp < rough && sharp < 1.5, "rough {rough}, sharp {sharp}");
        assert!(enc.refine(1 << 20).is_empty());
    }

    #[test]
    fn size_change_and_forced_refresh_send_everything() {
        let mut enc = Encoder::new();
        let a = desktop(320, 200, 3);
        assert!(!enc.encode(&a, 320, 200, 60).is_empty());
        let b = desktop(200, 320, 3);
        let rects = enc.encode(&b, 200, 320, 60);
        assert_eq!(rects.iter().map(|r| r.w as usize * r.h as usize).sum::<usize>(), 200 * 320);
        enc.force_full();
        let rects = enc.encode(&b, 200, 320, 60);
        assert_eq!(rects.iter().map(|r| r.w as usize * r.h as usize).sum::<usize>(), 200 * 320);
    }

    #[test]
    fn hostile_rectangles_are_errors() {
        let r = |codec, data: Vec<u8>| EncRect { x: 0, y: 0, w: 64, h: 64, codec, data };
        assert!(decode_rect(&r(CODEC_LZ4, vec![1, 2, 3])).is_err());
        assert!(decode_rect(&r(CODEC_JPEG, vec![0xff, 0xd8, 0xff])).is_err());
        assert!(decode_rect(&r(9, vec![])).is_err());
        // A valid JPEG of another size must not be accepted for this rectangle.
        let mut enc = Encoder::new();
        let f = desktop(128, 128, 4);
        let big = enc.encode(&f, 128, 128, 50).into_iter().find(|r| r.codec == CODEC_JPEG);
        if let Some(mut big) = big {
            big.w = 16;
            big.h = 16;
            assert!(decode_rect(&big).is_err());
        }
    }

    #[test]
    fn wide_changes_are_cut_into_pieces_that_tile_the_screen() {
        let (w, h) = (1920, 1080);
        let mut enc = Encoder::new();
        let rects = enc.encode(&desktop(w, h, 6), w, h, 60);
        assert!(rects.iter().all(|r| r.w as usize <= WIDE * TILE && r.h as usize <= BAND));
        assert_eq!(rects.len(), 4 * 5, "four columns by five bands");
        let mut covered = vec![0u8; w * h];
        for r in &rects {
            for y in r.y as usize..(r.y + r.h) as usize {
                for c in &mut covered[y * w + r.x as usize..y * w + (r.x + r.w) as usize] {
                    *c += 1;
                }
            }
        }
        assert!(covered.iter().all(|c| *c == 1), "every pixel is sent exactly once");
        // A change across a column border: two pieces that grow down together.
        let mut f = desktop(w, h, 6);
        for y in 100..400 {
            for x in 400..700 {
                f[(y * w + x) * 4] ^= 0x55;
            }
        }
        let rects = enc.encode(&f, w, h, 60);
        let mut shapes: Vec<_> = rects.iter().map(|r| (r.x, r.y, r.w, r.h)).collect();
        shapes.sort();
        assert_eq!(shapes, [(384, 64, 128, 256), (384, 320, 128, 128), (512, 64, 192, 256), (512, 320, 192, 128)]);
    }

    #[test]
    fn a_thumbnail_is_small_and_keeps_the_proportion() {
        let (w, h) = (1920, 1080);
        let f = desktop(w, h, 7);
        // The codec's canvas is RGBA; the test picture is BGRA, which makes no difference here.
        let jpeg = thumbnail(&f, w, h, 320, 200).unwrap();
        assert!(jpeg.len() < 40_000, "{} bytes", jpeg.len());
        let (px, tw, th) = decode_thumbnail(&jpeg, 512).unwrap();
        assert_eq!((tw, th), (320, 180));
        assert_eq!(px.len(), 320 * 180 * 4);
        // The flat background keeps its colour.
        let p = (10 * tw + 300) * 4;
        assert!(px[p].abs_diff(240) < 6 && px[p + 2].abs_diff(244) < 6, "{:?}", &px[p..p + 4]);
        // A tall screen is fitted by its height; a small one is not enlarged.
        let (_, tw, th) = decode_thumbnail(&thumbnail(&desktop(300, 900, 1), 300, 900, 320, 200).unwrap(), 512).unwrap();
        assert_eq!((tw, th), (66, 200));
        let (_, tw, th) = decode_thumbnail(&thumbnail(&desktop(100, 50, 1), 100, 50, 320, 200).unwrap(), 512).unwrap();
        assert_eq!((tw, th), (100, 50));
        assert!(thumbnail(&[], 0, 0, 320, 200).is_none());
        assert!(decode_thumbnail(&jpeg, 100).is_none(), "a picture larger than expected is refused");
        assert!(decode_thumbnail(b"not a picture", 512).is_none());
    }

    #[test]
    fn speed_report() {
        let (w, h) = (1920, 1080);
        let f = desktop(w, h, 5);
        let mut enc = Encoder::new();
        let t = std::time::Instant::now();
        let rects = enc.encode(&f, w, h, 60);
        let enc_ms = t.elapsed().as_secs_f64() * 1000.0;
        let bytes: usize = rects.iter().map(|r| r.data.len()).sum();
        let t = std::time::Instant::now();
        let _ = decode_rects(&rects).unwrap();
        let dec_ms = t.elapsed().as_secs_f64() * 1000.0;
        let t = std::time::Instant::now();
        assert!(enc.encode(&f, w, h, 60).is_empty());
        let diff_ms = t.elapsed().as_secs_f64() * 1000.0;
        println!(
            "1080p full frame: encode {enc_ms:.1} ms, decode {dec_ms:.1} ms, {} KB in {} rects; unchanged-frame check {diff_ms:.2} ms",
            bytes / 1024,
            rects.len()
        );
    }
}
