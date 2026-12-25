//! X11 backend. It exists so that the whole program can be tested on Linux;
//! the supported system is Windows.
use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use vitro_core::msg::*;
use vitro_core::session::{CursorImage, Frame, InputSink, Pointer, ScreenSource};
use x11rb::connection::Connection;
use x11rb::protocol::xfixes::ConnectionExt as _;
use x11rb::protocol::xproto::{self, ConnectionExt, ImageFormat};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;

fn err<E: std::fmt::Display>(e: E) -> io::Error {
    io::Error::other(e.to_string())
}

/// The part of the screen that is shown and takes the mouse: x, y, width,
/// height packed into one number, for the thread that moves the pointer.
static VIEW: AtomicU64 = AtomicU64::new(0);

fn pack(r: (u16, u16, u16, u16)) -> u64 {
    (r.0 as u64) << 48 | (r.1 as u64) << 32 | (r.2 as u64) << 16 | r.3 as u64
}

fn view() -> (u16, u16, u16, u16) {
    let v = VIEW.load(Ordering::Relaxed);
    ((v >> 48) as u16, (v >> 32) as u16, (v >> 16) as u16, v as u16)
}

pub struct X11Screen {
    conn: RustConnection,
    root: u32,
    buf: Vec<u8>,
    /// The bench may ask for a second "monitor": a quarter of the screen.
    two: bool,
    current: usize,
    size: (u16, u16),
    xfixes: bool,
    cursor: Option<(u64, CursorImage)>,
    cursor_at: Instant,
}

impl X11Screen {
    pub fn open() -> io::Result<Self> {
        let (conn, screen) = x11rb::connect(None).map_err(err)?;
        let s = &conn.setup().roots[screen];
        let (root, size) = (s.root, (s.width_in_pixels, s.height_in_pixels));
        let xfixes = conn.xfixes_query_version(4, 0).ok().and_then(|c| c.reply().ok()).is_some();
        let two = cfg!(debug_assertions) && std::env::var("VITRO_BENCH_MONITORS").is_ok_and(|v| v == "2");
        VIEW.store(pack((0, 0, size.0, size.1)), Ordering::Relaxed);
        Ok(X11Screen { conn, root, buf: Vec::new(), two, current: 0, size, xfixes, cursor: None, cursor_at: Instant::now() })
    }

    fn rect(&self) -> (u16, u16, u16, u16) {
        if self.current == 1 {
            (0, 0, self.size.0 / 2, self.size.1 / 2)
        } else {
            (0, 0, self.size.0, self.size.1)
        }
    }

    fn look_at_cursor(&mut self) {
        self.cursor_at = Instant::now();
        let Some(c) = self.conn.xfixes_get_cursor_image().ok().and_then(|c| c.reply().ok()) else {
            self.cursor = None;
            return;
        };
        let shape = c.cursor_serial as u64 + 1;
        if self.cursor.as_ref().is_some_and(|(s, _)| *s == shape) {
            return;
        }
        // The server gives ARGB with the colours already multiplied by alpha.
        let mut rgba = Vec::with_capacity(c.cursor_image.len() * 4);
        for px in &c.cursor_image {
            let a = px >> 24;
            let un = |v: u32| if a == 0 { 0 } else { ((v * 255 + a / 2) / a).min(255) as u8 };
            rgba.extend_from_slice(&[un(px >> 16 & 255), un(px >> 8 & 255), un(px & 255), a as u8]);
        }
        self.cursor = Some((shape, CursorImage { width: c.width, height: c.height, hot_x: c.xhot, hot_y: c.yhot, rgba }));
    }
}

/// For trying out by hand what a viewer sees when the screen is locked:
/// while the file named in VITRO_BENCH_HIDE exists, the screen counts as hidden.
fn bench_hidden() -> bool {
    cfg!(debug_assertions) && std::env::var_os("VITRO_BENCH_HIDE").is_some_and(|f| std::path::Path::new(&f).exists())
}

impl ScreenSource for X11Screen {
    fn hidden(&self) -> bool {
        bench_hidden()
    }

