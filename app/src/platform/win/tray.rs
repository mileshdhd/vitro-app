//! The icon beside the clock. It keeps the program at hand while its window
//! is closed: a click opens the window again, the menu ends the program.
use super::wide;
use crate::platform::{TrayAct, TrayTexts};
use std::cell::RefCell;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::Mutex;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const CLASS: PCWSTR = w!("VitroTray");
/// The icon tells its window what happened to it.
const WM_ICON: u32 = WM_APP + 1;
/// The settings changed: show the icon or take it away.
const WM_ENABLE: u32 = WM_APP + 2;
/// Notices wait to be shown.
const WM_NOTES: u32 = WM_APP + 3;
/// Another copy of the program asks for the window.
const WM_OPEN: u32 = WM_APP + 4;
/// A press of Enter or the space bar on the icon.
const NIN_KEYSELECT: u32 = NIN_SELECT | NINF_KEY;

/// The hidden window the icon belongs to.
static WINDOW: AtomicIsize = AtomicIsize::new(0);
/// The settings ask for the icon.
static WANTED: AtomicBool = AtomicBool::new(false);
/// The icon is there.
static SHOWN: AtomicBool = AtomicBool::new(false);
static NOTES: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

struct Tray {
    texts: Box<dyn Fn() -> TrayTexts>,
    act: Box<dyn Fn(TrayAct)>,
    icon: HICON,
    tip: String,
    /// The message Windows sends around when the taskbar starts anew.
    taskbar_created: u32,
    /// The icon reports in the current manner (the other is that of Windows XP).
    modern: bool,
    menu_open: bool,
}

thread_local! {
    static TRAY: RefCell<Option<Tray>> = const { RefCell::new(None) };
}

fn window() -> Option<HWND> {
    let raw = WINDOW.load(Ordering::SeqCst);
    (raw != 0).then_some(HWND(raw as *mut _))
}

fn post(msg: u32) {
    if let Some(hwnd) = window() {
        unsafe {
            let _ = PostMessageW(hwnd, msg, WPARAM(0), LPARAM(0));
        }
    }
}

/// Puts text into one of the fixed fields of the icon's record.
fn put(field: &mut [u16], text: &str) {
    let mut units: Vec<u16> = text.encode_utf16().take(field.len() - 1).collect();
    // Half of a character that takes two units is worse than none.
    if units.last().is_some_and(|u| (0xD800..0xDC00).contains(u)) {
        units.pop();
    }
    field[..units.len()].copy_from_slice(&units);
    field[units.len()..].fill(0);
}

fn record(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW { cbSize: size_of::<NOTIFYICONDATAW>() as u32, hWnd: hwnd, uID: 1, ..Default::default() }
}

unsafe fn add(hwnd: HWND, st: &mut Tray) {
    let mut nid = record(hwnd);
    nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
    nid.uCallbackMessage = WM_ICON;
    nid.hIcon = st.icon;
    st.tip = (st.texts)().tip;
    put(&mut nid.szTip, &st.tip);
    // Not there yet right after signing in: the timer tries again.
    let added = Shell_NotifyIconW(NIM_ADD, &nid).as_bool();
    if added {
        nid.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        st.modern = Shell_NotifyIconW(NIM_SETVERSION, &nid).as_bool();
    }
    SHOWN.store(added, Ordering::SeqCst);
}

unsafe fn take_away(hwnd: HWND) {
    if SHOWN.swap(false, Ordering::SeqCst) {
        let _ = Shell_NotifyIconW(NIM_DELETE, &record(hwnd));
    }
}

/// Shows the menu and tells what was chosen.
unsafe fn menu(hwnd: HWND, texts: &TrayTexts) -> Option<TrayAct> {
    let menu = CreatePopupMenu().ok()?;
    let (open, exit) = (wide(&texts.open), wide(&texts.exit));
    let _ = AppendMenuW(menu, MF_STRING, 1, PCWSTR(open.as_ptr()));
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    let _ = AppendMenuW(menu, MF_STRING, 2, PCWSTR(exit.as_ptr()));
    let mut at = POINT::default();
    let _ = GetCursorPos(&mut at);
    // Without this the menu would stay when the person clicks elsewhere.
    let _ = SetForegroundWindow(hwnd);
    let picked = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON, at.x, at.y, 0, hwnd, None);
    let _ = PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0));
    let _ = DestroyMenu(menu);
    match picked.0 {
        1 => Some(TrayAct::Open),
        2 => Some(TrayAct::Exit),
        _ => None,
    }
}

