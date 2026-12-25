//! Input for a locally selected native window. The only destinations are its
//! client area and descendants in the same process. The last primary click
//! chooses a logical text recipient without consulting Windows keyboard focus.
//!
//! Every message goes straight to the window, so the person at this computer
//! keeps the real mouse and keyboard. Five rules follow from that:
//!
//! * A key is a complete press: down, character, up. A browser deletes on the
//!   key message and a plain edit box on the character, and a browser accepts
//!   the character of Enter only between the press and the release of Enter.
//! * The receiving thread is shown the modifier keys of the remote person for
//!   the length of a press. It otherwise reads the keyboard of this computer,
//!   or a state left over from the time its window last had the keyboard.
//! * The control that took the press of the button keeps the pointer until the
//!   release, as it would with a real mouse capture.
//! * A wheel message carries whole notches of 120 and is not thrown away by a
//!   Chromium window that lies under another window.
//! * A click does not take the front and the keyboard from the person at this
//!   computer while they work in another window of the same program.
//!
//! Files that the remote person drops on the window go to the control at that
//! place if it, or a window around it, asked Windows for dropped files. That
//! is the classic way (`DragAcceptFiles`, `WM_DROPFILES`). A browser and most
//! newer programs take files only from a drag of the real mouse, which belongs
//! to the person at this computer; they are not given the files.
use crate::native_window::Target;
use std::{
    io,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use vitro_core::{msg::BTN_LEFT, session::InputSink};
use windows::Win32::{
    Foundation::{HWND, LPARAM, POINT, RECT, WPARAM},
    Graphics::Gdi::{ClientToScreen, ScreenToClient},
    System::Threading::{AttachThreadInput, GetCurrentThreadId},
    UI::{
        HiDpi::{GetWindowDpiAwarenessContext, SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT},
        Input::KeyboardAndMouse::{GetDoubleClickTime, GetKeyboardState, IsWindowEnabled, MapVirtualKeyW, SetKeyboardState, MAPVK_VK_TO_VSC},
        WindowsAndMessaging::*,
    },
};

const KEY_SHIFT: u16 = 16;
const KEY_CONTROL: u16 = 17;
const KEY_ENTER: u16 = 13;
// The key flags of a mouse message.
const HELD_BUTTON: usize = 1;
const HELD_SHIFT: usize = 4;
const HELD_CONTROL: usize = 8;

pub(crate) fn open(window: Arc<Target>) -> io::Result<Box<dyn InputSink>> {
    let mut pid = 0;
    if !window.valid() || unsafe { GetWindowThreadProcessId(window.hwnd(), Some(&mut pid)) } == 0 || pid == 0 {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "window is no longer shared"));
    }
    Ok(Box::new(WindowInput { window, pid, pointer: None, focus: None, pressed: None, shift: false, ctrl: false, click: None }))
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

/// The last press of the primary button, kept to recognise a double click.
struct Click {
    to: Control,
    at: POINT,
    when: Instant,
    doubled: bool,
}

struct WindowInput {
    window: Arc<Target>,
    pid: u32,
    pointer: Option<(u16, u16)>,
    focus: Option<Control>,
    pressed: Option<Control>,
    shift: bool,
    ctrl: bool,
    click: Option<Click>,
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

/// What one accepted key does: whether it is on the extended part of the
/// keyboard and which character Windows would translate the press to.
/// Letters, digits and signs come here only together with Ctrl; without it
/// they arrive as text.
fn translate(code: u16, ctrl: bool) -> Option<(bool, Option<u16>)> {
    Some(match code {
        8 => (false, Some(if ctrl { 0x7f } else { 8 })),
        9 => (false, (!ctrl).then_some(9)),
        13 => (false, Some(if ctrl { 10 } else { 13 })),
        27 => (false, (!ctrl).then_some(27)),
        // Page Up/Down, End, Home, the arrows, Insert and Delete.
        33..=40 | 45 | 46 => (true, None),
        65..=90 if ctrl => (false, Some(code - 64)),
        // Digits, and plus and minus for the zoom of a page.
        48..=57 | 0xbb | 0xbd if ctrl => (false, None),
        // F2 to F9 and F12. F1, F10 and F11 open a help window, a menu or
        // a full screen that the remote person cannot see or leave.
        113..=120 | 123 => (false, None),
        _ => return None,
    })
}

/// While this lives, the thread that receives the messages sees the modifier
/// keys of the remote person: not the keys held at this computer and not what
/// was held when its window last had the keyboard. Windows keeps that state
/// per input queue, so the queues are joined for the length of the press.
struct Modifiers {
    ours: u32,
    theirs: u32,
    saved: Option<[u8; 256]>,
}

impl Modifiers {
    fn force(theirs: u32, shift: bool, ctrl: bool) -> Self {
        unsafe {
            let ours = GetCurrentThreadId();
            // The calling thread needs an input queue of its own first.
            let _ = IsGUIThread(true);
            let mut state = Self { ours, theirs: 0, saved: None };
            if ours == theirs || !AttachThreadInput(ours, theirs, true).as_bool() {
                return state;
            }
            state.theirs = theirs;
            let mut keys = [0u8; 256];
            if GetKeyboardState(&mut keys).is_ok() {
                state.saved = Some(keys);
                state.set(shift, ctrl);
            }
            state
        }
    }

    fn set(&mut self, shift: bool, ctrl: bool) {
        let Some(mut keys) = self.saved else { return };
        // Shift, Ctrl and Alt: the common key, the left one and the right one.
        for (group, down) in [([0x10usize, 0xa0, 0xa1], shift), ([0x11, 0xa2, 0xa3], ctrl), ([0x12, 0xa4, 0xa5], false)] {
            for (i, key) in group.into_iter().enumerate() {
                keys[key] = if down && i < 2 { keys[key] | 0x80 } else { keys[key] & 0x7f };
            }
        }
        // The two Windows keys.
        keys[0x5b] &= 0x7f;
        keys[0x5c] &= 0x7f;
        unsafe {
            let _ = SetKeyboardState(&keys);
        }
    }
}

impl Drop for Modifiers {
    fn drop(&mut self) {
        unsafe {
            if let Some(saved) = self.saved {
                let _ = SetKeyboardState(&saved);
            }
            if self.theirs != 0 {
                let _ = AttachThreadInput(self.ours, self.theirs, false);
            }
        }
    }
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

    /// Coordinates are those of the receiving window until the guard drops.
    fn dpi(&self) -> Option<RestoreDpi> {
        if !self.window.valid() {
            return None;
        }
        let prior = unsafe { SetThreadDpiAwarenessContext(GetWindowDpiAwarenessContext(self.window.hwnd())) };
        (!prior.0.is_null()).then_some(RestoreDpi(prior))
    }

