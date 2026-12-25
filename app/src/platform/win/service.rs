//! The Windows service. An ordinary program cannot see the lock screen or
//! the prompts of User Account Control and cannot press Ctrl+Alt+Del; a
//! service of the system can. The service itself does little: it keeps a
//! helper running in the session that is on the screen. The helper is this
//! same program without a window: it lets viewers in exactly as the window
//! program does, with the rights of the system.
//!
//! Everything the service works with lies where only administrators can
//! write: the copy of the program under Program Files and, beside it, the
//! settings it was given.
use super::{from_wide, wide};
use crate::backend::Backend;
use crate::config::{Settings, Store};
use crate::i18n;
use crate::platform::{Native, ServiceState};
use crate::service::Status;
use crate::Mode;
use std::ffi::c_void;
use std::mem::size_of;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use vitro_core::files::{self, Home};
use windows::core::{s, w, PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Security::Authorization::*;
use windows::Win32::Security::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows::Win32::System::RemoteDesktop::{ProcessIdToSessionId, WTSGetActiveConsoleSessionId, WTSQueryUserToken};
use windows::Win32::System::Services::*;
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Shell::*;
use winreg::enums::{HKEY_LOCAL_MACHINE, KEY_READ};
use winreg::RegKey;

const SERVICE: PCWSTR = w!("VitroService");
/// Where the service notes what it changed, to undo it when it is removed.
const OUR_KEY: &str = "SOFTWARE\\Vitro";
const POLICY_KEY: &str = "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Policies\\System";
const SAS_POLICY: &str = "SoftwareSASGeneration";
/// Not the plain name of the program: Windows gives that one to the rules
/// it makes itself when a person answers its own question about a program.
const FIREWALL_RULE: &str = "Vitro service";
const NO_WINDOW: u32 = 0x0800_0000;

// What the steps of setting up answer with; the window turns them into words.
pub const DONE: i32 = 0;
pub const NO_PASSWORD: i32 = 2;
pub const NO_COPY: i32 = 3;
pub const NO_SETTINGS: i32 = 4;
pub const NO_SERVICE: i32 = 5;
pub const DECLINED: i32 = 6;
pub const NOT_ADMIN: i32 = 7;
pub const NOT_SYSTEM: i32 = 8;

pub fn main(mode: &Mode) -> i32 {
    match mode {
        Mode::Service => run_service(),
        Mode::Agent { stop, sas } => run_helper(*stop, *sas),
        Mode::InstallService { dir, sid, key } => install(dir, sid, key),
        Mode::RemoveService => remove(),
        Mode::Window => DONE,
    }
}

// ───────────────────────────── places ─────────────────────────────

/// Where the service's copy of the program goes. Asked of Windows itself:
/// the environment of a program is whatever its starter made it.
fn program_dir() -> Option<PathBuf> {
    unsafe {
        let path = SHGetKnownFolderPath(&FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, None).ok()?;
        let dir = PathBuf::from(path.to_string().ok()?);
        CoTaskMemFree(Some(path.0 as *const c_void));
        Some(dir.join("Vitro"))
    }
}

fn system_dir() -> PathBuf {
    let mut buf = [0u16; 300];
    let n = unsafe { GetSystemDirectoryW(Some(&mut buf)) } as usize;
    if n == 0 || n >= buf.len() {
        return PathBuf::from("C:\\Windows\\System32");
    }
    PathBuf::from(String::from_utf16_lossy(&buf[..n]))
}

/// The folder the service was set up in, as the set-up wrote it down where
/// only administrators can write.
fn installed_dir() -> Option<PathBuf> {
    let key = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey_with_flags(OUR_KEY, KEY_READ).ok()?;
    let dir: String = key.get_value("Dir").ok()?;
    (!dir.is_empty()).then(|| PathBuf::from(dir))
}

/// The settings, the journal and the status of the service, beside the
/// program that runs as it.
fn data_beside(exe_dir: &Path) -> PathBuf {
    exe_dir.join("data")
}

/// The journal the helper of the service keeps, for the window to show.
pub fn journal_file() -> Option<PathBuf> {
    Some(data_beside(&installed_dir()?).join("journal.jsonl"))
}

// ───────────────────────────── who runs this ─────────────────────────────

unsafe fn own_token(access: TOKEN_ACCESS_MASK) -> Option<HANDLE> {
    let mut token = HANDLE::default();
    OpenProcessToken(GetCurrentProcess(), access, &mut token).ok()?;
    Some(token)
}

/// The account a token stands for, in a buffer that keeps it alive.
unsafe fn token_user(token: HANDLE) -> Option<(Vec<u64>, PSID)> {
    let mut len = 0u32;
    let _ = GetTokenInformation(token, TokenUser, None, 0, &mut len);
    let mut buf = vec![0u64; (len as usize).div_ceil(8).max(1)];
    GetTokenInformation(token, TokenUser, Some(buf.as_mut_ptr() as *mut c_void), len, &mut len).ok()?;
    let sid = (*(buf.as_ptr() as *const TOKEN_USER)).User.Sid;
    Some((buf, sid))
}

fn is_system() -> bool {
    unsafe {
        let Some(token) = own_token(TOKEN_QUERY) else { return false };
        let system = token_user(token).is_some_and(|(_keep, sid)| IsWellKnownSid(sid, WinLocalSystemSid).as_bool());
        let _ = CloseHandle(token);
        system
    }
}

fn is_elevated() -> bool {
    unsafe {
        let Some(token) = own_token(TOKEN_QUERY) else { return false };
        let mut elevation = TOKEN_ELEVATION::default();
        let mut len = 0u32;
        let got =
            GetTokenInformation(token, TokenElevation, Some(&mut elevation as *mut _ as *mut c_void), size_of::<TOKEN_ELEVATION>() as u32, &mut len);
        let _ = CloseHandle(token);
        got.is_ok() && elevation.TokenIsElevated != 0
    }
}

/// The account of the person at the window, the way Windows writes it
/// (S-1-5-21-…). The set-up lets this account read the service's journal.
fn own_sid() -> Option<String> {
    unsafe {
        let token = own_token(TOKEN_QUERY)?;
        let text = token_user(token).and_then(|(_keep, sid)| {
            let mut out = PWSTR::null();
            ConvertSidToStringSidW(sid, &mut out).ok()?;
            let text = out.to_string().ok();
            let _ = LocalFree(HLOCAL(out.0 as *mut c_void));
            text
        });
        let _ = CloseHandle(token);
        text
    }
}

fn sid_is_plain(sid: &str) -> bool {
    sid.len() <= 184 && sid.starts_with("S-1-") && sid[4..].bytes().all(|b| b.is_ascii_digit() || b == b'-') && !sid.ends_with('-')
}

// ───────────────────────────── the service ─────────────────────────────

static STOP: AtomicIsize = AtomicIsize::new(0);
static REPORT_TO: AtomicIsize = AtomicIsize::new(0);

fn stop_event() -> HANDLE {
    HANDLE(STOP.load(Ordering::SeqCst) as *mut c_void)
}

unsafe fn report(state: SERVICE_STATUS_CURRENT_STATE) {
    let handle = SERVICE_STATUS_HANDLE(REPORT_TO.load(Ordering::SeqCst) as *mut c_void);
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: if state == SERVICE_RUNNING { SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN } else { 0 },
        dwWaitHint: if state == SERVICE_RUNNING || state == SERVICE_STOPPED { 0 } else { 10_000 },
        ..Default::default()
    };
    let _ = SetServiceStatus(handle, &status);
}