enum Todo {
    Nothing,
    Act(TrayAct),
    Menu(TrayTexts),
}

unsafe fn handle(hwnd: HWND, msg: u32, lp: LPARAM) -> bool {
    let todo = TRAY.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else { return None };
        let st = guard.as_mut()?;
        let wanted = WANTED.load(Ordering::SeqCst);
        Some(match msg {
            WM_ICON => {
                let what = (lp.0 & 0xFFFF) as u32;
                let (open, menu) = if st.modern {
                    (what == NIN_SELECT || what == NIN_KEYSELECT, what == WM_CONTEXTMENU)
                } else {
                    (what == WM_LBUTTONUP || what == WM_LBUTTONDBLCLK, what == WM_RBUTTONUP)
                };
                if open {
                    Todo::Act(TrayAct::Open)
                } else if menu && !st.menu_open {
                    st.menu_open = true;
                    Todo::Menu((st.texts)())
                } else {
                    Todo::Nothing
                }
            }
            WM_OPEN => Todo::Act(TrayAct::Open),
            WM_ENABLE => {
                match (wanted, SHOWN.load(Ordering::SeqCst)) {
                    (true, false) => add(hwnd, st),
                    (false, true) => take_away(hwnd),
                    _ => {}
                }
                Todo::Nothing
            }
            WM_TIMER => {
                if wanted && !SHOWN.load(Ordering::SeqCst) {
                    add(hwnd, st);
                } else if wanted {
                    // What the icon says follows what goes on.
                    let tip = (st.texts)().tip;
                    if tip != st.tip {
                        let mut nid = record(hwnd);
                        nid.uFlags = NIF_TIP | NIF_SHOWTIP;
                        put(&mut nid.szTip, &tip);
                        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
                        st.tip = tip;
                    }
                }
                Todo::Nothing
            }
            WM_NOTES => {
                for (title, text) in std::mem::take(&mut *NOTES.lock().unwrap()) {
                    if !SHOWN.load(Ordering::SeqCst) {
                        break;
                    }
                    let mut nid = record(hwnd);
                    nid.uFlags = NIF_INFO;
                    put(&mut nid.szInfoTitle, &title);
                    put(&mut nid.szInfo, &text);
                    nid.dwInfoFlags = NIIF_INFO | NIIF_RESPECT_QUIET_TIME;
                    let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
                }
                Todo::Nothing
            }
            // The taskbar started anew and knows nothing of the icon.
            m if m == st.taskbar_created && m != 0 => {
                SHOWN.store(false, Ordering::SeqCst);
                if wanted {
                    add(hwnd, st);
                }
                Todo::Nothing
            }
            _ => return None,
        })
    });
    let Some(todo) = todo else { return false };
    // The menu runs outside the borrow: while it is open, other messages
    // for this window are handled.
    let act = match todo {
        Todo::Nothing => None,
        Todo::Act(act) => Some(act),
        Todo::Menu(texts) => {
            let picked = menu(hwnd, &texts);
            TRAY.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut() {
                    if let Some(st) = guard.as_mut() {
                        st.menu_open = false;
                    }
                }
            });
            picked
        }
    };
    if let Some(act) = act {
        TRAY.with(|cell| {
            if let Ok(guard) = cell.try_borrow() {
                if let Some(st) = guard.as_ref() {
                    (st.act)(act);
                }
            }
        });
    }
    true
}