    /// Where the pointer of the remote person is on the screen of this computer.
    fn place(&self) -> Option<POINT> {
        let (x, y) = self.pointer?;
        let (w, h) = self.window.client_size()?;
        let mut screen = POINT { x: coordinate(x, w)?, y: coordinate(y, h)? };
        unsafe { ClientToScreen(self.window.hwnd(), &mut screen).as_bool() }.then_some(screen)
    }

    /// The same place as seen by a control that keeps the pointer. It may lie
    /// outside the control while the button is held.
    fn local(&self, to: Control) -> Option<LPARAM> {
        let mut point = self.place()?;
        if !unsafe { ScreenToClient(to.hwnd(), &mut point).as_bool() } {
            return None;
        }
        point_param(point)
    }

    fn hit(&self) -> Option<(Control, POINT, POINT)> {
        let screen = self.place()?;
        let mut hwnd = self.window.hwnd();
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

    /// The keys that a mouse message reports as held.
    fn held(&self, button: bool) -> usize {
        usize::from(button) * HELD_BUTTON | usize::from(self.shift) * HELD_SHIFT | usize::from(self.ctrl) * HELD_CONTROL
    }

    fn cancel_drag(&mut self) {
        if let Some(to) = self.pressed.take() {
            self.focus = None;
            self.send(to, WM_CANCELMODE, 0, LPARAM(0));
        }
    }

    /// True for the second press of a double click on a control that asked
    /// Windows for double clicks. Windows makes this decision for a real mouse.
    fn doubled(&mut self, to: Control, at: POINT) -> bool {
        let now = Instant::now();
        let (limit, width, height) = unsafe {
            (Duration::from_millis(GetDoubleClickTime() as u64), GetSystemMetrics(SM_CXDOUBLECLK).max(2), GetSystemMetrics(SM_CYDOUBLECLK).max(2))
        };
        let again = self.click.as_ref().is_some_and(|c| {
            !c.doubled
                && c.to == to
                && now.duration_since(c.when) <= limit
                && (c.at.x - at.x).abs() * 2 <= width
                && (c.at.y - at.y).abs() * 2 <= height
        });
        let doubled = again && unsafe { GetClassLongPtrW(to.hwnd(), GCL_STYLE) } as u32 & CS_DBLCLKS.0 != 0;
        self.click = Some(Click { to, at, when: now, doubled });
        doubled
    }

    /// Waits until the window has taken what Windows had queued for it. After a
    /// movement a browser asks Windows to be told when the pointer leaves the
    /// window. The real pointer is elsewhere, so the word that it left is in the
    /// queue at once. Read after a press it means that the button is up again:
    /// no selection with the pointer would begin. A window looks at its queue
    /// between two messages that are sent to it.
    fn settle(&self, to: Control) -> bool {
        (0..3).all(|_| self.send(to, WM_NULL, 0, LPARAM(0)))
    }

    /// One complete press of a key. The release is sent even if the character
    /// was refused, so that the program never keeps a key held.
    fn press(&self, to: Control, code: u16, extended: bool, character: Option<u16>) -> bool {
        let scan = unsafe { MapVirtualKeyW(code as u32, MAPVK_VK_TO_VSC) } & 255;
        let bits = 1 | (scan << 16) | (u32::from(extended) << 24);
        if !self.send(to, WM_KEYDOWN, code as usize, LPARAM(bits as isize)) {
            return false;
        }
        let typed = character.is_none_or(|c| self.send(to, WM_CHAR, c as usize, LPARAM(bits as isize)));
        self.send(to, WM_KEYUP, code as usize, LPARAM((bits | 0xc000_0000) as isize)) && typed
    }

    fn character(&mut self, to: Control, unit: u16) -> bool {
        if !self.send(to, WM_CHAR, unit as usize, LPARAM(1)) {
            self.focus = None;
            return false;
        }
        true
    }

    /// The window that takes files dropped at the pointer, and that place in
    /// its own coordinates: the control there, or the nearest window around
    /// it that asked Windows for dropped files. Windows looks for it the same
    /// way when a file is dropped with the mouse.
    fn taker(&self) -> Option<(Control, POINT)> {
        let (to, _, screen) = self.hit()?;
        let root = self.window.hwnd();
        let mut hwnd = to.hwnd();
        for _ in 0..32 {
            let control = self.control(hwnd)?;
            if unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32 & WS_EX_ACCEPTFILES.0 != 0 {
                let mut at = screen;
                return unsafe { ScreenToClient(hwnd, &mut at).as_bool() }.then_some((control, at));
            }
            if hwnd == root {
                return None;
            }
            hwnd = unsafe { GetAncestor(hwnd, GA_PARENT) };
        }
        None
    }

    /// A browser takes text only in the active window of its thread. If that is
    /// another of its windows and nobody works there, change to the window of
    /// the remote person.
    fn activate(&self, to: Control) {
        let root = self.window.hwnd();
        if self.chromium(to) && self.window.valid() && front::other(root, self.pid).is_some() && !front::working() {
            front::bring(root);
        }
    }

    /// Chrome, Edge, Yandex Browser, Opera and programs built on Electron or
    /// CEF. They take a line break only from a press of Enter.
    fn chromium(&self, to: Control) -> bool {
        let mut buf = [0u16; 64];
        [to.hwnd(), self.window.hwnd()].into_iter().any(|hwnd| {
            let n = unsafe { GetClassNameW(hwnd, &mut buf) };
            n > 0 && String::from_utf16_lossy(&buf[..n as usize]).starts_with("Chrome_")
        })
    }
}

impl InputSink for WindowInput {
    fn mouse_move(&mut self, x: u16, y: u16) {
        self.pointer = Some((x, y));
        let Some(_dpi) = self.dpi() else {
            self.cancel_drag();
            return;
        };
        if let Some(to) = self.pressed {
            // A selection, a slider or a scroll bar follows the pointer
            // also after it has left the control.
            match self.local(to) {
                Some(pos) => {
                    self.send(to, WM_MOUSEMOVE, self.held(true), pos);
                }
                None => self.cancel_drag(),
            }
            return;
        }
        let Some((to, local, _)) = self.hit() else { return };
        if let Some(pos) = point_param(local) {
            self.send(to, WM_MOUSEMOVE, self.held(false), pos);
        }
    }

