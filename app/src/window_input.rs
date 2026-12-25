//! Input for a locally selected native window. The only destinations are its
//! client area and descendants in the same process. The last primary click
//! chooses a logical text recipient without consulting Windows keyboard focus.
use crate::native_window::Target;
use std::{io, sync::Arc};
use vitro_core::{msg::BTN_LEFT, session::InputSink};
use windows::Win32::{
    Foundation::{HWND, LPARAM, POINT, RECT, WPARAM},
    Graphics::Gdi::{ClientToScreen, ScreenToClient},
    UI::{
        HiDpi::{GetWindowDpiAwarenessContext, SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT},
        Input::KeyboardAndMouse::{IsWindowEnabled, MapVirtualKeyW, MAPVK_VK_TO_VSC},
        WindowsAndMessaging::*,
    },
};

pub(crate) fn open(window: Arc<Target>) -> io::Result<Box<dyn InputSink>> {
    let mut pid = 0;
    if !window.valid() || unsafe { GetWindowThreadProcessId(window.hwnd(), Some(&mut pid)) } == 0 || pid == 0 {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "window is no longer shared"));
    }
    Ok(Box::new(WindowInput { window, pid, pointer: None, focus: None, pressed: None }))
}

// Store a non-owning handle value, never a pointer to process memory. A child
// can disappear between messages, so recheck its thread and ancestry each time.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Control {
    handle: isize,
    thread: u32,
}

impl Control {
    fn hwnd(self) -> HWND {
        HWND(self.handle as _)
    }
}

struct WindowInput {
    window: Arc<Target>,
    pid: u32,
    pointer: Option<(u16, u16)>,
    focus: Option<Control>,
    pressed: Option<Control>,
}

// Capture and input meet in normalized coordinates. Resolve them in the
// receiving window's coordinate space, including on a scaled monitor.
struct RestoreDpi(DPI_AWARENESS_CONTEXT);

impl Drop for RestoreDpi {
    fn drop(&mut self) {
        unsafe {
            SetThreadDpiAwarenessContext(self.0);
        }
    }
}

fn coordinate(value: u16, extent: usize) -> Option<i32> {
    if !(1..=32768).contains(&extent) {
        return None;
    }
    Some(((value as usize * (extent - 1) + 32767) / 65535) as i32)
}

fn point_param(point: POINT) -> Option<LPARAM> {
    let x = i16::try_from(point.x).ok()? as u16 as u32;
    let y = i16::try_from(point.y).ok()? as u16 as u32;
    Some(LPARAM((x | (y << 16)) as isize))
}

impl WindowInput {
    fn control(&self, mut hwnd: HWND) -> Option<Control> {
        let root = self.window.hwnd();
        let mut recipient = None;
        for _ in 0..32 {
            let mut pid = 0;
            let thread = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
            if thread == 0 || pid != self.pid || !unsafe { IsWindowVisible(hwnd).as_bool() && IsWindowEnabled(hwnd).as_bool() } {
                return None;
            }
            recipient.get_or_insert(Control { handle: hwnd.0 as isize, thread });
            if hwnd == root {
                return recipient;
            }
            hwnd = unsafe { GetAncestor(hwnd, GA_PARENT) };
            if hwnd.is_invalid() {
                return None;
            }
        }
        None
    }

    fn hit(&self) -> Option<(Control, POINT, POINT)> {
        let (x, y) = self.pointer?;
        let mut hwnd = self.window.hwnd();
        if !self.window.valid() {
            return None;
        }
        let prior = unsafe { SetThreadDpiAwarenessContext(GetWindowDpiAwarenessContext(hwnd)) };
        if prior.0.is_null() {
            return None;
        }
        let _restore = RestoreDpi(prior);
        let (w, h) = self.window.client_size()?;
        let mut screen = POINT { x: coordinate(x, w)?, y: coordinate(y, h)? };
        if !unsafe { ClientToScreen(hwnd, &mut screen).as_bool() } {
            return None;
        }
        for _ in 0..32 {
            let mut p = screen;
            let mut rect = RECT::default();
            unsafe {
                if !ScreenToClient(hwnd, &mut p).as_bool() {
                    return None;
                }
                GetClientRect(hwnd, &mut rect).ok()?;
                if p.x < 0 || p.y < 0 || p.x >= rect.right || p.y >= rect.bottom {
                    return None;
                }
                let next = ChildWindowFromPointEx(hwnd, p, CWP_SKIPINVISIBLE | CWP_SKIPTRANSPARENT);
                if next == hwnd {
                    return Some((self.control(hwnd)?, p, screen));
                }
                let mut pid = 0;
                if next.is_invalid() || GetAncestor(next, GA_PARENT) != hwnd || GetWindowThreadProcessId(next, Some(&mut pid)) == 0 || pid != self.pid
                {
                    return None;
                }
                hwnd = next;
            }
        }
        None
    }

