//! What differs between operating systems: the screen, input, sound, the
//! clipboard, the icon beside the clock.
use crate::config::Settings;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use vitro_core::audio::PlayBuffer;
use vitro_core::files::{self, Home};
use vitro_core::hostsvc::Question;
use vitro_core::msg::{FEAT_AUDIO, FEAT_FILES, FEAT_SERVICE};
use vitro_core::session::{AudioSource, ClipboardPort, InputSink, Platform, ScreenSource};

#[cfg(unix)]
mod bench;
#[cfg(windows)]
pub mod win;
#[cfg(unix)]
mod x11;

/// This computer as the side that is controlled.
pub struct Native {
    clipboard: AtomicBool,
    files: AtomicBool,
    sound: AtomicBool,
    /// This process is the helper of the Windows service: it runs with the
    /// rights of the system and sees the lock screen and system prompts.
    agent: bool,
}

impl Native {
    pub fn new(agent: bool) -> Native {
        Native { clipboard: AtomicBool::new(true), files: AtomicBool::new(true), sound: AtomicBool::new(true), agent }
    }

    /// What the person allowed in the settings.
    pub fn apply(&self, s: &Settings) {
        self.clipboard.store(s.clipboard, Ordering::SeqCst);
        self.files.store(s.files, Ordering::SeqCst);
        self.sound.store(s.sound, Ordering::SeqCst);
    }

    /// This process is the helper of the Windows service.
    pub fn is_agent(&self) -> bool {
        self.agent
    }

    /// True while the desktop people work on is in front, not the lock
    /// screen or a system prompt. The clipboard and the files of the person
    /// signed in are out of reach otherwise, also for the helper of the
    /// service, which does see those screens.
    fn at_the_desktop(&self) -> bool {
        #[cfg(windows)]
        return win::desktop::at_the_user_desktop();
        #[cfg(not(windows))]
        true
    }
}

impl Platform for Native {
    fn open_screen(&self) -> io::Result<Box<dyn ScreenSource>> {
        #[cfg(windows)]
        return win::screen::open(self.agent);
        #[cfg(unix)]
        return Ok(Box::new(x11::X11Screen::open()?));
    }

    fn open_input(&self) -> io::Result<Box<dyn InputSink>> {
        #[cfg(windows)]
        return Ok(Box::new(win::input::WinInput::new(self.agent)));
        #[cfg(unix)]
        return Ok(Box::new(x11::X11Input::open()?));
    }

    fn open_clipboard(&self) -> Option<Box<dyn ClipboardPort>> {
        if !self.clipboard.load(Ordering::SeqCst) {
            return None;
        }
        Clip::open().map(|c| Box::new(c) as Box<dyn ClipboardPort>)
    }

    fn open_audio(&self) -> io::Result<Box<dyn AudioSource>> {
        if !self.sound.load(Ordering::SeqCst) {
            return Err(io::Error::other("sound is switched off in the settings"));
        }
        #[cfg(windows)]
        return win::audio::open_capture(self.agent);
        #[cfg(unix)]
        return bench::open_tone();
    }

    fn features(&self) -> u32 {
        let mut f = 0;
        if self.files.load(Ordering::SeqCst) {
            f |= FEAT_FILES;
        }
        if self.sound.load(Ordering::SeqCst) && sound_capture_supported() {
            f |= FEAT_AUDIO;
        }
        if self.agent {
            f |= FEAT_SERVICE;
        }
        f
    }

    fn sas(&self) -> bool {
        #[cfg(windows)]
        if self.agent {
            return win::service::request_sas();
        }
        false
    }

    fn files_enter(&self) -> Option<Home> {
        if !self.files_allowed() {
            return None;
        }
        #[cfg(windows)]
        if self.agent {
            return win::service::enter_user_files();
        }
        Some(files::default_home())
    }

    fn files_allowed(&self) -> bool {
        self.files.load(Ordering::SeqCst) && self.at_the_desktop()
    }

    fn files_epoch(&self) -> u64 {
        #[cfg(windows)]
        if self.agent {
            return win::service::files_epoch();
        }
        0
    }
}

fn sound_capture_supported() -> bool {
    #[cfg(windows)]
    return true;
    #[cfg(unix)]
    return bench::tone_wanted();
}

/// The clipboard of this computer, for the side that controls another one.
pub fn open_clipboard() -> Option<Box<dyn ClipboardPort>> {
    Clip::open().map(|c| Box::new(c) as Box<dyn ClipboardPort>)
}