    fn capture(&mut self, _wait: Duration) -> io::Result<Option<Frame<'_>>> {
        if bench_hidden() {
            return Ok(None);
        }
        let geo = self.conn.get_geometry(self.root).map_err(err)?.reply().map_err(err)?;
        if (geo.width, geo.height) != self.size {
            self.size = (geo.width, geo.height);
            VIEW.store(pack(self.rect()), Ordering::Relaxed);
        }
        let (x, y, w, h) = self.rect();
        let img = self.conn.get_image(ImageFormat::Z_PIXMAP, self.root, x as i16, y as i16, w, h, !0).map_err(err)?.reply().map_err(err)?;
        let (w, h) = (w as usize, h as usize);
        if img.data.len() < w * h * 4 {
            return Err(io::Error::other("unexpected X11 image format"));
        }
        self.buf = img.data;
        Ok(Some(Frame { data: &self.buf[..w * h * 4], width: w, height: h }))
    }

    fn monitors(&mut self) -> Vec<MonitorInfo> {
        let mut list = vec![MonitorInfo { width: self.size.0 as u32, height: self.size.1 as u32, primary: true }];
        if self.two {
            list.push(MonitorInfo { width: self.size.0 as u32 / 2, height: self.size.1 as u32 / 2, primary: false });
        }
        list
    }

    fn monitor(&self) -> usize {
        self.current
    }

    fn select_monitor(&mut self, index: usize) {
        if index < if self.two { 2 } else { 1 } {
            self.current = index;
            VIEW.store(pack(self.rect()), Ordering::Relaxed);
        }
    }

    fn pointer(&mut self) -> Option<Pointer> {
        if !self.xfixes {
            return None;
        }
        if self.cursor_at.elapsed() > Duration::from_millis(100) || self.cursor.is_none() {
            self.look_at_cursor();
        }
        let p = self.conn.query_pointer(self.root).ok()?.reply().ok()?;
        let (x, y, w, h) = self.rect();
        let across =
            |v: i16, from: u16, len: u16| ((v as i32 - from as i32).clamp(0, len as i32 - 1) as u32 * 65535 / (len.max(2) as u32 - 1)) as u16;
        Some(Pointer { shape: self.cursor.as_ref().map_or(0, |c| c.0), x: across(p.root_x, x, w), y: across(p.root_y, y, h) })
    }

    fn pointer_image(&mut self, shape: u64) -> Option<CursorImage> {
        self.cursor.as_ref().filter(|c| c.0 == shape).map(|c| c.1.clone())
    }
}

pub struct X11Input {
    conn: RustConnection,
    root: u32,
    keys: HashMap<u32, (u8, bool)>,
    held_keys: HashSet<u8>,
    held_buttons: HashSet<u8>,
}

impl X11Input {
    pub fn open() -> io::Result<Self> {
        let (conn, screen) = x11rb::connect(None).map_err(err)?;
        let setup = conn.setup();
        let root = setup.roots[screen].root;
        let (min, max) = (setup.min_keycode, setup.max_keycode);
        let map = conn.get_keyboard_mapping(min, max - min + 1).map_err(err)?.reply().map_err(err)?;
        let per = map.keysyms_per_keycode as usize;
        let mut keys = HashMap::new();
        for (i, syms) in map.keysyms.chunks(per).enumerate() {
            for (level, sym) in syms.iter().take(2).enumerate() {
                if *sym != 0 {
                    keys.entry(*sym).or_insert((min + i as u8, level == 1));
                }
            }
        }
        Ok(X11Input { conn, root, keys, held_keys: HashSet::new(), held_buttons: HashSet::new() })
    }

    fn fake(&self, kind: u8, detail: u8, x: i16, y: i16) {
        let _ = self.conn.xtest_fake_input(kind, detail, 0, self.root, x, y, 0);
        let _ = self.conn.flush();
    }

