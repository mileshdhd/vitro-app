//! Explicitly invoked Windows smoke test. Both windows use disposable
//! profiles. The test executable opens a local red field in the guest window.
//! The field turns green after text input. No user pages or screenshots.
use crate::{
    config::Lang,
    native_window::{describe, Candidate, Windows},
};
use std::{
    ffi::OsString,
    fs,
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    process::{Child, Command as Launch},
    thread::sleep,
    time::{Duration, Instant},
};
use vitro_core::room::{Command, Room};
use windows::Win32::{
    Foundation::{BOOL, HWND, LPARAM, WPARAM},
    Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT,
    UI::WindowsAndMessaging::{EnumWindows, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, WM_CLOSE},
};

fn pid(hwnd: HWND) -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid
}

// Filter by the live child before asking Vitro to inspect any window.
fn child_windows(child: &Child) -> Vec<HWND> {
    struct Search(u32, Vec<HWND>);
    unsafe extern "system" fn collect(hwnd: HWND, data: LPARAM) -> BOOL {
        let search = unsafe { &mut *(data.0 as *mut Search) };
        if pid(hwnd) == search.0 && unsafe { IsWindowVisible(hwnd).as_bool() } {
            search.1.push(hwnd);
        }
        BOOL(1)
    }
    let mut search = Search(child.id(), vec![]);
    let _ = unsafe { EnumWindows(Some(collect), LPARAM((&mut search as *mut Search) as isize)) };
    search.1
}

fn candidate(child: &Child) -> Option<Candidate> {
    let mut windows = child_windows(child).into_iter().filter(|&h| pid(h) == child.id()).filter_map(describe);
    let window = windows.next()?;
    windows.next().is_none().then_some(window)
}

struct Owner {
    child: Child,
    hwnd: HWND,
    profile: PathBuf,
}

impl Owner {
    fn open() -> (Self, Candidate) {
        let exe = [
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
            r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
        ]
        .into_iter()
        .find(|p| Path::new(p).is_file())
        .expect("requires a system installation of Chrome or Edge");
        let profile = std::env::temp_dir().join(format!("vitro-test-owner-{:016x}", getrandom::u64().unwrap()));
        fs::create_dir(&profile).unwrap();
        let mut arg = OsString::from("--user-data-dir=");
        arg.push(&profile);
        let child = Launch::new(exe)
            .arg(arg)
            .args([
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-background-networking",
                "--disable-background-mode",
                "--disable-sync",
                "--disable-extensions",
                "--disable-component-update",
                "--host-resolver-rules=MAP * ~NOTFOUND",
                "--window-size=900,650",
                "--new-window",
                "about:blank",
            ])
            .spawn()
            .unwrap_or_else(|e| {
                let _ = fs::remove_dir(&profile);
                panic!("test browser did not launch: {e}");
            });
        let mut owner = Self { child, hwnd: HWND::default(), profile };
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            assert!(owner.child.try_wait().unwrap().is_none(), "test browser exited");
            if let Some(c) = candidate(&owner.child) {
                owner.hwnd = c.hwnd();
                sleep(Duration::from_millis(250));
                if candidate(&owner.child).as_ref() == Some(&c) {
                    return (owner, c);
                }
            }
            assert!(Instant::now() < end, "no unique test browser window");
            sleep(Duration::from_millis(60));
        }
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        // Also clean up our test process if startup failed before Vitro
        // found a selectable window. Never message another browser process.
        if matches!(self.child.try_wait(), Ok(None)) {
            for hwnd in child_windows(&self.child) {
                if pid(hwnd) == self.child.id() {
                    let _ = unsafe { PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0)) };
                }
            }
        }
        let deadline = Instant::now() + Duration::from_secs(12);
        while Instant::now() < deadline {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                // Only remove our newly created, direct child of the temp
                // directory. Refuse to follow a substituted junction.
                let Ok(meta) = fs::symlink_metadata(&self.profile) else { return };
                let Ok(temp) = fs::canonicalize(std::env::temp_dir()) else { return };
                let Ok(actual) = fs::canonicalize(&self.profile) else { return };
                if !meta.is_dir()
                    || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
                    || actual.parent() != Some(temp.as_path())
                    || actual.file_name() != self.profile.file_name()
                    || !actual.file_name().is_some_and(|n| n.to_string_lossy().starts_with("vitro-test-owner-"))
                {
                    return;
                }
                if fs::remove_dir_all(&actual).is_ok() {
                    return;
                }
            }
            sleep(Duration::from_millis(100));
        }
    }
}