pub enum Instance {
    /// No other copy of the program uses this settings folder. The file
    /// must be kept open for as long as the program runs.
    First(Option<std::fs::File>),
    Second,
}

pub fn single_instance(dir: &Path) -> Instance {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Others may read the file, nobody else may write it.
        options.share_mode(1);
    }
    match options.open(dir.join("vitro.lock")) {
        Ok(mut file) => {
            // The process number lets a second copy bring this one's window forward.
            use std::io::Write;
            let _ = file.set_len(0);
            let _ = write!(file, "{}", std::process::id());
            let _ = file.flush();
            Instance::First(Some(file))
        }
        // 32 = the file is in use by another process.
        Err(e) if cfg!(windows) && e.raw_os_error() == Some(32) => Instance::Second,
        Err(_) => Instance::First(None),
    }
}

/// Brings the window of the copy that already runs with this settings folder
/// to the front, opening it if it waits beside the clock. False when that
/// could not be done.
pub fn show_running(dir: &Path) -> bool {
    #[cfg(windows)]
    {
        let pid = std::fs::read_to_string(dir.join("vitro.lock")).ok().and_then(|t| t.trim().parse::<u32>().ok());
        pid.is_some_and(|pid| win::tray::ask_to_open(pid) || win::misc::show_window_of(pid))
    }
    #[cfg(not(windows))]
    {
        let _ = dir;
        false
    }
}

/// Brings this program's own window to the front.
pub fn show_own_window() {
    #[cfg(windows)]
    win::misc::show_window_of(std::process::id());
}

/// The native status strip. A question about a device that showed its code
/// has a second line: what the answers mean.
#[derive(Clone, PartialEq)]
pub struct Sign {
    pub text: String,
    pub buttons: Vec<(String, SignAct)>,
}

#[derive(Clone, Copy, PartialEq)]
pub enum SignAct {
    /// End the running session.
    End,
    /// Let the asking computer in. The number is that of the request the
    /// button was shown for, so that the answer goes to that one only.
    Allow(u64),
    /// Let this device in, now and from then on: it still needs the
    /// permanent password, but nobody is asked any more.
    Trust(u64),
    Decline(u64),
}

impl SignAct {
    /// The answers to a question, with the words on their buttons. "Always"
    /// is among them only where the core takes it for an answer.
    pub(crate) fn answers(tr: &crate::i18n::Tr, q: &Question) -> Vec<(&'static str, Self)> {
        let mut list = Vec::new();
        if q.is_phone() {
            list.push((tr.trust_phone, Self::Trust(q.id)));
        } else {
            list.push((tr.allow, Self::Allow(q.id)));
            if q.lasting {
                list.push((tr.allow_always, Self::Trust(q.id)));
            }
        }
        list.push((tr.decline, Self::Decline(q.id)));
        list
    }
}

