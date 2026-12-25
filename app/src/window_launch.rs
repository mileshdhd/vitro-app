//! Automatic windows come from one program explicitly selected on the host.
//! No path, command line, profile or window handle comes from a peer.
use super::{describe, ordinary_process, Candidate, Selected, Target};
use std::{
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io,
    mem::size_of,
    os::windows::{
        ffi::OsStringExt,
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, OnceLock,
    },
    thread,
    time::{Duration, Instant},
};
use vitro_core::room::Factory;
use windows::{
    core::{HSTRING, PWSTR},
    Win32::{
        Foundation::{BOOL, HANDLE, HWND, LPARAM, RECT, WAIT_OBJECT_0, WAIT_TIMEOUT},
        Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_SHARE_READ},
        System::Threading::*,
        UI::WindowsAndMessaging::*,
    },
};

fn unavailable() -> io::Error {
    io::Error::other("No separate application window")
}
fn image(pid: u32) -> io::Result<PathBuf> {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).map_err(io::Error::other)?;
        let _guard = OwnedHandle::from_raw_handle(handle.0);
        let mut data = vec![0u16; 32768];
        let mut len = data.len() as u32;
        QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(data.as_mut_ptr()), &mut len).map_err(io::Error::other)?;
        Ok(PathBuf::from(OsString::from_wide(&data[..len as usize])))
    }
}

