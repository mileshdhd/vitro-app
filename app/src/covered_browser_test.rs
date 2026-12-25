//! Explicitly invoked tests with a real browser in a disposable profile. A
//! guest types, deletes, selects and scrolls in a window that another window
//! covers completely, and in one window of a browser while the host works in
//! another. The local test page tells its state in the title of the window, so
//! the tests need no picture and also run under Wine: `VITRO_TEST_BROWSER`
//! names the browser and `VITRO_TEST_BROWSER_ARGS` gives more arguments for
//! it, separated by spaces.
use crate::{
    native_window::{describe, Target},
    window_awake,
    window_input::{self, front},
};
use std::{
    path::{Path, PathBuf},
    process::{Child, Command},
    sync::{mpsc, Arc},
    thread::{self, sleep},
    time::{Duration, Instant},
};
use vitro_core::{msg::BTN_LEFT, session::InputSink};
use windows::{
    core::w,
    Win32::{
        Foundation::{BOOL, HWND, LPARAM, WPARAM},
        System::Threading::GetCurrentThreadId,
        UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
};

// The page of the guest is called V, the one of the host H.
const PAGE: &str = r#"<!doctype html><meta charset="utf-8"><title>V</title>
<style>body{margin:0;height:9000px;background:linear-gradient(#fff,#48f)}
textarea{position:fixed;left:0;top:0;width:100vw;height:50vh;box-sizing:border-box;padding:10px;font:20px/30px sans-serif;resize:none}</style>
<textarea id="t" spellcheck="false"></textarea><script>
const t=document.getElementById('t'),log=[];let frames=0;t.focus();
for(const e of ['mousedown','mouseup','mousemove','dblclick','blur','focus'])addEventListener(e,x=>{log.push([e,x.detail||0,x.buttons||0,x.clientX||0,x.clientY||0,Math.round(x.timeStamp),x.getModifierState?['Shift','Control','Alt','Meta','CapsLock','NumLock','ScrollLock'].filter(k=>x.getModifierState(k)).join('+'):''].join(','));log.length>18&&log.shift()},true);
(function draw(){frames++;requestAnimationFrame(draw)})();
const tell=()=>{document.title=['V',document.visibilityState=='visible'?1:0,frames,Math.round(scrollY),innerHeight*devicePixelRatio,devicePixelRatio,t.selectionEnd-t.selectionStart,log.join(' '),t.value.replace(/\n/g,'¶'),''].join('|')};
setInterval(tell,100);for(const e of ['input','scroll','visibilitychange','selectionchange'])document.addEventListener(e,tell,true);
</script>"#;

#[derive(Debug, Clone, Default)]
struct State {
    visible: bool,
    frames: u64,
    scroll: i64,
    // The height of the page on the screen and the size of its pixels.
    height: f64,
    scale: f64,
    selected: usize,
    // The last presses, releases and changes of the focus, for a test that fails.
    // Only printed, when a test fails.
    #[allow(dead_code)]
    events: String,
    text: String,
}

fn state(hwnd: HWND, page: &str) -> Option<State> {
    let mut buf = [0u16; 2048];
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) }.max(0) as usize;
    let title = String::from_utf16_lossy(&buf[..n]);
    // The browser adds its name to the title, Edge also the name of the profile.
    let (title, _) = title.rsplit_once('|')?;
    let part: Vec<&str> = title.splitn(9, '|').collect();
    if part.len() != 9 || part[0] != page {
        return None;
    }
    Some(State {
        visible: part[1] == "1",
        frames: part[2].parse().ok()?,
        scroll: part[3].parse().ok()?,
        height: part[4].parse().ok()?,
        scale: part[5].parse().ok()?,
        selected: part[6].parse().ok()?,
        events: part[7].to_owned(),
        text: part[8].to_owned(),
    })
}

struct Browser {
    child: Child,
    exe: PathBuf,
    dir: PathBuf,
    // The window with the page of the guest.
    hwnd: HWND,
}

impl Browser {
    fn open() -> Self {
        let exe = std::env::var("VITRO_TEST_BROWSER").ok().map(PathBuf::from).or_else(|| {
            [
                r"C:\Program Files\Google\Chrome\Application\chrome.exe",
                r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
                r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
            ]
            .into_iter()
            .map(PathBuf::from)
            .find(|p| p.is_file())
        });
        let exe = exe.expect("requires a system installation of Chrome or Edge");
        let dir = std::env::temp_dir().join(format!("vitro-test-covered-{:016x}", getrandom::u64().unwrap()));
        std::fs::create_dir(&dir).unwrap();
        let child = Self::start(&exe, &dir, "V");
        let mut browser = Self { child, exe, dir, hwnd: HWND::default() };
        browser.hwnd = browser.window("V");
        browser
    }

    fn start(exe: &Path, dir: &Path, name: &str) -> Child {
        let page = dir.join(format!("{name}.html"));
        std::fs::write(&page, PAGE.replace("['V',", &format!("['{name}',"))).unwrap();
        Command::new(exe)
            .arg(format!("--user-data-dir={}", dir.join("profile").display()))
            .args(["--no-first-run", "--no-default-browser-check", "--disable-background-networking", "--disable-sync", "--disable-extensions"])
            .args(["--disable-component-update", "--host-resolver-rules=MAP * ~NOTFOUND", "--window-size=900,650", "--window-position=60,60"])
            .args(std::env::var("VITRO_TEST_BROWSER_ARGS").unwrap_or_default().split_whitespace())
            .arg("--new-window")
            .arg(&page)
            .spawn()
            .unwrap()
    }

    fn window(&self, page: &str) -> HWND {
        let end = Instant::now() + Duration::from_secs(40);
        loop {
            if let Some(hwnd) = self.windows().into_iter().find(|h| state(*h, page).is_some()) {
                return hwnd;
            }
            assert!(Instant::now() < end, "the test page did not open");
            sleep(Duration::from_millis(100));
        }
    }

    /// One more window of the same browser, for the host.
    fn second(&self) -> HWND {
        let _ = Self::start(&self.exe, &self.dir, "H").wait();
        self.window("H")
    }

    fn windows(&self) -> Vec<HWND> {
        unsafe extern "system" fn each(hwnd: HWND, data: LPARAM) -> BOOL {
            let (pid, list) = unsafe { &mut *(data.0 as *mut (u32, Vec<HWND>)) };
            let mut of = 0;
            unsafe { GetWindowThreadProcessId(hwnd, Some(&mut of)) };
            if of == *pid && unsafe { IsWindowVisible(hwnd).as_bool() } {
                list.push(hwnd);
            }
            BOOL(1)
        }
        let mut data = (self.child.id(), Vec::new());
        let _ = unsafe { EnumWindows(Some(each), LPARAM((&mut data as *mut (u32, Vec<HWND>)) as isize)) };
        data.1
    }

    /// Waits until the page is as expected and returns what it told last.
    fn wait(&self, what: &str, good: impl Fn(&State) -> bool) -> State {
        Self::wait_for(self.hwnd, "V", what, good)
    }

    fn wait_for(hwnd: HWND, page: &str, what: &str, good: impl Fn(&State) -> bool) -> State {
        let end = Instant::now() + Duration::from_secs(6);
        loop {
            let now = state(hwnd, page);
            match &now {
                Some(s) if good(s) => return now.unwrap(),
                _ => assert!(Instant::now() < end, "{what}: the page tells {now:?}"),
            }
            sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        for hwnd in self.windows() {
            let _ = unsafe { PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0)) };
        }
        let end = Instant::now() + Duration::from_secs(8);
        while matches!(self.child.try_wait(), Ok(None)) && Instant::now() < end {
            sleep(Duration::from_millis(50));
        }
        // Only the folder that this test made in the folder for such files.
        if Path::parent(&self.dir) == Some(std::env::temp_dir().as_path()) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

/// A window of the test program over the whole screen. It stays on top: Wine
/// lifts the browser at a click of a guest, which Windows does not allow to a
/// program in the background.
struct Cover(u32, Option<thread::JoinHandle<()>>);

impl Cover {
    fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        let thread = thread::spawn(move || unsafe {
            let (width, height) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
            let style = WS_OVERLAPPEDWINDOW | WS_VISIBLE;
            let hwnd = CreateWindowExW(WS_EX_TOPMOST, w!("STATIC"), w!("cover"), style, 0, 0, width, height, None, None, None, None).unwrap();
            let _ = SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, width, height, SWP_SHOWWINDOW);
            tx.send(GetCurrentThreadId()).unwrap();
            let mut m = MSG::default();
            while GetMessageW(&mut m, None, 0, 0).0 > 0 {
                DispatchMessageW(&m);
            }
            let _ = DestroyWindow(hwnd);
        });
        Self(rx.recv().unwrap(), Some(thread))
    }
}