unsafe extern "system" fn control(code: u32, _kind: u32, _data: *mut c_void, _context: *mut c_void) -> u32 {
    match code {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            report(SERVICE_STOP_PENDING);
            let _ = SetEvent(stop_event());
            NO_ERROR.0
        }
        SERVICE_CONTROL_INTERROGATE => NO_ERROR.0,
        _ => ERROR_CALL_NOT_IMPLEMENTED.0,
    }
}

unsafe extern "system" fn service_main(_count: u32, _args: *mut PWSTR) {
    let Ok(handle) = RegisterServiceCtrlHandlerExW(SERVICE, Some(control), None) else { return };
    REPORT_TO.store(handle.0 as isize, Ordering::SeqCst);
    report(SERVICE_START_PENDING);
    let Ok(stop) = CreateEventW(None, true, false, PCWSTR::null()) else {
        report(SERVICE_STOPPED);
        return;
    };
    STOP.store(stop.0 as isize, Ordering::SeqCst);
    report(SERVICE_RUNNING);
    crate::log(format!("Vitro {} service started", vitro_core::version()));
    let kept = std::panic::catch_unwind(|| keep_helper(stop));
    if kept.is_err() {
        crate::log("the service stopped with an internal error".into());
    }
    crate::log("service stopped".into());
    report(SERVICE_STOPPED);
}