/// Shows a small strip above all windows while someone is connected to this
/// computer or asks to be, so that it cannot go unnoticed behind a minimized
/// or closed window. `content` says what to show (or nothing), `act` receives
/// the pressed button. Windows only; elsewhere the main window does the job.
pub fn start_sign(content: Box<dyn Fn() -> Option<Sign> + Send>, act: Box<dyn Fn(SignAct) + Send>) {
    #[cfg(windows)]
    win::sign::start(content, act);
    #[cfg(not(windows))]
    {
        let _ = (content, act);
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TrayAct {
    /// Show the window.
    Open,
    /// End the program.
    Exit,
}

pub struct TrayTexts {
    pub open: String,
    pub exit: String,
    /// What the icon says when the pointer rests on it.
    pub tip: String,
}

/// Puts the program's icon beside the clock. `texts` is asked whenever the
/// words are needed, `act` is told what the person chose; both run on the
/// icon's own thread.
pub fn start_tray(texts: Box<dyn Fn() -> TrayTexts + Send>, act: Box<dyn Fn(TrayAct) + Send>) {
    #[cfg(windows)]
    win::tray::start(texts, act);
    #[cfg(unix)]
    bench::start_tray(texts, act);
}

/// Shows the icon or takes it away, as the settings say.
pub fn tray_enable(on: bool) {
    #[cfg(windows)]
    win::tray::enable(on);
    #[cfg(unix)]
    bench::tray_enable(on);
}

/// True while the icon is there, so that a closed window can be opened again.
pub fn tray_alive() -> bool {
    #[cfg(windows)]
    return win::tray::alive();
    #[cfg(unix)]
    return bench::tray_alive();
}

/// Takes the icon away before the program ends.
pub fn tray_remove() {
    #[cfg(windows)]
    win::tray::remove();
}

/// A notice beside the clock. Does nothing without the icon.
pub fn tray_notify(title: &str, text: &str) {
    #[cfg(windows)]
    win::tray::notify(title, text);
    #[cfg(unix)]
    bench::tray_notify(title, text);
}

/// Lets the windows of the calling thread handle what waits for them.
pub fn pump_messages() {
    #[cfg(windows)]
    win::misc::pump_messages();
}

/// Writes a line into the event log of Windows (Event Viewer, Windows Logs,
/// Application, source "Vitro"). That record is out of this program's hands:
/// clearing it takes administrator rights and leaves a trace of its own.
pub fn record_event(text: &str) {
    #[cfg(windows)]
    win::misc::event_log(text);
    #[cfg(not(windows))]
    let _ = text;
}

/// A plain message for the moments when there is no window to show it in.
pub fn message(title: &str, text: &str) {
    #[cfg(windows)]
    win::misc::message(title, text);
    #[cfg(not(windows))]
    eprintln!("{title}: {text}");
}

pub fn open_folder(path: &Path) {
    let _ = std::fs::create_dir_all(path);
    #[cfg(windows)]
    let program = win::misc::explorer();
    #[cfg(not(windows))]
    let program = "xdg-open";
    let _ = std::process::Command::new(program).arg(path).spawn();
}

/// Shows a file in its folder.
pub fn reveal(path: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new(win::misc::explorer()).raw_arg(format!("/select,\"{}\"", path.display())).spawn();
    }
    #[cfg(not(windows))]
    if let Some(dir) = path.parent() {
        open_folder(dir);
    }
}

/// Where files received from the other computer are put.
pub fn downloads_dir() -> PathBuf {
    files::default_home().inbox
}

/// Asks the person which files to send. The answer comes on another thread;
/// an empty list means nothing was chosen.
pub fn pick_files(title: String, done: Box<dyn FnOnce(Vec<PathBuf>) + Send>) {
    std::thread::spawn(move || {
        #[cfg(windows)]
        let picked = win::misc::pick_files(&title);
        #[cfg(unix)]
        let picked = bench::pick_files(&title);
        done(picked);
    });
}

/// Files the test bench "dropped" onto the window; nothing in a release build.
pub fn bench_drops() -> Vec<PathBuf> {
    #[cfg(unix)]
    return bench::drops();
    #[cfg(not(unix))]
    Vec::new()
}

/// Where the mouse is over the window of `ctx`, in the points of that window.
/// A window hears of no mouse movement while a file is dragged over it from
/// another program, so the place of a drop is asked from the system.
pub fn pointer_now(ctx: &egui::Context) -> Option<egui::Pos2> {
    #[cfg(windows)]
    {
        use windows::Win32::{Foundation::POINT, UI::WindowsAndMessaging::GetCursorPos};
        // The client area on the screen, in points, and the pixels of a point.
        let (inner, scale) = ctx.input(|i| (i.viewport().inner_rect, i.pixels_per_point));
        let mut at = POINT::default();
        if let (Some(inner), true) = (inner, scale > 0. && unsafe { GetCursorPos(&mut at) }.is_ok()) {
            return Some(egui::pos2(at.x as f32 / scale - inner.left(), at.y as f32 / scale - inner.top()));
        }
    }
    ctx.input(|i| i.pointer.latest_pos())
}

pub fn can_pick_files() -> bool {
    cfg!(windows) || cfg!(debug_assertions)
}

/// Encrypts a secret so that only this user account of this computer can
/// read it back (Windows keeps the key). `None` where that is not possible.
pub fn protect(secret: &str) -> Option<String> {
    #[cfg(windows)]
    return win::misc::protect(secret.as_bytes()).map(|b| crate::config::hex(&b));
    #[cfg(unix)]
    return bench::protect(secret);
}

pub fn unprotect(kept: &str) -> Option<String> {
    #[cfg(windows)]
    return String::from_utf8(win::misc::unprotect(&crate::config::unhex_vec(kept)?)?).ok();
    #[cfg(unix)]
    return bench::unprotect(kept);
}

pub fn can_protect() -> bool {
    cfg!(windows) || cfg!(debug_assertions)
}

/// Plays what is put into the buffer until it is dropped.
pub struct Player {
    stop: Arc<AtomicBool>,
}

impl Drop for Player {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

/// Starts playing the sound of the other computer. `None` if this computer
/// has nothing to play it with.
pub fn start_player(buffer: Arc<Mutex<PlayBuffer>>) -> Option<Player> {
    let stop = Arc::new(AtomicBool::new(false));
    #[cfg(windows)]
    let started = win::audio::start_player(buffer, stop.clone());
    #[cfg(unix)]
    let started = bench::start_player(buffer, stop.clone());
    started.then_some(Player { stop })
}

pub fn can_play_sound() -> bool {
    cfg!(windows) || cfg!(debug_assertions)
}

/// How far local time is ahead of UTC, in minutes.
pub fn local_offset_minutes() -> i32 {
    #[cfg(windows)]
    return win::misc::local_offset_minutes();
    #[cfg(unix)]
    return bench::local_offset_minutes();
}

/// The clipboard of this computer.
struct Clip {
    board: arboard::Clipboard,
    last: String,
    #[cfg(windows)]
    seq: u32,
}

impl Clip {
    fn open() -> Option<Clip> {
        let mut board = arboard::Clipboard::new().ok()?;
        // Whatever is in the clipboard before the session starts stays here.
        let last = board.get_text().unwrap_or_default();
        Some(Clip {
            board,
            last,
            #[cfg(windows)]
            seq: win::misc::clipboard_sequence(),
        })
    }

    /// The clipboard is touched only while the desktop people work on is
    /// in front: not while the computer is locked or asks for permission.
    fn reachable(&self) -> bool {
        #[cfg(windows)]
        return win::desktop::at_the_user_desktop();
        #[cfg(not(windows))]
        true
    }
}

impl ClipboardPort for Clip {
    fn set(&mut self, text: &str) {
        if !self.reachable() {
            return;
        }
        if self.board.set_text(text.to_string()).is_ok() {
            self.last = text.to_string();
            #[cfg(windows)]
            {
                self.seq = win::misc::clipboard_sequence();
            }
        }
    }

    fn changed(&mut self) -> Option<String> {
        if !self.reachable() {
            return None;
        }
        #[cfg(windows)]
        {
            let seq = win::misc::clipboard_sequence();
            if seq == self.seq {
                return None;
            }
            self.seq = seq;
            // What a password manager copied, marked as not for keeping,
            // stays on this computer.
            if win::misc::clipboard_is_private() {
                return None;
            }
        }
        let now = self.board.get_text().ok()?;
        if now.is_empty() || now == self.last {
            return None;
        }
        self.last = now.clone();
        Some(now)
    }
}

pub fn computer_name() -> String {
    let from_env = std::env::var("COMPUTERNAME").or_else(|_| std::env::var("HOSTNAME")).unwrap_or_default();
    let name = if from_env.trim().is_empty() { std::fs::read_to_string("/etc/hostname").unwrap_or_default() } else { from_env };
    let name = name.trim();
    if name.is_empty() {
        "computer".to_string()
    } else {
        name.chars().take(48).collect()
    }
}

/// Makes the program start with the system (Windows only).
pub fn set_autostart(on: bool) -> io::Result<()> {
    #[cfg(windows)]
    return win::misc::set_autostart(on);
    #[cfg(not(windows))]
    {
        let _ = on;
        Ok(())
    }
}

pub fn autostart_supported() -> bool {
    cfg!(windows)
}

/// Font files of the system for the interface: (regular, semibold, light).
pub fn font_candidates() -> [Vec<String>; 3] {
    let win = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
    let w = |f: &str| format!("{win}\\Fonts\\{f}");
    [
        vec![
            w("segoeui.ttf"),
            "/usr/share/fonts/opentype/inter/Inter-Regular.otf".into(),
            "/usr/share/fonts/truetype/inter/Inter-Regular.ttf".into(),
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf".into(),
        ],
        vec![
            w("seguisb.ttf"),
            w("segoeuib.ttf"),
            "/usr/share/fonts/opentype/inter/Inter-SemiBold.otf".into(),
            "/usr/share/fonts/truetype/inter/Inter-SemiBold.ttf".into(),
            "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf".into(),
        ],
        vec![
            w("segoeuisl.ttf"),
            w("segoeuil.ttf"),
            "/usr/share/fonts/opentype/inter/Inter-Light.otf".into(),
            "/usr/share/fonts/truetype/inter/Inter-Light.ttf".into(),
            "/usr/share/fonts/truetype/dejavu/DejaVuSans-ExtraLight.ttf".into(),
        ],
    ]
}

// ─────────────────────────── the Windows service ───────────────────────────

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[cfg_attr(not(windows), allow(dead_code))]
pub enum ServiceState {
    /// Not set up.
    Absent,
    Stopped,
    Running,
}

pub fn service_supported() -> bool {
    cfg!(windows)
}

pub fn service_state() -> ServiceState {
    #[cfg(windows)]
    return win::service::state();
    #[cfg(not(windows))]
    ServiceState::Absent
}

/// The mark of the settings the service was last given (see `home::service_key`).
pub fn service_pushed() -> String {
    #[cfg(windows)]
    return win::service::pushed();
    #[cfg(not(windows))]
    String::new()
}

/// How this computer can be reached, as the helper of the service reports it.
pub fn service_status() -> crate::service::Status {
    #[cfg(windows)]
    return win::service::status();
    #[cfg(not(windows))]
    crate::service::Status::default()
}

/// The journal the helper of the service keeps, while the service is set up.
pub fn service_journal_file() -> Option<PathBuf> {
    #[cfg(windows)]
    return win::service::journal_file();
    #[cfg(not(windows))]
    None
}

/// Sets the service up from the settings in `dir` (or passes it new ones),
/// or removes it. Windows asks for administrator rights; the call returns
/// when the work is done.
pub fn service_change(install: bool, dir: &Path, key: &str) -> Result<(), String> {
    #[cfg(windows)]
    return win::service::change(install, dir, key);
    #[cfg(not(windows))]
    {
        let _ = (install, dir, key);
        Err("not on this system".into())
    }
}

// ───────────────────────────── the mouse ─────────────────────────────

/// Where on the whole desktop a position across the shown monitor lies, in
/// the 0..65535 scale SendInput takes: the middle of the pixel that is meant.
#[cfg(any(windows, test))]
pub(crate) fn desktop_position(x: u16, y: u16, view: (i32, i32, i32, i32), whole: (i32, i32, i32, i32)) -> (i32, i32) {
    let (left, top, w, h) = view;
    let (vx, vy, vw, vh) = whole;
    let pixel = |v: u16, len: i32| (v as i64 * (len.max(1) as i64 - 1) + 32767) / 65535;
    let scale = |p: i64, from: i32, len: i32| (((p - from as i64) * 65536 + 32768) / len.max(1) as i64).clamp(0, 65535) as i32;
    (scale(left as i64 + pixel(x, w), vx, vw), scale(top as i64 + pixel(y, h), vy, vh))
}

#[cfg(test)]
mod tests {
    use super::desktop_position;

    /// The pixel SendInput lands on for a value on its 0..65535 scale, by
    /// either of the two ways Windows is said to work it out.
    fn lands(v: i32, len: i32) -> (i64, i64) {
        (v as i64 * len as i64 / 65536, (v as i64 * (len as i64 - 1) + 32767) / 65535)
    }

    #[test]
    fn the_mouse_lands_on_the_pixel_that_was_meant() {
        // One monitor: the corners and the middle.
        let one = (0, 0, 1920, 1080);
        for (x, y, px, py) in [(0u16, 0u16, 0i64, 0i64), (65535, 65535, 1919, 1079), (32768, 32768, 960, 540)] {
            let (dx, dy) = desktop_position(x, y, one, one);
            assert_eq!(lands(dx, 1920), (px, px), "x {x}");
            assert_eq!(lands(dy, 1080), (py, py), "y {y}");
        }
        // A second monitor to the left of the main one, and one to the right.
        let whole = (-1280, 0, 1280 + 1920 + 2560, 1440);
        let left = (-1280, 0, 1280, 1024);
        let right = (1920, 0, 2560, 1440);
        for (view, x, y, px, py) in
            [(left, 0u16, 0u16, 0i64, 0i64), (left, 65535, 65535, 1279, 1023), (right, 0, 0, 3200, 0), (right, 65535, 65535, 5759, 1439)]
        {
            let (dx, dy) = desktop_position(x, y, view, whole);
            assert_eq!(lands(dx, whole.2), (px, px));
            assert_eq!(lands(dy, whole.3), (py, py));
        }
    }
}
