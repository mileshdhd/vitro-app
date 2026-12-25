//! Small things the rest of the program asks of Windows.
use super::wide;
use std::io;
use std::mem::size_of;
use std::path::PathBuf;
use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Security::Cryptography::{CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB};
use windows::Win32::Security::PSID;
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::EventLog::{DeregisterEventSource, RegisterEventSourceW, ReportEventW, EVENTLOG_INFORMATION_TYPE};
use windows::Win32::System::LibraryLoader::{SetDefaultDllDirectories, LOAD_LIBRARY_SEARCH_SYSTEM32, LOAD_LIBRARY_SEARCH_USER_DIRS};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Power::{SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED};
use windows::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;
use windows::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};
use windows::Win32::UI::Controls::Dialogs::*;
use windows::Win32::UI::WindowsAndMessaging::*;

// ───────────────────────────── what runs as Vitro ─────────────────────────────

/// Windows looks for a library beside the program first. A file somebody put
/// there, into the folder with downloads say, would run as Vitro, with
/// administrator rights in the VPN window. From this call on libraries come
/// from the system folder or from the full path they are asked for with. The
/// ones Vitro.exe is linked to are loaded earlier: see build.rs for them.
pub fn system_libraries_only() {
    let _ = unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32 | LOAD_LIBRARY_SEARCH_USER_DIRS) };
}

/// Explorer by its full path: a bare name is looked for beside Vitro first.
pub fn explorer() -> PathBuf {
    let mut buf = [0u16; 300];
    let n = unsafe { GetSystemWindowsDirectoryW(Some(&mut buf)) } as usize;
    let folder = if n == 0 || n >= buf.len() { "C:\\Windows".into() } else { String::from_utf16_lossy(&buf[..n]) };
    PathBuf::from(folder).join("explorer.exe")
}

// ───────────────────────────── staying awake ─────────────────────────────

/// While it is set the display stays on and the computer awake. The request
/// belongs to the thread that makes it, so it has to end on that thread too.
#[derive(Default)]
pub struct Lit(bool);

impl Lit {
    pub fn set(&mut self, on: bool) {
        if self.0 != on {
            self.0 = on;
            let state = if on { ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED } else { ES_CONTINUOUS };
            unsafe { SetThreadExecutionState(state) };
        }
    }
}

impl Drop for Lit {
    fn drop(&mut self) {
        self.set(false);
    }
}

// ───────────────────────────── the clipboard ─────────────────────────────

pub fn clipboard_sequence() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

/// A number another program left in the clipboard under the given format.
unsafe fn clipboard_number(format: u32) -> Option<u32> {
    OpenClipboard(HWND::default()).ok()?;
    let value = (|| {
        let handle = HGLOBAL(GetClipboardData(format).ok()?.0);
        let at = GlobalLock(handle) as *const u32;
        if at.is_null() {
            return None;
        }
        let value = (GlobalSize(handle) >= 4).then(|| at.read_unaligned());
        let _ = GlobalUnlock(handle);
        value
    })();
    let _ = CloseClipboard();
    value
}

/// True when the program that filled the clipboard asked for its content to
/// be left alone: password managers mark what they copy this way, and
/// Windows itself keeps such content out of its clipboard history.
pub fn clipboard_is_private() -> bool {
    unsafe {
        let leave = RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing"));
        if leave != 0 && IsClipboardFormatAvailable(leave).is_ok() {
            return true;
        }
        for name in [w!("CanIncludeInClipboardHistory"), w!("CanUploadToCloudClipboard")] {
            let format = RegisterClipboardFormatW(name);
            // A zero under these says no. A mark that cannot be read counts as a no too.
            if format != 0 && IsClipboardFormatAvailable(format).is_ok() && clipboard_number(format).unwrap_or(0) == 0 {
                return true;
            }
        }
        false
    }
}

// ───────────────────────────── start with Windows ─────────────────────────────

pub fn set_autostart(on: bool) -> io::Result<()> {
    use winreg::enums::HKEY_CURRENT_USER;
    let (run, _) = winreg::RegKey::predef(HKEY_CURRENT_USER).create_subkey("Software\\Microsoft\\Windows\\CurrentVersion\\Run")?;
    if on {
        let exe = std::env::current_exe()?;
        run.set_value("Vitro", &format!("\"{}\" --minimized", exe.display()))
    } else {
        match run.delete_value("Vitro") {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

// ───────────────────────────── windows ─────────────────────────────

pub fn message(title: &str, text: &str) {
    let (title, text) = (wide(title), wide(text));
    unsafe {
        MessageBoxW(None, PCWSTR(text.as_ptr()), PCWSTR(title.as_ptr()), MB_OK | MB_ICONINFORMATION);
    }
}

/// A question with Yes and No; true for Yes.
pub fn confirm(title: &str, text: &str) -> bool {
    let (title, text) = (wide(title), wide(text));
    unsafe {
        MessageBoxW(None, PCWSTR(text.as_ptr()), PCWSTR(title.as_ptr()), MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2 | MB_SETFOREGROUND) == IDYES
    }
}

/// The main window of the process `pid`, if it shows one.
fn main_window_of(pid: u32) -> Option<HWND> {
    struct Search {
        pid: u32,
        found: Option<HWND>,
    }
    unsafe extern "system" fn each(hwnd: HWND, data: LPARAM) -> BOOL {
        let search = &mut *(data.0 as *mut Search);
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        // The sign on the screen is a tool window; the main window is not.
        let tool = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0;
        if pid == search.pid && !tool && IsWindowVisible(hwnd).as_bool() {
            search.found = Some(hwnd);
            return BOOL(0);
        }
        BOOL(1)
    }
    let mut search = Search { pid, found: None };
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut search as *mut Search as isize));
    }
    search.found
}