#[test]
#[ignore = "Opens two local Chromium windows in disposable profiles on an interactive Windows desktop"]
fn automatic_guest_has_its_own_chromium_window() {
    let (mut owner, candidate) = Owner::open();
    let room = Room::native("host");
    let host = room.owner();
    let guest = room.join("guest").unwrap();
    let mut map = Windows::default();
    map.start_auto(&room, candidate).unwrap();
    let deadline = Instant::now() + Duration::from_secs(35);
    let (hwnd, revision) = loop {
        map.sync(&room, &room.snapshot(host).unwrap(), Lang::Ru);
        let s = room.snapshot(guest).unwrap();
        if let Some(c) = map.assigned(guest) {
            if !s.loading && room.frame(guest, s.revision).is_some() {
                assert!(s.automatic && !s.error && s.viewing == guest);
                break (c.hwnd(), s.revision);
            }
        }
        assert!(Instant::now() < deadline, "automatic guest window did not deliver a frame");
        sleep(Duration::from_millis(50));
    };
    let guest_pid = pid(hwnd);
    assert_ne!(guest_pid, 0);
    assert_ne!(hwnd, owner.hwnd);
    assert_ne!(guest_pid, owner.child.id());
    // Read only the synthetic center pixel of the test guest. Never send
    // input unless the expected isolated local test page has fully rendered.
    let check = |green: bool| {
        let deadline = Instant::now() + Duration::from_secs(6);
        loop {
            if let Some(frame) = room.frame(guest, revision) {
                let offset = 4 * ((frame.height / 2) * frame.width + frame.width / 2);
                let px = &frame.data[offset..offset + 3];
                if if green { px[1] > 220 && px[2] < 30 && px[0] < 30 } else { px[1] < 30 && px[2] > 220 && px[0] < 30 } {
                    return true;
                }
            }
            if Instant::now() >= deadline {
                if let Some(f) = room.frame(guest, revision) {
                    let offset = 4 * ((f.height / 2) * f.width + f.width / 2);
                    eprintln!(
                        "Synthetic browser field timeout on {}x{}, frame {}, center {:?}",
                        f.width,
                        f.height,
                        f.seq,
                        &f.data[offset..offset + 3]
                    );
                } else {
                    eprintln!("Window stopped or revision changed. Error: {:?}", room.snapshot(guest).map(|s| (s.error, s.revision)));
                }
                return false;
            }
            sleep(Duration::from_millis(30));
        }
    };
    let ready = check(false);
    if ready {
        use vitro_core::msg::Msg;
        for msg in [
            Msg::Mouse { x: 32768, y: 32768 },
            Msg::Button { button: 0, down: true },
            Msg::Button { button: 0, down: false },
            Msg::Text { text: "З".into() },
        ] {
            room.input(guest, revision, msg);
        }
    }
    let typed = ready && check(true);
    room.command_at(guest, revision, Command::Close);
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        map.sync(&room, &room.snapshot(host).unwrap(), Lang::Ru);
        if map.assigned(guest).is_none() && pid(hwnd) != guest_pid {
            break;
        }
        assert!(Instant::now() < deadline, "guest window did not close");
        sleep(Duration::from_millis(60));
    }
    assert!(room.frame(guest, revision).is_none());
    assert!(room.snapshot(guest).unwrap().window.is_none());
    assert_eq!(pid(owner.hwnd), owner.child.id());
    assert!(owner.child.try_wait().unwrap().is_none());
    assert!(describe(owner.hwnd).is_some());
    room.stop();
    drop(map);
    let path = owner.profile.clone();
    drop(owner);
    assert!(!path.exists(), "owner test profile was not cleaned up");
    assert!(ready, "test field did not render");
    assert!(typed, "test field did not receive text");
}