impl Drop for Cover {
    fn drop(&mut self) {
        let _ = unsafe { PostThreadMessageW(self.0, WM_QUIT, WPARAM(0), LPARAM(0)) };
        let _ = self.1.take().unwrap().join();
    }
}

struct Guest {
    input: Box<dyn InputSink>,
    size: (f64, f64),
    page: f64,
    scale: f64,
}

impl Guest {
    fn new(browser: &Browser) -> Self {
        let first = browser.wait("open page", |s| s.visible && s.frames > 5);
        // The title of the page changes all the time, the window stays the same.
        let target: Arc<Target> = (0..40)
            .find_map(|_| {
                let found = describe(browser.hwnd).and_then(|c| Target::register(c).ok());
                if found.is_none() {
                    sleep(Duration::from_millis(15));
                }
                found
            })
            .expect("the browser window can be selected");
        let size = target.client_size().unwrap();
        let input = window_input::open(target).unwrap();
        Self { input, size: (size.0 as f64, size.1 as f64), page: first.height, scale: first.scale }
    }
    /// To a place of the page, in its own pixels.
    fn to(&mut self, x: f64, y: f64) {
        let (width, height) = self.size;
        let top = height - self.page;
        let at = |v: f64, of: f64| (v * 65535.0 / (of - 1.0)).round() as u16;
        self.input.mouse_move(at(x * self.scale, width), at(top + y * self.scale, height));
    }
    fn press(&mut self) {
        self.input.button(BTN_LEFT, true);
    }
    fn release(&mut self) {
        self.input.button(BTN_LEFT, false);
    }
    fn click(&mut self) {
        self.press();
        self.release();
    }
    /// With the button held from the start of the text to below its end.
    fn sweep(&mut self) {
        for step in 1..=8 {
            self.to(11.0 + 40.0 * step as f64, 20.0 + 6.0 * step as f64);
        }
    }
    fn key(&mut self, code: u16) {
        self.input.key(code, true);
        self.input.key(code, false);
    }
}

