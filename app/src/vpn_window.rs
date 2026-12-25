//! The elevated process owns only the VPN window. Its lifetime is tied to a
//! handle to the original Vitro process, even if Windows reuses the PID.
use crate::config::Lang;
use std::fs::OpenOptions;
use std::os::windows::{
    fs::OpenOptionsExt,
    io::{AsRawHandle, FromRawHandle, OwnedHandle},
};
use std::sync::{Mutex, OnceLock};
use windows::{
    core::{w, HSTRING, PWSTR},
    Win32::{
        Foundation::{GetLastError, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_CANCELLED, HANDLE, HWND, WAIT_TIMEOUT},
        Storage::FileSystem::{GetFinalPathNameByHandleW, FILE_SHARE_READ, VOLUME_NAME_NT},
        System::{
            RemoteDesktop::ProcessIdToSessionId,
            Threading::{
                CreateEventW, CreateMutexW, GetCurrentProcess, OpenEventW, OpenMutexW, OpenProcess, QueryFullProcessImageNameW, SetEvent,
                WaitForSingleObject, PROCESS_NAME_NATIVE, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, SYNCHRONIZATION_SYNCHRONIZE,
            },
        },
        UI::{
            Shell::{IsUserAnAdmin, ShellExecuteW},
            WindowsAndMessaging::SW_SHOWNORMAL,
        },
    },
};

static PARENT: OnceLock<(OwnedHandle, OwnedHandle)> = OnceLock::new();
// The main window may exit while its tray process keeps running.
static STOP: Mutex<Option<OwnedHandle>> = Mutex::new(None);

pub fn close_with_window() {
    if let Some(stop) = STOP.lock().unwrap().take() {
        let _ = unsafe { SetEvent(HANDLE(stop.as_raw_handle())) };
    }
}

fn stop_name(token: &str) -> HSTRING {
    HSTRING::from(format!("Local\\Vitro.VPN.Exit.{token}"))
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
    let name = window_name(pid);
    let open = unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, &name) };
    let exists = match open {
        Ok(handle) => {
            drop(unsafe { OwnedHandle::from_raw_handle(handle.0) });
            true
        }
        Err(error) => error.code() == ERROR_ACCESS_DENIED.to_hresult(),
    };
    if exists {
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
    let args = HSTRING::from(format!("--vpn-window {pid} {locale} {token}"));
    let result = unsafe { ShellExecuteW(HWND::default(), w!("runas"), &exe, &args, &dir, SW_SHOWNORMAL) };
    if result.0 as usize > 32 {
        close_with_window();
        *STOP.lock().unwrap() = Some(stop);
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
    let args: Vec<_> = std::env::args_os().skip(1).collect();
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
    // The check in launch avoids an unnecessary UAC prompt. This second
    // check serializes launches that raced before either window was ready.
    let name = window_name(pid);
    let Ok(mutex) = (unsafe { CreateMutexW(None, false, &name) }) else { return };
    let exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    let _reservation = unsafe { OwnedHandle::from_raw_handle(mutex.0) };
    if exists || PARENT.set((parent, stop)).is_err() || parent_closed() {
        return;
    }
    crate::vpn_ui::run(lang);
}

pub fn parent_closed() -> bool {
    let Some((parent, stop)) = PARENT.get() else { return true };
    unsafe {
        WaitForSingleObject(HANDLE(parent.as_raw_handle()), 0) != WAIT_TIMEOUT || WaitForSingleObject(HANDLE(stop.as_raw_handle()), 0) != WAIT_TIMEOUT
    }
}