// Reject redirected paths and executable replacement between local approval and launch.
#[derive(PartialEq, Eq, Clone, Copy)]
struct Identity(u32, u32, u32, u32, u32);
fn lock_image(path: &Path) -> io::Result<(File, Identity)> {
    let file = OpenOptions::new().read(true).share_mode(FILE_SHARE_READ.0).open(path)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe {
        GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info).map_err(io::Error::other)?;
    }
    let time = info.ftLastWriteTime;
    Ok((file, Identity(info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow, time.dwHighDateTime, time.dwLowDateTime)))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Chromium,
    Firefox,
    NotepadPlus,
    Desktop,
    #[cfg(test)]
    Fixture,
}
#[derive(Clone)]
pub(super) struct Plan {
    pub(super) path: PathBuf,
    identity: Identity,
    kind: Kind,
    class: String,
    owner_size: Option<(i32, i32)>,
}
impl Plan {
    pub(super) fn for_window(w: &Candidate) -> io::Result<Self> {
        if describe(HWND(w.handle as _)).as_ref() != Some(w) || !ordinary_process(std::process::id()) {
            return Err(unavailable());
        }
        let path = image(w.pid)?;
        let raw = path.to_str().ok_or_else(unavailable)?;
        if !path.is_absolute() || raw.as_bytes().get(1..3) != Some(b":\\") || raw.contains('"') {
            return Err(unavailable());
        }
        let name = path.file_name().and_then(|n| n.to_str()).ok_or_else(unavailable)?.to_ascii_lowercase();
        let canonical = path.canonicalize()?;
        if !canonical.to_string_lossy().strip_prefix(r"\\?\").is_some_and(|s| s.eq_ignore_ascii_case(raw)) {
            return Err(unavailable());
        }
        let (_, identity) = lock_image(&path)?;
        let mut bounds = RECT::default();
        let owner_size = unsafe { GetWindowRect(HWND(w.handle as _), &mut bounds) }
            .ok()
            .map(|()| (bounds.right.saturating_sub(bounds.left), bounds.bottom.saturating_sub(bounds.top)))
            .filter(|(width, height)| (160..=4096).contains(width) && (100..=4096).contains(height) && width * height <= 8_388_608);
        #[cfg(test)]
        if canonical == std::env::current_exe()?.canonicalize()? && w.class.eq_ignore_ascii_case("Static") && w.title.starts_with("Vitro test ") {
            return Ok(Self { path, identity, kind: Kind::Fixture, owner_size, class: w.class.clone() });
        }
        let installed = ["ProgramFiles", "ProgramFiles(x86)"].iter().filter_map(std::env::var_os).any(|root| path.starts_with(root));
        let personal_browser = std::env::var_os("LOCALAPPDATA").is_some_and(|local| {
            [
                r"Google\Chrome\Application\chrome.exe",
                r"Microsoft\Edge\Application\msedge.exe",
                r"BraveSoftware\Brave-Browser\Application\brave.exe",
                r"Mozilla Firefox\firefox.exe",
            ]
            .iter()
            .any(|rel| path == Path::new(&local).join(rel))
        });
        let system = std::env::var_os("SystemRoot").is_some_and(|root| {
            let base = PathBuf::from(root);
            path == base.join("System32").join(&name) || path == base.join(&name)
        });
        if !name.ends_with(".exe")
            || !installed && !personal_browser && !(system && matches!(name.as_str(), "notepad.exe" | "mspaint.exe" | "wordpad.exe"))
            || matches!(
                name.as_str(),
                "vitro.exe"
                    | "cmd.exe"
                    | "powershell.exe"
                    | "pwsh.exe"
                    | "windowsterminal.exe"
                    | "wt.exe"
                    | "explorer.exe"
                    | "mmc.exe"
                    | "conhost.exe"
                    | "msiexec.exe"
                    | "setup.exe"
                    | "update.exe"
                    | "installer.exe"
                    | "uninstall.exe"
            )
            || canonical == std::env::current_exe()?.canonicalize()?
        {
            return Err(unavailable());
        }
        let kind = match name.as_str() {
            "chrome.exe" | "msedge.exe" | "brave.exe" | "chromium.exe" => Kind::Chromium,
            "firefox.exe" => Kind::Firefox,
            "notepad++.exe" => Kind::NotepadPlus,
            _ => Kind::Desktop,
        };
        Ok(Self { path, identity, kind, owner_size, class: w.class.clone() })
    }
    pub(super) fn same_program(&self, other: &Self) -> bool {
        self.path == other.path && self.class == other.class && self.identity == other.identity
    }
    pub(super) fn name(&self) -> &str {
        self.path.file_stem().and_then(|s| s.to_str()).unwrap_or("Windows")
    }
    pub(super) fn fresh_profile(&self) -> bool {
        matches!(self.kind, Kind::Chromium | Kind::Firefox)
    }
    fn spawn(&self, ticket: &Ticket) -> io::Result<Process> {
        let (_lock, id) = lock_image(&self.path)?;
        if id != self.identity || ticket.cancelled.load(Ordering::Acquire) {
            return Err(unavailable());
        }
        #[cfg(test)]
        if self.kind == Kind::Fixture {
            use std::{os::windows::process::CommandExt, process::Command};
            let mut child = Command::new(&self.path);
            if ticket.single_instance.load(Ordering::Acquire) {
                child.env("VITRO_FIXTURE_SINGLE_INSTANCE", "1");
            } else {
                child.env_remove("VITRO_FIXTURE_SINGLE_INSTANCE");
            }
            let child = child
                .args(["--ignored", "--exact", "team_test::fixture_process"])
                .env("VITRO_UNIT_WINDOW", &ticket.tag)
                .env("VITRO_AUTO_SINGLE", "1")
                .creation_flags(CREATE_NO_WINDOW.0)
                .spawn()?;
            return Ok(Process { pid: child.id(), handle: child.into(), profile: None });
        }
        let mut command = format!("\"{}\"", self.path.display());
        let mut profile = None;
        if self.fresh_profile() {
            let dir = Profile::create()?;
            let folder = dir.path.to_str().ok_or_else(unavailable)?;
            if self.kind == Kind::Chromium {
                // We deliberately place new windows behind Vitro. Chromium
                // may otherwise stop painting fully covered guest windows.
                command.push_str(" --disable-features=CalculateNativeWinOcclusion");
                #[cfg(test)]
                command.push_str(" --disable-background-networking --disable-component-update \"--host-resolver-rules=MAP * ~NOTFOUND\"");
                #[cfg(test)]
                let start_url="data:text/html,%3Cstyle%3Einput%7Bwidth:95vw;height:90vh;background:red%7Dinput:valid%7Bbackground:lime%7D%3C/style%3E%3Cinput%20required%3E";
                #[cfg(not(test))]
                let start_url = "about:blank";
                command.push_str(&format!(
                    " --user-data-dir=\"{folder}\" --no-first-run --no-default-browser-check --disable-background-mode --new-window {start_url}"
                ));
            } else {
                command.push_str(&format!(" -no-remote -profile \"{folder}\" -new-window about:blank"));
            }
            profile = Some(dir);
        } else if self.kind == Kind::NotepadPlus {
            command.push_str(" -multiInst -nosession -noPlugin");
        }
        let exe = HSTRING::from(self.path.as_os_str());
        let dir = HSTRING::from(self.path.parent().ok_or_else(unavailable)?.as_os_str());
        let mut line: Vec<_> = command.encode_utf16().chain(Some(0)).collect();
        let start = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            dwFlags: STARTF_USESHOWWINDOW,
            wShowWindow: SW_SHOWNOACTIVATE.0 as u16,
            ..Default::default()
        };
        let mut child = PROCESS_INFORMATION::default();
        unsafe {
            CreateProcessW(&exe, PWSTR(line.as_mut_ptr()), None, None, false, CREATE_NO_WINDOW, None, &dir, &start, &mut child)
                .map_err(io::Error::other)?;
            drop(OwnedHandle::from_raw_handle(child.hThread.0));
            Ok(Process { pid: child.dwProcessId, handle: OwnedHandle::from_raw_handle(child.hProcess.0), profile })
        }
    }
}

