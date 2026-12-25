//! The elevated process owns only the VPN window. Its lifetime is tied to a
//! handle to the original Vitro process, even if Windows reuses the PID.
use crate::config::Lang;
use std::fs::OpenOptions;
use std::os::windows::{
    fs::OpenOptionsExt,
    io::{AsRawHandle, FromRawHandle, OwnedHandle},
};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Mutex, OnceLock,
};
use windows::{
    core::{w, HSTRING, PWSTR},
    Win32::{
        Foundation::{
            GetLastError, BOOL, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_CANCELLED, HANDLE, HWND, LPARAM, WAIT_OBJECT_0, WAIT_TIMEOUT, WPARAM,
        },
        Storage::FileSystem::{GetFinalPathNameByHandleW, FILE_SHARE_READ, VOLUME_NAME_NT},
        System::{
            RemoteDesktop::ProcessIdToSessionId,
            Threading::{
                CreateEventW, CreateMutexW, GetCurrentProcess, OpenEventW, OpenMutexW, OpenProcess, QueryFullProcessImageNameW, SetEvent,
                WaitForMultipleObjects, WaitForSingleObject, INFINITE, PROCESS_NAME_NATIVE, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
                SYNCHRONIZATION_SYNCHRONIZE,
            },
        },
        UI::{
            Shell::{IsUserAnAdmin, ShellExecuteW},
            WindowsAndMessaging::{
                AllowSetForegroundWindow, EnumWindows, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible, PostMessageW,
                SetForegroundWindow, ShowWindow, ASFW_ANY, SW_RESTORE, SW_SHOWNORMAL, WM_CLOSE,
            },
        },
    },
};

// In the VPN process: the main Vitro, the event that ends this window, and
// the event that asks this window to come to the front.
static PARENT: OnceLock<(OwnedHandle, OwnedHandle, Option<OwnedHandle>)> = OnceLock::new();
// In the main process: the events "end" and "come to the front" of the VPN
// window. The main window may exit while its tray process keeps running.
static STOP: Mutex<Option<(OwnedHandle, OwnedHandle)>> = Mutex::new(None);
// The main window is drawn with Direct3D: OpenGL does not work here, or the
// person chose so. The VPN window then takes the same way.
static DIRECT3D: AtomicBool = AtomicBool::new(false);
const DIRECT3D_FLAG: &str = "--dx";

/// From now on the VPN window opens with Direct3D instead of OpenGL.
pub fn use_direct3d() {
    DIRECT3D.store(true, Ordering::Relaxed);
}

/// Ends the VPN window that this Vitro started. Its network goes with it:
/// the members are disconnected, the code and the password stop working and
/// the adapter leaves Windows.
pub fn close_with_window() {
    if let Some((stop, _)) = STOP.lock().unwrap().take() {
        let _ = unsafe { SetEvent(HANDLE(stop.as_raw_handle())) };
    }
}

fn stop_name(token: &str) -> HSTRING {
    HSTRING::from(format!("Local\\Vitro.VPN.Exit.{token}"))
}

fn show_name(token: &str) -> HSTRING {
    HSTRING::from(format!("Local\\Vitro.VPN.Show.{token}"))
}

/// True while the VPN window that this Vitro started is open.
pub fn opened() -> bool {
    match unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, &window_name(std::process::id())) } {
        Ok(handle) => {
            drop(unsafe { OwnedHandle::from_raw_handle(handle.0) });
            true
        }
        Err(error) => error.code() == ERROR_ACCESS_DENIED.to_hresult(),
    }
}

fn window_name(pid: u32) -> HSTRING {
    HSTRING::from(format!("Local\\Vitro.VPN.Window.{pid}"))
}

fn image(process: HANDLE) -> Option<Vec<u16>> {
    let mut path = vec![0u16; 32768];
    let mut len = path.len() as u32;
    unsafe { QueryFullProcessImageNameW(process, PROCESS_NAME_NATIVE, PWSTR(path.as_mut_ptr()), &mut len) }.ok()?;
    path.truncate(len as usize);
    Some(path)
}

