//! The test subprocess owns one or two expendable Win32 windows. Never send
//! input to or inspect the pixels of a regular user's application.
use crate::native_window::{self, Candidate, Windows};
use std::{
    process::{Child, Command as Process},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    thread::sleep,
    time::{Duration, Instant},
};
use vitro_core::{
    msg::Msg,
    room::{Command, Picture, Room},
};
use windows::{
    core::{w, HSTRING},
    Win32::{
        Foundation::{HANDLE, HWND, LPARAM, WPARAM},
        UI::{
            HiDpi::{SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2},
            Input::KeyboardAndMouse::GetDoubleClickTime,
            WindowsAndMessaging::*,
        },
    },
};

const FIXTURE: &str = "VITRO_UNIT_WINDOW";
const SINGLE_MARK: windows::core::PCWSTR = w!("Vitro.Test.SingleEdit");
#[test]
#[ignore = "Only a helper for the selected-window tests"]
fn fixture_process() {
    let Ok(tag) = std::env::var(FIXTURE) else { return };
    let single = matches!(std::env::var("VITRO_AUTO_SINGLE").as_deref(), Ok("1"));
    // Single-instance programs can exit immediately after launch, leaving
    // only an existing window in another process. Do not create a decoy.
    if single && matches!(std::env::var("VITRO_FIXTURE_SINGLE_INSTANCE").as_deref(), Ok("1")) {
        return;
    }
    let alternate = matches!(std::env::var("VITRO_FIXTURE_WIDE").as_deref(), Ok("1"));
    unsafe {
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let mut windows = Vec::new();
        let count = if single { 1 } else { 2 };
        for i in 0..count {
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                &HSTRING::from(format!("{tag}-{i}")),
                WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN | WINDOW_STYLE(if i == 0 { 4 } else { 6 }),
                40 + i * 60,
                70,
                if alternate && i == 1 { 500 } else { 330 },
                270,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            let _edit = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("EDIT"),
                w!(""),
                WS_CHILD | WS_VISIBLE | WS_BORDER | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
                10,
                10,
                262,
                45,
                hwnd,
                HMENU(10 as *mut _),
                None,
                None,
            )
            .unwrap();
            if single {
                SetPropW(hwnd, SINGLE_MARK, HANDLE(std::process::id() as usize as *mut _)).unwrap();
            }
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            windows.push(hwnd);
        }
        let deadline = Instant::now() + Duration::from_secs(45);
        let mut m = MSG::default();
        while Instant::now() < deadline && windows.iter().any(|w| IsWindow(*w).as_bool()) {
            while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&m);
                DispatchMessageW(&m);
            }
            sleep(Duration::from_millis(3));
        }
    }
}
pub(crate) struct Fixture {
    child: Child,
    pub(crate) windows: Vec<Candidate>,
    handles: Vec<HWND>,
}
impl Fixture {
    pub(crate) fn new() -> Self {
        Self::launch(false)
    }
    fn launch(wide_alternative: bool) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let tag = format!("Vitro test {}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let mut proc = Process::new(std::env::current_exe().unwrap());
        proc.args(["--ignored", "--exact", "team_test::fixture_process"])
            .env(FIXTURE, &tag)
            .env("VITRO_FIXTURE_WIDE", if wide_alternative { "1" } else { "0" })
            .env_remove("VITRO_AUTO_SINGLE")
            .env_remove("VITRO_FIXTURE_SINGLE_INSTANCE");
        use std::os::windows::process::CommandExt;
        proc.creation_flags(0x08000000);
        let mut f = Self { child: proc.spawn().unwrap(), windows: vec![], handles: vec![] };
        let end = Instant::now() + Duration::from_secs(10);
        for i in 0..2 {
            let title = format!("{tag}-{i}");
            loop {
                if let Ok(hwnd) = unsafe { FindWindowW(w!("STATIC"), &HSTRING::from(&title)) } {
                    let mut pid = 0;
                    unsafe {
                        GetWindowThreadProcessId(hwnd, Some(&mut pid));
                    }
                    assert_eq!(pid, f.child.id());
                    if let Some(c) = native_window::choices().into_iter().find(|c| c.title == title) {
                        f.windows.push(c);
                        f.handles.push(hwnd);
                        break;
                    }
                }
                assert!(Instant::now() < end, "test window was not selectable");
                sleep(Duration::from_millis(70));
            }
        }
        f
    }
    fn text(&self, i: usize) -> String {
        edit_text(self.handles[i], self.child.id())
    }
}