fn run_service() -> i32 {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            crate::open_log(&data_beside(dir).join("service.log"));
        }
    }
    let table =
        [SERVICE_TABLE_ENTRYW { lpServiceName: PWSTR(SERVICE.0 as *mut u16), lpServiceProc: Some(service_main) }, SERVICE_TABLE_ENTRYW::default()];
    // Returns when the service has stopped. Fails when the program was not
    // started by Windows as a service.
    match unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) } {
        Ok(()) => DONE,
        Err(_) => NOT_SYSTEM,
    }
}

/// Starts this program as the helper in the given session, with the rights
/// of the system, on the desktop people work on. It is handed the two
/// signals it shares with the service: `ask` tells it to end, and with
/// `sas` it asks for Ctrl+Alt+Del.
unsafe fn start_helper(session: u32, ask: HANDLE, sas: HANDLE) -> windows::core::Result<HANDLE> {
    let exe = std::env::current_exe().map_err(|_| windows::core::Error::from(E_FAIL))?;
    let mut own = HANDLE::default();
    OpenProcessToken(GetCurrentProcess(), TOKEN_DUPLICATE | TOKEN_QUERY, &mut own)?;
    let mut token = HANDLE::default();
    let copied = DuplicateTokenEx(own, TOKEN_ALL_ACCESS, None, SecurityImpersonation, TokenPrimary, &mut token);
    let _ = CloseHandle(own);
    copied?;
    let started = (|| {
        SetTokenInformation(token, TokenSessionId, &session as *const u32 as *const c_void, size_of::<u32>() as u32)?;
        let file = wide(&exe.display().to_string());
        let mut line = wide(&format!("\"{}\" --agent --signals {}:{}", exe.display(), ask.0 as usize, sas.0 as usize));
        let mut desktop = wide("winsta0\\default");
        let startup = STARTUPINFOW { cb: size_of::<STARTUPINFOW>() as u32, lpDesktop: PWSTR(desktop.as_mut_ptr()), ..Default::default() };
        let mut made = PROCESS_INFORMATION::default();
        CreateProcessAsUserW(
            token,
            PCWSTR(file.as_ptr()),
            PWSTR(line.as_mut_ptr()),
            None,
            None,
            // For the two signals; nothing else here can be inherited.
            true,
            PROCESS_CREATION_FLAGS(NO_WINDOW),
            None,
            PCWSTR::null(),
            &startup,
            &mut made,
        )?;
        let _ = CloseHandle(made.hThread);
        Ok(made.hProcess)
    })();
    let _ = CloseHandle(token);
    started
}

unsafe fn end_helper(process: HANDLE, ask: HANDLE) {
    // Asked first, so that it can close a session properly and give the
    // router its port back; ended if it does not go.
    let _ = SetEvent(ask);
    if WaitForSingleObject(process, 8000) != WAIT_OBJECT_0 {
        let _ = TerminateProcess(process, 1);
        WaitForSingleObject(process, 2000);
    }
    let _ = CloseHandle(process);
    let _ = ResetEvent(ask);
}