    fn button(&mut self, button: u8, down: bool) {
        // No context menus, auxiliary navigation or non-client buttons.
        if button != BTN_LEFT {
            return;
        }
        let Some(_dpi) = self.dpi() else {
            self.cancel_drag();
            return;
        };
        if down {
            self.cancel_drag();
            self.focus = None;
            let Some((to, local, screen)) = self.hit() else { return };
            let Some(pos) = point_param(local) else { return };
            let msg = if self.doubled(to, screen) { WM_LBUTTONDBLCLK } else { WM_LBUTTONDOWN };
            let other = front::other(self.window.hwnd(), self.pid);
            let working = other.is_some() && front::working();
            let kept = other.filter(|_| working).map(front::keep);
            if other.is_some() && self.chromium(to) {
                // Active before the press, the window has less to rearrange
                // after it. Windows reports the place of the real pointer to
                // the pressed page then, again without a button.
                front::bring(self.window.hwnd());
                if !working {
                    // Nobody is held up by a moment more.
                    std::thread::sleep(front::PAUSE);
                }
            }
            let ready = self.settle(to);
            if ready && kept.is_some() {
                front::occupy(to.hwnd());
            }
            if ready && self.send(to, msg, self.held(true), pos) {
                self.pressed = Some(to);
                self.focus = Some(to);
            }
        } else if let Some(to) = self.pressed.take() {
            let released = self.local(to).is_some_and(|pos| self.send(to, WM_LBUTTONUP, self.held(false), pos));
            if !released {
                self.focus = None;
                self.send(to, WM_CANCELMODE, 0, LPARAM(0));
            }
        }
    }

    fn wheel(&mut self, dx: i16, dy: i16) {
        // One direction at a time. Chromium takes a vertical message for a
        // horizontal one when both reach it in the same instant.
        let (msg, delta) = if dy.unsigned_abs() >= dx.unsigned_abs() { (WM_MOUSEWHEEL, dy) } else { (WM_MOUSEHWHEEL, dx) };
        if delta == 0 {
            return;
        }
        let Some(_dpi) = self.dpi() else { return };
        let Some((to, _, screen)) = self.hit() else { return };
        let Some(pos) = point_param(screen) else { return };
        // Chromium asks Windows which window lies at the place of the wheel. If
        // that is another program it drops the message, and if it is another of
        // its own windows it scrolls that one. The selected window usually lies
        // behind other windows, so cover the place for the length of the call.
        let under = unsafe { WindowFromPoint(screen) };
        let _cover = if self.control(under).is_none() { shield::cover(screen) } else { None };
        self.send(to, msg, self.held(self.pressed.is_some()) | ((delta as u16 as usize) << 16), pos);
    }

    fn key(&mut self, code: u16, down: bool) {
        match code {
            KEY_SHIFT => return self.shift = down,
            KEY_CONTROL => return self.ctrl = down,
            _ => {}
        }
        // Complete each press at once so that no key stays held.
        if !down {
            return;
        }
        let Some(to) = self.focus else { return };
        let Some((extended, character)) = translate(code, self.ctrl) else { return };
        self.activate(to);
        let _state = Modifiers::force(to.thread, self.shift, self.ctrl);
        if !self.press(to, code, extended, character) {
            self.focus = None;
        }
    }

    fn text(&mut self, text: &str) {
        if text.len() > 4096 {
            return;
        }
        let Some(to) = self.focus else { return };
        self.activate(to);
        let mut state = Modifiers::force(to.thread, false, false);
        let chromium = self.chromium(to);
        let mut cr = false;
        for c in text.chars() {
            let skip_lf = cr && c == '\n';
            cr = c == '\r';
            if skip_lf || (c.is_control() && !matches!(c, '\r' | '\n' | '\t')) {
                continue;
            }
            if chromium && matches!(c, '\r' | '\n') {
                // Shift+Enter is a new line in a multi-line field and never
                // "send" in a chat.
                state.set(true, false);
                let typed = self.press(to, KEY_ENTER, false, Some(KEY_ENTER));
                state.set(false, false);
                if !typed {
                    self.focus = None;
                    return;
                }
                continue;
            }
            let c = if c == '\n' { '\r' } else { c };
            for &unit in c.encode_utf16(&mut [0; 2]).iter() {
                if !self.character(to, unit) {
                    return;
                }
            }
        }
    }

    fn drop_files(&mut self, x: u16, y: u16, paths: &[PathBuf]) -> bool {
        self.pointer = Some((x, y));
        let Some(_dpi) = self.dpi() else { return false };
        let Some((to, at)) = self.taker() else { return false };
        // Windows copies the list into the other program while the message is
        // posted, and waits for that program. Do not wait for one that hangs.
        if !self.send(to, WM_NULL, 0, LPARAM(0)) {
            return false;
        }
        let Some(list) = dropped::list(at, paths) else { return false };
        dropped::post(to.hwnd(), list, self.pid != std::process::id())
    }

    fn release_all(&mut self) {
        self.cancel_drag();
        self.pointer = None;
        self.focus = None;
        self.shift = false;
        self.ctrl = false;
        self.click = None;
    }
}

impl Drop for WindowInput {
    fn drop(&mut self) {
        self.release_all();
    }
}

/// Files for a program that takes them the classic way: it asked Windows for
/// dropped files and reads the message `WM_DROPFILES`.
mod dropped {
    use std::{os::windows::ffi::OsStrExt, path::PathBuf};
    use windows::Win32::{
        Foundation::{GlobalFree, HGLOBAL, HWND, LPARAM, POINT, WPARAM},
        System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GHND},
        UI::{
            Shell::DROPFILES,
            WindowsAndMessaging::{PostMessageW, WM_DROPFILES},
        },
    };

    /// The list as Windows hands it over: a header with the place of the drop
    /// in the window, then each path with a zero at its end and one more zero
    /// after the last.
    pub(super) fn list(at: POINT, paths: &[PathBuf]) -> Option<HGLOBAL> {
        let mut names: Vec<u16> = Vec::new();
        for path in paths {
            let from = names.len();
            names.extend(path.as_os_str().encode_wide());
            // An empty name or a zero inside one would end the list early.
            if names.len() == from || names[from..].contains(&0) {
                return None;
            }
            names.push(0);
        }
        if names.is_empty() {
            return None;
        }
        names.push(0);
        let head = DROPFILES { pFiles: size_of::<DROPFILES>() as u32, pt: at, fNC: false.into(), fWide: true.into() };
        unsafe {
            let block = GlobalAlloc(GHND, size_of::<DROPFILES>() + names.len() * 2).ok()?;
            let memory = GlobalLock(block).cast::<u8>();
            if memory.is_null() {
                let _ = GlobalFree(block);
                return None;
            }
            std::ptr::copy_nonoverlapping(std::ptr::from_ref(&head).cast::<u8>(), memory, size_of::<DROPFILES>());
            std::ptr::copy_nonoverlapping(names.as_ptr().cast::<u8>(), memory.add(size_of::<DROPFILES>()), names.len() * 2);
            let _ = GlobalUnlock(block);
            Some(block)
        }
    }

