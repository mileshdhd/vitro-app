//! The program's icon, drawn by code: the same picture serves the window, the
//! exe file and the logo inside the program. It uses nothing but `std`,
//! because the build script includes this file as well.

fn smooth(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Signed distance to a rounded square centred on the origin.
fn sd_round_box(px: f32, py: f32, half: f32, r: f32) -> f32 {
    let qx = px.abs() - (half - r);
    let qy = py.abs() - (half - r);
    let (ox, oy) = (qx.max(0.0), qy.max(0.0));
    (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - r
}

fn sd_segment(px: f32, py: f32, a: (f32, f32), b: (f32, f32)) -> f32 {
    let (pax, pay) = (px - a.0, py - a.1);
    let (bax, bay) = (b.0 - a.0, b.1 - a.1);
    let h = ((pax * bax + pay * bay) / (bax * bax + bay * bay)).clamp(0.0, 1.0);
    let (dx, dy) = (pax - bax * h, pay - bay * h);
    (dx * dx + dy * dy).sqrt()
}

fn mix(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

/// RGBA pixels with straight (not premultiplied) alpha, `size` × `size`:
/// a dark glass tile with a white "V".
pub fn render(size: usize) -> Vec<u8> {
    let s = size as f32;
    let px = 1.0 / s; // one pixel in the -0.5..0.5 coordinates used below
    let mut out = vec![0u8; size * size * 4];
    for y in 0..size {
        for x in 0..size {
            let u = (x as f32 + 0.5) / s - 0.5;
            let v = (y as f32 + 0.5) / s - 0.5;

            let d_tile = sd_round_box(u, v, 0.47, 0.215);
            let a_tile = (0.5 - d_tile / px).clamp(0.0, 1.0);
            if a_tile <= 0.0 {
                continue;
            }
            // The tile: darker towards the bottom, a soft light from the top left.
            let mut c = mix([0.205, 0.235, 0.315], [0.045, 0.055, 0.085], smooth(-0.5, 0.5, v));
            let glow = 1.0 - smooth(0.0, 0.8, ((u + 0.28).powi(2) + (v + 0.5).powi(2)).sqrt());
            c = mix(c, [1.0, 1.0, 1.0], 0.16 * glow);
            // A thin bright rim, strongest at the top.
            let rim = 1.0 - smooth(0.0, (1.5 * px).max(0.014), -d_tile);
            c = mix(c, [1.0, 1.0, 1.0], rim * (0.42 - 0.34 * smooth(-0.5, 0.4, v)));
            // The mark.
            let tip = (0.0, 0.2);
            let d_v = sd_segment(u, v, (-0.19, -0.175), tip).min(sd_segment(u, v, (0.19, -0.175), tip)) - 0.058;
            let a_v = (0.5 - d_v / px).clamp(0.0, 1.0);
            // A hint of shadow under the mark gives it depth on larger sizes.
            let shade = (1.0 - smooth(0.0, 0.05, d_v - 0.004)) * 0.28;
            c = mix(c, [0.0, 0.0, 0.0], shade * (1.0 - a_v));
            c = mix(c, mix([1.0, 1.0, 1.0], [0.82, 0.87, 0.97], smooth(-0.2, 0.26, v)), a_v);

            let i = (y * size + x) * 4;
            out[i] = (c[0].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            out[i + 1] = (c[1].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            out[i + 2] = (c[2].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            out[i + 3] = (a_tile * 255.0 + 0.5) as u8;
        }
    }
    out
}

/// The icon as the bytes of a Windows `.ico` file with the usual sizes.
#[allow(dead_code)]
pub fn ico_file() -> Vec<u8> {
    const SIZES: [usize; 7] = [16, 24, 32, 48, 64, 128, 256];
    let mut images = Vec::new();
    for size in SIZES {
        let rgba = render(size);
        let mask_row = size.div_ceil(32) * 4;
        let mut img = Vec::with_capacity(40 + size * size * 4 + mask_row * size);
        img.extend_from_slice(&40u32.to_le_bytes()); // BITMAPINFOHEADER
        img.extend_from_slice(&(size as i32).to_le_bytes());
        img.extend_from_slice(&((size * 2) as i32).to_le_bytes()); // picture + mask
        img.extend_from_slice(&1u16.to_le_bytes());
        img.extend_from_slice(&32u16.to_le_bytes());
        img.extend_from_slice(&0u32.to_le_bytes());
        img.extend_from_slice(&((size * size * 4 + mask_row * size) as u32).to_le_bytes());
        img.extend_from_slice(&[0u8; 16]);
        for y in (0..size).rev() {
            for x in 0..size {
                let p = &rgba[(y * size + x) * 4..][..4];
                img.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
            }
        }
        img.resize(img.len() + mask_row * size, 0); // the mask: all opaque, alpha decides
        images.push((size, img));
    }
    let mut out = Vec::new();
    out.extend_from_slice(&[0, 0, 1, 0]);
    out.extend_from_slice(&(images.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * images.len();
    for (size, img) in &images {
        let side = if *size >= 256 { 0u8 } else { *size as u8 };
        out.extend_from_slice(&[side, side, 0, 0]);
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&32u16.to_le_bytes());
        out.extend_from_slice(&(img.len() as u32).to_le_bytes());
        out.extend_from_slice(&(offset as u32).to_le_bytes());
        offset += img.len();
    }
    for (_, img) in images {
        out.extend_from_slice(&img);
    }
    out
}