/// Presses Ctrl+Alt+Del. Windows takes that from a service of the system
/// only, and only where its policy allows services to do it.
unsafe fn press_sas() {
    let pressed = LoadLibraryExW(w!("sas.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok().and_then(|lib| GetProcAddress(lib, s!("SendSAS")));
    match pressed {
        Some(send) => {
            let send: unsafe extern "system" fn(BOOL) = std::mem::transmute(send);
            send(BOOL(0));
        }
        None => crate::log("Ctrl+Alt+Del is not available on this system".into()),
    }
}

/// The work of the service: one helper in whichever session is on the screen.
unsafe fn keep_helper(stop: HANDLE) {
    // The helper inherits these two. They have no names: a name is
    // something another program could have taken first.
    let pass_on =
        SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: std::ptr::null_mut(), bInheritHandle: BOOL(1) };
    let sas = CreateEventW(Some(&pass_on), false, false, PCWSTR::null()).unwrap_or_default();
    let ask = CreateEventW(Some(&pass_on), true, false, PCWSTR::null()).unwrap_or_default();
    let mut helper: Option<(HANDLE, u32, Instant)> = None;
    let mut start_at = Instant::now();
    let mut pause = Duration::from_secs(1);
    loop {
        let mut handles = vec![stop];
        if !sas.is_invalid() {
            handles.push(sas);
        }
        if let Some((process, _, _)) = helper {
            handles.push(process);
        }
        let woke = WaitForMultipleObjects(&handles, false, 1000);
        if woke == WAIT_FAILED {
            std::thread::sleep(Duration::from_secs(1));
        }
        let which = woke.0.wrapping_sub(WAIT_OBJECT_0.0) as usize;
        if which == 0 {
            break;
        }
        match handles.get(which) {
            Some(h) if *h == sas => press_sas(),
            Some(_) => {
                // The helper ended by itself. Started again after a pause
                // that grows while it keeps ending at once.
                if let Some((process, _, since)) = helper.take() {
                    let _ = CloseHandle(process);
                    pause = if since.elapsed() > Duration::from_secs(60) { Duration::from_secs(1) } else { (pause * 2).min(Duration::from_secs(60)) };
                    start_at = Instant::now() + pause;
                    crate::log("the helper ended; it will be started again".into());
                }
            }
            None => {}
        }
        // The session on the screen changes when another person signs in.
        let session = WTSGetActiveConsoleSessionId();
        if let Some((process, in_session, _)) = helper {
            if in_session != session {
                end_helper(process, ask);
                helper = None;
                start_at = Instant::now();
            }
        }
        if helper.is_none() && session != u32::MAX && Instant::now() >= start_at {
            match start_helper(session, ask, sas) {
                Ok(process) => {
                    crate::log(format!("helper started in session {session}"));
                    helper = Some((process, session, Instant::now()));
                }
                Err(e) => {
                    crate::log(format!("the helper could not be started in session {session}: {e}"));
                    pause = (pause * 2).min(Duration::from_secs(60));
                    start_at = Instant::now() + pause;
                }
            }
        }
    }
    if let Some((process, _, _)) = helper {
        end_helper(process, ask);
    }
}

// ───────────────────────────── the helper ─────────────────────────────

/// The signal the helper asks for Ctrl+Alt+Del with, as the service handed it over.
static SAS_SIGNAL: AtomicIsize = AtomicIsize::new(0);

/// Lets viewers in, with the rights of the system and without a window,
/// until the service says stop. `stop` and `sas` are the signals inherited
/// from the service.
fn run_helper(stop: usize, sas: usize) -> i32 {
    // Only the service starts the helper. Anyone else would get a second
    // door with settings of their own choosing.
    if !is_system() {
        return NOT_SYSTEM;
    }
    // The settings beside the program, where only administrators can
    // write, and no others.
    let Some(dir) = std::env::current_exe().ok().and_then(|exe| exe.parent().map(data_beside)) else { return NO_SETTINGS };
    let stop = HANDLE(stop as *mut c_void);
    SAS_SIGNAL.store(sas as isize, Ordering::SeqCst);
    let store = Store::new(Some(dir.clone()));
    crate::open_log(&store.log_file());
    std::panic::set_hook(Box::new(|info| crate::log(format!("internal error: {info}"))));
    let Some(settings) = Settings::from_file(&dir.join("config.json")).filter(|s| s.permanent.is_some()) else {
        crate::log("the service has no settings with a permanent password; nobody is let in".into());
        // Not at once again: the service would start the helper over and over.
        std::thread::sleep(Duration::from_secs(30));
        return NO_PASSWORD;
    };
    crate::log(format!("Vitro {} helper of the service starting", vitro_core::version()));
    let backend = Backend::start(store, &settings, Native::new(true));
    // A program on this computer must not borrow the rights of the system
    // by calling in from here.
    backend.host.refuse_own.store(true, Ordering::SeqCst);
    let status_file = dir.join("status.txt");
    let mut written = String::new();
    let mut written_at = Instant::now();
    loop {
        let woke = if stop.is_invalid() { WAIT_FAILED } else { unsafe { WaitForSingleObject(stop, 500) } };
        if woke == WAIT_OBJECT_0 {
            break;
        }
        if woke != WAIT_TIMEOUT {
            std::thread::sleep(Duration::from_millis(500));
        }
        // What the window shows about the service. Written again every few
        // seconds even when nothing changed: a report that stops coming
        // tells the window that the helper is gone.
        let mut status = backend.status();
        status.visitor = backend.host.active().map(|a| (a.peer, a.from));
        let text = status.to_text();
        if (text != written || written_at.elapsed() > REPORT_EVERY) && std::fs::write(&status_file, &text).is_ok() {
            written = text;
            written_at = Instant::now();
        }
    }
    backend.shutdown();
    let _ = std::fs::remove_file(&status_file);
    crate::log("helper closed".into());
    DONE
}

/// Asks the service to press Ctrl+Alt+Del. True if the request went out.
pub fn request_sas() -> bool {
    let signal = HANDLE(SAS_SIGNAL.load(Ordering::SeqCst) as *mut c_void);
    !signal.is_invalid() && unsafe { SetEvent(signal) }.is_ok()
}

/// The token of the person signed in at the session this helper runs in.
unsafe fn session_user() -> Option<HANDLE> {
    let mut session = 0u32;
    ProcessIdToSessionId(GetCurrentProcessId(), &mut session).ok()?;
    let mut token = HANDLE::default();
    WTSQueryUserToken(session, &mut token).ok()?;
    Some(token)
}

/// Gives the calling thread the rights of the person signed in here, and no
/// more, for its work with files; tells where that person's folders are.
/// `None`, and the thread stays without access to anybody's files, when
/// nobody is signed in or anything goes wrong.
pub fn enter_user_files() -> Option<Home> {
    unsafe {
        let _ = RevertToSelf();
        let token = session_user()?;
        let home = (|| {
            let mut buf = [0u16; 600];
            let mut len = buf.len() as u32;
            GetUserProfileDirectoryW(token, PWSTR(buf.as_mut_ptr()), &mut len).ok()?;
            let profile = PathBuf::from(from_wide(&buf));
            ImpersonateLoggedOnUser(token).ok()?;
            // Looked up as that person: what they cannot see is not offered.
            Some(files::home_in(&profile))
        })();
        let _ = CloseHandle(token);
        home
    }
}

/// A number that stands for the person signed in here: another one after
/// each sign-in, zero while nobody is signed in.
pub fn files_epoch() -> u64 {
    static SEEN: Mutex<Option<(Instant, u64)>> = Mutex::new(None);
    let mut seen = SEEN.lock().unwrap();
    if let Some((at, epoch)) = *seen {
        if at.elapsed() < Duration::from_secs(1) {
            return epoch;
        }
    }
    let epoch = unsafe {
        session_user().map_or(0, |token| {
            let mut stats = TOKEN_STATISTICS::default();
            let mut len = 0u32;
            let got = GetTokenInformation(
                token,
                TokenStatistics,
                Some(&mut stats as *mut _ as *mut c_void),
                size_of::<TOKEN_STATISTICS>() as u32,
                &mut len,
            );
            let _ = CloseHandle(token);
            match got {
                Ok(()) => 1 << 63 | (stats.AuthenticationId.HighPart as u32 as u64) << 32 | stats.AuthenticationId.LowPart as u64,
                Err(_) => 0,
            }
        })
    };
    *seen = Some((Instant::now(), epoch));
    epoch
}

// ───────────────────────────── what the window asks ─────────────────────────────

unsafe fn open_service(access: u32) -> Result<(SC_HANDLE, SC_HANDLE), Option<windows::core::Error>> {
    let manager = OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT).map_err(|_| None)?;
    match OpenServiceW(manager, SERVICE, access) {
        Ok(service) => Ok((manager, service)),
        Err(e) => {
            let _ = CloseServiceHandle(manager);
            Err(Some(e))
        }
    }
}