pub fn launch(lang: Lang) -> Result<(), String> {
    let t = |ru: &str, en: &str| if lang == Lang::Ru { ru.to_owned() } else { en.to_owned() };
    let pid = std::process::id();
    if opened() {
        // The window can be minimized or behind other windows. It comes to
        // the front itself: this process may not move an elevated window.
        if let Some((_, show)) = STOP.lock().unwrap().as_ref() {
            unsafe {
                let _ = AllowSetForegroundWindow(ASFW_ANY);
                let _ = SetEvent(HANDLE(show.as_raw_handle()));
            }
            return Ok(());
        }
        return Err(t("Окно Vitro VPN уже открыто.", "The Vitro VPN window is already open."));
    }

    // No path or parameters are supplied by the UI or a peer. Keep the exe
    // locked against writes/deletion until the shell has launched it.
    let invalid = || t("Не удалось проверить путь к Vitro.exe.", "Could not verify the Vitro executable.");
    let exe = std::env::current_exe().map_err(|_| invalid())?;
    if !exe.is_absolute() || !exe.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("exe")) {
        return Err(invalid());
    }
    let file = OpenOptions::new().read(true).share_mode(FILE_SHARE_READ.0).open(&exe).map_err(|_| invalid())?;
    let mut path = vec![0u16; 32768];
    let n = unsafe { GetFinalPathNameByHandleW(HANDLE(file.as_raw_handle()), &mut path, VOLUME_NAME_NT) } as usize;
    if n == 0 || n >= path.len() || image(unsafe { GetCurrentProcess() }).as_deref() != Some(&path[..n]) {
        return Err(invalid());
    }
    let dir = HSTRING::from(exe.parent().ok_or_else(invalid)?.as_os_str());
    let exe = HSTRING::from(exe.as_os_str());
    let locale = if lang == Lang::Ru { "ru" } else { "en" };
    let token = crate::config::hex(&vitro_core::crypto::random_bytes::<16>());
    let event = unsafe { CreateEventW(None, true, false, &stop_name(&token)) }.map_err(|e| e.to_string())?;
    let stop = unsafe { OwnedHandle::from_raw_handle(event.0) };
    // Resets itself, so the other process needs no right to change it.
    let event = unsafe { CreateEventW(None, false, false, &show_name(&token)) }.map_err(|e| e.to_string())?;
    let show = unsafe { OwnedHandle::from_raw_handle(event.0) };
    let mut args = format!("--vpn-window {pid} {locale} {token}");
    if DIRECT3D.load(Ordering::Relaxed) {
        args = format!("{args} {DIRECT3D_FLAG}");
    }
    let args = HSTRING::from(args);
    let result = unsafe { ShellExecuteW(HWND::default(), w!("runas"), &exe, &args, &dir, SW_SHOWNORMAL) };
    if result.0 as usize > 32 {
        close_with_window();
        *STOP.lock().unwrap() = Some((stop, show));
        Ok(())
    } else if unsafe { GetLastError() } == ERROR_CANCELLED {
        Err(t("Запуск Vitro VPN отменён.", "Vitro VPN launch cancelled."))
    } else {
        Err(t("Не удалось открыть Vitro VPN с правами администратора.", "Could not launch Vitro VPN as administrator."))
    }
}

fn open_parent(pid: u32) -> Option<OwnedHandle> {
    let own_pid = std::process::id();
    if pid == 0 || pid == own_pid {
        return None;
    }
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, false, pid) }.ok()?;
    let owned = unsafe { OwnedHandle::from_raw_handle(process.0) };
    let (mut parent_session, mut own_session) = (0, 0);
    unsafe {
        ProcessIdToSessionId(pid, &mut parent_session).ok()?;
        ProcessIdToSessionId(own_pid, &mut own_session).ok()?;
    }
    if parent_session != own_session || image(process)? != image(unsafe { GetCurrentProcess() })? {
        return None;
    }
    (unsafe { WaitForSingleObject(process, 0) } == WAIT_TIMEOUT).then_some(owned)
}