    /// Hands the list to the window. The program that reads the list frees it
    /// (`DragFinish`). For a window of another program Windows gives that
    /// program a copy and frees ours itself while it posts the message, so the
    /// list is ours to free only if a window of this process did not get it.
    pub(super) fn post(to: HWND, list: HGLOBAL, foreign: bool) -> bool {
        let posted = unsafe { PostMessageW(to, WM_DROPFILES, WPARAM(list.0 as usize), LPARAM(0)) }.is_ok();
        if !posted && !foreign {
            unsafe {
                let _ = GlobalFree(list);
            }
        }
        posted
    }
}

/// The windows of one program often share a thread, and a thread has one active
/// window. A browser makes a window active and brings it to the front at every
/// press of the button in it. While the person at this computer works in
/// another window of the same browser, a click of the remote person would take
/// the screen and the keyboard away from them, and what they type next would
/// land in the page of the remote person.
///
/// So their window stays on top for the length of the press and is the active
/// one again right after it. The click, a selection with the pointer and the
/// wheel work all the same. Only text needs the active window: the remote
/// person can type there when the person at this computer has not touched the
/// mouse and the keyboard for a few seconds.
///
/// Windows of different programs need none of this. Windows does not let a
/// program in the background come to the front by itself.
pub(crate) mod front {
    use windows::Win32::{
        Foundation::{HWND, LPARAM, WPARAM},
        System::{
            SystemInformation::GetTickCount,
            Threading::{AttachThreadInput, GetCurrentThreadId},
        },
        UI::{
            Input::KeyboardAndMouse::{GetLastInputInfo, ReleaseCapture, SetFocus, LASTINPUTINFO},
            WindowsAndMessaging::*,
        },
    };

    pub(crate) const WORKING_MS: u32 = 3000;
    /// How long a window of a browser takes to look like the active one.
    pub(super) const PAUSE: std::time::Duration = std::time::Duration::from_millis(30);

    /// Empty messages for a pressed page, enough for a few milliseconds. A
    /// queue takes ten thousand.
    const QUEUED: usize = 400;

    /// Whether the person at this computer used the mouse or the keyboard in
    /// the last seconds. Messages of a remote person do not count here.
    pub(crate) fn working() -> bool {
        #[cfg(test)]
        if let Some(assumed) = *ASSUME.lock().unwrap() {
            return assumed;
        }
        let mut last = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
        let idle = unsafe { GetLastInputInfo(&mut last).as_bool().then(|| GetTickCount().wrapping_sub(last.dwTime)) };
        // The two clocks can differ a little: an event may lie ahead.
        idle.is_some_and(|ms| ms < WORKING_MS || ms > u32::MAX - 1000)
    }

    /// The answer of `working` for a test. Under Wine a released button counts
    /// as input, and on a real desktop the tester may touch the mouse.
    #[cfg(test)]
    pub(crate) static ASSUME: std::sync::Mutex<Option<bool>> = std::sync::Mutex::new(None);

    /// The window in front, if it is another one of the same program.
    pub(super) fn other(root: HWND, pid: u32) -> Option<HWND> {
        unsafe {
            let front = GetForegroundWindow();
            (owner(front) == pid && GetAncestor(front, GA_ROOTOWNER) != root).then_some(front)
        }
    }

    fn owner(hwnd: HWND) -> u32 {
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        pid
    }

    /// Joined to the thread that has the front, a thread may give it away.
    fn joined(to: HWND, work: impl FnOnce()) {
        unsafe {
            let (ours, theirs) = (GetCurrentThreadId(), GetWindowThreadProcessId(to, None));
            let _ = IsGUIThread(true);
            let joined = theirs != 0 && theirs != ours && AttachThreadInput(ours, theirs, true).as_bool();
            work();
            if joined {
                let _ = AttachThreadInput(ours, theirs, false);
            }
        }
    }

    pub(crate) fn bring(window: HWND) {
        joined(unsafe { GetForegroundWindow() }, || unsafe {
            let _ = SetForegroundWindow(window);
        });
    }

    /// Gives the thread of a window something to read before it looks at the
    /// mouse. A pressed page takes the mouse for itself. If the thread looked
    /// at the mouse before `Kept` gives it back, the page would learn where the
    /// real pointer is, without a button held there, and drop the selection
    /// that the press began. Windows hands out posted messages before the mouse.
    pub(super) fn occupy(window: HWND) {
        for _ in 0..QUEUED {
            if unsafe { PostMessageW(window, WM_NULL, WPARAM(0), LPARAM(0)) }.is_err() {
                break;
            }
        }
    }

    /// The window keeps the front while this lives.
    pub(super) struct Kept {
        window: HWND,
        focus: HWND,
        lifted: bool,
    }

    const IN_PLACE: SET_WINDOW_POS_FLAGS = SET_WINDOW_POS_FLAGS(SWP_NOMOVE.0 | SWP_NOSIZE.0 | SWP_NOACTIVATE.0);

    pub(super) fn keep(window: HWND) -> Kept {
        unsafe {
            let mut info = GUITHREADINFO { cbSize: size_of::<GUITHREADINFO>() as u32, ..Default::default() };
            let known = GetGUIThreadInfo(GetWindowThreadProcessId(window, None), &mut info).is_ok();
            // On top of all windows it does not disappear behind the other
            // one even for a moment.
            let above = GetWindowLongPtrW(window, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0;
            let lifted = !above && SetWindowPos(window, HWND_TOPMOST, 0, 0, 0, 0, IN_PLACE).is_ok();
            Kept { window, focus: if known { info.hwndFocus } else { HWND::default() }, lifted }
        }
    }

    impl Drop for Kept {
        fn drop(&mut self) {
            unsafe {
                let now = GetForegroundWindow();
                // Another program in front is a choice of the person here.
                if now != self.window && owner(now) == owner(self.window) {
                    joined(now, || {
                        // The pressed page holds the mouse. In the thread that
                        // has the front this is the real one: every movement
                        // and click of the person here would go to that page.
                        let _ = ReleaseCapture();
                        let _ = SetForegroundWindow(self.window);
                        if IsChild(self.window, self.focus).as_bool() {
                            let _ = SetFocus(self.focus);
                        }
                    });
                }
                if self.lifted {
                    let _ = SetWindowPos(self.window, HWND_NOTOPMOST, 0, 0, 0, 0, IN_PLACE);
                }
            }
        }
    }
}

/// A window of three pixels that makes Chromium accept a wheel message for a
/// window that lies under another one. Chromium leaves the message alone if
/// the window at the place of the wheel belongs to the touchpad driver of a
/// ThinkPad, and it knows that driver by the name of its window class
/// (`ui/base/win/mouse_wheel_util.cc`). The window is nearly transparent, never
/// takes the keyboard and is shown only while a wheel message is delivered.
mod shield {
    use std::sync::{mpsc, Mutex, MutexGuard, OnceLock};
    use std::time::Duration;
    use windows::{
        core::{w, PCWSTR},
        Win32::{
            Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM},
            System::LibraryLoader::GetModuleHandleW,
            UI::WindowsAndMessaging::*,
        },
    };