pub fn state() -> ServiceState {
    unsafe {
        match open_service(SERVICE_QUERY_STATUS) {
            Ok((manager, service)) => {
                let mut status = SERVICE_STATUS::default();
                let running = QueryServiceStatus(service, &mut status).is_ok() && status.dwCurrentState == SERVICE_RUNNING;
                let _ = CloseServiceHandle(service);
                let _ = CloseServiceHandle(manager);
                if running {
                    ServiceState::Running
                } else {
                    ServiceState::Stopped
                }
            }
            // Set up but not for this account to ask about: still set up.
            Err(Some(e)) if e.code() != ERROR_SERVICE_DOES_NOT_EXIST.to_hresult() => ServiceState::Stopped,
            Err(_) => ServiceState::Absent,
        }
    }
}

/// The mark of the settings the service was last given.
pub fn pushed() -> String {
    RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey_with_flags(OUR_KEY, KEY_READ).and_then(|k| k.get_value("Pushed")).unwrap_or_default()
}

/// The helper writes its report at least this often.
const REPORT_EVERY: Duration = Duration::from_secs(4);
/// A report older than this is no report.
const REPORT_STALE: Duration = Duration::from_secs(15);
/// When the window last had a fresh report, or began to wait for one.
static HEARD: Mutex<Option<Instant>> = Mutex::new(None);