#[test]
#[ignore = "Opens a local Chromium window in a disposable profile on an interactive desktop"]
fn a_guest_works_in_a_browser_that_other_windows_cover() {
    let browser = Browser::open();
    let mut guest = Guest::new(&browser);

    let cover = Cover::new();
    // Windows tells the browser that another window lies over it. Wine does
    // not, so let the browser look: it does so when the exception ends.
    let look = window_awake::hold(browser.hwnd);
    sleep(Duration::from_millis(200));
    drop(look);
    let stopped = browser.wait("covered window", |s| !s.visible).frames;
    sleep(Duration::from_millis(700));
    let still = state(browser.hwnd, "V").unwrap();
    assert!(!still.visible && still.frames <= stopped + 2, "the covered page went on drawing: {still:?}");

    // From here on a guest has the window.
    let awake = window_awake::hold(browser.hwnd);
    let from = browser.wait("window of a guest", |s| s.visible).frames;
    browser.wait("drawing", |s| s.frames > from + 15);

    guest.to(200.0, 25.0);
    guest.click();
    guest.input.text("Привет, world");
    browser.wait("typed text", |s| s.text == "Привет, world");
    for _ in 0..6 {
        guest.key(8);
    }
    browser.wait("Backspace", |s| s.text == "Привет,");
    // Home, Delete: the first letter goes.
    guest.key(36);
    guest.key(46);
    browser.wait("Delete", |s| s.text == "ривет,");
    guest.input.key(17, true);
    guest.key(b'A' as u16);
    guest.input.key(17, false);
    browser.wait("Ctrl+A", |s| s.selected == 6);
    guest.key(8);
    browser.wait("the selection is deleted", |s| s.text.is_empty());

    guest.input.text("раз\nдва");
    browser.wait("two lines", |s| s.text == "раз¶два");
    // Select with the pointer, from the start to below the last line.
    guest.to(11.0, 20.0);
    guest.press();
    guest.sweep();
    guest.release();
    browser.wait("selection with the pointer", |s| s.selected == 7);
    guest.key(46);
    browser.wait("the selected lines are deleted", |s| s.text.is_empty());

    guest.input.text("alpha beta");
    browser.wait("two words", |s| s.text == "alpha beta");
    sleep(Duration::from_millis(600));
    guest.to(25.0, 25.0);
    // At the pace of a hand. The browser counts two presses of the same
    // moment as one.
    guest.click();
    sleep(Duration::from_millis(130));
    guest.click();
    browser.wait("a double click takes the word", |s| s.selected == 5 || s.selected == 6);
    guest.key(8);
    browser.wait("the word is deleted", |s| s.text.trim() == "beta");

    // The wheel over the page itself, three notches down and then up to its top.
    guest.to(300.0, guest.page / guest.scale * 0.8);
    for _ in 0..3 {
        guest.input.wheel(0, -120);
    }
    // A notch is 100 pixels of the page in these browsers.
    browser.wait("the wheel scrolls down", |s| (280..=320).contains(&s.scroll));
    for _ in 0..4 {
        guest.input.wheel(0, 120);
    }
    browser.wait("the wheel scrolls up", |s| s.scroll == 0);

    // The guest has left: the browser may save power again.
    drop(awake);
    browser.wait("nobody works there", |s| !s.visible);
    drop(guest);
    drop(cover);
    window_awake::end();
}