pub fn run_window() {
    let mut args: Vec<_> = std::env::args_os().skip(1).collect();
    let direct3d = args.pop_if(|last| last == DIRECT3D_FLAG).is_some();
    let [flag, pid, locale, token] = args.as_slice() else { return };
    if flag != "--vpn-window" || !unsafe { IsUserAnAdmin() }.as_bool() {
        return;
    }
    let lang = match locale.to_str() {
        Some("ru") => Lang::Ru,
        Some("en") => Lang::En,
        _ => return,
    };
    let Some(pid) = pid.to_str().and_then(|p| p.parse::<u32>().ok()) else { return };
    let Some(parent) = open_parent(pid) else { return };
    let Some(token) = token.to_str().filter(|v| crate::config::unhex::<16>(v).is_some()) else {
        return;
    };
    let Ok(event) = (unsafe { OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, false, &stop_name(token)) }) else {
        return;
    };
    let stop = unsafe { OwnedHandle::from_raw_handle(event.0) };
    let show =
        unsafe { OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, false, &show_name(token)) }.ok().map(|e| unsafe { OwnedHandle::from_raw_handle(e.0) });
    // The check in launch avoids an unnecessary UAC prompt. This second
    // check serializes launches that raced before either window was ready.
    let name = window_name(pid);
    let Ok(mutex) = (unsafe { CreateMutexW(None, false, &name) }) else { return };
    let exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    let _reservation = unsafe { OwnedHandle::from_raw_handle(mutex.0) };
    if exists || PARENT.set((parent, stop, show)).is_err() || parent_closed() {
        return;
    }
    crate::vpn_ui::run(lang, if direct3d { eframe::Renderer::Wgpu } else { eframe::Renderer::Glow });
}

pub fn parent_closed() -> bool {
    let Some((parent, stop, _)) = PARENT.get() else { return true };
    unsafe {
        WaitForSingleObject(HANDLE(parent.as_raw_handle()), 0) != WAIT_TIMEOUT || WaitForSingleObject(HANDLE(stop.as_raw_handle()), 0) != WAIT_TIMEOUT
    }
}

// The window of this process. A minimized window is found as well.
fn own_window() -> Option<HWND> {
    unsafe extern "system" fn find(hwnd: HWND, data: LPARAM) -> BOOL {
        unsafe {
            let mut pid = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            let mut title = [0u16; 32];
            let n = GetWindowTextW(hwnd, &mut title).max(0) as usize;
            if pid == std::process::id()
                && (IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool())
                && String::from_utf16_lossy(&title[..n]) == "Vitro VPN"
            {
                *(data.0 as *mut Option<HWND>) = Some(hwnd);
                return BOOL(0);
            }
        }
        BOOL(1)
    }
    let mut found: Option<HWND> = None;
    let _ = unsafe { EnumWindows(Some(find), LPARAM((&mut found as *mut Option<HWND>) as isize)) };
    found
}

/// A window that does not draw, a minimized one for example, does not look
/// at its events. This thread does: it brings the window to the front when
/// the main window asks, and ends it with the main window, so the network
/// never stays behind without its owner.
pub fn watch(wake: impl Fn() + Send + 'static) {
    let Some((parent, stop, show)) = PARENT.get() else { return };
    let handle = |h: &OwnedHandle| h.as_raw_handle() as isize;
    let (parent, stop, show) = (handle(parent), handle(stop), show.as_ref().map(handle));
    let _ = std::thread::Builder::new().name("vitro-vpn-watch".into()).spawn(move || loop {
        let mut list = vec![HANDLE(parent as *mut _), HANDLE(stop as *mut _)];
        list.extend(show.map(|h| HANDLE(h as *mut _)));
        let event = unsafe { WaitForMultipleObjects(&list, false, INFINITE) };
        if event.0 == WAIT_OBJECT_0.0 + 2 {
            if let Some(hwnd) = own_window() {
                unsafe {
                    if IsIconic(hwnd).as_bool() {
                        let _ = ShowWindow(hwnd, SW_RESTORE);
                    }
                    let _ = SetForegroundWindow(hwnd);
                }
            }
            wake();
            continue;
        }
        // The main window ended or asked this one to end.
        wake();
        if let Some(hwnd) = own_window() {
            let _ = unsafe { PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0)) };
        }
        break;
    });
}