/// How this computer can be reached, as the helper of the service reports
/// it. Marked silent when no report has come for a while.
pub fn status() -> Status {
    static SEEN: Mutex<Option<(Instant, Status)>> = Mutex::new(None);
    let mut seen = SEEN.lock().unwrap();
    if let Some((at, status)) = seen.as_ref() {
        if at.elapsed() < Duration::from_millis(500) {
            return status.clone();
        }
    }
    // The report is for the account the service was set up from; for
    // another one Windows refuses to say anything about the file.
    let mut private = false;
    let fresh = installed_dir().and_then(|dir| {
        let file = data_beside(&dir).join("status.txt");
        let about = std::fs::metadata(&file).map_err(|e| private = e.kind() == std::io::ErrorKind::PermissionDenied).ok()?;
        let age = about.modified().ok()?.elapsed().unwrap_or_default();
        (age < REPORT_STALE).then(|| std::fs::read_to_string(&file).ok())?
    });
    let mut heard = HEARD.lock().unwrap();
    let status = match fresh {
        Some(text) => {
            *heard = Some(Instant::now());
            Status::from_text(&text)
        }
        None if private => Status { private: true, ..Default::default() },
        // Still "checking" for a little while: the helper needs a moment to start.
        None => Status { silent: heard.get_or_insert_with(Instant::now).elapsed() > REPORT_STALE, ..Default::default() },
    };
    *seen = Some((Instant::now(), status.clone()));
    status
}

/// Sets the service up from the settings in `dir` (or passes it new ones),
/// or removes it, in a copy of this program that Windows starts with
/// administrator rights after asking the person. Returns when that copy is
/// done; the error is one of the numbers above, or `cancelled`.
pub fn change(install: bool, dir: &Path, key: &str) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|_| NO_COPY.to_string())?;
    let params = if install {
        let dir = dir.display().to_string();
        let sid = own_sid().filter(|s| sid_is_plain(s)).unwrap_or_else(|| "-".into());
        format!("--install-service \"{}\" --for {sid} --key {key}", dir.trim_end_matches('\\'))
    } else {
        "--remove-service".to_string()
    };
    unsafe {
        let (file, params) = (wide(&exe.display().to_string()), wide(&params));
        let mut run = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS,
            lpVerb: w!("runas"),
            lpFile: PCWSTR(file.as_ptr()),
            lpParameters: PCWSTR(params.as_ptr()),
            nShow: 1,
            ..Default::default()
        };
        if let Err(e) = ShellExecuteExW(&mut run) {
            return Err(if e.code() == ERROR_CANCELLED.to_hresult() { "cancelled".to_string() } else { NOT_ADMIN.to_string() });
        }
        if run.hProcess.is_invalid() {
            return Err(NOT_ADMIN.to_string());
        }
        WaitForSingleObject(run.hProcess, INFINITE);
        let mut code = 1u32;
        let _ = GetExitCodeProcess(run.hProcess, &mut code);
        let _ = CloseHandle(run.hProcess);
        if code == DONE as u32 {
            // The helper of a service just set up needs a moment to report.
            *HEARD.lock().unwrap() = Some(Instant::now());
            Ok(())
        } else {
            Err(code.to_string())
        }
    }
}

// ───────────────────────────── setting up ─────────────────────────────

/// Lets only the system and administrators into a folder, and optionally
/// lets one account read what is in it.
unsafe fn lock_down(dir: &Path, reader: Option<&str>) -> bool {
    let mut rules = String::from("D:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)");
    if let Some(sid) = reader {
        rules.push_str(&format!("(A;OICI;FR;;;{sid})"));
    }
    let rules = wide(&rules);
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    if ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(rules.as_ptr()), SDDL_REVISION_1, &mut descriptor, None).is_err() {
        return false;
    }
    let (mut present, mut defaulted) = (BOOL(0), BOOL(0));
    let mut list: *mut ACL = std::ptr::null_mut();
    let found = GetSecurityDescriptorDacl(descriptor, &mut present, &mut list, &mut defaulted).is_ok() && present.as_bool() && !list.is_null();
    let path = wide(&dir.display().to_string());
    let set = found
        && SetNamedSecurityInfoW(
            PCWSTR(path.as_ptr()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            PSID::default(),
            PSID::default(),
            Some(list),
            None,
        ) == ERROR_SUCCESS;
    let _ = LocalFree(HLOCAL(descriptor.0));
    set
}

fn netsh(arguments: &str) -> bool {
    std::process::Command::new(system_dir().join("netsh.exe")).raw_arg(arguments).creation_flags(NO_WINDOW).status().is_ok_and(|s| s.success())
}