fn window_pid(hwnd: HWND) -> u32 {
    let mut pid = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    pid
}

fn edit_text(hwnd: HWND, pid: u32) -> String {
    assert_ne!(pid, 0);
    assert_eq!(window_pid(hwnd), pid);
    let mut buf = [0u16; 128];
    let mut n = 0usize;
    unsafe {
        let edit = GetDlgItem(hwnd, 10).unwrap();
        assert_eq!(window_pid(edit), pid);
        assert_ne!(
            SendMessageTimeoutW(edit, WM_GETTEXT, WPARAM(buf.len()), LPARAM(buf.as_mut_ptr() as isize), SMTO_ABORTIFHUNG, 800, Some(&mut n)).0,
            0
        );
    }
    String::from_utf16_lossy(&buf[..n])
}
impl Drop for Fixture {
    fn drop(&mut self) {
        for &hwnd in &self.handles {
            let mut pid = 0;
            unsafe {
                GetWindowThreadProcessId(hwnd, Some(&mut pid));
                if pid == self.child.id() {
                    let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
                }
            }
        }
        for _ in 0..50 {
            if self.child.try_wait().ok().flatten().is_some() {
                return;
            }
            sleep(Duration::from_millis(20));
        }
    }
}
pub(crate) fn wait_frame(room: &Room, id: u64) -> Arc<Picture> {
    let end = Instant::now() + Duration::from_secs(18);
    loop {
        let s = room.snapshot(id).unwrap();
        if let Some(f) = room.frame(id, s.revision) {
            return f;
        }
        assert!(!s.error && s.app.is_some() && Instant::now() < end, "Capture failed {s:?}");
        sleep(Duration::from_millis(25));
    }
}
fn enter(room: &Room, id: u64, text: &str) {
    enter_at(room, id, text, 16500, 9000);
}
fn enter_at(room: &Room, id: u64, text: &str, x: u16, y: u16) {
    let rev = room.snapshot(id).unwrap().revision;
    for msg in
        [Msg::Mouse { x, y }, Msg::Button { button: 0, down: true }, Msg::Button { button: 0, down: false }, Msg::Text { text: text.to_string() }]
    {
        room.input(id, rev, msg);
    }
}
fn expect(f: &Fixture, a: &str, b: &str) {
    let end = Instant::now() + Duration::from_secs(4);
    loop {
        let pair = (f.text(0), f.text(1));
        if pair.0 == a && pair.1 == b {
            return;
        }
        assert!(Instant::now() < end, "actual edit buffers = {pair:?}, expected {a:?} and {b:?}");
        sleep(Duration::from_millis(35));
    }
}
#[test]
#[ignore = "Two temporary Win32 test windows only, no external service"]
fn two_native_windows_and_attended_control() {
    let f = Fixture::new();
    let room = Room::native("Автор");
    let host = room.owner();
    let guest = room.join("Друг").unwrap();
    let mut map = Windows::default();
    map.assign(&room, host, f.windows[0].clone()).unwrap();
    assert!(map.assign(&room, guest, f.windows[0].clone()).is_err());
    map.assign(&room, guest, f.windows[1].clone()).unwrap();
    let a = wait_frame(&room, host);
    let b = wait_frame(&room, guest);
    let center = |x: &Picture| x.data[(x.width * (x.height / 2) + x.width / 2) * 4];
    // SS_BLACKRECT and SS_WHITERECT use theme colors. They need to be
    // distinguishable so we can check the precise source of both ghosts.
    assert_ne!(center(&a), center(&b), "test windows need contrasting theme colors");
    assert!(a.width > 240 && a.width < 330 && a.height > 130 && a.height < 270);
    for id in [host, guest] {
        room.command(id, Command::Share(true));
    }
    let h = room.snapshot(host).unwrap();
    let g = room.snapshot(guest).unwrap();
    assert_eq!(h.ghost, Some(guest));
    assert_eq!(g.ghost, Some(host));
    assert_eq!(center(&room.ghost_frame(host, h.revision).unwrap()), center(&b));
    assert_eq!(center(&room.ghost_frame(guest, g.revision).unwrap()), center(&a));
    enter(&room, host, "Один");
    enter(&room, guest, "Два");
    expect(&f, "Один", "Два");
    // Repeat with both fields active on the same Windows message queue.
    // Keep input addressed to the approved field regardless of OS focus.
    for n in 0..6 {
        for id in [host, guest] {
            let rev = room.snapshot(id).unwrap().revision;
            room.input(id, rev, Msg::Text { text: "x".into() });
        }
        let suffix = "x".repeat(n + 1);
        expect(&f, &format!("Один{suffix}"), &format!("Два{suffix}"));
    }
    for id in [host, guest] {
        let rev = room.snapshot(id).unwrap().revision;
        for _ in 0..6 {
            room.input(id, rev, Msg::Key { code: 8, down: true });
        }
    }
    expect(&f, "Один", "Два");
    room.command(guest, Command::Minimize(true));
    assert!(room.frame(guest, room.snapshot(guest).unwrap().revision).is_none());
    assert!(!room.snapshot(host).unwrap().minimized);
    room.command(guest, Command::Visit(host));
    enter(&room, guest, "!");
    room.command(guest, Command::RequestControl);
    enter(&room, guest, "!");
    sleep(Duration::from_millis(150));
    expect(&f, "Один", "Два");
    let s = room.snapshot(host).unwrap();
    assert_eq!(s.request, Some(guest));
    room.command_at(host, s.revision, Command::AnswerControl(guest, true));
    let control = room.snapshot(guest).unwrap();
    assert_eq!(control.controller, Some(guest));
    enter(&room, guest, " плюс");
    expect(&f, "Один плюс", "Два");
    room.command(host, Command::ReleaseControl);
    room.input(guest, control.revision, Msg::Text { text: "!".to_owned() });
    enter(&room, guest, "!");
    sleep(Duration::from_millis(125));
    expect(&f, "Один плюс", "Два");
    room.unassign(host);
    map.sync(&room, &room.snapshot(host).unwrap(), crate::config::Lang::Ru);
    assert_eq!(room.snapshot(guest).unwrap().viewing, guest);
    expect(&f, "Один плюс", "Два");
    room.stop();
}

