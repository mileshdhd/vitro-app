//! Chrome, Edge, Firefox and programs built on Electron stop drawing a window
//! that other windows cover completely. The window of a guest usually lies
//! under the windows of the host, and the guest would see a picture that
//! stands still: typed text, deleted text and a turned wheel would all seem to
//! do nothing.
//!
//! These programs make an exception while Windows shows the small pictures of
//! the taskbar or of Alt+Tab, because covered windows are drawn there too.
//! They learn of it from the accessibility event that a window of the class
//! `TaskListThumbnailWnd` was shown, and save power again after the event that
//! it was hidden (`native_window_occlusion_tracker_win.cc` in Chromium,
//! `WinWindowOcclusionTracker.cpp` in Firefox). While a guest's window belongs
//! to such a program, Vitro raises the first event for a window of its own
//! that is never shown, and the second one after that. Nothing changes on the
//! screen or in the settings of the browser, and a minimized window stays
//! without a picture.
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Mutex, MutexGuard, OnceLock,
    },
    time::Duration,
};
use windows::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::{BOOL, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM},
        System::LibraryLoader::GetModuleHandleW,
        UI::{Accessibility::NotifyWinEvent, WindowsAndMessaging::*},
    },
};

const CLASS: PCWSTR = w!("TaskListThumbnailWnd");
const LOOK: u32 = WM_APP + 1;
// A real picture of the taskbar ends the exception when it disappears, so the
// event is raised again at this interval.
const AGAIN_MS: u32 = 250;

static HELD: Mutex<Vec<isize>> = Mutex::new(Vec::new());
static RAISED: AtomicBool = AtomicBool::new(false);
static HERALD: OnceLock<Option<isize>> = OnceLock::new();

fn held() -> MutexGuard<'static, Vec<isize>> {
    HELD.lock().unwrap_or_else(|e| e.into_inner())
}

/// The window goes on drawing while this lives, also when it is covered.
pub(crate) struct Awake(isize);

pub(crate) fn hold(window: HWND) -> Awake {
    let handle = window.0 as isize;
    held().push(handle);
    look();
    Awake(handle)
}

impl Drop for Awake {
    fn drop(&mut self) {
        let mut held = held();
        if let Some(i) = held.iter().position(|h| *h == self.0) {
            held.swap_remove(i);
        }
        drop(held);
        look();
    }
}

/// The program ends: browsers may save power again.
pub(crate) fn end() {
    let Some(hwnd) = HERALD.get().copied().flatten() else { return };
    let raised = RAISED.load(Ordering::Acquire);
    held().clear();
    if RAISED.swap(false, Ordering::AcqRel) {
        tell(HWND(hwnd as _), EVENT_OBJECT_HIDE);
    }
    if raised {
        // The receivers ask for the class of the window. Let it live so long.
        std::thread::sleep(Duration::from_millis(80));
    }
}

fn tell(hwnd: HWND, event: u32) {
    unsafe { NotifyWinEvent(event, hwnd, OBJID_WINDOW.0, CHILDID_SELF as i32) };
}

fn look() {
    if let Some(hwnd) = herald() {
        let _ = unsafe { PostMessageW(hwnd, LOOK, WPARAM(0), LPARAM(0)) };
    }
}

// Chromium, Electron, CEF and WebView2 use window classes that start with
// "Chrome_", Firefox "Mozilla". The page can be a window inside the window of
// another program.
fn saves_power(window: HWND) -> bool {
    fn browser(hwnd: HWND) -> bool {
        let mut buf = [0u16; 64];
        let n = unsafe { GetClassNameW(hwnd, &mut buf) }.max(0) as usize;
        let class = String::from_utf16_lossy(&buf[..n]);
        class.starts_with("Chrome_") || class.starts_with("Mozilla")
    }
    unsafe extern "system" fn each(hwnd: HWND, found: LPARAM) -> BOOL {
        if browser(hwnd) {
            unsafe { *(found.0 as *mut bool) = true };
            return BOOL(0);
        }
        BOOL(1)
    }
    let mut found = browser(window);
    if !found {
        let _ = unsafe { EnumChildWindows(window, Some(each), LPARAM((&mut found as *mut bool) as isize)) };
    }
    found
}

fn round(hwnd: HWND) {
    let windows = held().clone();
    if windows.iter().any(|w| saves_power(HWND(*w as _))) {
        RAISED.store(true, Ordering::Release);
        tell(hwnd, EVENT_OBJECT_SHOW);
    } else if RAISED.swap(false, Ordering::AcqRel) {
        tell(hwnd, EVENT_OBJECT_HIDE);
    }
    unsafe {
        if windows.is_empty() {
            let _ = KillTimer(hwnd, 1);
        } else {
            // A program can also open its first page later.
            SetTimer(hwnd, 1, AGAIN_MS, None);
        }
    }
}

unsafe extern "system" fn procedure(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if matches!(msg, LOOK | WM_TIMER) {
        round(hwnd);
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, w, l) }
}

// The window that the events speak of. It has a thread of its own, because a
// window must answer the messages that Windows sends to all.
fn herald() -> Option<HWND> {
    let handle = HERALD.get_or_init(|| {
        let (tx, rx) = mpsc::channel();
        let made = std::thread::Builder::new().name("Vitro awake".into()).spawn(move || unsafe {
            let instance = HINSTANCE(GetModuleHandleW(None).map(|m| m.0).unwrap_or_default());
            let class = WNDCLASSW { lpfnWndProc: Some(procedure), hInstance: instance, lpszClassName: CLASS, ..Default::default() };
            RegisterClassW(&class);
            let hwnd = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, CLASS, w!(""), WS_OVERLAPPED, 0, 0, 0, 0, None, None, instance, None);
            let Ok(hwnd) = hwnd else {
                let _ = tx.send(None);
                return;
            };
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