    fn keysym_for_vk(code: u16) -> Option<u32> {
        Some(match code {
            0x41..=0x5A => code as u32 + 0x20,
            0x30..=0x39 | 0x20 => code as u32,
            0x08 => 0xFF08,
            0x09 => 0xFF09,
            0x0D => 0xFF0D,
            0x1B => 0xFF1B,
            0x10 | 0xA0 => 0xFFE1,
            0x11 | 0xA2 => 0xFFE3,
            0x12 | 0xA4 => 0xFFE9,
            0x5B => 0xFFEB,
            0x21 => 0xFF55,
            0x22 => 0xFF56,
            0x23 => 0xFF57,
            0x24 => 0xFF50,
            0x25 => 0xFF51,
            0x26 => 0xFF52,
            0x27 => 0xFF53,
            0x28 => 0xFF54,
            0x2D => 0xFF63,
            0x2E => 0xFFFF,
            0x70..=0x7B => 0xFFBE + (code as u32 - 0x70),
            _ => return None,
        })
    }
}

impl InputSink for X11Input {
    fn mouse_move(&mut self, x: u16, y: u16) {
        let (vx, vy, vw, vh) = view();
        let px = (vx as u32 + x as u32 * (vw.max(1) as u32 - 1) / 65535) as i16;
        let py = (vy as u32 + y as u32 * (vh.max(1) as u32 - 1) / 65535) as i16;
        self.fake(xproto::MOTION_NOTIFY_EVENT, 0, px, py);
    }
    fn button(&mut self, button: u8, down: bool) {
        let b = match button {
            BTN_LEFT => 1,
            BTN_MIDDLE => 2,
            BTN_RIGHT => 3,
            BTN_BACK => 8,
            _ => 9,
        };
        if down {
            self.held_buttons.insert(b);
        } else {
            self.held_buttons.remove(&b);
        }
        self.fake(if down { xproto::BUTTON_PRESS_EVENT } else { xproto::BUTTON_RELEASE_EVENT }, b, 0, 0);
    }
    fn wheel(&mut self, dx: i16, dy: i16) {
        for (delta, plus, minus) in [(dy, 4u8, 5u8), (dx, 7, 6)] {
            let b = if delta > 0 { plus } else { minus };
            for _ in 0..(delta.unsigned_abs() / 120).min(20) {
                self.fake(xproto::BUTTON_PRESS_EVENT, b, 0, 0);
                self.fake(xproto::BUTTON_RELEASE_EVENT, b, 0, 0);
            }
        }
    }
    fn key(&mut self, code: u16, down: bool) {
        let Some((kc, _)) = Self::keysym_for_vk(code).and_then(|s| self.keys.get(&s).copied()) else {
            return;
        };
        if down {
            self.held_keys.insert(kc);
        } else {
            self.held_keys.remove(&kc);
        }
        self.fake(if down { xproto::KEY_PRESS_EVENT } else { xproto::KEY_RELEASE_EVENT }, kc, 0, 0);
    }
    fn text(&mut self, text: &str) {
        let shift = self.keys.get(&0xFFE1).map(|k| k.0);
        for ch in text.chars() {
            let sym = match ch {
                '\n' | '\r' => 0xFF0D,
                '\t' => 0xFF09,
                c if (c as u32) < 0x100 => c as u32,
                c => 0x0100_0000 + c as u32,
            };
            let Some((kc, shifted)) = self.keys.get(&sym).copied() else {
                continue;
            };
            if let (true, Some(s)) = (shifted, shift) {
                self.fake(xproto::KEY_PRESS_EVENT, s, 0, 0);
            }
            self.fake(xproto::KEY_PRESS_EVENT, kc, 0, 0);
            self.fake(xproto::KEY_RELEASE_EVENT, kc, 0, 0);
            if let (true, Some(s)) = (shifted, shift) {
                self.fake(xproto::KEY_RELEASE_EVENT, s, 0, 0);
            }
        }
    }
    fn release_all(&mut self) {
        for kc in std::mem::take(&mut self.held_keys) {
            self.fake(xproto::KEY_RELEASE_EVENT, kc, 0, 0);
        }
        for b in std::mem::take(&mut self.held_buttons) {
            self.fake(xproto::BUTTON_RELEASE_EVENT, b, 0, 0);
        }
    }
}