#[test]
fn session_slider_changes_and_persists_opacity() {
    use crate::{config::Settings, theme};
    use egui::{pos2, vec2, Event, Pos2, Rect};
    let ctx = egui::Context::default();
    theme::install_fonts(&ctx);
    let l = theme::Look { pal: theme::Pal::blend(1.), tex: theme::Tex::new(&ctx) };
    theme::apply_visuals(&ctx, &l.pal);
    let mut cfg = Settings::default();
    assert_eq!(cfg.ghost_opacity, 35);
    let draw = |cfg: &mut Settings, events| {
        let input = egui::RawInput { events, screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(950., 420.))), ..Default::default() };
        ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                crate::spaces::team_settings(ui, &l, cfg);
            });
        })
    };
    let out = draw(&mut cfg, vec![]);
    let percentage = |out: &egui::FullOutput, value: u8| {
        let label = format!("{value} %");
        out.shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == label => Some(t.pos.x),
                _ => None,
            })
            .expect("visible opacity percentage")
    };
    let label_left = percentage(&out, cfg.ghost_opacity);
    let knob = out
        .shapes
        .iter()
        .find_map(|s| match &s.shape {
            egui::Shape::Circle(c) if c.center.y < 40. && c.center.x > 100. => Some(c.center),
            _ => None,
        })
        .expect("slider knob");
    let end = pos2((knob.x + label_left) * 0.5, knob.y);
    let button = |pos: Pos2, pressed| Event::PointerButton { button: egui::PointerButton::Primary, pos, pressed, modifiers: Default::default() };
    draw(&mut cfg, vec![Event::PointerMoved(knob)]);
    draw(&mut cfg, vec![button(knob, true)]);
    draw(&mut cfg, vec![Event::PointerMoved(end)]);
    draw(&mut cfg, vec![button(end, false)]);
    assert!(cfg.ghost_opacity > 45 && cfg.ghost_opacity <= 85, "opacity = {}", cfg.ghost_opacity);
    percentage(&draw(&mut cfg, vec![]), cfg.ghost_opacity);
    let back: Settings = serde_json::from_slice(&serde_json::to_vec(&cfg).unwrap()).unwrap();
    assert_eq!(back.ghost_opacity, cfg.ghost_opacity);
}

#[test]
#[ignore = "Reopen two temporary Windows controls in five successive rooms"]
fn reopen_after_last_window_closes() {
    let f = Fixture::new();
    for i in 0..5 {
        let room = Room::native("Owner");
        let host = room.owner();
        let mut windows = Windows::default();
        let w = f.windows[i % 2].clone();
        windows.assign(&room, host, w.clone()).unwrap();
        let first = wait_frame(&room, host);
        assert_eq!(room.snapshot(host).unwrap().window, Some(w.title));
        assert!(first.width > 1);
        room.unassign(host);
        windows.sync(&room, &room.snapshot(host).unwrap(), crate::config::Lang::Ru);
        room.stop();
        drop(windows);
        sleep(Duration::from_millis(280));
    }
}