    pub(super) const CLASS: PCWSTR = w!("SynTrackCursorWindowClass");
    static WINDOW: OnceLock<Option<isize>> = OnceLock::new();
    static BUSY: Mutex<()> = Mutex::new(());

    unsafe extern "system" fn procedure(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        unsafe { DefWindowProcW(hwnd, msg, w, l) }
    }

    // A window needs a thread that answers its messages at any time. The
    // thread that delivers input sleeps while a space is idle.
    fn window() -> Option<HWND> {
        let handle = WINDOW.get_or_init(|| {
            let (tx, rx) = mpsc::channel();
            let made = std::thread::Builder::new().name("Vitro wheel".into()).spawn(move || unsafe {
                let instance = HINSTANCE(GetModuleHandleW(None).map(|m| m.0).unwrap_or_default());
                let class = WNDCLASSW { lpfnWndProc: Some(procedure), hInstance: instance, lpszClassName: CLASS, ..Default::default() };
                RegisterClassW(&class);
                let hwnd = CreateWindowExW(
                    WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
                    CLASS,
                    w!(""),
                    WS_POPUP,
                    0,
                    0,
                    3,
                    3,
                    None,
                    None,
                    instance,
                    None,
                );
                let Ok(hwnd) = hwnd else {
                    let _ = tx.send(None);
                    return;
                };
                let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 1, LWA_ALPHA);
                let _ = tx.send(Some(hwnd.0 as isize));
                let mut m = MSG::default();
                while GetMessageW(&mut m, None, 0, 0).0 > 0 {
                    DispatchMessageW(&m);
                }
            });
            made.ok().and_then(|_| rx.recv_timeout(Duration::from_secs(2)).ok().flatten())
        });
        handle.map(|h| HWND(h as _))
    }