unsafe fn wait_stopped(service: SC_HANDLE) {
    let until = Instant::now() + Duration::from_secs(25);
    let mut status = SERVICE_STATUS::default();
    while Instant::now() < until && QueryServiceStatus(service, &mut status).is_ok() && status.dwCurrentState != SERVICE_STOPPED {
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Stops the service if it is there and waits until it has gone quiet.
unsafe fn stop_service() {
    if let Ok((manager, service)) = open_service(SERVICE_STOP | SERVICE_QUERY_STATUS) {
        let mut status = SERVICE_STATUS::default();
        let _ = ControlService(service, SERVICE_CONTROL_STOP, &mut status);
        wait_stopped(service);
        let _ = CloseServiceHandle(service);
        let _ = CloseServiceHandle(manager);
    }
}

/// Registers the service for `exe` (or points the one that is there at it)
/// and starts it.
unsafe fn register(exe: &Path, description: &str) -> bool {
    let Ok(manager) = OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT | SC_MANAGER_CREATE_SERVICE) else { return false };
    let line = wide(&format!("\"{}\" --service", exe.display()));
    let access = SERVICE_START | SERVICE_CHANGE_CONFIG | SERVICE_QUERY_STATUS;
    let service = match OpenServiceW(manager, SERVICE, access) {
        Ok(service) => ChangeServiceConfigW(
            service,
            SERVICE_WIN32_OWN_PROCESS,
            SERVICE_AUTO_START,
            SERVICE_ERROR_NORMAL,
            PCWSTR(line.as_ptr()),
            PCWSTR::null(),
            None,
            PCWSTR::null(),
            PCWSTR::null(),
            PCWSTR::null(),
            w!("Vitro"),
        )
        .map(|()| service),
        Err(_) => CreateServiceW(
            manager,
            SERVICE,
            w!("Vitro"),
            access,
            SERVICE_WIN32_OWN_PROCESS,
            SERVICE_AUTO_START,
            SERVICE_ERROR_NORMAL,
            PCWSTR(line.as_ptr()),
            PCWSTR::null(),
            None,
            PCWSTR::null(),
            PCWSTR::null(),
            PCWSTR::null(),
        ),
    };
    let started = match service {
        Ok(service) => {
            let mut words = wide(description);
            let about = SERVICE_DESCRIPTIONW { lpDescription: PWSTR(words.as_mut_ptr()) };
            let _ = ChangeServiceConfig2W(service, SERVICE_CONFIG_DESCRIPTION, Some(&about as *const _ as *const c_void));
            let started = match StartServiceW(service, None) {
                Ok(()) => true,
                Err(e) => e.code() == ERROR_SERVICE_ALREADY_RUNNING.to_hresult(),
            };
            let _ = CloseServiceHandle(service);
            started
        }
        Err(_) => false,
    };
    let _ = CloseServiceHandle(manager);
    started
}

/// Allows services to press Ctrl+Alt+Del and remembers what the policy
/// said before, to put it back when the service is removed.
fn allow_sas(ours: &RegKey) {
    let Ok((policy, _)) = RegKey::predef(HKEY_LOCAL_MACHINE).create_subkey(POLICY_KEY) else { return };
    let before: Option<u32> = policy.get_value(SAS_POLICY).ok();
    if ours.get_value::<String, _>("SasBefore").is_err() {
        let _ = ours.set_value("SasBefore", &before.map_or("none".to_string(), |v| v.to_string()));
    }
    let _ = policy.set_value(SAS_POLICY, &(before.unwrap_or(0) | 1));
}

fn restore_sas(ours: &RegKey) {
    let Ok(before) = ours.get_value::<String, _>("SasBefore") else { return };
    let Ok((policy, _)) = RegKey::predef(HKEY_LOCAL_MACHINE).create_subkey(POLICY_KEY) else { return };
    match before.parse::<u32>() {
        Ok(v) => {
            let _ = policy.set_value(SAS_POLICY, &v);
        }
        Err(_) => {
            let _ = policy.delete_value(SAS_POLICY);
        }
    }
}

/// A file that another program still holds is given a few seconds.
fn patiently(mut work: impl FnMut() -> std::io::Result<()>) -> bool {
    for _ in 0..40 {
        if work().is_ok() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    false
}

/// Sets the service up with the settings found in `from`, or gives a
/// service that is there new settings. Runs with administrator rights.
fn install(from: &Path, sid: &str, key: &str) -> i32 {
    if !is_elevated() {
        return NOT_ADMIN;
    }
    // The folder named here belongs to an ordinary account: nothing is
    // taken from it but the settings, read once and checked.
    let Some(mut settings) = Settings::from_file(&from.join("config.json")) else { return NO_SETTINGS };
    if settings.permanent.is_none() {
        return NO_PASSWORD;
    }
    let tr = i18n::tr(settings.lang);
    // Whoever started this is asked once more, in so many words: the
    // question Windows asked before does not say what is about to happen.
    if !super::misc::confirm("Vitro", tr.service_confirm) {
        return DECLINED;
    }
    let (Some(dir), Ok(exe)) = (program_dir(), std::env::current_exe()) else { return NO_COPY };
    let target = dir.join("Vitro.exe");
    unsafe { stop_service() };
    if exe != target {
        if std::fs::create_dir_all(&dir).is_err() || !patiently(|| std::fs::copy(&exe, &target).map(|_| ())) {
            return NO_COPY;
        }
    }
    let data = data_beside(&dir);
    let reader = Some(sid).filter(|s| sid_is_plain(s));
    if std::fs::create_dir_all(&data).is_err() || !unsafe { lock_down(&data, reader) } {
        return NO_SETTINGS;
    }
    // The service needs what decides who gets in and how it is reached,
    // not what the window keeps for the person's own use.
    settings.recent.clear();
    // Installing the system service requires its own explicit confirmation.
    // The window's outgoing-only preference belongs to the interactive user.
    settings.accept_incoming = true;
    settings.auto_p2p = false;
    settings.vitro_direct = false;
    settings.window_p2p = false;
    settings.p2p_always = false;
    settings.internet_identity.clear();
    settings.internet_region = None;
    settings.device_key.clear();
    settings.autostart = false;
    settings.tray = false;
    settings.old_password_notice = false;
    Store::new(Some(data)).save(&settings);

    let Ok((ours, _)) = RegKey::predef(HKEY_LOCAL_MACHINE).create_subkey(OUR_KEY) else { return NO_SETTINGS };
    let _ = ours.set_value("Dir", &dir.display().to_string());
    allow_sas(&ours);
    // Windows asks about the firewall only for programs with a window.
    netsh(&format!("advfirewall firewall delete rule name=\"{FIREWALL_RULE}\""));
    if !netsh(&format!(
        "advfirewall firewall add rule name=\"{FIREWALL_RULE}\" dir=in action=allow protocol=TCP program=\"{}\" enable=yes profile=any",
        target.display()
    )) {
        crate::log("the firewall rule could not be added".into());
    }
    if !unsafe { register(&target, tr.service_about) } {
        return NO_SERVICE;
    }
    if key.len() == 16 && key.bytes().all(|b| b.is_ascii_hexdigit()) {
        let _ = ours.set_value("Pushed", &key);
    }
    DONE
}

/// Takes the service away and undoes what its set-up changed.
fn remove() -> i32 {
    if !is_elevated() {
        return NOT_ADMIN;
    }
    unsafe {
        stop_service();
        if let Ok((manager, service)) = open_service(0x0001_0000) {
            let deleted = DeleteService(service).is_ok();
            let _ = CloseServiceHandle(service);
            let _ = CloseServiceHandle(manager);
            if !deleted {
                return NO_SERVICE;
            }
        }
    }
    netsh(&format!("advfirewall firewall delete rule name=\"{FIREWALL_RULE}\""));
    let machine = RegKey::predef(HKEY_LOCAL_MACHINE);
    let dir = installed_dir().or_else(program_dir);
    if let Ok(ours) = machine.open_subkey_with_flags(OUR_KEY, winreg::enums::KEY_ALL_ACCESS) {
        restore_sas(&ours);
    }
    let _ = machine.delete_subkey_all(OUR_KEY);
    // The service's own folder and nothing else: the name is checked, in
    // case the note about where it lies was tampered with.
    if let Some(dir) = dir.filter(|d| d.file_name().is_some_and(|n| n.eq_ignore_ascii_case("Vitro"))) {
        let own = std::env::current_exe().ok();
        let _ = std::fs::remove_dir_all(data_beside(&dir));
        let copy = dir.join("Vitro.exe");
        if own.as_deref() != Some(copy.as_path()) {
            patiently(|| match std::fs::remove_file(&copy) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            });
            let _ = std::fs::remove_dir(&dir);
        }
    }
    DONE
}