fn until(seconds: u64, description: &str, mut ready: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(seconds);
    while !ready() {
        assert!(Instant::now() < end, "Timed out waiting for {description}");
        sleep(Duration::from_millis(25));
    }
}

// Keep driving the same update path as the UI while workers are launching,
// completing capture, detaching or closing. No global fixture list is used.
fn drive(room: &Room, map: &mut Windows, description: &str, mut ready: impl FnMut(&Windows) -> bool) {
    until(18, description, || {
        map.sync(room, &room.snapshot(room.owner()).unwrap(), crate::config::Lang::Ru);
        ready(map)
    });
}

fn wait_assigned(room: &Room, map: &mut Windows, people: &[u64]) {
    drive(room, map, "separate live windows", |map| {
        people.iter().all(|&id| {
            let s = room.snapshot(id).unwrap();
            assert!(!s.error, "Window capture failed for {id}");
            let Some(candidate) = map.assigned(id) else { return false };
            assert_eq!(s.viewing, id);
            assert_eq!(s.automatic, id != room.owner());
            assert_eq!(s.window.as_ref(), Some(&candidate.title));
            room.frame(id, s.revision).is_some()
        })
    });
}

struct AutoWindow {
    hwnd: HWND,
    pid: u32,
}
impl AutoWindow {
    fn assigned(map: &Windows, id: u64) -> Self {
        let candidate = map.assigned(id).unwrap();
        assert!(candidate.title.starts_with("VitroAuto-") && candidate.title.ends_with("-0"));
        let hwnd = candidate.hwnd();
        let pid = window_pid(hwnd);
        assert_ne!(pid, 0);
        assert_ne!(pid, std::process::id());
        // Never direct the test at a real application if selecting a newly
        // launched instance inadvertently matched an existing window.
        assert_eq!(unsafe { GetPropW(hwnd, SINGLE_MARK) }.0 as usize, pid as usize);
        Self { hwnd, pid }
    }
    fn text(&self) -> String {
        edit_text(self.hwnd, self.pid)
    }
    fn gone(&self) -> bool {
        window_pid(self.hwnd) != self.pid
    }
}

#[test]
#[ignore = "Only temporary local Win32 controls, including per-guest child processes"]
fn auto_windows_follow_members_and_require_consent() {
    let f = Fixture::new();
    let room = Room::native("Владелец");
    let host = room.owner();
    let a = room.join("Анна").unwrap();
    let b = room.join("Борис").unwrap();
    let mut map = Windows::default();
    map.start_auto(&room, f.windows[0].clone()).unwrap();
    wait_assigned(&room, &mut map, &[host, a, b]);
    assert_eq!(map.assigned(host), Some(&f.windows[0]));
    let first = AutoWindow::assigned(&map, a);
    let second = AutoWindow::assigned(&map, b);
    assert_ne!(first.hwnd, second.hwnd);
    assert_ne!(first.pid, second.pid);
    for app in [&first, &second] {
        assert_ne!(app.pid, f.child.id());
        assert!(!f.handles.contains(&app.hwnd));
    }
    assert!(room.snapshot(host).unwrap().people.iter().all(|p| p.assigned && !p.shared));
    enter(&room, host, "Я");
    enter(&room, a, "А");
    enter(&room, b, "Б");
    drive(&room, &mut map, "independent edit buffers", |_| f.text(0) == "Я" && first.text() == "А" && second.text() == "Б");
    assert_eq!(f.text(1), "");

    // Even the host must wait for the guest to share, then explicitly
    // grant control. A guest edit after the blocked input acts as a barrier.
    room.command(host, Command::Visit(a));
    assert_eq!(room.snapshot(host).unwrap().viewing, host);
    room.command(a, Command::Share(true));
    room.command(host, Command::Visit(a));
    assert_eq!(room.snapshot(host).unwrap().viewing, a);
    assert!(room.snapshot(host).unwrap().automatic);
    room.command(host, Command::RequestControl);
    assert!(room.snapshot(host).unwrap().pending);
    enter(&room, host, "!");
    enter(&room, a, "1");
    drive(&room, &mut map, "owner-only input while control is pending", |_| first.text() == "А1");
    let ask = room.snapshot(a).unwrap();
    assert_eq!(ask.request, Some(host));
    room.command_at(a, ask.revision, Command::AnswerControl(host, true));
    assert_eq!(room.snapshot(host).unwrap().controller, Some(host));
    enter(&room, host, "2");
    drive(&room, &mut map, "guest-approved edit", |_| first.text() == "А12");
    assert_eq!(second.text(), "Б");
    room.command(a, Command::ReleaseControl);
    room.command(a, Command::Close);
    drive(&room, &mut map, "closure of just the first guest's window", |map| map.assigned(a).is_none() && first.gone());
    assert_eq!(room.snapshot(host).unwrap().viewing, host);
    assert!(!room.snapshot(host).unwrap().automatic);
    assert_eq!(second.text(), "Б");
    expect(&f, "Я", "");

    // The first guest stays in the roster with no window. A new arrival
    // must receive its own instance without reopening the closed one.
    let late = room.join("Вера").unwrap();
    wait_assigned(&room, &mut map, &[host, b, late]);
    let third = AutoWindow::assigned(&map, late);
    assert_ne!(third.pid, f.child.id());
    assert_ne!(third.pid, second.pid);
    assert_ne!(third.hwnd, second.hwnd);
    assert_eq!(third.text(), "");
    enter(&room, late, "В");
    drive(&room, &mut map, "a late guest's input", |_| third.text() == "В");
    room.remove(b);
    drive(&room, &mut map, "disconnected guest's window to close", |map| second.gone() && map.assigned(b).is_none());
    assert_eq!(third.text(), "В");
    assert!(map.assigned(a).is_none() && map.pending_tag(a).is_none());
    assert!(room.snapshot(a).unwrap().window.is_none());

    room.stop();
    drop(map);
    until(6, "last guest's window to close", || third.gone());
    expect(&f, "Я", "");
}