unsafe extern "system" fn tray_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // A panic must not cross into the system's code.
    match std::panic::catch_unwind(|| handle(hwnd, msg, lp)) {
        Ok(true) => LRESULT(0),
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

unsafe fn tray_thread(texts: Box<dyn Fn() -> TrayTexts>, act: Box<dyn Fn(TrayAct)>) -> windows::core::Result<()> {
    let instance = GetModuleHandleW(None)?;
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(tray_proc),
        hInstance: instance.into(),
        lpszClassName: CLASS,
        ..Default::default()
    };
    if RegisterClassExW(&wc) == 0 {
        return Err(windows::core::Error::from_win32());
    }
    // Never shown. A window of the ordinary kind all the same: only those
    // are told when the taskbar starts anew.
    let hwnd = CreateWindowExW(WS_EX_TOOLWINDOW, CLASS, w!("Vitro"), WS_POPUP, 0, 0, 0, 0, None, None, instance, None)?;
    // The program's own icon in the size of the taskbar; the system's plain one if that fails.
    let (cx, cy) = (GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON));
    let icon = match LoadImageW(instance, PCWSTR(1 as *const u16), IMAGE_ICON, cx, cy, LR_DEFAULTCOLOR) {
        Ok(handle) => HICON(handle.0),
        Err(_) => LoadIconW(None, IDI_APPLICATION)?,
    };
    let taskbar_created = RegisterWindowMessageW(w!("TaskbarCreated"));
    TRAY.with(|cell| {
        *cell.borrow_mut() = Some(Tray { texts, act, icon, tip: String::new(), taskbar_created, modern: false, menu_open: false });
    });
    WINDOW.store(hwnd.0 as isize, Ordering::SeqCst);
    let _ = PostMessageW(hwnd, WM_ENABLE, WPARAM(0), LPARAM(0));
    SetTimer(hwnd, 1, 2000, None);
    let mut msg = MSG::default();
    while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
        let _ = TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
    Ok(())
}

/// Starts the icon's thread. The icon itself appears once `enable(true)`
/// has been called.
pub fn start(texts: Box<dyn Fn() -> TrayTexts + Send>, act: Box<dyn Fn(TrayAct) + Send>) {
    let started = std::thread::Builder::new().name("tray".into()).spawn(move || {
        let (texts, act): (Box<dyn Fn() -> TrayTexts>, Box<dyn Fn(TrayAct)>) = (texts, act);
        let run = std::panic::AssertUnwindSafe(|| unsafe { tray_thread(texts, act) });
        match std::panic::catch_unwind(run) {
            Ok(Ok(())) => {}
            Ok(Err(e)) => crate::log(format!("the icon beside the clock could not be shown: {e}")),
            Err(_) => crate::log("the icon beside the clock stopped with an internal error".into()),
        }
    });
    if started.is_err() {
        crate::log("the icon beside the clock could not be started".into());
    }
}

pub fn enable(on: bool) {
    WANTED.store(on, Ordering::SeqCst);
    post(WM_ENABLE);
}

pub fn alive() -> bool {
    SHOWN.load(Ordering::SeqCst)
}

pub fn notify(title: &str, text: &str) {
    if !alive() {
        return;
    }
    let mut notes = NOTES.lock().unwrap();
    if notes.len() < 8 {
        notes.push((title.to_string(), text.to_string()));
    }
    drop(notes);
    post(WM_NOTES);
}

/// Takes the icon away for good, before the program ends: Windows would
/// leave it standing until the pointer passes over it.
pub fn remove() {
    if let Some(hwnd) = window() {
        unsafe { take_away(hwnd) }
    }
}

/// Asks the copy of the program that runs as process `pid` to show its
/// window. False if that copy cannot be asked.
pub fn ask_to_open(pid: u32) -> bool {
    unsafe {
        let mut after = HWND::default();
        loop {
            let Ok(hwnd) = FindWindowExW(None, after, CLASS, PCWSTR::null()) else { return false };
            let mut owner = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut owner));
            if owner == pid {
                // The other copy may then put its window in front of everything.
                let _ = AllowSetForegroundWindow(pid);
                return PostMessageW(hwnd, WM_OPEN, WPARAM(0), LPARAM(0)).is_ok();
            }
            after = hwnd;
        }
    }
}