// Each browser gets a new empty directory. Never read or copy a user's profile.
// Keep the directory if an application is still running (e.g. a save prompt).
struct Profile {
    path: PathBuf,
    canonical: PathBuf,
    retain: bool,
}
impl Profile {
    fn create() -> io::Result<Self> {
        let root = std::env::temp_dir();
        let n = getrandom::u64().map_err(|_| unavailable())?;
        let path = root.join(format!("Vitro-browser-{n:016x}"));
        if !path.is_absolute() || path.to_str().is_none_or(|s| s.contains('"')) {
            return Err(unavailable());
        }
        fs::create_dir(&path)?;
        let canonical = path.canonicalize()?;
        if canonical.parent() != Some(root.canonicalize()?.as_path()) || canonical.file_name() != path.file_name() {
            return Err(unavailable());
        }
        Ok(Self { path, canonical, retain: false })
    }
}
impl Drop for Profile {
    fn drop(&mut self) {
        if !self.retain && self.path.canonicalize().ok().as_ref() == Some(&self.canonical) {
            for _ in 0..6 {
                if fs::remove_dir_all(&self.canonical).is_ok() || !self.path.exists() {
                    return;
                }
                thread::sleep(Duration::from_millis(80));
            }
            crate::log("Could not remove temporary team browser profile".into());
        }
    }
}
struct Process {
    pid: u32,
    handle: OwnedHandle,
    profile: Option<Profile>,
}
impl Process {
    fn running(&self, wait_ms: u32) -> bool {
        unsafe { WaitForSingleObject(HANDLE(self.handle.as_raw_handle()), wait_ms) == WAIT_TIMEOUT }
    }
    fn windows(&self) -> Vec<Candidate> {
        struct List {
            pid: u32,
            items: Vec<Candidate>,
        }
        unsafe extern "system" fn collect(hwnd: HWND, data: LPARAM) -> BOOL {
            let list = unsafe { &mut *(data.0 as *mut List) };
            let mut pid = 0;
            unsafe {
                GetWindowThreadProcessId(hwnd, Some(&mut pid));
            }
            if pid == list.pid {
                if let Some(w) = describe(hwnd) {
                    list.items.push(w);
                }
            }
            BOOL(1)
        }
        let mut list = List { pid: self.pid, items: Vec::new() };
        let _ = unsafe { EnumWindows(Some(collect), LPARAM((&mut list as *mut List) as isize)) };
        list.items
    }
    fn find(&self, plan: &Plan) -> io::Result<Arc<Target>> {
        let end = Instant::now() + Duration::from_secs(12);
        let mut last = None;
        // Never follow a launcher into a pre-existing process or pick a
        // guessed window based on its title, foreground order or timestamp.
        while self.running(55) && Instant::now() < end {
            let windows = self.windows();
            if let [w] = windows.as_slice() {
                if w.class == plan.class && last == Some((w.handle, w.tid)) && self.running(0) && image(self.pid)? == plan.path {
                    let target = Target::register(w.clone())?;
                    if target.valid() {
                        // Keep it renderable (neither minimized nor hidden) behind other windows.
                        unsafe {
                            let hwnd = target.hwnd();
                            let mut flags = SWP_NOACTIVATE | SWP_NOMOVE | SWP_ASYNCWINDOWPOS;
                            // Match the owner's aspect ratio for overlays when the
                            // application accepts an ordinary resizable window.
                            let (width, height) = plan
                                .owner_size
                                .filter(|_| !IsZoomed(hwnd).as_bool() && GetWindowLongPtrW(hwnd, GWL_STYLE) as u32 & WS_THICKFRAME.0 != 0)
                                .unwrap_or_else(|| {
                                    flags |= SWP_NOSIZE;
                                    (0, 0)
                                });
                            let _ = SetWindowPos(hwnd, HWND_BOTTOM, 0, 0, width, height, flags);
                        }
                    }
                    return Ok(target);
                }
                last = Some((w.handle, w.tid));
            } else {
                last = None;
            }
        }
        Err(unavailable())
    }
}
impl Drop for Process {
    fn drop(&mut self) {
        if let Some(profile) = self.profile.as_mut() {
            if unsafe { WaitForSingleObject(HANDLE(self.handle.as_raw_handle()), 3500) } == WAIT_OBJECT_0 {
                return;
            }
            // An app may have opened another window or be awaiting local confirmation.
            // Do not remove live state and never terminate a process.
            profile.retain = true;
            crate::log("Browser still open, retained its temporary profile".into());
        }
    }
}