#[test]
#[ignore = "Cancels a test-only local child launch before assignment"]
fn stop_room_while_auto_window_is_starting() {
    let f = Fixture::new();
    let room = Room::native("Host");
    let mut map = Windows::default();
    map.start_auto(&room, f.windows[0].clone()).unwrap();
    wait_assigned(&room, &mut map, &[room.owner()]);
    let late = room.join("Late").unwrap();
    drive(&room, &mut map, "a pending child process", |map| map.pending_tag(late).is_some());
    let tag = map.pending_tag(late).unwrap();
    assert!(tag.starts_with("VitroAuto-"));
    assert!(map.assigned(late).is_none());
    room.stop();
    drop(map);

    // A pending child may not have published its window yet. Require
    // continuous absence rather than accepting the first empty lookup.
    let title = HSTRING::from(format!("{tag}-0"));
    let mut absent_since = Instant::now();
    until(8, "the cancelled fixture to stay closed", || {
        if unsafe { FindWindowW(w!("STATIC"), &title) }.is_ok() {
            absent_since = Instant::now();
        }
        absent_since.elapsed() >= Duration::from_secs(2)
    });
    expect(&f, "", "");
}

#[test]
#[ignore = "Six independent Windows child processes, each with a temporary local edit control"]
fn auto_six_concurrent_guests() {
    let f = Fixture::new();
    let room = Room::native("Host");
    let guests: Vec<_> = (1..=6).map(|n| room.join(&format!("Guest {n}")).unwrap()).collect();
    assert!(room.join("One too many").is_none());
    let mut map = Windows::default();
    let started = Instant::now();
    map.start_auto(&room, f.windows[0].clone()).unwrap();
    wait_assigned(&room, &mut map, &guests);
    let all_ready = started.elapsed();
    let apps: Vec<_> = guests.iter().map(|&id| AutoWindow::assigned(&map, id)).collect();
    let unique: std::collections::BTreeSet<_> = apps.iter().map(|app| app.pid).collect();
    assert_eq!(unique.len(), 6);
    let begin = Instant::now();
    for &id in &guests {
        enter(&room, id, &format!("space {id}"));
    }
    until(5, "six independent edits", || apps.iter().zip(&guests).all(|(app, id)| app.text() == format!("space {id}")));
    eprintln!("Six native test windows, first frames {all_ready:?}, all six fields updated in {:?}", begin.elapsed());
    expect(&f, "", "");
    room.stop();
    // No host GUI ticks. Stopping the room must release all the factories.
    until(7, "closure without a GUI tick", || apps.iter().all(|a| a.gone()));
    expect(&f, "", "");
}