/// The real keyboard of the host. It types into the window in front.
fn host_types(text: &str) {
    for unit in text.encode_utf16() {
        for up in [KEYBD_EVENT_FLAGS(0), KEYEVENTF_KEYUP] {
            let ki = KEYBDINPUT { wScan: unit, dwFlags: KEYEVENTF_UNICODE | up, ..Default::default() };
            let input = INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki } };
            assert_eq!(unsafe { SendInput(&[input], size_of::<INPUT>() as i32) }, 1);
        }
        sleep(Duration::from_millis(5));
    }
}

#[test]
#[ignore = "Opens two local Chromium windows in a disposable profile on an interactive desktop and types there"]
fn a_guest_leaves_the_keyboard_to_the_host_in_another_window_of_the_browser() {
    let browser = Browser::open();
    let mut guest = Guest::new(&browser);
    let _awake = window_awake::hold(browser.hwnd);
    let host = browser.second();
    let in_front = || unsafe { GetForegroundWindow() };
    let above_all = |hwnd: HWND| unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32 & WS_EX_TOPMOST.0 != 0;
    // The window of the browser that gets all movements and clicks of the mouse.
    let holds_mouse = |hwnd: HWND| unsafe {
        let mut info = GUITHREADINFO { cbSize: size_of::<GUITHREADINFO>() as u32, ..Default::default() };
        GetGUIThreadInfo(GetWindowThreadProcessId(hwnd, None), &mut info).unwrap();
        info.hwndCapture
    };
    Browser::wait_for(host, "H", "page of the host", |s| s.visible && s.frames > 5);

    // Only the real mouse and keyboard tell that somebody works here.
    front::bring(host);
    host_types("one");
    assert!(front::working());
    Browser::wait_for(host, "H", "text of the host", |s| s.text == "one");
    sleep(Duration::from_millis(front::WORKING_MS as u64 + 200));
    assert!(!front::working(), "was the mouse moved during the test?");
    let host_works = |yes: bool| *front::ASSUME.lock().unwrap() = Some(yes);

    // Nobody works at the computer: the window of the guest comes to the
    // front with the click, as the browser wants it, and takes the text.
    host_works(false);
    guest.to(200.0, 25.0);
    guest.click();
    guest.input.text("alpha beta");
    browser.wait("typed text", |s| s.text == "alpha beta");
    assert_eq!(in_front(), browser.hwnd);
    // The same with a press that begins a selection.
    front::bring(host);
    guest.to(11.0, 20.0);
    guest.press();
    guest.sweep();
    guest.release();
    browser.wait("a selection while nobody works here", |s| s.selected == 10);
    assert_eq!(in_front(), browser.hwnd);

    // The host goes on working in the other window.
    host_works(true);
    front::bring(host);
    // A selection with the pointer in the window of the guest leaves the front,
    // the keyboard, the mouse and the place of the host's window alone. No
    // double click here: the browser forgets the first press as soon as the
    // real mouse moves over any of its windows.
    host_types(" two");
    sleep(Duration::from_millis(150));
    let mut broken = 0;
    for attempt in 1.. {
        guest.to(200.0, 25.0);
        guest.click();
        browser.wait("a click ends the selection", |s| s.selected == 0);
        guest.to(11.0, 20.0);
        guest.press();
        assert_eq!(in_front(), host, "the press took the front");
        assert!(!above_all(host), "the window of the host stayed above all others");
        assert_eq!(holds_mouse(host), HWND::default(), "the press took the mouse");
        guest.sweep();
        if attempt == 1 {
            host_types(" three");
        }
        guest.release();
        assert_eq!(in_front(), host, "the release took the front");
        sleep(Duration::from_millis(500));
        let page = state(browser.hwnd, "V").unwrap();
        if page.selected == 10 && attempt >= 6 {
            break;
        }
        // The front changes twice during the press. If the browser looks at the
        // mouse in between, the pressed page learns where the real pointer is
        // and drops the selection.
        if page.selected != 10 {
            broken += 1;
            eprintln!("attempt {attempt}: no selection, the page tells {page:?}");
            assert!(broken < 3, "no selection with the pointer");
        }
    }
    Browser::wait_for(host, "H", "the host types on", |s| s.text == "one two three");
    // The wheel needs neither.
    guest.to(300.0, guest.page / guest.scale * 0.8);
    guest.input.wheel(0, -120);
    browser.wait("the wheel scrolls", |s| s.scroll > 0);
    assert_eq!(in_front(), host);
    assert_eq!(browser.wait("the text of the guest", |_| true).text, "alpha beta");

    // The host pauses. The guest types without another click, and the text
    // that they selected is replaced.
    host_works(false);
    guest.input.text("x");
    browser.wait("the guest types", |s| s.text == "x");
    assert_eq!(in_front(), browser.hwnd);
    assert_eq!(Browser::wait_for(host, "H", "the text of the host", |_| true).text, "one two three");
}
