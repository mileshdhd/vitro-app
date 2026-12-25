//! Keep only one mobile-sized ARGB framebuffer. Decode one bounded desktop
//! rectangle at a time and sample against a global grid so tiles stay aligned.
use std::collections::HashMap;
use vitro_core::{
    codec,
    msg::{EncRect, Msg, MAX_CURSOR},
};

const MAX_DIM: usize = 8192;
const MAX_SOURCE: usize = 4096 * 2160;
const MAX_OUTPUT: usize = 2_097_152;
const MAX_RECTS: usize = 4096;
const MAX_TILE: usize = 2_097_152;
const MAX_SHAPES: usize = 24;
const BLACK: i32 = 0xff000000u32 as i32;

struct Shape {
    w: usize,
    hot_x: usize,
    hot_y: usize,
    rgba: Vec<u8>,
}

#[derive(Default)]
pub(crate) struct Display {
    source: (usize, usize),
    size: (usize, usize),
    // The first two elements are the width and height returned to Java.
    argb: Vec<i32>,
    columns: Vec<usize>,
    shapes: HashMap<u32, Shape>,
    shape: u32,
    pointer: Option<(u16, u16)>,
    hidden: bool,
    changed: bool,
    pending: usize,
    ack: Option<u32>,
}

impl Display {
    fn resize(&mut self, w: usize, h: usize) -> Result<(), ()> {
        if w == 0 || h == 0 || w > MAX_DIM || h > MAX_DIM || w * h > MAX_SOURCE {
            return Err(());
        }
        let scale = ((MAX_OUTPUT as f64 / (w * h) as f64).sqrt()).min(1.);
        let width = ((w as f64 * scale) as usize).max(1);
        let height = ((h as f64 * scale) as usize).max(1);
        self.changed = !self.argb.is_empty() || self.hidden;
        self.source = (w, h);
        self.size = (width, height);
        self.columns = (0..width).map(|x| x * w / width).collect();
        self.argb = vec![BLACK; 2 + width * height];
        self.argb[0] = width as i32;
        self.argb[1] = height as i32;
        Ok(())
    }

    fn frame(&mut self, id: u32, rects: Vec<EncRect>) -> Result<(), ()> {
        let (sw, sh) = self.source;
        let (w, h) = self.size;
        if sw == 0 || rects.is_empty() || rects.len() > MAX_RECTS || self.pending >= 32 {
            return Err(());
        }
        let mut left = sw * sh;
        for r in rects {
            let (x, y, rw, rh) = (r.x as usize, r.y as usize, r.w as usize, r.h as usize);
            if rw == 0 || rh == 0 || x + rw > sw || y + rh > sh || rw * rh > MAX_TILE {
                return Err(());
            }
            left = left.checked_sub(rw * rh).ok_or(())?;
            let data = codec::decode_rect(&r).map_err(|_| ())?;
            let x0 = (x * w).div_ceil(sw);
            let x1 = ((x + rw) * w).div_ceil(sw);
            for dy in (y * h).div_ceil(sh)..((y + rh) * h).div_ceil(sh) {
                let src = (dy * sh / h - y) * rw;
                let row = 2 + dy * w;
                for (dst, &sx) in self.argb[row + x0..row + x1].iter_mut().zip(&self.columns[x0..x1]) {
                    let i = 4 * (src + sx - x);
                    *dst = i32::from_be_bytes([255, data[i], data[i + 1], data[i + 2]]);
                }
            }
        }
        self.ack = Some(id);
        self.pending += 1;
        self.changed |= !self.hidden;
        Ok(())
    }

    pub fn apply(&mut self, msg: Msg) -> Result<(), ()> {
        match msg {
            Msg::Screen { width, height, .. } => self.resize(width as usize, height as usize)?,
            Msg::Frame { id, rects } => self.frame(id, rects)?,
            Msg::Hidden { hidden } => {
                if hidden && !self.argb.is_empty() {
                    self.argb[2..].fill(BLACK);
                }
                self.changed |= hidden != self.hidden;
                self.hidden = hidden;
            }
            Msg::CursorShape { id, width, height, hot_x, hot_y, rgba } => {
                let (w, h) = (width as usize, height as usize);
                if id == 0 || w == 0 || h == 0 || w > MAX_CURSOR || h > MAX_CURSOR || rgba.len() != w * h * 4 {
                    return Err(());
                }
                if self.shapes.len() >= MAX_SHAPES && !self.shapes.contains_key(&id) {
                    if let Some(old) = self.shapes.keys().copied().find(|&i| i != self.shape) {
                        self.shapes.remove(&old);
                    }
                }
                self.shapes.insert(id, Shape { w, hot_x: (hot_x as usize).min(w - 1), hot_y: (hot_y as usize).min(h - 1), rgba });
                self.changed |= self.shape == id && !self.hidden;
            }
            Msg::Cursor { id } => {
                self.changed |= self.shape != id && !self.hidden;
                self.shape = id;
            }
            _ => return Err(()),
        }
        Ok(())
    }

    /// Return an independent picture without burning the cursor into the
    /// background. Acknowledgements follow consumption, not socket reads.
    pub fn take(&mut self, pointer: Option<(u16, u16)>) -> (Option<Vec<i32>>, Option<u32>) {
        let ack = self.ack.take();
        self.pending = 0;
        let shape = self.shapes.get(&self.shape);
        self.changed |= pointer != self.pointer && shape.is_some() && !self.hidden;
        self.pointer = pointer;
        if !self.changed || self.argb.is_empty() {
            return (None, ack);
        }
        self.changed = false;
        let mut out = self.argb.clone();
        if self.hidden {
            out[2..].fill(BLACK);
        } else if let (Some(shape), Some((x, y))) = (shape, pointer) {
            let (w, h) = self.size;
            let left = ((x as usize * (w - 1)) / 65535) as isize - shape.hot_x as isize;
            let top = ((y as usize * (h - 1)) / 65535) as isize - shape.hot_y as isize;
            for (n, src) in shape.rgba.chunks_exact(4).enumerate() {
                let x = (left + (n % shape.w) as isize) as usize;
                let y = (top + (n / shape.w) as isize) as usize;
                if x >= w || y >= h || src[3] == 0 {
                    continue;
                }
                let dst = &mut out[2 + y * w + x];
                let bg = dst.to_be_bytes();
                let a = src[3] as u32;
                let mix = |i: usize| ((src[i] as u32 * a + bg[i + 1] as u32 * (255 - a) + 127) / 255) as u8;
                *dst = i32::from_be_bytes([255, mix(0), mix(1), mix(2)]);
            }
        }
        (Some(out), ack)
    }
}