/// Brings the main window of the process `pid` to the front. False when
/// that process shows no window.
pub fn show_window_of(pid: u32) -> bool {
    let Some(hwnd) = main_window_of(pid) else { return false };
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
    }
    true
}

/// Lets the windows of the calling thread handle what waits for them.
pub fn pump_messages() {
    unsafe {
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// The system's own dialog for choosing files. Empty when the person
/// changed their mind.
pub fn pick_files(title: &str) -> Vec<PathBuf> {
    let mut buf = vec![0u16; 32 * 1024];
    let title = wide(title);
    let mut ofn = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        // Over the program's window, which waits until the choice is made.
        hwndOwner: main_window_of(std::process::id()).unwrap_or_default(),
        lpstrFile: PWSTR(buf.as_mut_ptr()),
        nMaxFile: buf.len() as u32,
        lpstrTitle: PCWSTR(title.as_ptr()),
        Flags: OFN_ALLOWMULTISELECT | OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_HIDEREADONLY | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    if !unsafe { GetOpenFileNameW(&mut ofn) }.as_bool() {
        return Vec::new();
    }
    // One file comes as its whole path; several as the folder followed by
    // the names. Each piece ends with a zero, the list with two.
    let parts: Vec<String> = buf.split(|c| *c == 0).take_while(|p| !p.is_empty()).map(String::from_utf16_lossy).collect();
    match parts.as_slice() {
        [] => Vec::new(),
        [one] => vec![PathBuf::from(one)],
        [dir, names @ ..] => names.iter().map(|n| PathBuf::from(dir).join(n)).collect(),
    }
}

// ───────────────────────────── secrets ─────────────────────────────

/// Mixed into the encryption so that what this program stored cannot be
/// handed to another program's request to decrypt "its" data unnoticed.
const PURPOSE: &[u8] = b"Vitro saved password 1";

fn blob(bytes: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB { cbData: bytes.len() as u32, pbData: bytes.as_ptr() as *mut u8 }
}

unsafe fn take(out: CRYPT_INTEGER_BLOB) -> Option<Vec<u8>> {
    if out.pbData.is_null() {
        return None;
    }
    let bytes = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
    let _ = LocalFree(HLOCAL(out.pbData as *mut _));
    Some(bytes)
}

/// Encrypts with a key Windows keeps for this user account of this computer.
pub fn protect(secret: &[u8]) -> Option<Vec<u8>> {
    unsafe {
        let mut out = CRYPT_INTEGER_BLOB::default();
        CryptProtectData(&blob(secret), PCWSTR::null(), Some(&blob(PURPOSE)), None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out).ok()?;
        take(out)
    }
}

pub fn unprotect(kept: &[u8]) -> Option<Vec<u8>> {
    unsafe {
        let mut out = CRYPT_INTEGER_BLOB::default();
        CryptUnprotectData(&blob(kept), None, Some(&blob(PURPOSE)), None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out).ok()?;
        take(out)
    }
}

// ───────────────────────────── time and records ─────────────────────────────

/// How far local time is ahead of UTC right now, in minutes.
pub fn local_offset_minutes() -> i32 {
    unsafe {
        let mut zone = TIME_ZONE_INFORMATION::default();
        let season = match GetTimeZoneInformation(&mut zone) {
            1 => zone.StandardBias,
            2 => zone.DaylightBias,
            _ => 0,
        };
        -(zone.Bias + season)
    }
}

/// A line in the event log of Windows (Event Viewer, Windows Logs,
/// Application, source "Vitro").
pub fn event_log(text: &str) {
    unsafe {
        let Ok(source) = RegisterEventSourceW(PCWSTR::null(), w!("Vitro")) else { return };
        let text = wide(text);
        let _ = ReportEventW(source, EVENTLOG_INFORMATION_TYPE, 0, 1, PSID::default(), 0, Some(&[PCWSTR(text.as_ptr())]), None);
        let _ = DeregisterEventSource(source);
    }
}