#[test]
#[ignore = "Temporary local Win32 controls. Simulates a program that accepts only one instance."]
fn single_instance_failure_allows_a_different_guest_app() {
    use windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT;

    // The EDIT starts at (10,10) in a per-monitor-aware fixture. Normalize
    // the click against each actual capture to tolerate different borders.
    let edit = |room: &Room, id, text: &str| {
        let frame = wait_frame(room, id);
        enter_at(room, id, text, (65535 * 36 / frame.width) as u16, (65535 * 25 / frame.height) as u16);
    };
    // Measure both templates as physical pixels, just like the fixture.
    // Restore the harness thread's DPI context even on assertion failure.
    struct RestoreDpi(DPI_AWARENESS_CONTEXT);
    impl Drop for RestoreDpi {
        fn drop(&mut self) {
            unsafe {
                SetThreadDpiAwarenessContext(self.0);
            }
        }
    }
    let prior = unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    assert!(!prior.0.is_null());
    let _restore = RestoreDpi(prior);
    let f = Fixture::launch(true);
    let room = Room::native("Host");
    let host = room.owner();
    let working = room.join("First").unwrap();
    let mut map = Windows::default();
    map.start_auto(&room, f.windows[0].clone()).unwrap();
    wait_assigned(&room, &mut map, &[host, working]);
    let first = AutoWindow::assigned(&map, working);
    edit(&room, host, "Я");
    edit(&room, working, "А");
    drive(&room, &mut map, "initial guest and host edits", |_| f.text(0) == "Я" && first.text() == "А");

    let guest = room.join("Second").unwrap();
    map.simulate_single_instance();
    drive(&room, &mut map, "failed independent launch to detach", |map| {
        let s = room.snapshot(guest).unwrap();
        s.error && s.window.is_none() && !s.automatic && map.assigned(guest).is_none() && map.pending_tag(guest).is_none()
    });
    let failed = room.snapshot(guest).unwrap();
    assert!(room.frame(guest, failed.revision).is_none());
    assert!(failed.people.iter().any(|p| p.id == guest && !p.assigned && !p.shared));
    enter(&room, guest, "!");
    assert!(map.automatic());
    assert_eq!(map.assigned(host), Some(&f.windows[0]));
    assert_eq!(first.text(), "А");
    expect(&f, "Я", "");

    // The second template is wider but lives in the same fixture process.
    // Its existing window must never become the guest's input destination.
    for occupied in [host, working] {
        assert!(map.open_other(&room, occupied, f.windows[1].clone()).is_err());
    }
    map.open_other(&room, guest, f.windows[1].clone()).unwrap();
    wait_assigned(&room, &mut map, &[host, working, guest]);
    let replacement = AutoWindow::assigned(&map, guest);
    assert!(!f.handles.contains(&replacement.hwnd));
    assert_ne!(replacement.pid, f.child.id());
    assert_ne!(replacement.pid, first.pid);
    assert_ne!(replacement.hwnd, first.hwnd);
    assert_eq!(first.hwnd, map.assigned(working).unwrap().hwnd());
    assert_eq!(replacement.text(), "");
    let ready = room.snapshot(guest).unwrap();
    assert!(!ready.error && ready.automatic && ready.revision != failed.revision);
    assert!(ready.people.iter().all(|p| !p.shared));
    let narrow = wait_frame(&room, working).width;
    drive(&room, &mut map, "the selected alternate template's wider client area", |_| {
        room.frame(guest, ready.revision).is_some_and(|p| p.width > narrow)
    });
    edit(&room, guest, "Б");
    drive(&room, &mut map, "typing only into the fresh guest window", |_| replacement.text() == "Б");
    assert_eq!(first.text(), "А");
    expect(&f, "Я", "");

    room.command(guest, Command::Close);
    drive(&room, &mut map, "closure of the alternate app", |map| replacement.gone() && map.assigned(guest).is_none());
    // A press at the same place would still be the second one of a double
    // click, which selects the word that was typed before.
    sleep(Duration::from_millis(unsafe { GetDoubleClickTime() } as u64 + 50));
    edit(&room, host, "1");
    edit(&room, working, "2");
    drive(&room, &mut map, "unchanged host and first guest still editing", |_| f.text(0) == "Я1" && first.text() == "А2");
    assert!(room.snapshot(guest).unwrap().window.is_none());
    assert!(map.assigned(guest).is_none() && map.pending_tag(guest).is_none());
    assert!(map.automatic());
    room.stop();
    drop(map);
    until(6, "the first guest's window to close", || first.gone());
    expect(&f, "Я1", "");
}