    pub(super) struct Cover(HWND, #[allow(dead_code)] MutexGuard<'static, ()>);

    /// Shows the window over `point`, which is in the coordinates of the
    /// calling thread. One wheel message at a time uses it.
    pub(super) fn cover(point: POINT) -> Option<Cover> {
        let busy = BUSY.lock().unwrap_or_else(|e| e.into_inner());
        let hwnd = window()?;
        unsafe { SetWindowPos(hwnd, HWND_TOPMOST, point.x - 1, point.y - 1, 3, 3, SWP_NOACTIVATE | SWP_SHOWWINDOW) }.ok()?;
        Some(Cover(hwnd, busy))
    }

    impl Drop for Cover {
        fn drop(&mut self) {
            unsafe {
                let _ = SetWindowPos(self.0, None, 0, 0, 0, 0, SWP_HIDEWINDOW | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_window::{self, LENIENT};
    use std::{
        process::{Child, Command},
        sync::atomic::{AtomicIsize, AtomicU64, Ordering},
        thread::sleep,
    };
    use windows::{
        core::{s, w, HSTRING, PCWSTR},
        Win32::{
            Foundation::{HANDLE, LRESULT},
            System::LibraryLoader::{GetModuleHandleW, GetProcAddress},
            UI::{
                Input::KeyboardAndMouse::GetKeyState,
                Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, DragQueryPoint, HDROP},
            },
        },
    };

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

    #[test]
    fn a_key_is_translated_as_windows_would() {
        // Backspace and Enter are a key and a character. A browser needs the key.
        assert_eq!(translate(8, false), Some((false, Some(8))));
        assert_eq!(translate(13, false), Some((false, Some(13))));
        assert_eq!(translate(9, false), Some((false, Some(9))));
        // With Ctrl: delete a word, a line feed, no character for Tab.
        assert_eq!(translate(8, true), Some((false, Some(0x7f))));
        assert_eq!(translate(13, true), Some((false, Some(10))));
        assert_eq!(translate(9, true), Some((false, None)));
        // The arrows and Delete are extended keys without a character.
        assert_eq!(translate(37, false), Some((true, None)));
        assert_eq!(translate(46, true), Some((true, None)));
        // A letter is a key only with Ctrl, and then it is a control character.
        assert_eq!(translate(b'A' as u16, false), None);
        assert_eq!(translate(b'A' as u16, true), Some((false, Some(1))));
        assert_eq!(translate(b'V' as u16, true), Some((false, Some(22))));
        // No help window, menu bar, full screen or Alt.
        for code in [112, 121, 122, 18, 91] {
            assert_eq!(translate(code, true), None);
        }
    }

    // The windows below belong to a helper process started by the test. What
    // they receive is kept in window properties, which the test reads back.
    const FIXTURE: &str = "VITRO_INPUT_WINDOW";
    const PROBE: PCWSTR = w!("VitroInputProbe");
    const EDIT: i32 = 10;
    const PAD: i32 = 11;
    // A control that takes dropped files, and a label inside it that does not.
    const TRAY: i32 = 12;
    const LABEL: i32 = 13;

    /// What a window reads from a list of dropped files: how many, the place
    /// and whether it lies in the client area, and the names.
    unsafe fn read_drop(drop: HDROP) -> (u32, POINT, bool, Vec<String>) {
        unsafe {
            let count = DragQueryFileW(drop, u32::MAX, None);
            let mut at = POINT::default();
            let inside = DragQueryPoint(drop, &mut at).as_bool();
            let mut buf = vec![0u16; 1024];
            let names = (0..count)
                .map(|i| {
                    let n = DragQueryFileW(drop, i, Some(&mut buf)) as usize;
                    String::from_utf16_lossy(&buf[..n])
                })
                .collect();
            (count, at, inside, names)
        }
    }

    fn names_mark(names: &[String]) -> isize {
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        for unit in names.iter().flat_map(|n| n.encode_utf16().chain([0])) {
            hash = (hash ^ unit as u64).wrapping_mul(0x0100_0000_01b3);
        }
        (hash >> 1) as isize
    }

    /// Wine posts the message to another process without the list. Windows
    /// copies the list into that process.
    fn wine() -> bool {
        unsafe { GetModuleHandleW(w!("ntdll.dll")).is_ok_and(|ntdll| GetProcAddress(ntdll, s!("wine_get_version")).is_some()) }
    }
    static EDIT_PROC: AtomicIsize = AtomicIsize::new(0);

    fn prop(name: &str) -> HSTRING {
        HSTRING::from(format!("vitro.{name}"))
    }
    fn read(hwnd: HWND, name: &str) -> isize {
        unsafe { GetPropW(hwnd, &prop(name)).0 as isize }
    }
    unsafe fn write(hwnd: HWND, name: &str, value: isize) {
        let _ = unsafe { SetPropW(hwnd, &prop(name), HANDLE(value as *mut _)) };
    }
    unsafe fn add(hwnd: HWND, name: &str, value: isize) {
        unsafe { write(hwnd, name, read(hwnd, name) + value) };
    }
    fn word(value: usize, high: bool) -> i16 {
        (if high { value >> 16 } else { value }) as u16 as i16
    }

    unsafe extern "system" fn probe(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        unsafe {
            let (x, y) = (word(lp.0 as usize, false) as isize, word(lp.0 as usize, true) as isize);
            match msg {
                WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                    add(hwnd, if msg == WM_MOUSEWHEEL { "wheel" } else { "hwheel" }, word(wp.0, true) as isize);
                    write(hwnd, "wheelkeys", word(wp.0, false) as isize + 1);
                    // What Chromium looks at: the window at the place of the wheel.
                    let under = WindowFromPoint(POINT { x: x as i32, y: y as i32 });
                    let mut buf = [0u16; 64];
                    let n = GetClassNameW(under, &mut buf).max(0) as usize;
                    let class = String::from_utf16_lossy(&buf[..n]);
                    write(
                        hwnd,
                        "under",
                        if class == "SynTrackCursorWindowClass" {
                            1
                        } else if under == hwnd || IsChild(hwnd, under).as_bool() {
                            2
                        } else {
                            3
                        },
                    );
                    return LRESULT(0);
                }
                WM_DROPFILES => {
                    add(hwnd, "drops", 1);
                    // Wine hands over the list of another process as it is: a
                    // handle that means nothing here and must not be read.
                    if !wine() {
                        let drop = HDROP(wp.0 as _);
                        let (count, at, inside, names) = read_drop(drop);
                        write(hwnd, "dropcount", count as isize);
                        write(hwnd, "dropx", at.x as isize + 40000);
                        write(hwnd, "dropy", at.y as isize + 40000);
                        write(hwnd, "dropinside", isize::from(inside));
                        write(hwnd, "dropnames", names_mark(&names));
                        DragFinish(drop);
                    }
                    return LRESULT(0);
                }
                WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_LBUTTONUP | WM_MOUSEMOVE => {
                    add(
                        hwnd,
                        ["down", "dbl", "up", "moves"]
                            [[WM_LBUTTONDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_MOUSEMOVE].iter().position(|m| *m == msg).unwrap()],
                        1,
                    );
                    write(hwnd, "x", x + 40000);
                    write(hwnd, "y", y + 40000);
                    write(hwnd, "keys", wp.0 as isize + 1);
                    return LRESULT(0);
                }
                _ => {}
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        }
    }

    // Counts the key messages of the edit box and what its thread believes
    // about Shift and Ctrl at that moment, then lets the edit box work.
    unsafe extern "system" fn edit(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        unsafe {
            let root = GetAncestor(hwnd, GA_ROOT);
            match msg {
                WM_KEYDOWN => {
                    add(root, &format!("down{}", wp.0), 1);
                    add(root, "shift", isize::from(GetKeyState(16) < 0));
                    add(root, "ctrl", isize::from(GetKeyState(17) < 0));
                    add(root, "alt", isize::from(GetKeyState(18) < 0));
                }
                WM_KEYUP => add(root, &format!("up{}", wp.0), 1),
                WM_CHAR => add(root, &format!("char{}", wp.0), 1),
                _ => {}
            }
            let old: WNDPROC = std::mem::transmute(EDIT_PROC.load(Ordering::Relaxed));
            CallWindowProcW(old, hwnd, msg, wp, lp)
        }
    }

    #[test]
    #[ignore = "Only a helper for the window input tests"]
    fn fixture_process() {
        let Ok(tag) = std::env::var(FIXTURE) else { return };
        unsafe {
            let class = WNDCLASSW { style: CS_DBLCLKS, lpfnWndProc: Some(probe), lpszClassName: PROBE, ..Default::default() };
            RegisterClassW(&class);
            let root = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PROBE,
                &HSTRING::from(&tag),
                WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
                60,
                60,
                420,
                320,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            let style = WS_CHILD | WS_VISIBLE | WS_BORDER;
            let field = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("EDIT"),
                w!(""),
                style | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
                10,
                10,
                300,
                40,
                root,
                HMENU(EDIT as _),
                None,
                None,
            )
            .unwrap();
            EDIT_PROC.store(SetWindowLongPtrW(field, GWLP_WNDPROC, edit as *const () as isize), Ordering::Relaxed);
            CreateWindowExW(WINDOW_EX_STYLE(0), PROBE, w!(""), style, 10, 70, 120, 60, root, HMENU(PAD as _), None, None).unwrap();
            let tray = CreateWindowExW(WINDOW_EX_STYLE(0), PROBE, w!(""), style, 150, 70, 140, 80, root, HMENU(TRAY as _), None, None).unwrap();
            DragAcceptFiles(tray, true);
            CreateWindowExW(WINDOW_EX_STYLE(0), PROBE, w!(""), WS_CHILD | WS_VISIBLE, 20, 20, 60, 30, tray, HMENU(LABEL as _), None, None).unwrap();
            let _ = ShowWindow(root, SW_SHOWNOACTIVATE);
            let deadline = Instant::now() + Duration::from_secs(60);
            let mut m = MSG::default();
            while Instant::now() < deadline && IsWindow(root).as_bool() {
                while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&m);
                    DispatchMessageW(&m);
                }
                sleep(Duration::from_millis(2));
            }
        }
    }

    struct Fixture {
        child: Child,
        root: HWND,
        input: Box<dyn InputSink>,
        _target: Arc<Target>,
    }

    impl Fixture {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(1);
            LENIENT.store(true, Ordering::Relaxed);
            let tag = format!("Vitro input {}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
            let mut proc = Command::new(std::env::current_exe().unwrap());
            proc.args(["--ignored", "--exact", "window_input::tests::fixture_process"]).env(FIXTURE, &tag);
            use std::os::windows::process::CommandExt;
            proc.creation_flags(0x08000000);
            let child = proc.spawn().unwrap();
            let end = Instant::now() + Duration::from_secs(20);
            let (root, window) = loop {
                if let Ok(hwnd) = unsafe { FindWindowW(PROBE, &HSTRING::from(&tag)) } {
                    if let Some(c) = native_window::describe(hwnd) {
                        break (hwnd, c);
                    }
                }
                assert!(Instant::now() < end, "test window did not appear");
                sleep(Duration::from_millis(50));
            };
            let target = Target::register(window).unwrap();
            let input = open(target.clone()).unwrap();
            Self { child, root, input, _target: target }
        }
        fn item(&self, id: i32) -> HWND {
            unsafe { GetDlgItem(self.root, id) }.unwrap()
        }
        /// The pointer position for a pixel of the client area.
        fn at(&self, x: i32, y: i32) -> (u16, u16) {
            let mut r = RECT::default();
            unsafe { GetClientRect(self.root, &mut r) }.unwrap();
            let scale = |v: i32, extent: i32| ((v as i64 * 65535 + (extent as i64 - 1) / 2) / (extent as i64 - 1)) as u16;
            (scale(x, r.right), scale(y, r.bottom))
        }
        fn point(&mut self, x: i32, y: i32) {
            let (x, y) = self.at(x, y);
            self.input.mouse_move(x, y);
        }
        fn click(&mut self, x: i32, y: i32) {
            self.point(x, y);
            self.input.button(BTN_LEFT, true);
            self.input.button(BTN_LEFT, false);
        }
        fn text(&self) -> String {
            let mut buf = [0u16; 256];
            let n = unsafe { SendMessageW(self.item(EDIT), WM_GETTEXT, WPARAM(buf.len()), LPARAM(buf.as_mut_ptr() as isize)) }.0 as usize;
            String::from_utf16_lossy(&buf[..n])
        }
        fn selection(&self) -> (usize, usize) {
            // EM_GETSEL
            let packed = unsafe { SendMessageW(self.item(EDIT), 0x00B0, WPARAM(0), LPARAM(0)) }.0 as usize;
            (packed & 0xffff, (packed >> 16) & 0xffff)
        }
        fn press(&mut self, code: u16) {
            self.input.key(code, true);
            self.input.key(code, false);
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            unsafe {
                let _ = PostMessageW(self.root, WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    #[test]
    #[ignore = "One temporary Win32 test window only"]
    fn typed_text_can_be_deleted_and_modifiers_belong_to_the_remote_person() {
        let mut f = Fixture::new();
        let root = f.root;
        f.click(60, 30);
        f.input.text("abcdef");
        assert_eq!(f.text(), "abcdef");

        // Backspace is a key press and a character: one of each, one letter gone.
        f.press(8);
        assert_eq!(f.text(), "abcde");
        assert_eq!((read(root, "down8"), read(root, "char8"), read(root, "up8")), (1, 1, 1));
        assert_eq!((read(root, "shift"), read(root, "ctrl"), read(root, "alt")), (0, 0, 0));

        // Shift held by the remote person selects with the arrows.
        f.input.key(KEY_SHIFT, true);
        f.press(37);
        f.press(37);
        f.input.key(KEY_SHIFT, false);
        assert_eq!(read(root, "shift"), 2, "the edit box did not see Shift");
        assert_eq!(f.selection(), (3, 5));
        f.press(8);
        assert_eq!(f.text(), "abc");

        // Released again: the arrow moves the caret and selects nothing.
        f.press(37);
        assert_eq!(read(root, "shift"), 2);
        assert_eq!(f.selection(), (2, 2));

        // Ctrl+A selects everything, the next letter replaces it.
        f.input.key(KEY_CONTROL, true);
        f.press(b'A' as u16);
        f.input.key(KEY_CONTROL, false);
        assert_eq!(read(root, "ctrl"), 1, "the edit box did not see Ctrl");
        assert_eq!(f.selection(), (0, 3));
        f.input.text("x");
        assert_eq!(f.text(), "x");

        // Enter and Tab are key presses with their character.
        f.press(13);
        f.press(9);
        assert_eq!((read(root, "down13"), read(root, "char13"), read(root, "up13")), (1, 1, 1));
        assert_eq!((read(root, "down9"), read(root, "char9")), (1, 1));
        // Delete removes the letter after the caret.
        f.input.text("yz");
        f.press(36);
        f.press(46);
        assert_eq!(f.text(), "yz");
        // A key that was never allowed does nothing.
        f.press(112);
        f.press(0x5b);
        assert_eq!(read(root, "down112") + read(root, "down91"), 0);
    }

    #[test]
    #[ignore = "One temporary Win32 test window only"]
    fn the_wheel_carries_whole_notches_also_under_another_window() {
        let mut f = Fixture::new();
        let pad = f.item(PAD);
        f.point(60, 100);
        f.input.wheel(0, 120);
        assert_eq!(read(pad, "wheel"), 120);
        f.input.wheel(0, -360);
        assert_eq!(read(pad, "wheel"), -240);
        // One direction for one message, the stronger one.
        f.input.wheel(-120, 30);
        assert_eq!((read(pad, "wheel"), read(pad, "hwheel")), (-240, -120));
        f.input.wheel(20, 120);
        assert_eq!((read(pad, "wheel"), read(pad, "hwheel")), (-120, -120));
        // Ctrl of the remote person travels in the message (zoom of a page).
        assert_eq!(read(pad, "wheelkeys") - 1, 0);
        f.input.key(KEY_CONTROL, true);
        f.input.wheel(0, 120);
        f.input.key(KEY_CONTROL, false);
        assert_eq!(read(pad, "wheelkeys") - 1, HELD_CONTROL as isize);

        // Another program on top: the place of the wheel is covered by the
        // helper window, which Chromium accepts, and only during the message.
        let cover = unsafe {
            // SS_NOTIFY: a static control is otherwise transparent to the mouse.
            let style = WS_POPUP | WS_VISIBLE | WINDOW_STYLE(0x100);
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                w!("STATIC"),
                w!("cover"),
                style,
                0,
                0,
                900,
                700,
                None,
                None,
                None,
                None,
            )
            .unwrap()
        };
        let mut place = POINT { x: 70, y: 100 };
        unsafe {
            let _ = ClientToScreen(f.root, &mut place);
            assert_eq!(WindowFromPoint(place), cover);
        }
        f.input.wheel(0, 120);
        assert_eq!(read(pad, "wheel"), 120);
        assert_eq!(read(pad, "under"), 1, "the wheel was not shielded from the covering window");
        unsafe {
            assert_eq!(WindowFromPoint(place), cover, "the helper window stayed on the screen");
            let _ = DestroyWindow(cover);
        }
    }

    #[test]
    #[ignore = "One temporary Win32 test window only"]
    fn a_drag_keeps_its_control_and_two_presses_make_a_double_click() {
        let mut f = Fixture::new();
        let (root, pad) = (f.root, f.item(PAD));
        f.point(60, 100);
        let moves = read(pad, "moves");
        f.input.button(BTN_LEFT, true);
        assert_eq!((read(pad, "down"), read(pad, "keys") - 1), (1, HELD_BUTTON as isize));
        // Out of the pad, over the empty part of the window: the pad still
        // gets the movement, with a position outside of itself.
        f.point(300, 250);
        assert_eq!(read(pad, "moves"), moves + 1);
        let mut seen = POINT { x: 300, y: 250 };
        unsafe {
            let _ = ClientToScreen(root, &mut seen);
            let _ = ScreenToClient(pad, &mut seen);
        }
        assert!(seen.x > 120 && seen.y > 60, "the place must lie outside the pad");
        assert_eq!((read(pad, "x") - 40000, read(pad, "y") - 40000), (seen.x as isize, seen.y as isize));
        assert_eq!(read(root, "moves"), 0);
        f.input.button(BTN_LEFT, false);
        assert_eq!((read(pad, "up"), read(root, "up")), (1, 0));
        // Free again: the movement belongs to the window under the pointer.
        f.point(301, 251);
        assert_eq!((read(pad, "moves"), read(root, "moves")), (moves + 1, 1));

        // Two quick presses in one place are a double click, a third starts anew.
        // (Away from the place of the press above, which would count as the first.)
        f.click(100, 120);
        f.click(100, 120);
        assert_eq!((read(pad, "down"), read(pad, "dbl")), (2, 1));
        f.click(100, 120);
        assert_eq!((read(pad, "down"), read(pad, "dbl")), (3, 1));
        // Shift of the remote person travels with the click.
        f.input.key(KEY_SHIFT, true);
        f.point(20, 80);
        f.input.button(BTN_LEFT, true);
        assert_eq!(read(pad, "keys") - 1, (HELD_BUTTON | HELD_SHIFT) as isize);
        f.input.button(BTN_LEFT, false);
    }

    #[test]
    fn a_list_of_dropped_files_reads_as_windows_reads_it() {
        use std::sync::Mutex;
        static GOT: Mutex<Vec<(u32, (i32, i32), bool, Vec<String>)>> = Mutex::new(Vec::new());
        unsafe extern "system" fn taker(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
            unsafe {
                if msg == WM_DROPFILES {
                    let drop = HDROP(wp.0 as _);
                    let (count, at, inside, names) = read_drop(drop);
                    GOT.lock().unwrap().push((count, (at.x, at.y), inside, names));
                    DragFinish(drop);
                    return LRESULT(0);
                }
                DefWindowProcW(hwnd, msg, wp, lp)
            }
        }
        // No list without a file, and none with a name that would end it early.
        let at = POINT { x: 37, y: 41 };
        assert!(dropped::list(at, &[]).is_none());
        assert!(dropped::list(at, &[PathBuf::from("")]).is_none());

        // A window of this process, without a place on the screen, that reads
        // the list with the functions of Windows as a program does.
        let files = [
            PathBuf::from("C:\\Vitro тест\\заметки и планы.txt"),
            PathBuf::from(format!("C:\\Vitro\\{}.bin", "длинное имя ".repeat(20))),
            PathBuf::from("D:\\a.b"),
        ];
        unsafe {
            let class = WNDCLASSW { lpfnWndProc: Some(taker), lpszClassName: w!("VitroDropTaker"), ..Default::default() };
            RegisterClassW(&class);
            let window =
                CreateWindowExW(WS_EX_ACCEPTFILES, w!("VitroDropTaker"), w!(""), WINDOW_STYLE(0), 0, 0, 0, 0, HWND_MESSAGE, None, None, None)
                    .unwrap();
            let list = dropped::list(at, &files).unwrap();
            assert!(dropped::post(window, list, false));
            let end = Instant::now() + Duration::from_secs(5);
            let mut m = MSG::default();
            while GOT.lock().unwrap().is_empty() {
                assert!(Instant::now() < end, "the window did not get the list");
                while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&m);
                }
                sleep(Duration::from_millis(2));
            }
            let _ = DestroyWindow(window);
        }
        let got = GOT.lock().unwrap();
        assert_eq!(got.len(), 1);
        let (count, place, inside, names) = &got[0];
        assert_eq!((*count, *place, *inside), (3, (37, 41), true));
        assert_eq!(names, &files.iter().map(|f| f.to_string_lossy().into_owned()).collect::<Vec<_>>());
    }

    #[test]
    #[ignore = "One temporary Win32 test window only"]
    fn dropped_files_go_to_the_window_around_the_place_that_takes_them() {
        let mut f = Fixture::new();
        let (root, pad, tray) = (f.root, f.item(PAD), f.item(TRAY));
        let label = unsafe { GetDlgItem(tray, LABEL) }.unwrap();
        let files = [PathBuf::from("C:\\Vitro\\заметки.txt"), PathBuf::from("C:\\Vitro\\b.bin")];
        let wait = |window: HWND, drops: isize| {
            let end = Instant::now() + Duration::from_secs(5);
            while read(window, "drops") != drops {
                assert!(Instant::now() < end, "the window did not get the files");
                sleep(Duration::from_millis(5));
            }
        };
        // The place as the window that takes the files will see it.
        let seen = |x: i32, y: i32| {
            let mut p = POINT { x, y };
            unsafe {
                let _ = ClientToScreen(root, &mut p);
                let _ = ScreenToClient(tray, &mut p);
            }
            (p.x as isize, p.y as isize)
        };

        // Over a control that takes no files, in a window that takes none:
        // the files are given to nobody.
        for (x, y) in [(60, 100), (60, 30), (300, 250)] {
            let (x, y) = f.at(x, y);
            assert!(!f.input.drop_files(x, y, &files));
        }
        // Over the tray, which asked Windows for dropped files.
        let (x, y) = f.at(270, 130);
        assert!(f.input.drop_files(x, y, &files));
        wait(tray, 1);
        // Over the label inside the tray: the label takes none, the tray around
        // it does, and the place is told in the coordinates of the tray.
        let (x, y) = f.at(180, 100);
        assert!(f.input.drop_files(x, y, &files[..1]));
        wait(tray, 2);
        assert_eq!((read(pad, "drops"), read(root, "drops"), read(label, "drops")), (0, 0, 0));
        // Nothing else happened to the window: no click.
        assert_eq!((read(tray, "down"), read(label, "down"), read(pad, "down")), (0, 0, 0));
        if wine() {
            eprintln!("Wine posts the message without the list: what the other program reads is checked only on Windows.");
            return;
        }
        assert_eq!(read(tray, "dropcount"), 1);
        assert_eq!((read(tray, "dropx") - 40000, read(tray, "dropy") - 40000), seen(180, 100));
        assert_eq!(read(tray, "dropinside"), 1);
        assert_eq!(read(tray, "dropnames"), names_mark(&[files[0].to_string_lossy().into_owned()]));
    }
}