    fn send(&self, to: Control, msg: u32, w: usize, l: LPARAM) -> bool {
        if self.window.client_size().is_none() || self.control(to.hwnd()) != Some(to) || !self.window.valid() {
            return false;
        }
        // A denied or hung destination stops delivery. No alternate recipient
        // or asynchronous replay into a future session.
        let flags = SMTO_BLOCK | SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT;
        // A focus change in another window owned by the same UI thread
        // may be waiting for the compositor. Give a click or character a
        // longer deadline than motion without adding latency on success.
        let timeout = if msg == WM_MOUSEMOVE { 35 } else { 250 };
        let ok = unsafe { SendMessageTimeoutW(to.hwnd(), msg, WPARAM(w), l, flags, timeout, None).0 != 0 };
        #[cfg(test)]
        if !ok {
            eprintln!("Test window rejected message {msg:#x}: {}", std::io::Error::last_os_error());
        }
        ok
    }

    fn cancel_drag(&mut self) {
        if let Some(to) = self.pressed.take() {
            self.focus = None;
            self.send(to, WM_CANCELMODE, 0, LPARAM(0));
        }
    }

    fn character(&mut self, unit: u16) -> bool {
        let Some(to) = self.focus else { return false };
        if !unsafe { IsWindowUnicode(to.hwnd()).as_bool() } || !self.send(to, WM_CHAR, unit as usize, LPARAM(1)) {
            self.focus = None;
            return false;
        }
        true
    }
}

impl InputSink for WindowInput {
    fn mouse_move(&mut self, x: u16, y: u16) {
        self.pointer = Some((x, y));
        let Some((to, local, _)) = self.hit() else {
            self.cancel_drag();
            return;
        };
        if self.pressed.is_some_and(|p| p != to) {
            self.cancel_drag();
        }
        if let Some(pos) = point_param(local) {
            self.send(to, WM_MOUSEMOVE, usize::from(self.pressed.is_some()), pos);
        }
    }

    fn button(&mut self, button: u8, down: bool) {
        // No context menus, auxiliary navigation or non-client buttons.
        if button != BTN_LEFT {
            return;
        }
        if down {
            self.cancel_drag();
            self.focus = None;
        }
        let Some((to, local, _)) = self.hit() else {
            self.cancel_drag();
            return;
        };
        let Some(pos) = point_param(local) else {
            self.cancel_drag();
            return;
        };
        if down {
            if self.send(to, WM_LBUTTONDOWN, 1, pos) {
                self.pressed = Some(to);
                self.focus = Some(to);
            }
        } else if self.pressed == Some(to) {
            self.pressed = None;
            if !self.send(to, WM_LBUTTONUP, 0, pos) {
                self.focus = None;
            }
        } else {
            self.cancel_drag();
        }
    }

    fn wheel(&mut self, dx: i16, dy: i16) {
        let Some((to, _, screen)) = self.hit() else { return };
        let Some(pos) = point_param(screen) else { return };
        for (msg, delta) in [(WM_MOUSEWHEEL, dy), (WM_MOUSEHWHEEL, dx)] {
            if delta != 0 && !self.send(to, msg, (delta as u16 as usize) << 16, pos) {
                break;
            }
        }
    }

    fn key(&mut self, code: u16, down: bool) {
        let Some(to) = self.focus else { return };
        if !down {
            return;
        }
        match code {
            8 | 13 => {
                self.character(code);
            }
            // Page Up/Down, End, Home, arrows and Delete. Complete each
            // press immediately so no virtual modifier or held key survives.
            33..=40 | 46 => {
                let scan = unsafe { MapVirtualKeyW(code as u32, MAPVK_VK_TO_VSC) } & 255;
                let bits = 1 | (scan << 16) | (1 << 24);
                if !self.send(to, WM_KEYDOWN, code as usize, LPARAM(bits as isize))
                    || !self.send(to, WM_KEYUP, code as usize, LPARAM((bits | 0xc000_0000) as isize))
                {
                    self.focus = None;
                }
            }
            _ => {}
        }
    }

    fn text(&mut self, text: &str) {
        if text.len() > 4096 {
            return;
        }
        let mut cr = false;
        for c in text.chars() {
            let skip_lf = cr && c == '\n';
            cr = c == '\r';
            if skip_lf || (c.is_control() && !matches!(c, '\r' | '\n' | '\t')) {
                continue;
            }
            let c = if c == '\n' { '\r' } else { c };
            for &unit in c.encode_utf16(&mut [0; 2]).iter() {
                if !self.character(unit) {
                    return;
                }
            }
        }
    }

    fn release_all(&mut self) {
        self.cancel_drag();
        self.pointer = None;
        self.focus = None;
    }
}

impl Drop for WindowInput {
    fn drop(&mut self) {
        self.release_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_only_representable_client_and_wheel_positions() {
        assert_eq!(coordinate(0, 1920), Some(0));
        assert_eq!(coordinate(65535, 1920), Some(1919));
        assert_eq!(coordinate(32768, 1920), Some(960));
        assert_eq!(coordinate(65535, 1), Some(0));
        assert_eq!(coordinate(4000, 0), None);
        assert_eq!(coordinate(4000, 32769), None);
        assert_eq!(point_param(POINT { x: -1, y: 20 }).unwrap().0, 0x0014_ffff);
        assert!(point_param(POINT { x: 33000, y: 50 }).is_none());
    }
}