// This lease lives in the room factory for exactly one invocation. It is
// released on Close, session teardown, capture failure and rejected launches,
// including when the main UI is minimized and not polling the roster.
static RUNNING: AtomicUsize = AtomicUsize::new(0);
struct Lease {
    ticket: Arc<Ticket>,
    process: OnceLock<Process>,
}
impl Lease {
    fn open(&self, plan: &Plan) -> io::Result<Arc<dyn vitro_core::session::Platform>> {
        let child = plan.spawn(&self.ticket)?;
        let proc = self.process.get_or_init(|| child);
        let target = proc.find(plan)?;
        self.ticket.target.set(target.clone()).map_err(|_| unavailable())?;
        if self.ticket.cancelled.load(Ordering::Acquire) {
            target.close_created();
            return Err(unavailable());
        }
        Ok(Arc::new(Selected(target)))
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        self.ticket.cancel();
        drop(self.process.take());
        RUNNING.fetch_sub(1, Ordering::AcqRel);
    }
}
pub(crate) fn drain() {
    let until = Instant::now() + Duration::from_secs(16);
    while RUNNING.load(Ordering::Acquire) != 0 && Instant::now() < until {
        thread::sleep(Duration::from_millis(24));
    }
}

#[derive(Default)]
pub(super) struct Ticket {
    pub(super) target: OnceLock<Arc<Target>>,
    cancelled: AtomicBool,
    #[cfg(test)]
    pub(super) tag: String,
    #[cfg(test)]
    pub(super) single_instance: AtomicBool,
}
impl Ticket {
    pub(super) fn new() -> Arc<Self> {
        #[cfg(test)]
        {
            static SEQUENCE: AtomicUsize = AtomicUsize::new(1);
            return Arc::new(Self {
                tag: format!("VitroAuto-{}-{}", std::process::id(), SEQUENCE.fetch_add(1, Ordering::Relaxed)),
                ..Self::default()
            });
        }
        #[cfg(not(test))]
        Arc::new(Self::default())
    }
    pub(super) fn title(&self, plan: &Plan) -> String {
        #[cfg(test)]
        if plan.kind == Kind::Fixture {
            return format!("{}-0", self.tag);
        }
        plan.name().to_owned()
    }
    pub(super) fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        if let Some(target) = self.target.get() {
            target.close_created();
        }
    }
    pub(super) fn factory(self: &Arc<Self>, plan: Plan) -> Factory {
        RUNNING.fetch_add(1, Ordering::AcqRel);
        let lease = Lease { ticket: self.clone(), process: OnceLock::new() };
        Arc::new(move |_| lease.open(&plan))
    }
}
