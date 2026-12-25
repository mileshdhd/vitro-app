//! Whole sessions over real sockets with a stand-in screen and keyboard.
use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, TcpListener};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use vitro_core::client::{connect, ConnectError, ServerSettings};
use vitro_core::code::Target;
use vitro_core::crypto::HsError;
use vitro_core::files::Home;
use vitro_core::hostsvc::{run_listener, run_relay, Access, HostEvent, HostState, Platform, RelayStatus};
use vitro_core::msg::*;
use vitro_core::relay::{serve, RelayError, ServerConfig};
use vitro_core::session::*;

const W: usize = 400;
const H: usize = 300;
/// The second monitor of the stand-in computer.
const W2: usize = 320;
const H2: usize = 200;
/// The key that switches the lamp on the stand-in screen.
const LAMP_KEY: u16 = 0x4C;
const LAMP_AT: (usize, usize) = (60, 120);
const BLUE: [u8; 3] = [0, 0, 255];
const GREY: [u8; 3] = [230, 230, 230];

#[derive(Default)]
struct World {
    events: Vec<String>,
    pointer: (u16, u16),
    clipboard: String,
    clip_dirty: bool,
    ticks: u32,
    captures: u32,
    /// The screen cannot be seen: a locked computer in real life.
    locked: bool,
    /// Nothing moves on the screen by itself.
    still: bool,
    lamp: bool,
    /// Grows whenever the picture changes.
    changes: u64,
    /// How many monitors there are; 0 = the computer cannot tell.
    monitors: usize,
    /// The pointer as this computer shows it: look, x, y.
    cursor: Option<(u64, u16, u16)>,
    can_sas: bool,
    sas: u32,
    files_off: bool,
    no_sound: bool,
    sound_reads: u32,
    /// The program takes files that are dropped on it.
    takes_drops: bool,
    /// What was dropped: the place, and each file with its content.
    drops: Vec<((u16, u16), Vec<(String, Vec<u8>)>)>,
}

#[derive(Default)]
struct Shared {
    world: Mutex<World>,
    changed: Condvar,
}

impl Shared {
    fn lock(&self) -> std::sync::LockResult<MutexGuard<'_, World>> {
        self.world.lock()
    }
    /// Changes the world and tells a screen that waits for changes.
    fn change(&self, f: impl FnOnce(&mut World)) {
        let mut w = self.world.lock().unwrap();
        f(&mut w);
        w.changes += 1;
        drop(w);
        self.changed.notify_all();
    }
}

struct FakeScreen {
    s: Arc<Shared>,
    buf: Vec<u8>,
    /// Like a screen that reports its changes; otherwise one that has to be asked.
    waits: bool,
    seen: u64,
    monitor: usize,
}

impl ScreenSource for FakeScreen {
    fn capture(&mut self, wait: Duration) -> io::Result<Option<Frame<'_>>> {
        let mut w = self.s.lock().unwrap();
        w.captures += 1;
        if w.locked {
            return Ok(None);
        }
        if self.waits {
            let until = Instant::now() + wait;
            while w.changes == self.seen {
                let left = until.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Ok(None);
                }
                w = self.s.changed.wait_timeout(w, left).unwrap().0;
            }
            self.seen = w.changes;
        }
        if !w.still {
            w.ticks += 1;
        }
        let (sw, sh) = if self.monitor == 1 { (W2, H2) } else { (W, H) };
        let (px, py) = (w.pointer.0 as usize * (sw - 8) / 65535, w.pointer.1 as usize * (sh - 8) / 65535);
        let (ticks, lamp) = (w.ticks as usize, w.lamp);
        drop(w);
        self.buf.resize(sw * sh * 4, 0);
        for (i, px4) in self.buf.chunks_exact_mut(4).enumerate() {
            let (x, y) = (i % sw, i / sw);
            let c: [u8; 4] = if x >= px && x < px + 8 && y >= py && y < py + 8 {
                [0, 0, 255, 255] // red square under the "pointer"
            } else if y < 20 && x < (ticks * 4) % sw {
                [0, 200, 0, 255] // a progress bar that moves every frame
            } else if lamp && (40..80).contains(&x) && (100..140).contains(&y) {
                [255, 0, 0, 255] // the lamp, blue
            } else {
                [230, 230, 230, 255]
            };
            px4.copy_from_slice(&c);
        }
        Ok(Some(Frame { data: &self.buf, width: sw, height: sh }))
    }
    fn waits(&self) -> bool {
        self.waits
    }
    fn hidden(&self) -> bool {
        self.s.lock().unwrap().locked
    }
    fn monitors(&mut self) -> Vec<MonitorInfo> {
        let n = self.s.lock().unwrap().monitors;
        let all =
            [MonitorInfo { width: W as u32, height: H as u32, primary: true }, MonitorInfo { width: W2 as u32, height: H2 as u32, primary: false }];
        all[..n.min(2)].to_vec()
    }
    fn monitor(&self) -> usize {
        self.monitor
    }
    fn select_monitor(&mut self, index: usize) {
        if index < self.s.lock().unwrap().monitors {
            self.monitor = index;
            self.seen = u64::MAX;
        }
    }
    fn pointer(&mut self) -> Option<Pointer> {
        self.s.lock().unwrap().cursor.map(|(shape, x, y)| Pointer { shape, x, y })
    }
    fn pointer_image(&mut self, shape: u64) -> Option<CursorImage> {
        // Look 99 is a picture nobody can use.
        let len = if shape == 99 { 5 } else { 16 * 16 * 4 };
        Some(CursorImage { width: 16, height: 16, hot_x: 1, hot_y: 2, rgba: [shape as u8, 0, 0, 255].repeat(len / 4 + 1)[..len].to_vec() })
    }
}

struct FakeInput(Arc<Shared>);

impl InputSink for FakeInput {
    fn mouse_move(&mut self, x: u16, y: u16) {
        self.0.change(|w| {
            w.pointer = (x, y);
            if let Some(c) = &mut w.cursor {
                (c.1, c.2) = (x, y);
            }
            w.events.push(format!("move {x} {y}"));
        });
    }
    fn button(&mut self, b: u8, down: bool) {
        self.0.lock().unwrap().events.push(format!("button {b} {down}"));
    }
    fn wheel(&mut self, dx: i16, dy: i16) {
        self.0.lock().unwrap().events.push(format!("wheel {dx} {dy}"));
    }
    fn key(&mut self, code: u16, down: bool) {
        if code == LAMP_KEY {
            if down {
                self.0.change(|w| w.lamp = !w.lamp);
            }
            return;
        }
        self.0.lock().unwrap().events.push(format!("key {code} {down}"));
    }
    fn text(&mut self, text: &str) {
        self.0.lock().unwrap().events.push(format!("text {text}"));
    }
    fn release_all(&mut self) {
        self.0.lock().unwrap().events.push("release".into());
    }
    fn drop_files(&mut self, x: u16, y: u16, paths: &[PathBuf]) -> bool {
        let files = paths.iter().map(|p| (p.file_name().unwrap().to_string_lossy().into_owned(), std::fs::read(p).unwrap())).collect();
        let mut w = self.0.lock().unwrap();
        w.drops.push(((x, y), files));
        w.takes_drops
    }
}

struct FakeClipboard(Arc<Shared>);

impl ClipboardPort for FakeClipboard {
    fn set(&mut self, text: &str) {
        let mut w = self.0.lock().unwrap();
        w.clipboard = text.to_string();
        w.events.push(format!("clipboard {text}"));
    }
    fn changed(&mut self) -> Option<String> {
        let mut w = self.0.lock().unwrap();
        if std::mem::take(&mut w.clip_dirty) {
            Some(w.clipboard.clone())
        } else {
            None
        }
    }
}

/// A sound card that plays a steady tone: 440 Hz left, 1000 Hz right.
struct FakeAudio(Arc<Shared>, u64);

impl AudioSource for FakeAudio {
    fn read(&mut self, out: &mut Vec<i16>) -> io::Result<()> {
        std::thread::sleep(Duration::from_millis(10));
        let mut w = self.0.lock().unwrap();
        if w.no_sound {
            return Err(io::Error::other("the sound card went away"));
        }
        w.sound_reads += 1;
        drop(w);
        for _ in 0..480 {
            let t = self.1 as f32 / 48_000.0;
            out.push(((t * 440.0 * std::f32::consts::TAU).sin() * 0.3 * 32767.0) as i16);
            out.push(((t * 1000.0 * std::f32::consts::TAU).sin() * 0.2 * 32767.0) as i16);
            self.1 += 1;
        }
        Ok(())
    }
}

struct FakePlatform {
    s: Arc<Shared>,
    waits: bool,
    dir: PathBuf,
}

impl Platform for FakePlatform {
    fn open_screen(&self) -> io::Result<Box<dyn ScreenSource>> {
        Ok(Box::new(FakeScreen { s: self.s.clone(), buf: Vec::new(), waits: self.waits, seen: u64::MAX, monitor: 0 }))
    }
    fn open_input(&self) -> io::Result<Box<dyn InputSink>> {
        Ok(Box::new(FakeInput(self.s.clone())))
    }
    fn open_clipboard(&self) -> Option<Box<dyn ClipboardPort>> {
        Some(Box::new(FakeClipboard(self.s.clone())))
    }
    fn open_audio(&self) -> io::Result<Box<dyn AudioSource>> {
        if self.s.lock().unwrap().no_sound {
            return Err(io::Error::other("no sound card"));
        }
        Ok(Box::new(FakeAudio(self.s.clone(), 0)))
    }
    fn features(&self) -> u32 {
        FEAT_FILES | FEAT_AUDIO
    }
    fn sas(&self) -> bool {
        let mut w = self.s.lock().unwrap();
        if w.can_sas {
            w.sas += 1;
        }
        w.can_sas
    }
    fn files_enter(&self) -> Option<Home> {
        Some(Home { inbox: self.dir.join("inbox"), roots: vec![("Home".into(), self.dir.join("home"))] })
    }
    fn files_allowed(&self) -> bool {
        !self.s.lock().unwrap().files_off
    }
}

/// A folder of its own for each host and viewer of each test.
fn temp_dir(tag: &str) -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    let dir = std::env::temp_dir().join(format!("vitro-e2e-{}-{}-{tag}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

struct Host {
    state: Arc<HostState>,
    world: Arc<Shared>,
    platform: Arc<dyn Platform>,
    addr: std::net::SocketAddrV4,
    stop: Arc<AtomicBool>,
    events: Arc<Mutex<Vec<HostEvent>>>,
    dir: PathBuf,
}

impl Drop for Host {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.state.stop_session();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn host(password: &str) -> Host {
    host_with(password, false)
}

fn host_with(password: &str, waits: bool) -> Host {
    let world = Arc::new(Shared::default());
    let events = Arc::new(Mutex::new(Vec::new()));
    let seen = events.clone();
    let state = HostState::new("test-host".into(), Box::new(|| {}), Box::new(|_| {}), Box::new(move |e| seen.lock().unwrap().push(e)));
    state.set_permanent(Some(Access::from_password(password)));
    let dir = temp_dir("host");
    let platform: Arc<dyn Platform> = Arc::new(FakePlatform { s: world.clone(), waits, dir: dir.clone() });
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = match listener.local_addr().unwrap() {
        std::net::SocketAddr::V4(a) => a,
        _ => unreachable!(),
    };
    let stop = Arc::new(AtomicBool::new(false));
    let (s, p, st) = (state.clone(), platform.clone(), stop.clone());
    std::thread::spawn(move || run_listener(listener, s, p, st));
    Host { state, world, platform, addr, stop, events, dir }
}

struct Viewer {
    session: ViewerSession,
    woken: Receiver<()>,
    dir: PathBuf,
    canvas: Vec<u8>,
    size: (usize, usize),
    host_name: String,
    frames: u32,
    clipboard: Vec<String>,
    hidden: Vec<bool>,
    monitors: Option<(usize, Vec<MonitorInfo>)>,
    shapes: HashMap<u32, CursorImage>,
    shapes_told: u32,
    cursor: Option<u32>,
    pointer: Option<(u16, u16)>,
    features: u32,
    notices: Vec<u8>,
    listing: Option<(String, String, bool, Vec<FsEntry>)>,
    closed: Option<Option<u8>>,
}

impl Drop for Viewer {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Viewer {
    fn new(conn: Conn) -> Viewer {
        let (tx, woken) = mpsc::channel();
        let dir = temp_dir("viewer");
        let session = ViewerSession::start(
            conn,
            "test-viewer".into(),
            dir.clone(),
            Arc::new(move || {
                let _ = tx.send(());
            }),
        );
        Viewer {
            session,
            woken,
            dir,
            canvas: Vec::new(),
            size: (0, 0),
            host_name: String::new(),
            frames: 0,
            clipboard: Vec::new(),
            hidden: Vec::new(),
            monitors: None,
            shapes: HashMap::new(),
            shapes_told: 0,
            cursor: None,
            pointer: None,
            features: 0,
            notices: Vec::new(),
            listing: None,
            closed: None,
        }
    }
    fn pump(&mut self) {
        for e in self.session.poll() {
            match e {
                ViewerEvent::Screen { width, height, host_name } => {
                    self.size = (width, height);
                    self.canvas = vec![0; width * height * 4];
                    self.host_name = host_name;
                }
                ViewerEvent::Patches(patches) => {
                    self.frames += 1;
                    for p in patches {
                        for row in 0..p.h {
                            let dst = ((p.y + row) * self.size.0 + p.x) * 4;
                            self.canvas[dst..dst + p.w * 4].copy_from_slice(&p.rgba[row * p.w * 4..(row + 1) * p.w * 4]);
                        }
                    }
                }
                ViewerEvent::Clipboard(t) => self.clipboard.push(t),
                ViewerEvent::Hidden(h) => self.hidden.push(h),
                ViewerEvent::Monitors { current, list } => self.monitors = Some((current, list)),
                ViewerEvent::CursorShape { id, image } => {
                    self.shapes_told += 1;
                    self.shapes.insert(id, image);
                }
                ViewerEvent::Cursor(id) => self.cursor = Some(id),
                ViewerEvent::Pointer { x, y } => self.pointer = Some((x, y)),
                ViewerEvent::Info { features } => self.features = features,
                ViewerEvent::Notice(code) => self.notices.push(code),
                ViewerEvent::Listing { path, parent, ok, entries } => self.listing = Some((path, parent, ok, entries)),
                ViewerEvent::Closed(why) => self.closed = Some(why),
            }
        }
    }
    /// Pumps events until `done` holds; panics after five seconds.
    fn until(&mut self, what: &str, mut done: impl FnMut(&Viewer) -> bool) {
        let t = Instant::now();
        loop {
            self.pump();
            if done(self) {
                return;
            }
            assert!(t.elapsed() < Duration::from_secs(5), "timed out waiting for: {what}");
            // Sleeps until the session has something new, at most a moment.
            let _ = self.woken.recv_timeout(Duration::from_millis(5));
        }
    }
    fn pixel(&self, x: usize, y: usize) -> [u8; 3] {
        let p = (y * self.size.0 + x) * 4;
        [self.canvas[p], self.canvas[p + 1], self.canvas[p + 2]]
    }
    /// The files that are or were on their way, as (to the host?, name, state).
    fn transfer(&self, id: u32, up: bool) -> Transfer {
        self.session.transfers().1.into_iter().find(|t| t.id == id && t.up == up).expect("a transfer with this number")
    }
    /// Asks for a folder of the host and waits for the answer.
    fn list(&mut self, path: &str) -> (String, bool, Vec<FsEntry>) {
        self.listing = None;
        self.session.send(Msg::FsList { path: path.to_string() });
        self.until("a folder listing", |v| v.listing.is_some());
        let (told, parent, ok, entries) = self.listing.take().unwrap();
        assert_eq!(told, path);
        (parent, ok, entries)
    }
}

/// A long way in front of a host: whatever is sent in either direction
/// arrives `delay` later, as it does through the internet.
fn far_away(to: std::net::SocketAddrV4, delay: Duration) -> std::net::SocketAddrV4 {
    use std::io::{Read, Write};
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = match listener.local_addr().unwrap() {
        std::net::SocketAddr::V4(a) => a,
        _ => unreachable!(),
    };
    std::thread::spawn(move || {
        for near in listener.incoming().flatten() {
            let Ok(far) = std::net::TcpStream::connect(to) else { continue };
            for (mut from, mut into) in [(near.try_clone().unwrap(), far.try_clone().unwrap()), (far, near)] {
                let _ = into.set_nodelay(true);
                let (tx, rx) = mpsc::channel::<(Instant, Vec<u8>)>();
                std::thread::spawn(move || {
                    let mut buf = vec![0u8; 64 * 1024];
                    while let Ok(n @ 1..) = from.read(&mut buf) {
                        if tx.send((Instant::now() + delay, buf[..n].to_vec())).is_err() {
                            break;
                        }
                    }
                });
                std::thread::spawn(move || {
                    for (due, data) in rx {
                        std::thread::sleep(due.saturating_duration_since(Instant::now()));
                        if into.write_all(&data).is_err() {
                            break;
                        }
                    }
                    let _ = into.shutdown(std::net::Shutdown::Both);
                });
            }
        }
    });
    addr
}

fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < Duration::from_secs(5), "timed out waiting for: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn no_server() -> ServerSettings {
    ServerSettings::default()
}

#[test]
fn direct_code_to_local_peer_with_no_services() {
    let h = host("abc234");
    let code = vitro_core::code::internet_code(h.addr);
    let target = vitro_core::code::parse_target(&code).unwrap();
    let mut viewer = Viewer::new(connect(&target, "abc234", &no_server()).unwrap());
    viewer.until("direct picture", |v| v.frames > 0);
    viewer.session.send(Msg::Key { code: LAMP_KEY, down: true });
    viewer.until("direct input", |v| v.pixel(LAMP_AT.0, LAMP_AT.1) == BLUE);
    h.state.stop_session();
    viewer.until("closed", |v| v.closed.is_some());
}

#[test]
fn direct_ipv6_uses_its_numeric_address_and_port() {
    let h = host("v6pass");
    let sock = TcpListener::bind("[::1]:0").unwrap();
    let std::net::SocketAddr::V6(addr) = sock.local_addr().unwrap() else { panic!() };
    let (s, p, stop) = (h.state.clone(), h.platform.clone(), h.stop.clone());
    std::thread::spawn(move || run_listener(sock, s, p, stop));
    let target = vitro_core::code::parse_target(&vitro_core::code::ipv6_code(addr)).unwrap();
    let mut viewer = Viewer::new(connect(&target, "v6pass", &no_server()).unwrap());
    viewer.until("IPv6 picture", |v| v.frames > 0);
    h.state.stop_session();
    viewer.until("closed", |v| v.closed.is_some());
}

// VD codes are public-only. Test the transport directly using loopback
// addresses so neither connection attempt leaves this machine.
fn dual_with_closed_ipv6(h: &Host) -> Target {
    let socket = TcpListener::bind("[::1]:0").unwrap();
    let std::net::SocketAddr::V6(v6) = socket.local_addr().unwrap() else { unreachable!() };
    drop(socket);
    Target::Dual(h.addr, v6)
}

#[test]
fn dual_direct_falls_back_to_ipv4_with_one_approval_and_interactive_video() {
    let h = host("dual-desktop");
    h.state.ask_before.store(true, Ordering::SeqCst);
    let target = dual_with_closed_ipv6(&h);
    let approval = answer_next(&h.state, true);
    let start = Instant::now();
    let mut viewer = Viewer::new(connect(&target, "dual-desktop", &no_server()).unwrap());
    assert_eq!(approval.join().unwrap(), "127.0.0.1");
    viewer.until("dual direct first frame", |v| v.frames > 0 && v.size == (W, H));
    println!("Vitro Direct loopback to first frame including approval: {:?}", start.elapsed());
    assert_eq!(viewer.session.link.path(), PathKind::Direct);
    assert_eq!(viewer.pixel(LAMP_AT.0, LAMP_AT.1), GREY);
    viewer.session.send(Msg::Key { code: LAMP_KEY, down: true });
    viewer.until("dual direct input", |v| v.pixel(LAMP_AT.0, LAMP_AT.1) == BLUE);
    assert!(h.state.pending_ask().is_none());
    assert_eq!(h.events.lock().unwrap().as_slice(), &[HostEvent::Started { peer: String::new(), from: "127.0.0.1".into(), via_server: false }]);
    h.state.stop_session();
    viewer.until("dual direct closed", |v| v.closed.is_some());
}

#[test]
fn user_can_share_their_desktop_when_only_the_viewer_can_accept_tcp() {
    let receiver = host("not-used");
    check_reverse_share(&receiver, Target::Direct(receiver.addr));
}

#[test]
fn dual_direct_allows_reverse_sharing_with_one_screen_approval() {
    let receiver = host("not-used");
    check_reverse_share(&receiver, dual_with_closed_ipv6(&receiver));
}

fn check_reverse_share(receiver: &Host, target: Target) {
    use vitro_core::client::offer_screen;
    receiver.state.set_permanent(None);
    receiver.state.receive_offers(true);
    let password = receiver.state.one_time();
    assert!(matches!(offer_screen(&target, "incorrect"), Err(ConnectError::Handshake(HsError::BadPassword))));
    assert!(receiver.state.pending_ask().is_none());
    let sharing = host("different-password");
    let reply = answer_next(&receiver.state, true);
    let conn = offer_screen(&target, &password).unwrap();
    assert_eq!(reply.join().unwrap(), "screen:127.0.0.1");
    let (st, platform) = (sharing.state.clone(), sharing.platform.clone());
    let done = std::thread::spawn(move || vitro_core::hostsvc::share_outgoing(conn, "viewer".into(), &st, &platform));
    let mut accepted = None;
    wait_for("accepted by viewer", || {
        accepted = receiver.state.take_offer();
        accepted.is_some()
    });
    let mut v = Viewer::new(accepted.unwrap());
    v.until("screen offered", |v| v.frames > 0);
    assert!(receiver.state.active().is_none());
    assert!(sharing.state.active().is_some());
    v.session.send(Msg::Key { code: LAMP_KEY, down: true });
    v.until("input on the sharing side", |v| v.pixel(LAMP_AT.0, LAMP_AT.1) == BLUE);
    sharing.state.stop_session();
    v.until("owner stopped sharing", |v| v.closed.is_some());
    done.join().unwrap();
    wait_for("receiver rotated its password", || receiver.state.one_time() != password);
}

#[test]
fn offering_a_screen_requires_an_open_viewer_and_explicit_consent() {
    use vitro_core::client::offer_screen;
    let h = host("test-password");
    let target = Target::Direct(h.addr);
    assert!(matches!(offer_screen(&target, "test-password"), Err(ConnectError::Handshake(HsError::Declined))));
    assert!(h.state.take_offer().is_none() && h.state.active().is_none());
    h.state.receive_offers(true);
    let reply = answer_next(&h.state, false);
    assert!(matches!(offer_screen(&target, "test-password"), Err(ConnectError::Handshake(HsError::Declined))));
    assert_eq!(reply.join().unwrap(), "screen:127.0.0.1");
    assert!(h.state.take_offer().is_none() && h.state.active().is_none());
}

#[test]
fn public_tcp_always_asks_even_with_an_old_lan_profile() {
    let h = host("testpass");
    h.state.ask_before.store(false, Ordering::SeqCst);
    let sock = TcpListener::bind("127.0.0.1:0").unwrap();
    let std::net::SocketAddr::V4(a) = sock.local_addr().unwrap() else { panic!() };
    let (st, p) = (h.state.clone(), h.platform.clone());
    let t = std::thread::spawn(move || {
        let (s, _) = sock.accept().unwrap();
        vitro_core::hostsvc::serve_connection(s, "203.0.113.19".parse().unwrap(), false, &st, &p);
    });
    let answer = answer_next(&h.state, false);
    assert!(matches!(connect(&Target::Direct(a), "testpass", &no_server()), Err(ConnectError::Handshake(HsError::Declined))));
    assert_eq!(answer.join().unwrap(), "203.0.113.19");
    t.join().unwrap();
    assert!(h.state.active().is_none());
}

#[test]
fn closing_viewer_withdraws_an_offer_and_never_exposes_the_receiver() {
    let h = host("testpass");
    h.state.receive_offers(true);
    let dest = Target::Direct(h.addr);
    let call = std::thread::spawn(move || vitro_core::client::offer_screen(&dest, "testpass"));
    wait_for("offer pending", || h.state.pending_ask().is_some());
    h.state.receive_offers(false);
    assert!(matches!(call.join().unwrap(), Err(ConnectError::Handshake(HsError::Declined))));
    assert!(h.state.take_offer().is_none() && h.state.active().is_none() && h.state.pending_ask().is_none());
}

/// Two independent ephemeral endpoints, a synthetic display and no access
/// to the actual desktop. Run explicitly because this contacts public relays.
#[cfg(feature = "internet")]
#[test]
#[ignore = "requires the public iroh test network"]
fn internet_number_round_trip() {
    use vitro_core::internet::{Internet, Status};
    let h = host("separate-local-password");
    let start = Instant::now();
    h.state.set_permanent(None);
    h.state.ask_before.store(false, Ordering::SeqCst);
    let identity = vitro_core::crypto::random_bytes();
    let start_host = |region| Internet::start(identity, region, h.state.clone(), h.platform.clone(), Arc::new(|| {}));
    let internet = start_host(None);
    let sharing = host("different-password");
    let other = Internet::start(vitro_core::crypto::random_bytes(), None, sharing.state.clone(), sharing.platform.clone(), Arc::new(|| {}));
    let text = loop {
        match internet.status() {
            Status::Ready(code) => break code,
            Status::Waiting if start.elapsed() < Duration::from_secs(25) => std::thread::sleep(Duration::from_millis(20)),
            status => panic!("not online: {status:?}"),
        }
    };
    println!("Internet code ready in {:?}", start.elapsed());
    let target = vitro_core::code::parse_target(&text).unwrap();
    let wrong = connect(&target, "separate-local-password", &no_server());
    assert!(matches!(wrong, Err(ConnectError::Handshake(HsError::BadPassword))), "unexpected: {:?}", wrong.err());
    assert!(h.state.pending_ask().is_none() && h.state.active().is_none());
    wait_for("both peers registered", || other.dialer().is_some());
    let answer = answer_next(&h.state, true);
    let start = Instant::now();
    let password = h.state.one_time();
    let mut v = Viewer::new(vitro_core::client::connect_p2p(&text, &password, false, other.dialer()).unwrap());
    assert_eq!(answer.join().unwrap(), "Vitro P2P");
    assert_eq!(internet.status(), Status::Ready(text.clone()));
    v.until("first frame", |v| v.frames > 0 && v.size == (W, H));
    println!("From connect to first frame including confirmation: {:?}", start.elapsed());
    v.session.send(Msg::Key { code: LAMP_KEY, down: true });
    v.until("key changed the picture", |v| v.pixel(LAMP_AT.0, LAMP_AT.1) == BLUE);
    v.until("30 frames", |v| v.frames >= 30);
    v.until("local peers upgrade to a direct channel", |v| v.session.link.path() == vitro_core::session::PathKind::Direct);
    println!("Selected path after 30 frames: {:?}", v.session.link.path());
    h.state.stop_session();
    v.until("closed by the host", |v| v.closed.is_some());
    assert_eq!(v.closed, Some(Some(BYE_HOST_STOPPED)));
    wait_for("new password", || h.state.active().is_none() && h.state.one_time() != password);
    assert_eq!(internet.status(), Status::Ready(text.clone()));
    let stale = connect(&target, &password, &no_server());
    assert!(matches!(stale, Err(ConnectError::Handshake(HsError::BadPassword))));
    let answer = answer_next(&h.state, true);
    let second_password = h.state.one_time();
    let mut again = Viewer::new(connect(&target, &second_password, &no_server()).unwrap());
    assert_eq!(answer.join().unwrap(), "Vitro P2P");
    again.until("reconnected with new password", |v| v.frames > 0);
    h.state.stop_session();
    again.until("second session closed", |v| v.closed.is_some());
    wait_for("host idle", || h.state.active().is_none());
    assert_ne!(h.state.one_time(), second_password, "idle hosts must already show the fresh password");
    // The caller can also deliberately offer its own screen on the same
    // transport. The recipient must opt in and explicitly accept it.
    h.state.receive_offers(true);
    let password = h.state.one_time();
    let reply = answer_next(&h.state, true);
    let conn = vitro_core::client::connect_p2p(&text, &password, true, other.dialer()).unwrap();
    assert_eq!(reply.join().unwrap(), "screen:Vitro P2P");
    let (st, platform) = (sharing.state.clone(), sharing.platform.clone());
    let done = std::thread::spawn(move || vitro_core::hostsvc::share_outgoing(conn, "viewer".into(), &st, &platform));
    let mut accepted = None;
    wait_for("accepted by viewer", || {
        accepted = h.state.take_offer();
        accepted.is_some()
    });
    let mut reversed = Viewer::new(accepted.unwrap());
    reversed.until("screen offered", |v| v.frames > 0);
    assert!(h.state.active().is_none());
    assert!(sharing.state.active().is_some());
    reversed.session.send(Msg::Key { code: LAMP_KEY, down: true });
    reversed.until("input on the sharing side", |v| v.pixel(LAMP_AT.0, LAMP_AT.1) == BLUE);
    sharing.state.stop_session();
    reversed.until("owner stopped sharing", |v| v.closed.is_some());
    done.join().unwrap();
    wait_for("receiver rotated its password", || h.state.one_time() != password);
    drop(reversed);
    h.state.receive_offers(false);
    let region = internet.connected_region().expect("connected region");
    drop(internet);
    drop((v, again));
    h.state.set_permanent(Some(Access::from_password("test-permanent-password")));
    let start = Instant::now();
    let internet = start_host(Some(region));
    while internet.status() != Status::Ready(text.clone()) {
        assert!(start.elapsed() < Duration::from_secs(18), "no stable number after restarting");
        std::thread::sleep(Duration::from_millis(20));
    }
    println!("Same code after restart in {:?}", start.elapsed());
    let answer = answer_next(&h.state, false);
    let denied = connect(&target, "test-permanent-password", &no_server());
    assert_eq!(answer.join().unwrap(), "Vitro P2P");
    assert!(matches!(denied, Err(ConnectError::Handshake(HsError::Declined))), "unexpected: {:?}", denied.err());
    assert!(h.state.active().is_none());
}

fn no_desktop(h: &Host) {
    assert!(h.state.active().is_none() && h.state.take_offer().is_none());
    let world = h.world.lock().unwrap();
    assert_eq!(world.captures, 0);
    assert!(world.events.is_empty());
}

mod devices {
    use super::*;
    use ring::rand::SystemRandom;
    use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};
    use std::collections::HashSet;
    use vitro_core::client::connect_device;
    use vitro_core::hostsvc::{device_fingerprint, DeviceTrust};
    use vitro_core::room::Room;

    const PASSWORD: &str = "local-device-test";

    #[derive(Default)]
    struct Memory {
        keys: Mutex<HashSet<[u8; 65]>>,
        writes: AtomicU32,
        read_only: AtomicBool,
    }

    impl DeviceTrust for Memory {
        fn trusted(&self, public: &[u8; 65]) -> bool {
            self.keys.lock().unwrap().contains(public)
        }

        fn remember(&self, public: &[u8; 65]) -> bool {
            self.writes.fetch_add(1, Ordering::SeqCst);
            if self.read_only.load(Ordering::SeqCst) {
                return false;
            }
            self.keys.lock().unwrap().insert(*public);
            true
        }

        fn forget(&self, public: &[u8; 65]) -> bool {
            self.keys.lock().unwrap().remove(public)
        }
    }

    fn enable(h: &Host) -> Arc<Memory> {
        let memory = Arc::new(Memory::default());
        h.state.enable_device_trust(memory.clone());
        memory
    }

    // Ephemeral test keys, never the platform keystore or a real device.
    struct Device {
        pair: EcdsaKeyPair,
        public: [u8; 65],
    }

    #[derive(Clone, Copy)]
    enum Reply {
        Approve,
        RevokeThenApprove,
        Decline,
        OrdinaryYes,
    }

    impl Device {
        fn new() -> Self {
            let rng = SystemRandom::new();
            let alg = &ECDSA_P256_SHA256_ASN1_SIGNING;
            let doc = EcdsaKeyPair::generate_pkcs8(alg, &rng).unwrap();
            let pair = EcdsaKeyPair::from_pkcs8(alg, doc.as_ref(), &rng).unwrap();
            let public = pair.public_key().as_ref().try_into().unwrap();
            Self { pair, public }
        }

        fn sign(&self, challenge: &[u8; 32]) -> io::Result<Vec<u8>> {
            self.pair.sign(&SystemRandom::new(), challenge).map(|s| s.as_ref().to_vec()).map_err(|_| io::Error::other("test signing failed"))
        }

        fn login(&self, h: &Host, password: &str, enroll: bool, reply: Option<Reply>) -> Result<Conn, ConnectError> {
            self.login_with(h, &Target::Direct(h.addr), password, enroll, reply, |challenge| self.sign(challenge))
        }

        fn login_with(
            &self,
            h: &Host,
            target: &Target,
            password: &str,
            enroll: bool,
            reply: Option<Reply>,
            mut sign: impl FnMut(&[u8; 32]) -> io::Result<Vec<u8>> + Send,
        ) -> Result<Conn, ConnectError> {
            std::thread::scope(|scope| {
                let call = scope.spawn(move || connect_device(target, password, &self.public, enroll, &mut sign));
                let mut prompts = vec![];
                // Answer even unexpected prompts so a regression fails immediately.
                while !call.is_finished() {
                    if let Some((id, label)) = h.state.pending_ask() {
                        prompts.push(label);
                        match reply {
                            Some(Reply::Approve | Reply::RevokeThenApprove) if prompts.len() == 1 => {
                                h.state.approve_device(id.wrapping_add(1));
                                assert_eq!(h.state.pending_ask().map(|q| q.0), Some(id));
                                if matches!(reply, Some(Reply::RevokeThenApprove)) {
                                    assert!(h.state.revoke_device(&self.public));
                                }
                                h.state.approve_device(id);
                            }
                            Some(Reply::OrdinaryYes) => h.state.answer_ask(id, true),
                            _ => h.state.answer_ask(id, false),
                        }
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                let result = call.join().unwrap();
                assert_eq!(prompts.len(), usize::from(reply.is_some()), "prompts: {prompts:?}, error: {:?}", result.as_ref().err());
                if let Some(label) = prompts.first() {
                    let code = label.strip_prefix("device:").expect("device-specific approval");
                    assert_eq!(code, device_fingerprint(&self.public));
                    assert_eq!(code.len(), 11);
                    assert!(code.bytes().enumerate().all(|(i, b)| if i == 5 { b == b'-' } else { b.is_ascii_hexdigit() && !b.is_ascii_lowercase() }));
                }
                assert!(h.state.pending_ask().is_none());
                result
            })
        }

        fn pair(&self, h: &Host) {
            let mut viewer = Viewer::new(self.login(h, PASSWORD, true, Some(Reply::Approve)).unwrap());
            viewer.until("paired viewer", |v| v.frames > 0);
            h.state.stop_session();
            viewer.until("pairing session ended", |v| v.closed.is_some());
            wait_for("host idle", || h.state.active().is_none());
        }
    }

    #[test]
    fn pairing_requires_an_enabled_store_and_a_permanent_password() {
        let h = host(PASSWORD);
        let device = Device::new();
        assert!(matches!(device.login(&h, PASSWORD, true, None), Err(ConnectError::DeviceUnavailable)));
        let memory = enable(&h);
        h.state.set_permanent(None);
        assert!(matches!(device.login(&h, &h.state.one_time(), true, None), Err(ConnectError::DeviceUnavailable)));
        assert_eq!(memory.writes.load(Ordering::SeqCst), 0);
        no_desktop(&h);
    }

    #[test]
    fn only_device_approval_can_remember_a_new_key() {
        for reply in [Reply::Decline, Reply::OrdinaryYes] {
            let h = host(PASSWORD);
            let memory = enable(&h);
            let device = Device::new();
            h.state.ask_before.store(false, Ordering::SeqCst);
            assert!(matches!(device.login(&h, PASSWORD, true, Some(reply)), Err(ConnectError::Handshake(HsError::Declined))));
            assert!(!memory.trusted(&device.public));
            assert_eq!(memory.writes.load(Ordering::SeqCst), 0);
            no_desktop(&h);
        }
    }

    #[test]
    fn failed_trust_write_does_not_open_the_desktop() {
        let h = host(PASSWORD);
        let memory = enable(&h);
        memory.read_only.store(true, Ordering::SeqCst);
        let device = Device::new();
        assert!(matches!(device.login(&h, PASSWORD, true, Some(Reply::Approve)), Err(ConnectError::NotTrusted)));
        assert_eq!(memory.writes.load(Ordering::SeqCst), 1);
        assert!(!memory.trusted(&device.public));
        no_desktop(&h);
    }

    #[test]
    fn approving_an_old_prompt_does_not_undo_revocation() {
        let h = host(PASSWORD);
        let memory = enable(&h);
        let device = Device::new();
        assert!(memory.remember(&device.public));
        assert!(device.login(&h, PASSWORD, true, Some(Reply::RevokeThenApprove)).is_err());
        assert_eq!(memory.writes.load(Ordering::SeqCst), 1);
        assert!(!memory.trusted(&device.public));
        assert!(matches!(device.login(&h, PASSWORD, false, None), Err(ConnectError::NotTrusted)));
        no_desktop(&h);
    }

    #[test]
    fn a_trusted_device_still_needs_the_password_and_a_fresh_proof() {
        let h = host(PASSWORD);
        let memory = enable(&h);
        h.state.ask_before.store(true, Ordering::SeqCst);
        let device = Device::new();
        device.pair(&h);
        assert!(memory.trusted(&device.public));
        assert!(matches!(device.login(&h, "other-password", false, None), Err(ConnectError::Handshake(HsError::BadPassword))));
        assert!(matches!(Device::new().login(&h, PASSWORD, false, None), Err(ConnectError::NotTrusted)));
        assert!(h.state.active().is_none());

        let mut previous = vec![];
        let conn = device
            .login_with(&h, &Target::Direct(h.addr), PASSWORD, false, None, |challenge| {
                previous = device.sign(challenge)?;
                Ok(previous.clone())
            })
            .unwrap();
        let mut viewer = Viewer::new(conn);
        viewer.until("trusted repeat", |v| v.frames > 0);
        viewer.session.send(Msg::Key { code: LAMP_KEY, down: true });
        viewer.until("paired input", |v| v.pixel(LAMP_AT.0, LAMP_AT.1) == BLUE);
        h.state.stop_session();
        viewer.until("trusted viewer closed", |v| v.closed.is_some());
        wait_for("trusted viewer gone", || h.state.active().is_none());

        let stale = device.login_with(&h, &Target::Direct(h.addr), PASSWORD, false, None, |_| Ok(previous.clone()));
        assert!(matches!(stale, Err(ConnectError::NotTrusted)));
        assert_eq!(memory.writes.load(Ordering::SeqCst), 1);
        assert!(h.state.active().is_none());
        // Even on the same address, ordinary access still requires the host's answer.
        let answer = answer_next(&h.state, false);
        assert!(matches!(connect(&Target::Direct(h.addr), PASSWORD, &no_server()), Err(ConnectError::Handshake(HsError::Declined))));
        assert_eq!(answer.join().unwrap(), h.addr.ip().to_string());
    }

    #[test]
    fn revocation_ends_the_device_session_and_requires_pairing_again() {
        let h = host(PASSWORD);
        let memory = enable(&h);
        let device = Device::new();
        device.pair(&h);
        let mut viewer = Viewer::new(device.login(&h, PASSWORD, false, None).unwrap());
        viewer.until("active device", |v| v.frames > 0);
        assert!(h.state.revoke_device(&device.public));
        viewer.until("revocation disconnected the device", |v| v.closed.is_some());
        wait_for("revocation complete", || h.state.active().is_none());
        assert!(!memory.trusted(&device.public));
        for _ in 0..2 {
            assert!(matches!(device.login(&h, PASSWORD, false, None), Err(ConnectError::NotTrusted)));
            assert!(h.state.active().is_none());
        }
        device.pair(&h);
        assert!(memory.trusted(&device.public));
        assert_eq!(memory.writes.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn hosting_or_visiting_a_room_disables_trusted_desktop_connections() {
        let h = host(PASSWORD);
        let memory = enable(&h);
        let device = Device::new();
        assert!(memory.remember(&device.public));
        let room = Room::native("host");
        let password = h.state.start_room(room.clone()).unwrap();
        assert!(matches!(device.login(&h, &password, false, None), Err(ConnectError::Handshake(HsError::Version))));
        assert!(matches!(Device::new().login(&h, &password, true, None), Err(ConnectError::Handshake(HsError::Version))));
        assert_eq!(room.snapshot(room.owner()).unwrap().people.len(), 1);
        h.state.stop_room();
        assert!(h.state.visiting_room(true));
        assert!(matches!(device.login(&h, PASSWORD, false, None), Err(ConnectError::Handshake(HsError::Busy))));
        assert!(h.state.visiting_room(false));
        assert_eq!(memory.writes.load(Ordering::SeqCst), 1);
        no_desktop(&h);
    }

    /// Like the phone, each call dials the displayed number with a fresh
    /// endpoint. The only persistent test identity is the device key.
    #[cfg(feature = "internet")]
    #[test]
    #[ignore = "requires the public iroh test network"]
    fn internet_device_pair_and_reconnect() {
        use vitro_core::internet::{Internet, Status};
        let password = vitro_core::code::strong_password();
        let h = host(&password);
        h.state.ask_before.store(true, Ordering::SeqCst);
        let memory = enable(&h);
        let device = Device::new();
        let internet = Internet::start(vitro_core::crypto::random_bytes(), None, h.state.clone(), h.platform.clone(), Arc::new(|| {}));
        let start = Instant::now();
        let code = loop {
            if let Status::Ready(code) = internet.status() {
                break code;
            }
            assert!(start.elapsed() < Duration::from_secs(35), "device host did not come online");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(code.len(), 12);
        assert!(code.bytes().all(|b| b.is_ascii_digit()));
        let target = vitro_core::code::parse_target(&code).unwrap();
        assert!(matches!(target, Target::Internet(_)));
        for enroll in [true, false] {
            let start = Instant::now();
            let reply = enroll.then_some(Reply::Approve);
            let conn = device.login_with(&h, &target, &password, enroll, reply, |challenge| device.sign(challenge)).unwrap();
            let mut viewer = Viewer::new(conn);
            viewer.until("device display over Auto-P2P", |v| v.frames > 0 && v.size == (W, H));
            println!("Device {} to first frame: {:?}", if enroll { "pairing" } else { "reconnect" }, start.elapsed());
            assert!(memory.trusted(&device.public));
            assert_eq!(memory.writes.load(Ordering::SeqCst), 1);
            if !enroll {
                viewer.session.send(Msg::Key { code: LAMP_KEY, down: true });
                viewer.until("input over trusted Auto-P2P", |v| v.pixel(LAMP_AT.0, LAMP_AT.1) == BLUE);
            }
            h.state.stop_session();
            viewer.until("device disconnected", |v| v.closed.is_some());
            wait_for("device host idle", || h.state.active().is_none());
            assert_eq!(internet.status(), Status::Ready(code.clone()));
        }
    }
}

/// Computers that show a card when they connect, and the list the host keeps
/// of them: some may come in without a question.
mod computers {
    use super::*;
    use vitro_core::client::{connect_introduced, Introduction};
    use vitro_core::crypto::DeviceKey;
    use vitro_core::devices::{Book, Card};
    use vitro_core::hostsvc::Question;

    const PASSWORD: &str = "always the same password";

    /// Gives the host a list and returns it with what was last saved of it.
    fn keep_book(h: &Host) -> (Arc<Book>, Arc<Mutex<Vec<u8>>>) {
        let kept = Arc::new(Mutex::new(Vec::new()));
        let k = kept.clone();
        let save = move |bytes: &[u8]| {
            *k.lock().unwrap() = bytes.to_vec();
            true
        };
        let book = Arc::new(Book::open(None, Box::new(save)));
        h.state.enable_book(book.clone());
        (book, kept)
    }

    struct Pc {
        key: DeviceKey,
        name: &'static str,
    }

    impl Pc {
        fn new(n: u8, name: &'static str) -> Pc {
            Pc { key: DeviceKey::from_seed(&[n; 32]), name }
        }

        fn card(&self) -> Card {
            Card { key: self.key.public(), name: self.name.into() }
        }

        fn call(&self, h: &Host, password: &str) -> Result<Conn, ConnectError> {
            self.call_by(&Target::Direct(h.addr), password)
        }

        fn call_by(&self, target: &Target, password: &str) -> Result<Conn, ConnectError> {
            connect_introduced(target, password, &no_server(), Introduction { key: &self.key, name: self.name })
        }

        /// Connects while the person at the host gives this answer, and
        /// returns what that person was asked.
        fn call_and_ask(&self, h: &Host, password: &str, say: Say) -> (Result<Conn, ConnectError>, Question) {
            let asked = reply(h, say);
            let result = self.call(h, password);
            (result, asked.join().unwrap())
        }
    }

    #[derive(Clone, Copy)]
    enum Say {
        Yes,
        Always,
        No,
    }

    /// Answers the next question at the host, on a thread of its own.
    fn reply(h: &Host, say: Say) -> std::thread::JoinHandle<Question> {
        let st = h.state.clone();
        std::thread::spawn(move || {
            wait_for("the question appears", || st.question().is_some());
            let q = st.question().unwrap();
            match say {
                Say::Yes => st.answer_ask(q.id, true),
                Say::Always => st.approve_device(q.id),
                Say::No => st.answer_ask(q.id, false),
            }
            q
        })
    }

    /// The session works, and then it is over.
    fn leave(h: &Host, conn: Conn) {
        let mut v = Viewer::new(conn);
        v.until("a picture", |v| v.frames > 0);
        h.state.stop_session();
        v.until("the end of the session", |v| v.closed.is_some());
        wait_for("the host is free", || h.state.active().is_none());
    }

    fn careful_host() -> Host {
        let h = host(PASSWORD);
        h.state.ask_before.store(true, Ordering::SeqCst);
        h
    }

    fn declined(result: Result<Conn, ConnectError>) -> bool {
        matches!(result, Err(ConnectError::Handshake(HsError::Declined)))
    }

    #[test]
    fn a_computer_that_was_told_always_is_not_asked_about_again() {
        let h = careful_host();
        let (book, kept) = keep_book(&h);
        let anna = Pc::new(1, "ANNA-PC");
        // A yes is for one time.
        let (conn, question) = anna.call_and_ask(&h, PASSWORD, Say::Yes);
        assert_eq!((question.computer, question.lasting, question.from.as_str()), (Some(anna.card()), true, "127.0.0.1"));
        leave(&h, conn.unwrap());
        assert_eq!(book.list().iter().map(|k| (k.name.as_str(), k.trusted)).collect::<Vec<_>>(), [("ANNA-PC", false)]);
        // "Always" is for good, with the same password.
        let (conn, question) = anna.call_and_ask(&h, PASSWORD, Say::Always);
        assert!(question.lasting);
        leave(&h, conn.unwrap());
        let trusted = HostEvent::Trusted { name: "ANNA-PC".into(), from: "127.0.0.1".into() };
        assert_eq!(h.events.lock().unwrap().iter().filter(|e| **e == trusted).count(), 1);
        for _ in 0..2 {
            leave(&h, anna.call(&h, PASSWORD).unwrap());
        }
        // Nobody was asked, so the record has to say who that was.
        let came = HostEvent::Started { peer: "ANNA-PC".into(), from: "127.0.0.1".into(), via_server: false };
        assert_eq!(h.events.lock().unwrap().iter().filter(|e| **e == came).count(), 4);
        // Also after a restart of the host. The password is still needed.
        let book = Arc::new(Book::open(Some(&kept.lock().unwrap()), Box::new(|_| true)));
        h.state.enable_book(book.clone());
        leave(&h, anna.call(&h, PASSWORD).unwrap());
        assert!(matches!(anna.call(&h, "another password"), Err(ConnectError::Handshake(HsError::BadPassword))));
        assert_eq!(h.events.lock().unwrap().iter().filter(|e| **e == trusted).count(), 1);

        // Taken back: a running session ends at once, the next call asks.
        let mut v = Viewer::new(anna.call(&h, PASSWORD).unwrap());
        v.until("a picture", |v| v.frames > 0);
        assert!(!h.state.trust_computer(&anna.key.public()), "whoever is connected must not hand out access");
        assert!(h.state.revoke_computer(&anna.key.public(), false));
        v.until("the end of the session", |v| v.closed.is_some());
        wait_for("the host is free", || h.state.active().is_none());
        let (result, question) = anna.call_and_ask(&h, PASSWORD, Say::No);
        assert!(declined(result) && question.lasting);
        assert!(h.state.revoke_computer(&anna.key.public(), true));
        assert!(book.list().is_empty());
    }

    #[test]
    fn the_name_is_no_proof_and_old_programs_are_asked_about_as_before() {
        let h = careful_host();
        keep_book(&h);
        leave(&h, Pc::new(1, "ANNA-PC").call_and_ask(&h, PASSWORD, Say::Always).0.unwrap());
        // The same name, another key.
        assert!(declined(Pc::new(2, "ANNA-PC").call_and_ask(&h, PASSWORD, Say::No).0));
        // A program from before the cards: "always" is not on offer, and is
        // no answer either.
        for (say, enters) in [(Say::Yes, true), (Say::Always, false)] {
            let h = careful_host();
            let (book, _) = keep_book(&h);
            let asked = reply(&h, say);
            let result = connect(&Target::Direct(h.addr), PASSWORD, &no_server());
            let question = asked.join().unwrap();
            assert_eq!((question.computer, question.lasting), (None, false));
            assert_eq!(result.is_ok(), enters);
            assert!(book.list().is_empty());
        }
        // A new program at a host that keeps no list.
        let h = careful_host();
        let (conn, question) = Pc::new(1, "ANNA-PC").call_and_ask(&h, PASSWORD, Say::Yes);
        leave(&h, conn.unwrap());
        assert_eq!(question.computer, None);
    }

    #[test]
    fn the_owner_can_say_always_later_from_the_list() {
        let h = careful_host();
        let (book, _) = keep_book(&h);
        let anna = Pc::new(1, "ANNA-PC");
        assert!(!h.state.trust_computer(&anna.key.public()), "it was never here");
        leave(&h, anna.call_and_ask(&h, PASSWORD, Say::Yes).0.unwrap());
        assert!(h.state.trust_computer(&anna.key.public()));
        leave(&h, anna.call(&h, PASSWORD).unwrap());
        assert!(book.list()[0].trusted);
    }

    #[test]
    fn always_goes_with_a_password_that_stays_the_same() {
        let h = careful_host();
        let (book, _) = keep_book(&h);
        let anna = Pc::new(1, "ANNA-PC");
        leave(&h, anna.call_and_ask(&h, PASSWORD, Say::Always).0.unwrap());
        // Back to one-time passwords: the owner is asked again, "always" is
        // not on offer, and not from the list either.
        h.state.set_permanent(None);
        assert!(!h.state.trust_computer(&anna.key.public()));
        let first = h.state.one_time();
        let (conn, question) = anna.call_and_ask(&h, &first, Say::Yes);
        assert!(!question.lasting);
        leave(&h, conn.unwrap());
        assert_ne!(h.state.one_time(), first);
        // With a new permanent password it comes in again, with that one only.
        assert!(book.list()[0].trusted);
        h.state.set_permanent(Some(Access::from_password("a new password")));
        assert!(matches!(anna.call(&h, PASSWORD), Err(ConnectError::Handshake(HsError::BadPassword))));
        leave(&h, anna.call(&h, "a new password").unwrap());
    }

    #[test]
    fn a_computer_is_noted_where_nobody_is_asked_and_not_when_it_is_refused() {
        let h = careful_host();
        let (book, _) = keep_book(&h);
        let (anna, boris) = (Pc::new(1, "ANNA-PC"), Pc::new(2, "BORIS-PC"));
        assert!(declined(boris.call_and_ask(&h, PASSWORD, Say::No).0));
        assert!(book.list().is_empty());
        h.state.ask_before.store(false, Ordering::SeqCst);
        leave(&h, anna.call(&h, PASSWORD).unwrap());
        assert_eq!(book.list().iter().map(|k| (k.name.as_str(), k.trusted)).collect::<Vec<_>>(), [("ANNA-PC", false)]);
    }

    #[test]
    fn whoever_comes_in_does_not_get_to_answer_always_for_another() {
        let h = careful_host();
        let (book, _) = keep_book(&h);
        let (anna, boris) = (Pc::new(1, "ANNA-PC"), Pc::new(2, "BORIS-PC"));
        leave(&h, anna.call_and_ask(&h, PASSWORD, Say::Always).0.unwrap());
        std::thread::scope(|scope| {
            let call = scope.spawn(|| boris.call(&h, PASSWORD));
            wait_for("the question about Boris", || h.state.question().is_some());
            let id = h.state.question().unwrap().id;
            let mut v = Viewer::new(anna.call(&h, PASSWORD).unwrap());
            v.until("a picture", |v| v.frames > 0);
            assert!(h.state.question().is_none(), "the question is gone before the viewer sees the screen");
            h.state.approve_device(id);
            assert!(declined(call.join().unwrap()));
        });
        assert_eq!(book.list().len(), 1);
    }

    #[test]
    fn taking_access_back_beats_a_call_that_is_under_way() {
        let h = careful_host();
        let (book, _) = keep_book(&h);
        let anna = Pc::new(1, "ANNA-PC");
        leave(&h, anna.call_and_ask(&h, PASSWORD, Say::Yes).0.unwrap());
        // The yes comes after the computer was struck off the list.
        std::thread::scope(|scope| {
            let call = scope.spawn(|| anna.call(&h, PASSWORD));
            wait_for("the question", || h.state.question().is_some());
            assert!(h.state.revoke_computer(&anna.key.public(), true));
            h.state.approve_device(h.state.question().unwrap().id);
            assert!(declined(call.join().unwrap()));
        });
        assert!(book.list().is_empty());
        no_session(&h);
    }

    fn no_session(h: &Host) {
        assert!(h.state.active().is_none() && h.state.question().is_none());
    }

    #[test]
    fn a_room_knows_no_computers() {
        use vitro_core::room::Room;
        let h = careful_host();
        let (book, _) = keep_book(&h);
        let anna = Pc::new(1, "ANNA-PC");
        leave(&h, anna.call_and_ask(&h, PASSWORD, Say::Always).0.unwrap());
        let room = Room::native("host");
        h.state.start_room(room.clone()).unwrap();
        assert!(matches!(anna.call(&h, PASSWORD), Err(ConnectError::Handshake(HsError::Version))));
        h.state.stop_room();
        assert!(h.state.visiting_room(true));
        assert!(!h.state.trust_computer(&anna.key.public()));
        assert!(matches!(anna.call(&h, PASSWORD), Err(ConnectError::Handshake(HsError::Busy))));
        assert!(h.state.visiting_room(false));
        leave(&h, anna.call(&h, PASSWORD).unwrap());
        assert_eq!(book.list().len(), 1);
    }

    /// All of a lasting access over the public network: one code, one
    /// password, one "always", and a restart of the host in between.
    #[cfg(feature = "internet")]
    #[test]
    #[ignore = "requires the public iroh test network"]
    fn internet_code_and_access_outlive_a_restart() {
        use vitro_core::internet::{Internet, Status};
        let password = vitro_core::code::strong_password();
        let h = host(&password);
        h.state.ask_before.store(true, Ordering::SeqCst);
        let (book, _) = keep_book(&h);
        let (anna, boris) = (Pc::new(1, "ANNA-PC"), Pc::new(2, "BORIS-PC"));
        let identity = vitro_core::crypto::random_bytes();
        let online = |region| {
            let internet = Internet::start(identity, region, h.state.clone(), h.platform.clone(), Arc::new(|| {}));
            internet.keep_code(true);
            let start = Instant::now();
            loop {
                if let Status::Ready(code) = internet.status() {
                    println!("code ready in {:?}", start.elapsed());
                    break (internet, code);
                }
                assert!(start.elapsed() < Duration::from_secs(35), "the host did not come online");
                std::thread::sleep(Duration::from_millis(20));
            }
        };

        let (internet, code) = online(None);
        let target = vitro_core::code::parse_target(&code).unwrap();
        let asked = reply(&h, Say::Always);
        leave(&h, anna.call_by(&target, &password).unwrap());
        assert_eq!(asked.join().unwrap().computer, Some(anna.card()));
        assert_eq!(internet.status(), Status::Ready(code.clone()), "the code outlives a session");
        let region = internet.connected_region();
        drop(internet);

        let (_internet, again) = online(region);
        assert_eq!(again, code);
        let start = Instant::now();
        leave(&h, anna.call_by(&target, &password).unwrap());
        println!("a whole visit without a question took {:?}", start.elapsed());
        // Nobody else gets in by the same code and password.
        let asked = reply(&h, Say::No);
        assert!(declined(boris.call_by(&target, &password)));
        assert_eq!(asked.join().unwrap().computer, Some(boris.card()));
        assert_eq!(book.list().len(), 1);
    }
}

mod rooms {
    use super::*;
    use std::collections::HashSet;
    use vitro_core::meeting::Remote;
    use vitro_core::room::{Command, Room};

    fn start(h: &Host) -> (Arc<Room>, String) {
        start_with_apps(h, |_| Arc::new(Shared::default()))
    }

    fn start_with_apps(h: &Host, app: impl Fn(bool) -> Arc<Shared> + Send + Sync + 'static) -> (Arc<Room>, String) {
        // Every opened app gets its own synthetic display/input pair. None
        // uses the fake desktop behind h.platform or starts a real browser.
        let dir = h.dir.join("room");
        let room = Room::new(
            "host",
            Arc::new(move |kind| {
                let s = app(kind);
                s.lock().unwrap().still = true;
                Ok(Arc::new(FakePlatform { s, waits: true, dir: dir.clone() }))
            }),
        );
        let password = h.state.start_room(room.clone()).unwrap();
        (room, password)
    }

    fn join(target: &Target, password: &str, name: &str) -> Result<Conn, ConnectError> {
        vitro_core::client::join_room(
            target,
            password,
            name,
            #[cfg(feature = "internet")]
            None,
        )
    }

    fn approve(h: &Host, target: &Target, password: &str, name: &str) -> Conn {
        // A fresh Internet endpoint can take longer to dial than a loopback call.
        std::thread::scope(|scope| {
            let call = scope.spawn(|| join(target, password, name));
            let start = Instant::now();
            let expected = format!("room:{name}");
            let prompt = loop {
                if let Some((id, from)) = h.state.pending_ask() {
                    h.state.answer_ask(id, from == expected);
                    break Some(from);
                }
                if call.is_finished() || start.elapsed() >= Duration::from_secs(25) {
                    break None;
                }
                std::thread::sleep(Duration::from_millis(5));
            };
            let conn = call.join().unwrap().expect("room login");
            assert_eq!(prompt, Some(expected));
            conn
        })
    }

    #[test]
    fn rooms_and_desktop_calls_require_separate_credentials_and_purposes() {
        let h = host("desktop-only");
        let target = Target::Direct(h.addr);
        assert!(matches!(join(&target, "desktop-only", "guest"), Err(ConnectError::Handshake(HsError::Version))));
        let (room, password) = start(&h);
        assert!(matches!(connect(&target, &password, &no_server()), Err(ConnectError::Handshake(HsError::Version))));
        assert!(matches!(vitro_core::client::offer_screen(&target, &password), Err(ConnectError::Handshake(HsError::Version))));
        assert!(matches!(join(&target, "desktop-only", "guest"), Err(ConnectError::Handshake(HsError::BadPassword))));
        assert!(h.state.pending_ask().is_none());
        let deny = answer_next(&h.state, false);
        assert!(matches!(join(&target, &password, "guest"), Err(ConnectError::Handshake(HsError::Declined))));
        assert_eq!(deny.join().unwrap(), "room:guest");
        assert_eq!(room.snapshot(room.owner()).unwrap().people.len(), 1);
        h.state.stop_room();
        let _ = start(&h);
        assert!(matches!(join(&target, &password, "guest"), Err(ConnectError::Handshake(HsError::BadPassword))));
        h.state.stop_room();
        no_desktop(&h);
    }

    #[test]
    fn stopping_a_room_revokes_pending_approval() {
        let h = host("desktop-only");
        let (room, password) = start(&h);
        let target = Target::Direct(h.addr);
        let call = std::thread::spawn(move || join(&target, &password, "pending"));
        wait_for("pending room approval", || h.state.pending_ask().is_some());
        let (id, name) = h.state.pending_ask().unwrap();
        assert_eq!(name, "room:pending");
        assert_eq!(room.snapshot(room.owner()).unwrap().people.len(), 1);
        h.state.stop_room();
        h.state.answer_ask(id, true);
        assert!(matches!(call.join().unwrap(), Err(ConnectError::Handshake(HsError::Declined))));
        assert!(room.stopped() && h.state.pending_ask().is_none());
        no_desktop(&h);
    }

    fn lamp(guest: &Remote) -> Option<bool> {
        guest.frame(guest.snapshot()?.revision).as_deref().map(lit)
    }

    fn lit(picture: &vitro_core::room::Picture) -> bool {
        assert_eq!((picture.width, picture.height), (W, H));
        let p = (LAMP_AT.1 * W + LAMP_AT.0) * 4;
        // A switched-on lamp is blue, an inactive one is grey (BGRA).
        picture.data[p] > 180 && picture.data[p + 1] < 80
    }

    fn ghost_lamp(guest: &Remote) -> Option<bool> {
        guest.ghost_frame(guest.snapshot()?.revision).as_deref().map(lit)
    }

    #[test]
    fn private_program_selection_parking_and_revocation_over_tcp() {
        let h = host("desktop-only");
        let target = Target::Direct(h.addr);
        let room = Room::native("host");
        let password = h.state.start_room(room.clone()).unwrap();
        let guest = Remote::start(approve(&h, &target, &password, "guest"));
        let visitor = Remote::start(approve(&h, &target, &password, "visitor"));
        wait_for("program clients", || guest.snapshot().is_some() && visitor.snapshot().is_some());
        let id = guest.snapshot().unwrap().me;
        let launches = Arc::new(AtomicU32::new(0));
        let make = || -> vitro_core::room::ProgramFactory {
            let dir = h.dir.join("catalog-test");
            let launches = launches.clone();
            Arc::new(move || {
                // A new launch always starts with its lamp off. Only the
                // original parked process can restore the changed picture.
                launches.fetch_add(1, Ordering::SeqCst);
                let s = Arc::new(Shared::default());
                s.change(|w| w.still = true);
                let dir = dir.clone();
                let app: vitro_core::room::Factory = Arc::new(move |_| Ok(Arc::new(FakePlatform { s: s.clone(), waits: true, dir: dir.clone() })));
                app
            })
        };
        let first = room.allow_program(id, "Draft", make()).unwrap();
        let second = room.allow_program(id, "Viewer", make()).unwrap();
        wait_for("recipient sees two grants", || guest.snapshot().unwrap().programs.len() == 2);
        assert!(visitor.snapshot().unwrap().programs.is_empty());
        visitor.command(Command::UseProgram(first));
        visitor.command(Command::AllowControl(false));
        wait_for("foreign selection rejected", || !visitor.snapshot().unwrap().allow_control);
        assert_eq!(launches.load(Ordering::SeqCst), 0);
        guest.command(Command::UseProgram(first));
        wait_for("first app starts", || lamp(&guest) == Some(false));
        let original = guest.snapshot().unwrap().revision;
        guest.input(original, Msg::Key { code: LAMP_KEY, down: true });
        wait_for("private app changed", || lamp(&guest) == Some(true));
        guest.command(Command::Share(true));
        wait_for("visitor sees share", || visitor.snapshot().unwrap().people.iter().any(|p| p.id == id && p.shared));
        visitor.command(Command::Visit(id));
        wait_for("visitor sees only the selected app", || lamp(&visitor) == Some(true));
        assert!(visitor.snapshot().unwrap().programs.is_empty());
        let visit = visitor.snapshot().unwrap().revision;

        guest.command(Command::UseProgram(second));
        wait_for("second app starts privately", || {
            let s = guest.snapshot().unwrap();
            let v = visitor.snapshot().unwrap();
            s.window.as_deref() == Some("Viewer")
                && lamp(&guest) == Some(false)
                && s.programs.len() == 2
                && s.programs.iter().all(|p| p.running && p.active == (p.id == second))
                && v.viewing == v.me
                && lamp(&visitor).is_none()
        });
        assert!(guest.frame(original).is_none() && visitor.frame(visit).is_none());
        guest.command_at(original, Command::Close);
        guest.command(Command::UseProgram(first));
        wait_for("resumed app retained its lamp", || lamp(&guest) == Some(true));
        assert_eq!(launches.load(Ordering::SeqCst), 2);
        room.revoke_program(id, second);
        wait_for("parked grant removed", || guest.snapshot().unwrap().programs.len() == 1);
        assert_eq!(lamp(&guest), Some(true));
        room.revoke_program(id, first);
        wait_for("active app and stale pixels cleared", || {
            let s = guest.snapshot().unwrap();
            s.programs.is_empty() && s.app.is_none() && s.window.is_none() && lamp(&guest).is_none()
        });
        guest.command(Command::UseProgram(first));
        guest.command(Command::AllowControl(false));
        wait_for("revoked selection discarded", || !guest.snapshot().unwrap().allow_control);
        assert_eq!(launches.load(Ordering::SeqCst), 2);
        assert!(guest.snapshot().unwrap().app.is_none());
        h.state.stop_room();
        wait_for("catalog clients disconnected", || guest.closed() && visitor.closed());
        no_desktop(&h);
    }

    #[test]
    fn automatic_window_close_only_detaches_its_guest_over_tcp() {
        let h = host("desktop-only");
        let target = Target::Direct(h.addr);
        let room = Room::native("host");
        let password = h.state.start_room(room.clone()).unwrap();
        let guest = Remote::start(approve(&h, &target, &password, "guest"));
        let observer = Remote::start(approve(&h, &target, &password, "observer"));
        wait_for("both clients connected", || guest.snapshot().is_some() && observer.snapshot().is_some());
        let id = guest.snapshot().unwrap().me;
        let owner = room.owner();
        let factory = |lamp_on: bool| -> vitro_core::room::Factory {
            let s = Arc::new(Shared::default());
            s.change(|w| {
                w.still = true;
                w.lamp = lamp_on;
            });
            let dir = h.dir.join("fake-window");
            Arc::new(move |_| Ok(Arc::new(FakePlatform { s: s.clone(), waits: true, dir: dir.clone() })))
        };
        assert!(room.assign(owner, "Host window", factory(false)));
        assert!(room.assign_automatic(id, "Guest window", factory(true)));
        wait_for("automatic guest window over TCP", || {
            let s = guest.snapshot().unwrap();
            s.native && s.automatic && s.window.as_deref() == Some("Guest window") && lamp(&guest) == Some(true)
        });
        assert!(!observer.snapshot().unwrap().automatic);
        guest.command(Command::Share(true));
        wait_for("observer can visit", || observer.snapshot().unwrap().people.iter().any(|p| p.id == id && p.shared));
        observer.command(Command::Visit(id));
        wait_for("automatic flag follows the viewed window", || observer.snapshot().unwrap().automatic && lamp(&observer) == Some(true));

        // The following settings change confirms processing of Close on the same stream.
        observer.command(Command::Close);
        observer.command(Command::AllowControl(false));
        wait_for("observer close processed", || !observer.snapshot().unwrap().allow_control);
        assert_eq!(observer.snapshot().unwrap().viewing, id);
        assert_eq!(lamp(&guest), Some(true));
        let before = guest.snapshot().unwrap().revision;
        guest.command_at(before, Command::Close);
        wait_for("only the guest assignment withdrawn", || {
            let a = guest.snapshot().unwrap();
            let b = observer.snapshot().unwrap();
            !a.automatic
                && a.app.is_none()
                && a.window.is_none()
                && b.viewing == b.me
                && !b.automatic
                && a.people.iter().any(|p| p.id == id && !p.assigned && !p.shared)
                && a.people.iter().any(|p| p.id == owner && p.assigned)
        });
        assert!(guest.frame(before).is_none() && lamp(&observer).is_none());
        guest.command(Command::Open(false));
        guest.command(Command::Open(true));
        guest.command(Command::AllowControl(false));
        wait_for("still connected after close", || !guest.snapshot().unwrap().allow_control);
        let after = guest.snapshot().unwrap();
        assert!(after.app.is_none() && after.window.is_none() && !after.automatic && lamp(&guest).is_none());
        assert!(!guest.closed() && !observer.closed() && after.people.len() == 3);

        let host_view = room.snapshot(owner).unwrap();
        assert_eq!(host_view.window.as_deref(), Some("Host window"));
        assert!(!host_view.automatic);
        wait_for("host window ready", || room.frame(owner, host_view.revision).is_some_and(|f| !lit(&f)));
        room.input(owner, host_view.revision, Msg::Key { code: LAMP_KEY, down: true });
        wait_for("host still controls its own window", || room.frame(owner, host_view.revision).is_some_and(|f| lit(&f)));
        h.state.stop_room();
        wait_for("room stop disconnects both clients", || guest.closed() && observer.closed());
        no_desktop(&h);
    }

    #[test]
    fn native_assignments_consent_and_withdrawal_over_tcp() {
        let h = host("desktop-only");
        let target = Target::Direct(h.addr);
        let room = Room::native("host");
        let password = h.state.start_room(room.clone()).unwrap();
        let guest = Remote::start(approve(&h, &target, &password, "guest"));
        let other = Remote::start(approve(&h, &target, &password, "other"));
        wait_for("native room clients", || guest.snapshot().is_some() && other.snapshot().is_some());
        let source = guest.snapshot().unwrap().me;
        let visitor = other.snapshot().unwrap().me;

        // The following setting change acknowledges both preceding commands
        // on this ordered stream, without a timing-dependent negative check.
        guest.command(Command::Open(false));
        guest.command(Command::Open(true));
        guest.command(Command::AllowControl(false));
        wait_for("guest commands processed", || !guest.snapshot().unwrap().allow_control);
        let empty = guest.snapshot().unwrap();
        assert!(empty.native && empty.app.is_none() && empty.window.is_none() && lamp(&guest).is_none());
        assert!(empty.people.iter().all(|p| !p.assigned));
        guest.command(Command::AllowControl(true));
        wait_for("requests re-enabled", || guest.snapshot().unwrap().allow_control);

        let assign = |id, title: &str| {
            let world = Arc::new(Shared::default());
            world.lock().unwrap().still = true;
            let s = world.clone();
            let dir = h.dir.join("fake-window");
            assert!(room.assign(id, title, Arc::new(move |_| { Ok(Arc::new(FakePlatform { s: s.clone(), waits: true, dir: dir.clone() })) })));
            world
        };
        let first = assign(source, "Private draft");
        wait_for("host assignment visible to recipient", || {
            lamp(&guest) == Some(false) && other.snapshot().unwrap().people.iter().any(|p| p.id == source && p.assigned)
        });
        assert_eq!(guest.snapshot().unwrap().window.as_deref(), Some("Private draft"));
        let outside = other.snapshot().unwrap();
        assert!(outside.window.is_none() && lamp(&other).is_none());
        assert!(!serde_json::to_string(&outside).unwrap().contains("Private draft"));
        let second = assign(visitor, "Independent window");
        wait_for("second private window", || lamp(&other) == Some(false));
        guest.input(guest.snapshot().unwrap().revision, Msg::Key { code: LAMP_KEY, down: true });
        wait_for("guest window changed independently", || lamp(&guest) == Some(true));
        assert_eq!(lamp(&other), Some(false));

        guest.command(Command::Share(true));
        wait_for("shared window listed", || other.snapshot().unwrap().people.iter().any(|p| p.id == source && p.shared));
        assert_eq!(other.snapshot().unwrap().window.as_deref(), Some("Independent window"));
        other.command(Command::Visit(source));
        wait_for("visitor sees the shared window", || other.snapshot().unwrap().can_request && lamp(&other) == Some(true));
        assert_eq!(other.snapshot().unwrap().window.as_deref(), Some("Private draft"));
        other.command(Command::RequestControl);
        wait_for("explicit consent needed", || other.snapshot().unwrap().pending && guest.snapshot().unwrap().request == Some(visitor));
        let pending = other.snapshot().unwrap().revision;
        other.input(pending, Msg::Text { text: "before consent".into() });
        other.input(pending, Msg::Mouse { x: 700, y: 900 });
        wait_for("visitor may point before consent", || {
            guest.snapshot().unwrap().people.iter().any(|p| p.id == visitor && p.cursor == Some((700, 900)))
        });
        let send_text = |client: &Remote, world: &Shared, text: &str| {
            client.input(client.snapshot().unwrap().revision, Msg::Text { text: text.into() });
            wait_for("text reached the assigned window", || world.lock().unwrap().events.contains(&format!("text {text}")));
        };
        send_text(&guest, &first, "assignee");
        guest.command(Command::AnswerControl(visitor, true));
        wait_for("control transferred after approval", || {
            guest.snapshot().unwrap().controller == Some(visitor) && other.snapshot().unwrap().controller == Some(visitor)
        });
        let granted = other.snapshot().unwrap().revision;
        send_text(&other, &first, "approved visitor");

        room.unassign(source);
        wait_for("withdrawal clears both views", || {
            let a = guest.snapshot().unwrap();
            let b = other.snapshot().unwrap();
            a.window.is_none()
                && a.app.is_none()
                && a.controller.is_none()
                && lamp(&guest).is_none()
                && b.viewing == visitor
                && b.controller.is_none()
                && b.window.as_deref() == Some("Independent window")
                && lamp(&other) == Some(false)
                && b.people.iter().any(|p| p.id == source && !p.shared && !p.assigned)
        });
        assert!(other.frame(granted).is_none());
        other.input(granted, Msg::Text { text: "expired".into() });
        send_text(&other, &second, "back home");
        let texts = |world: &Shared| world.lock().unwrap().events.iter().filter(|e| e.starts_with("text ")).cloned().collect::<Vec<_>>();
        assert_eq!(texts(&first), ["text assignee", "text approved visitor"]);
        assert_eq!(texts(&second), ["text back home"]);
        h.state.stop_room();
        wait_for("native clients disconnected", || guest.closed() && other.closed());
        no_desktop(&h);
    }

    #[test]
    fn overlay_is_read_only_and_control_requires_exclusive_approval_over_tcp() {
        let h = host("desktop-only");
        let target = Target::Direct(h.addr);
        let apps = [Arc::new(Shared::default()), Arc::new(Shared::default())];
        let worlds = apps.clone();
        let (room, password) = start_with_apps(&h, move |kind| worlds[kind as usize].clone());
        let owner = Remote::start(approve(&h, &target, &password, "owner"));
        let visitor = Remote::start(approve(&h, &target, &password, "visitor"));
        wait_for("both members joined", || owner.snapshot().is_some() && visitor.snapshot().is_some());
        let source = owner.snapshot().unwrap().me;
        let guest = visitor.snapshot().unwrap().me;
        owner.command(Command::Open(true));
        visitor.command(Command::Open(false));
        wait_for("independent apps", || lamp(&owner) == Some(false) && lamp(&visitor) == Some(false));

        owner.input(owner.snapshot().unwrap().revision, Msg::Key { code: LAMP_KEY, down: true });
        wait_for("source light on", || lamp(&owner) == Some(true));
        owner.command(Command::Share(true));
        let shared = || visitor.snapshot().unwrap().people.iter().any(|p| p.id == source && p.shared);
        wait_for("source shared", shared);
        visitor.command(Command::Ghost(Some(source)));
        wait_for("different main and overlay frames", || lamp(&visitor) == Some(false) && ghost_lamp(&visitor) == Some(true));
        let overlay = visitor.snapshot().unwrap();
        assert_eq!((overlay.viewing, overlay.ghost, overlay.can_request), (guest, Some(source), false));
        visitor.input(overlay.revision, Msg::Key { code: LAMP_KEY, down: true });
        wait_for("primary changes under overlay", || lamp(&visitor) == Some(true));
        owner.input(owner.snapshot().unwrap().revision, Msg::Key { code: LAMP_KEY, down: true });
        wait_for("overlay updates independently", || lamp(&owner) == Some(false) && ghost_lamp(&visitor) == Some(false));
        assert_eq!(lamp(&visitor), Some(true));
        visitor.command(Command::Ghost(None));
        wait_for("viewer hides the overlay", || visitor.snapshot().unwrap().ghost.is_none() && lamp(&visitor) == Some(true));
        assert!(visitor.ghost_frame(overlay.revision).is_none() && ghost_lamp(&visitor).is_none());
        visitor.command(Command::Ghost(Some(source)));
        wait_for("overlay is live after changing revisions", || ghost_lamp(&visitor) == Some(false));
        let previous = visitor.snapshot().unwrap().revision;
        owner.command(Command::Share(false));
        wait_for("withdrawal clears the overlay", || {
            !shared()
                && !owner.snapshot().unwrap().people.iter().any(|p| p.id == source && p.shared)
                && visitor.snapshot().unwrap().ghost.is_none()
                && lamp(&visitor) == Some(true)
        });
        assert!(visitor.ghost_frame(previous).is_none() && ghost_lamp(&visitor).is_none());
        owner.command(Command::Share(true));
        wait_for("source shared again", shared);
        visitor.command(Command::Visit(source));
        wait_for("visiting the source", || visitor.snapshot().unwrap().viewing == source && lamp(&visitor) == Some(false));
        assert!(ghost_lamp(&visitor).is_none());

        owner.command(Command::AllowControl(false));
        wait_for("requests disabled", || !owner.snapshot().unwrap().allow_control && !visitor.snapshot().unwrap().can_request);
        owner.command(Command::AllowControl(true));
        wait_for("requests enabled", || visitor.snapshot().unwrap().can_request);
        let before = owner.snapshot().unwrap().revision;
        visitor.command(Command::RequestControl);
        wait_for("request awaiting consent", || visitor.snapshot().unwrap().pending && owner.snapshot().unwrap().request == Some(guest));
        assert!(owner.snapshot().unwrap().controller.is_none());

        // Use ordered pointer messages as a barrier: once the other member
        // sees a cursor, the server has processed the preceding text packet.
        let blocked = |caller: &Remote, observer: &Remote, x| {
            let s = caller.snapshot().unwrap();
            caller.input(s.revision, Msg::Text { text: "blocked".into() });
            caller.input(s.revision, Msg::Mouse { x, y: 750 });
            wait_for("cursor without app input", || observer.snapshot().unwrap().people.iter().any(|p| p.id == s.me && p.cursor == Some((x, 750))));
        };
        let type_text = |caller: &Remote, text: &str| {
            caller.input(caller.snapshot().unwrap().revision, Msg::Text { text: text.into() });
            wait_for("text reached the source", || apps[1].lock().unwrap().events.contains(&format!("text {text}")));
        };
        blocked(&visitor, &owner, 1000);
        owner.command_at(before, Command::AnswerControl(guest, true));
        type_text(&owner, "before consent");
        assert_eq!(owner.snapshot().unwrap().request, Some(guest));
        owner.command(Command::AnswerControl(guest, true));
        wait_for("only the visitor controls the app", || {
            owner.snapshot().unwrap().controller == Some(guest) && visitor.snapshot().unwrap().controller == Some(guest)
        });
        let granted = visitor.snapshot().unwrap().revision;
        blocked(&owner, &visitor, 2000);
        type_text(&visitor, "approved");
        owner.command(Command::ReleaseControl);
        wait_for("owner regained control", || owner.snapshot().unwrap().controller.is_none() && visitor.snapshot().unwrap().controller.is_none());
        visitor.input(granted, Msg::Text { text: "stale".into() });
        blocked(&visitor, &owner, 3000);
        type_text(&owner, "after release");
        let texts = |app: &Shared| app.lock().unwrap().events.iter().filter(|e| e.starts_with("text ")).cloned().collect::<Vec<_>>();
        assert_eq!(texts(&apps[1]), ["text before consent", "text approved", "text after release"]);
        assert!(texts(&apps[0]).is_empty());
        h.state.stop_room();
        wait_for("both guests disconnected", || owner.closed() && visitor.closed());
        assert!(room.stopped());
        no_desktop(&h);
    }

    fn check_shared_space(room: &Room, owner: &Remote, visitor: &Remote) {
        let owner_id = owner.snapshot().unwrap().me;
        owner.input(owner.snapshot().unwrap().revision, Msg::Key { code: LAMP_KEY, down: true });
        wait_for("owner's app changes independently", || lamp(owner) == Some(true));
        assert_eq!(lamp(visitor), Some(false));
        owner.command(Command::Share(true));
        wait_for("guest shares a space", || visitor.snapshot().unwrap().people.iter().any(|p| p.id == owner_id && p.shared));
        visitor.command(Command::Visit(owner_id));
        wait_for("another guest sees the shared app", || visitor.snapshot().unwrap().viewing == owner_id && lamp(visitor) == Some(true));
        let visit = visitor.snapshot().unwrap();
        visitor.input(visit.revision, Msg::Mouse { x: 1200, y: 3400 });
        owner.input(owner.snapshot().unwrap().revision, Msg::Mouse { x: 500, y: 600 });
        wait_for("each sees the other's cursor", || {
            owner.snapshot().unwrap().people.iter().any(|p| p.id == visit.me && p.cursor == Some((1200, 3400)))
                && visitor.snapshot().unwrap().people.iter().any(|p| p.id == owner_id && p.cursor == Some((500, 600)))
        });
        assert!(room.snapshot(room.owner()).unwrap().people.iter().all(|p| p.cursor.is_none()));
        visitor.command(Command::Minimize(true));
        wait_for("only the visitor minimizes", || {
            visitor.snapshot().unwrap().minimized && owner.snapshot().unwrap().people.iter().all(|p| p.id != visit.me || p.cursor.is_none())
        });
        assert!(!owner.snapshot().unwrap().minimized);
        assert_eq!(lamp(visitor), None);
        assert_eq!(lamp(owner), Some(true));
    }

    // Keep every admitted connection live. In particular, six callers sharing
    // the same address bucket must not consume six pending handshake slots.
    fn six_guests(h: &Host, room: &Room, target: &Target, password: &str) {
        let mut guests: Vec<_> = (1..=6).map(|i| Remote::start(approve(h, target, password, &format!("guest{i}")))).collect();
        let roster = room.snapshot(room.owner()).unwrap().people;
        assert_eq!(roster.len(), 7);
        assert_eq!(roster.iter().map(|p| p.color).collect::<HashSet<_>>().len(), 7);
        assert!(roster.iter().all(|p| p.id == p.viewing && !p.shared));
        wait_for("all six guests see the full roster", || guests.iter().all(|g| !g.closed() && g.snapshot().is_some_and(|s| s.people == roster)));
        for (i, guest) in guests.iter().enumerate() {
            let me = guest.snapshot().unwrap().me;
            let person = roster.iter().find(|p| p.id == me).unwrap();
            assert_eq!(person.name, format!("guest{}", i + 1));
        }
        assert!(matches!(join(target, password, "guest7"), Err(ConnectError::Handshake(HsError::Busy))));
        assert!(h.state.pending_ask().is_none());
        no_desktop(h);

        for guest in &guests {
            guest.command(Command::Open(true));
        }
        wait_for("six separate app frames", || guests.iter().all(|guest| lamp(guest) == Some(false)));
        let removed = guests.remove(2);
        let old_id = removed.snapshot().unwrap().me;
        check_shared_space(room, &removed, &guests[0]);
        room.remove(old_id);
        wait_for("only the evicted guest disconnects and visitors return home", || {
            removed.closed() && guests.iter().all(|g| !g.closed() && g.snapshot().is_some_and(|s| s.people.len() == 6 && s.viewing == s.me))
        });
        wait_for("visitor returns to the unchanged app", || lamp(&guests[0]) == Some(false));
        let replacement = Remote::start(approve(h, target, password, "guest3"));
        wait_for("rejoined guest gets a new private space", || {
            replacement.snapshot().is_some_and(|s| s.me != old_id && s.people.iter().any(|p| p.id == s.me && p.name == "guest3" && !p.shared))
        });
        guests.push(replacement);
        wait_for("six guests connected again", || guests.iter().all(|g| !g.closed() && g.snapshot().is_some_and(|s| s.people.len() == 7)));
        h.state.stop_room();
        wait_for("every remaining guest disconnected", || guests.iter().all(|g| g.closed()));
        assert!(room.stopped() && h.state.room().is_none());
        no_desktop(h);
    }

    /// Time from a key press of a guest to the changed picture of its room
    /// window, in milliseconds: (median, worst) of forty presses at odd moments.
    fn room_key_to_picture() -> (f64, f64) {
        let h = host("desktop-only");
        let target = Target::Direct(h.addr);
        let (_room, password) = start(&h);
        let guest = Remote::start(approve(&h, &target, &password, "guest"));
        wait_for("guest joined", || guest.snapshot().is_some());
        guest.command(Command::Open(true));
        wait_for("the app shows", || lamp(&guest) == Some(false));
        std::thread::sleep(Duration::from_millis(300));
        let mut times = Vec::new();
        for i in 0..40u64 {
            // Not in step with any clock of the host.
            std::thread::sleep(Duration::from_micros(41_000 + i * 7919 % 37_000));
            let revision = guest.snapshot().unwrap().revision;
            let lit = lamp(&guest).unwrap();
            let t = Instant::now();
            guest.input(revision, Msg::Key { code: LAMP_KEY, down: true });
            while lamp(&guest) != Some(!lit) {
                assert!(t.elapsed() < Duration::from_secs(5), "the lamp did not change");
                std::thread::sleep(Duration::from_micros(200));
            }
            times.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        times.sort_by(|a, b| a.total_cmp(b));
        (times[times.len() / 2], times[times.len() - 1])
    }

    #[test]
    fn a_key_press_shows_on_the_room_picture_without_waiting_for_a_clock() {
        let (median, worst) = room_key_to_picture();
        println!("room: key to picture {median:.1} ms (worst {worst:.1} ms)");
        assert!(median < 12.0, "a key press took {median:.1} ms to show in the room");
    }

    /// Pictures a second that a guest gets of a window that keeps moving.
    fn room_moving_rate(fps: u32, delay: Duration) -> f64 {
        vitro_core::room::set_frame_rate(fps);
        let h = host("desktop-only");
        let target = Target::Direct(if delay.is_zero() { h.addr } else { far_away(h.addr, delay) });
        let app = Arc::new(Shared::default());
        let opened = app.clone();
        let (_room, password) = start_with_apps(&h, move |_| opened.clone());
        let (tell, told) = mpsc::channel();
        let guest = Remote::start_with(
            approve(&h, &target, &password, "guest"),
            Arc::new(move || {
                let _ = tell.send(());
            }),
        );
        wait_for("guest joined", || guest.snapshot().is_some());
        guest.command(Command::Open(true));
        wait_for("the app shows", || lamp(&guest) == Some(false));
        // Something in the window moves all the time, faster than any frame rate.
        let done = Arc::new(AtomicBool::new(false));
        let (world, over) = (app.clone(), done.clone());
        let mover = std::thread::spawn(move || {
            while !over.load(Ordering::SeqCst) {
                world.change(|w| w.pointer.0 = w.pointer.0.wrapping_add(331));
                std::thread::sleep(Duration::from_millis(2));
            }
        });
        let revision = guest.snapshot().unwrap().revision;
        let mut shown = 0;
        let mut count = |time: Duration| {
            let (t, mut pictures) = (Instant::now(), 0u32);
            while t.elapsed() < time {
                let _ = told.recv_timeout(Duration::from_millis(2));
                let seq = guest.frame(revision).map_or(shown, |p| p.seq);
                if seq != shown {
                    shown = seq;
                    pictures += 1;
                }
            }
            pictures as f64 / t.elapsed().as_secs_f64()
        };
        count(Duration::from_millis(300));
        let rate = count(Duration::from_millis(1500));
        done.store(true, Ordering::SeqCst);
        mover.join().unwrap();
        assert!(!guest.closed());
        rate
    }

    #[test]
    fn a_moving_room_window_comes_at_the_chosen_rate() {
        for fps in [30u32, 60, 120] {
            let rate = room_moving_rate(fps, Duration::ZERO);
            println!("room: {fps} a second chosen, {rate:.1} came");
            assert!(rate > fps as f64 * 0.9 && rate < fps as f64 * 1.05, "{fps} a second chosen for the room: {rate:.1} came");
        }
        // 25 ms there and 25 ms back: two pictures on the way at a time
        // would make 40 a second of it.
        for fps in [60u32, 120] {
            let rate = room_moving_rate(fps, Duration::from_millis(25));
            println!("room: {fps} a second chosen over a way of 50 ms there and back, {rate:.1} came");
            assert!(rate > fps as f64 * 0.85 && rate < fps as f64 * 1.05, "{fps} a second for the room over a long way: {rate:.1} came");
        }
        vitro_core::room::set_frame_rate(60);
    }

    #[test]
    fn a_guest_drops_files_on_its_window_and_the_program_gets_them() {
        use vitro_core::meeting::Sent;
        let h = host("desktop-only");
        let target = Target::Direct(h.addr);
        let app = Arc::new(Shared::default());
        let opened = app.clone();
        let (_room, password) = start_with_apps(&h, move |_| opened.clone());
        let guest = Remote::start(approve(&h, &target, &password, "guest"));
        wait_for("guest joined", || guest.snapshot().is_some());
        guest.command(Command::Open(true));
        wait_for("the app shows", || lamp(&guest) == Some(false));
        wait_for("the host says that it takes files", || guest.takes_files());
        let revision = guest.snapshot().unwrap().revision;

        // Three files of this computer: a small one, one of many pieces and an empty one.
        let mine = temp_dir("guest-files");
        std::fs::create_dir_all(&mine).unwrap();
        let files = [("заметки.txt", "привет".as_bytes().to_vec()), ("big.bin", pattern(300_000, 7)), ("empty.dat", Vec::new())];
        let paths: Vec<PathBuf> = files
            .iter()
            .map(|(name, data)| {
                let path = mine.join(name);
                std::fs::write(&path, data).unwrap();
                path
            })
            .collect();
        let all = |guest: &Remote, state: Sent, count: usize| {
            let list = guest.sending();
            list.len() == count && list.iter().all(|f| f.state == state)
        };

        // The program takes dropped files: it gets all three at once, at
        // the place of the drop, and each is whole.
        app.lock().unwrap().takes_drops = true;
        assert!(guest.send_files(revision, (1000, 2000), paths.clone()));
        wait_for("the program was given the files", || all(&guest, Sent::Given, 3));
        let inbox = h.dir.join("inbox");
        {
            let w = app.lock().unwrap();
            assert_eq!(w.drops.len(), 1, "one drop for the three files");
            assert_eq!(w.drops[0].0, (1000, 2000));
            let names = |list: &[(String, Vec<u8>)]| list.iter().map(|(name, data)| (name.clone(), data.len())).collect::<Vec<_>>();
            let sent: Vec<(String, Vec<u8>)> = files.iter().map(|(name, data)| (name.to_string(), data.clone())).collect();
            assert_eq!(names(&w.drops[0].1), names(&sent));
            assert!(w.drops[0].1 == sent, "the program reads other bytes than were sent");
        }
        for (sent, (name, data)) in guest.sending().iter().zip(&files) {
            assert_eq!((sent.name.as_str(), sent.size, sent.have), (*name, data.len() as u64, data.len() as u64));
            assert_eq!(PathBuf::from(&sent.place), inbox.join(name), "the guest is told where the file lies");
            assert!(&std::fs::read(&sent.place).unwrap() == data, "{name} lies changed in the folder");
        }
        // The person at the host finds each file in the journal.
        let arrived: Vec<String> = h
            .events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                HostEvent::File { name, taken: false } => Some(name.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(arrived, ["заметки.txt", "big.bin", "empty.dat"]);

        // A program that does not take dropped files: the file is kept in
        // the folder, under a name that is free, and the guest is told so.
        guest.forget_sent();
        app.lock().unwrap().takes_drops = false;
        assert!(guest.send_files(revision, (5, 6), vec![paths[0].clone()]));
        wait_for("the file is kept", || all(&guest, Sent::Kept, 1));
        assert_eq!(PathBuf::from(&guest.sending()[0].place), inbox.join("заметки (2).txt"));
        assert_eq!(app.lock().unwrap().drops.len(), 2, "the program was asked and did not take it");

        // A drop on a view that is no longer shown reaches no program.
        guest.forget_sent();
        app.lock().unwrap().takes_drops = true;
        assert!(guest.send_files(revision + 1, (5, 6), vec![paths[2].clone()]));
        wait_for("the file is kept", || all(&guest, Sent::Kept, 1));
        assert_eq!(app.lock().unwrap().drops.len(), 2);

        // The person at the host switched files off: nothing is written.
        guest.forget_sent();
        h.world.lock().unwrap().files_off = true;
        let before = std::fs::read_dir(&inbox).unwrap().count();
        assert!(guest.send_files(revision, (5, 6), vec![paths[1].clone(), paths[0].clone()]));
        wait_for("the files are refused", || all(&guest, Sent::Refused, 2));
        assert_eq!(std::fs::read_dir(&inbox).unwrap().count(), before);
        assert_eq!(app.lock().unwrap().drops.len(), 2);

        // A file that is not there fails alone; the one after it arrives.
        guest.forget_sent();
        h.world.lock().unwrap().files_off = false;
        assert!(guest.send_files(revision, (7, 8), vec![mine.join("gone.txt"), paths[0].clone()]));
        wait_for("one failed and one was given", || {
            let list = guest.sending();
            list.len() == 2 && list[0].state == Sent::Failed && list[1].state == Sent::Given
        });
        assert_eq!(app.lock().unwrap().drops.last().unwrap().1.len(), 1);
        // The same when it is the last file of the drop that is not there:
        // the first one still goes to the program, and at this drop's place.
        guest.forget_sent();
        assert!(guest.send_files(revision, (9, 10), vec![paths[0].clone(), mine.join("gone.txt")]));
        wait_for("one was given and one failed", || {
            let list = guest.sending();
            list.len() == 2 && list[0].state == Sent::Given && list[1].state == Sent::Failed
        });
        {
            let w = app.lock().unwrap();
            let last = w.drops.last().unwrap();
            assert_eq!((last.0, last.1.len()), ((9, 10), 1));
        }
        // Two drops, one right after the other: the files do not mix.
        guest.forget_sent();
        let before = app.lock().unwrap().drops.len();
        assert!(guest.send_files(revision, (11, 12), vec![paths[1].clone(), paths[0].clone()]));
        assert!(guest.send_files(revision, (13, 14), vec![paths[2].clone()]));
        wait_for("both drops were given", || all(&guest, Sent::Given, 3));
        {
            let w = app.lock().unwrap();
            let places: Vec<((u16, u16), Vec<&str>)> =
                w.drops[before..].iter().map(|(at, files)| (*at, files.iter().map(|(name, _)| name.as_str()).collect())).collect();
            assert_eq!(places.len(), 2);
            assert_eq!(places[0].0, (11, 12));
            assert_eq!(places[0].1.len(), 2);
            // It is the third copy of this file in the folder.
            assert_eq!(places[1], ((13, 14), vec!["empty (3).dat"]));
        }
        // The mouse and the keyboard were not disturbed by any of it.
        assert!(!guest.closed());
        guest.input(revision, Msg::Key { code: LAMP_KEY, down: true });
        wait_for("the lamp is lit", || lamp(&guest) == Some(true));
        let _ = std::fs::remove_dir_all(&mine);
    }

    #[test]
    fn a_file_on_its_way_does_not_hold_up_the_keyboard() {
        use vitro_core::meeting::Sent;
        let h = host("desktop-only");
        // The guest is far away: 25 ms each way.
        let target = Target::Direct(far_away(h.addr, Duration::from_millis(25)));
        let app = Arc::new(Shared::default());
        let opened = app.clone();
        let (_room, password) = start_with_apps(&h, move |_| opened.clone());
        let guest = Remote::start(approve(&h, &target, &password, "guest"));
        wait_for("guest joined", || guest.snapshot().is_some());
        guest.command(Command::Open(true));
        wait_for("the app shows", || lamp(&guest) == Some(false));
        wait_for("the host says that it takes files", || guest.takes_files());
        let revision = guest.snapshot().unwrap().revision;
        // The longest of eight key presses, from the press to the changed picture.
        let presses = |guest: &Remote| {
            (0..8)
                .map(|_| {
                    let lit = lamp(guest);
                    let t = Instant::now();
                    guest.input(revision, Msg::Key { code: LAMP_KEY, down: true });
                    wait_for("the lamp changes", || lamp(guest) != lit);
                    t.elapsed().as_secs_f64() * 1000.0
                })
                .fold(0.0, f64::max)
        };
        let alone = presses(&guest);

        let mine = temp_dir("guest-big");
        let data = pattern(3_000_000, 3);
        let path = mine.join("big.bin");
        std::fs::write(&path, &data).unwrap();
        app.lock().unwrap().takes_drops = true;
        let started = Instant::now();
        assert!(guest.send_files(revision, (1, 1), vec![path]));
        wait_for("the file is on its way", || guest.sending()[0].have > 0);
        let with_file = presses(&guest);
        assert_eq!(guest.sending()[0].state, Sent::Running, "the presses were made while the file was on its way");
        wait_for("the file arrived", || guest.sending()[0].state == Sent::Given);
        let took = started.elapsed().as_secs_f64();
        assert!(std::fs::read(&guest.sending()[0].place).unwrap() == data, "the file arrived changed");
        eprintln!(
            "key to picture over a 50 ms round trip: {alone:.1} ms alone, {with_file:.1} ms with a file on its way ({:.2} MB/s)",
            data.len() as f64 / 1e6 / took
        );
        assert!(with_file < alone + 40.0, "a file held up the keyboard: {with_file:.1} ms instead of {alone:.1} ms");
        // The file is not slower than the way allows by much.
        assert!(took < 4.5, "3 MB took {took:.1} s");
        let _ = std::fs::remove_dir_all(&mine);
    }

    #[test]
    fn a_window_is_told_of_a_new_picture_and_gets_only_what_changed() {
        let h = host("desktop-only");
        let target = Target::Direct(h.addr);
        let (_room, password) = start(&h);
        let (tell, told) = mpsc::channel();
        let guest = Remote::start_with(
            approve(&h, &target, &password, "guest"),
            Arc::new(move || {
                let _ = tell.send(());
            }),
        );
        wait_for("guest joined", || guest.snapshot().is_some());
        guest.command(Command::Open(true));
        wait_for("the app shows", || lamp(&guest) == Some(false));
        // Let the sharpening of the still picture pass.
        std::thread::sleep(Duration::from_millis(900));
        let revision = guest.snapshot().unwrap().revision;
        // A window that shows nothing gets the whole picture.
        let first = guest.update(revision, None).unwrap();
        assert!(first.whole && first.parts.len() == 1 && (first.width, first.height) == (W, H));
        let mut screen = first.parts[0].rgba.clone();
        let mut shown = first.seq;
        assert!(guest.update(revision, Some(shown)).is_none());
        while told.try_recv().is_ok() {}

        guest.input(revision, Msg::Key { code: LAMP_KEY, down: true });
        let next = loop {
            told.recv_timeout(Duration::from_secs(5)).expect("no word of the new picture");
            if let Some(update) = guest.update(revision, Some(shown)) {
                break update;
            }
        };
        // The lamp is 40 by 40 pixels and lies in four tiles of 64 by 64.
        let area: usize = next.parts.iter().map(|p| p.width * p.height).sum();
        assert!(!next.whole && area > 0 && area <= 128 * 128, "{area} pixels came for the lamp");
        fn paste(update: vitro_core::meeting::Update, screen: &mut [u8]) -> u64 {
            assert!(!update.whole);
            for part in &update.parts {
                for (row, line) in part.rgba.chunks_exact(part.width * 4).enumerate() {
                    let at = ((part.y + row) * W + part.x) * 4;
                    screen[at..at + line.len()].copy_from_slice(line);
                }
            }
            update.seq
        }
        shown = paste(next, &mut screen);
        // The parts, laid over what the window had, give the picture as the
        // connection holds it (a later sharpening included).
        loop {
            let picture = guest.frame(revision).unwrap();
            match guest.update(revision, Some(shown)) {
                Some(update) => shown = paste(update, &mut screen),
                None if picture.seq == shown => {
                    let expected: Vec<u8> = picture.data.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0], 255]).collect();
                    assert!(screen == expected, "the window does not show the picture of the connection");
                    assert!(lit(&picture));
                    break;
                }
                None => {}
            }
        }
        // A window that lost its copy gets the whole picture again.
        assert!(guest.update(revision, None).unwrap().whole);
    }

    #[test]
    fn a_guest_gets_the_long_list_of_host_windows_and_keeps_it_over_tcp() {
        use vitro_core::room::MAX_WINDOWS;
        let h = host("desktop-only");
        let target = Target::Direct(h.addr);
        let room = Room::native("host");
        let password = h.state.start_room(room.clone()).unwrap();
        let guest = Remote::start(approve(&h, &target, &password, "guest"));
        wait_for("guest joined", || guest.snapshot().is_some());
        let id = guest.snapshot().unwrap().me;
        // The guest saw that the host is of this version and answered.
        wait_for("the guest said what it can do", || room.modern(id));
        let make = || -> vitro_core::room::ProgramFactory {
            let dir = h.dir.join("windows-test");
            Arc::new(move || {
                let s = Arc::new(Shared::default());
                s.change(|w| w.still = true);
                let dir = dir.clone();
                let app: vitro_core::room::Factory = Arc::new(move |_| Ok(Arc::new(FakePlatform { s: s.clone(), waits: true, dir: dir.clone() })));
                app
            })
        };
        let windows: Vec<u64> =
            (0..MAX_WINDOWS).map(|n| room.allow_window(id, &format!("Окно {n}: длинное название открытой вкладки"), make()).unwrap()).collect();
        wait_for("the whole list arrives", || guest.snapshot().unwrap().programs.len() == MAX_WINDOWS);
        assert!(guest.snapshot().unwrap().programs.iter().all(|p| p.window && !p.running));
        guest.command(Command::UseProgram(windows[3]));
        wait_for("the chosen window shows", || lamp(&guest) == Some(false));
        // The state changes many times. The list does not travel again, and
        // the guest still has all of it.
        let revision = guest.snapshot().unwrap().revision;
        for i in 0..20u16 {
            guest.input(revision, Msg::Mouse { x: i * 900, y: 700 });
            std::thread::sleep(Duration::from_millis(3));
        }
        guest.command(Command::Minimize(true));
        wait_for("minimized", || guest.snapshot().unwrap().minimized);
        guest.command(Command::Minimize(false));
        wait_for("the list is whole after many changes", || {
            let s = guest.snapshot().unwrap();
            !s.minimized && s.programs.len() == MAX_WINDOWS && s.programs.iter().filter(|p| p.active).map(|p| p.id).eq([windows[3]])
        });
        room.rename_program(id, windows[3], "Другая вкладка");
        wait_for("the new title arrives", || {
            let s = guest.snapshot().unwrap();
            s.window.as_deref() == Some("Другая вкладка") && s.programs.iter().any(|p| p.id == windows[3] && p.name == "Другая вкладка")
        });
        room.revoke_program(id, windows[0]);
        wait_for("a closed window leaves the list", || guest.snapshot().unwrap().programs.len() == MAX_WINDOWS - 1);
        assert!(!guest.closed());
        h.state.stop_room();
        wait_for("the guest is disconnected", || guest.closed());
    }

    #[test]
    fn six_guests_share_one_tcp_room() {
        let h = host("desktop-only");
        let (room, password) = start(&h);
        six_guests(&h, &room, &Target::Direct(h.addr), &password);
    }

    #[cfg(feature = "internet")]
    #[test]
    #[ignore = "requires the public iroh test network"]
    fn room_can_add_then_remove_internet_without_interrupting_tcp() {
        use vitro_core::internet::{Internet, Status};

        // Start with only the loopback TCP route. The shared app, input and
        // screen are synthetic, and both passwords are unique to this run.
        let h = host(&vitro_core::code::strong_password());
        let (room, password) = start(&h);
        let local = Remote::start(approve(&h, &Target::Direct(h.addr), &password, "local"));
        wait_for("first local guest", || local.snapshot().is_some());
        let local_id = local.snapshot().unwrap().me;
        local.command(Command::Open(true));
        wait_for("local app before enabling Internet", || lamp(&local) == Some(false));
        local.command(Command::Share(true));
        wait_for("local sharing enabled", || room.snapshot(room.owner()).unwrap().people.iter().any(|p| p.id == local_id && p.shared));

        let internet = Internet::start_room(None, h.state.clone(), h.platform.clone(), Arc::new(|| {}));
        let started = Instant::now();
        let code = loop {
            if let Status::Ready(code) = internet.status() {
                break code;
            }
            assert!(started.elapsed() < Duration::from_secs(35), "temporary room did not come online");
            std::thread::sleep(Duration::from_millis(20));
        };
        let target = vitro_core::code::parse_target(&code).unwrap();
        assert!(matches!(target, Target::Internet(_)));
        assert!(matches!(connect(&target, &password, &no_server()), Err(ConnectError::Handshake(HsError::Version))));
        assert!(h.state.pending_ask().is_none());
        no_desktop(&h);

        let remote = Remote::start(approve(&h, &target, &password, "remote"));
        let roster = room.snapshot(room.owner()).unwrap().people;
        assert_eq!(roster.len(), 3);
        wait_for("both routes share one roster", || {
            [&local, &remote].iter().all(|g| !g.closed() && g.snapshot().is_some_and(|s| s.people == roster))
        });
        remote.command(Command::Visit(local_id));
        wait_for("Internet guest sees the app shared over TCP", || {
            remote.snapshot().is_some_and(|s| s.viewing == local_id) && lamp(&remote) == Some(false)
        });
        local.input(local.snapshot().unwrap().revision, Msg::Key { code: LAMP_KEY, down: true });
        wait_for("same updated frame over both transports", || lamp(&local) == Some(true) && lamp(&remote) == Some(true));

        // Stop accepting new Internet guests without closing the room or
        // restarting its original TCP member's app.
        drop(internet);
        assert!(Arc::ptr_eq(&h.state.room().unwrap(), &room));
        let same = local.snapshot().unwrap();
        assert_eq!(same.me, local_id);
        local.input(same.revision, Msg::Key { code: LAMP_KEY, down: true });
        wait_for("TCP input still works without the Internet listener", || !local.closed() && lamp(&local) == Some(false));
        h.state.stop_room();
        wait_for("closing the room disconnects both transports", || local.closed() && remote.closed());
        no_desktop(&h);
    }

    #[cfg(feature = "internet")]
    #[test]
    #[ignore = "requires the public iroh test network"]
    fn six_guests_share_one_internet_number() {
        use vitro_core::internet::{Internet, Status};
        let h = host("desktop-only");
        h.state.set_permanent(None);
        let (room, password) = start(&h);
        let internet = Internet::start(vitro_core::crypto::random_bytes(), None, h.state.clone(), h.platform.clone(), Arc::new(|| {}));
        let started = Instant::now();
        let code = loop {
            match internet.status() {
                Status::Ready(code) => break code,
                Status::Waiting if started.elapsed() < Duration::from_secs(25) => std::thread::sleep(Duration::from_millis(20)),
                _ => panic!("room did not come online"),
            }
        };
        let target = vitro_core::code::parse_target(&code).unwrap();
        assert!(matches!(target, Target::Internet(_)));
        six_guests(&h, &room, &target, &password);
        assert!(internet.status() == Status::Ready(code));
    }
}

fn pattern(len: usize, seed: u8) -> Vec<u8> {
    (0..len).map(|i| (i as u8).wrapping_mul(31).wrapping_add((i >> 8) as u8).wrapping_add(seed)).collect()
}

#[test]
fn a_whole_session_picture_input_clipboard_goodbye() {
    let h = host("k7m2x9");
    let conn = connect(&Target::Direct(h.addr), "k7m2x9", &no_server()).expect("connect");
    let mut v = Viewer::new(conn);

    v.until("first picture", |v| v.size == (W, H) && v.frames >= 1);
    assert_eq!(v.host_name, "test-host");
    assert_eq!(v.pixel(200, 150), GREY);
    assert_eq!(v.features, FEAT_FILES | FEAT_AUDIO, "what the host can do is told before the first picture");
    wait_for("the host learns the viewer's name", || h.state.active().is_some_and(|a| a.peer == "test-viewer"));

    // Input arrives in order and shows up in the picture.
    v.session.send(Msg::Mouse { x: 32768, y: 32768 });
    v.session.send(Msg::Button { button: BTN_LEFT, down: true });
    v.session.send(Msg::Button { button: BTN_LEFT, down: false });
    v.session.send(Msg::Key { code: 0x41, down: true });
    v.session.send(Msg::Key { code: 0x41, down: false });
    v.session.send(Msg::Text { text: "привет".into() });
    v.session.send(Msg::Wheel { dx: 0, dy: -120 });
    let (cx, cy) = (32768 * (W - 8) / 65535 + 4, 32768 * (H - 8) / 65535 + 4);
    v.until("the red square under the pointer", |v| v.pixel(cx, cy) == [255, 0, 0]);
    let events = h.world.lock().unwrap().events.clone();
    assert_eq!(events, ["move 32768 32768", "button 0 true", "button 0 false", "key 65 true", "key 65 false", "text привет", "wheel 0 -120"]);

    // The picture keeps moving at a reasonable rate.
    let (f0, t0) = (v.frames, Instant::now());
    v.until("thirty more frames", |v| v.frames >= f0 + 30);
    assert!(t0.elapsed() < Duration::from_secs(3), "30 frames took {:?}", t0.elapsed());
    assert!(t0.elapsed() > Duration::from_millis(700), "30 frames at 30 a second took only {:?}", t0.elapsed());

    // Clipboard both ways.
    v.session.send(Msg::Clipboard { text: "to host".into() });
    wait_for("clipboard on the host", || h.world.lock().unwrap().clipboard == "to host");
    {
        let mut w = h.world.lock().unwrap();
        w.clipboard = "to viewer".into();
        w.clip_dirty = true;
    }
    v.until("clipboard on the viewer", |v| v.clipboard == ["to viewer"]);

    // Round trip time gets measured.
    wait_for("round trip time", || v.session.stats.rtt_us.load(Ordering::Relaxed) > 0);

    v.session.close();
    wait_for("the host notices the goodbye", || h.state.active().is_none());
    assert_eq!(h.world.lock().unwrap().events.last().map(String::as_str), Some("release"), "keys are released at the end");

    // What happened is on record for the person at the host.
    wait_for("the end of the session is on record", || h.events.lock().unwrap().len() == 2);
    let events = h.events.lock().unwrap().clone();
    assert_eq!(events[0], HostEvent::Started { peer: String::new(), from: "127.0.0.1".into(), via_server: false });
    assert!(matches!(&events[1], HostEvent::Ended { peer, from, via_server: false, .. } if peer == "test-viewer" && from == "127.0.0.1"));
}

#[test]
fn a_locked_screen_is_reported_and_the_session_lives_on() {
    let h = host("k7m2x9");
    h.world.lock().unwrap().locked = true;
    let conn = connect(&Target::Direct(h.addr), "k7m2x9", &no_server()).expect("connect");
    let mut v = Viewer::new(conn);

    // Nothing to show from the start: the viewer hears why instead of a picture.
    v.until("word that the screen is hidden", |v| v.hidden == [true]);
    assert_eq!((v.size, v.frames), ((0, 0), 0));

    h.world.lock().unwrap().locked = false;
    v.until("the picture once the screen is back", |v| v.hidden == [true, false] && v.size == (W, H) && v.frames >= 1);

    // Hidden again in the middle of a session: no new pictures, no goodbye.
    h.world.lock().unwrap().locked = true;
    v.until("word that the screen is hidden again", |v| v.hidden == [true, false, true]);
    std::thread::sleep(Duration::from_millis(150));
    v.pump();
    let frames = v.frames;
    std::thread::sleep(Duration::from_millis(250));
    v.pump();
    assert_eq!(v.frames, frames, "no pictures while the screen is hidden");
    assert!(v.closed.is_none() && h.state.active().is_some(), "the session goes on");

    h.world.lock().unwrap().locked = false;
    v.until("pictures again", |v| v.hidden.len() == 4 && v.frames > frames);
}

#[test]
fn wrong_passwords_are_counted_and_lock_the_door() {
    let h = host("right1");
    for _ in 0..5 {
        match connect(&Target::Direct(h.addr), "wrong1", &no_server()) {
            Err(ConnectError::Handshake(HsError::BadPassword)) => {}
            other => panic!("expected a wrong-password error, got {:?}", other.err()),
        }
    }
    wait_for("five failures counted", || {
        matches!(connect(&Target::Direct(h.addr), "right1", &no_server()), Err(ConnectError::Handshake(HsError::Locked)))
    });
    let wrong = HostEvent::WrongPassword { from: "127.0.0.1".into(), via_server: false };
    assert_eq!(*h.events.lock().unwrap(), vec![wrong; 5], "each wrong password is on record, and nothing else is");
    assert!(h.state.active().is_none());
}

#[test]
fn the_helper_of_the_service_takes_no_calls_from_its_own_computer() {
    let h = host("right1");
    h.state.refuse_own.store(true, Ordering::SeqCst);
    // The right password changes nothing: the call is not even heard out.
    match connect(&Target::Direct(h.addr), "right1", &no_server()) {
        Err(ConnectError::Handshake(_)) | Err(ConnectError::Unreachable(_)) => {}
        other => panic!("expected the call to be dropped, got {:?}", other.err()),
    }
    assert!(h.events.lock().unwrap().is_empty(), "a refused call leaves no session behind");
    h.state.refuse_own.store(false, Ordering::SeqCst);
    connect(&Target::Direct(h.addr), "right1", &no_server()).expect("without the rule the same call gets through");
}

#[test]
fn a_caller_that_says_nothing_is_dropped_and_counts_for_nothing() {
    use std::io::Read;
    let h = host("pw2345");
    // Two callers that connect and keep silent hold the two places their
    // address has; the third call is told to come later.
    let mut silent = std::net::TcpStream::connect(h.addr).unwrap();
    let _silent2 = std::net::TcpStream::connect(h.addr).unwrap();
    std::thread::sleep(Duration::from_millis(150));
    assert!(matches!(connect(&Target::Direct(h.addr), "pw2345", &no_server()), Err(ConnectError::Handshake(HsError::Busy))));
    // The host hangs up on them by itself, well before a minute has passed.
    silent.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    let t = Instant::now();
    let mut buf = [0u8; 16];
    assert!(matches!(silent.read(&mut buf), Ok(0) | Err(_)));
    assert!(t.elapsed() < Duration::from_secs(15), "the host waited {:?} for a silent caller", t.elapsed());
    // Then the door is open as before, and nothing was counted as a wrong password.
    let mut v = Viewer::new(connect(&Target::Direct(h.addr), "pw2345", &no_server()).expect("connect after the silent callers"));
    v.until("first picture", |v| v.frames >= 1);
    assert!(!h.events.lock().unwrap().iter().any(|e| matches!(e, HostEvent::WrongPassword { .. })));
}

#[test]
fn only_one_viewer_at_a_time_and_the_host_can_end_it() {
    let h = host("pw2345");
    let mut v = Viewer::new(connect(&Target::Direct(h.addr), "pw2345", &no_server()).unwrap());
    v.until("first picture", |v| v.frames >= 1);
    match connect(&Target::Direct(h.addr), "pw2345", &no_server()) {
        Err(ConnectError::Handshake(HsError::Busy)) => {}
        other => panic!("expected busy, got {:?}", other.err()),
    }
    h.state.stop_session();
    v.until("the viewer is told the host ended the session", |v| v.closed == Some(Some(BYE_HOST_STOPPED)));
    wait_for("the host is free again", || h.state.active().is_none());
    let mut again = Viewer::new(connect(&Target::Direct(h.addr), "pw2345", &no_server()).unwrap());
    again.until("a new session works", |v| v.frames >= 1);
}

/// Answers the next question about a caller on a thread of its own.
fn answer_next(state: &Arc<HostState>, allow: bool) -> std::thread::JoinHandle<String> {
    let st = state.clone();
    std::thread::spawn(move || {
        wait_for("the question appears", || st.pending_ask().is_some());
        let (id, from) = st.pending_ask().unwrap();
        st.answer_ask(id, allow);
        from
    })
}

#[test]
fn the_person_at_the_host_can_say_no_or_yes() {
    // A no: the caller is turned away, and that is on record.
    let h = host("pw2345");
    h.state.ask_before.store(true, Ordering::SeqCst);
    let answer = answer_next(&h.state, false);
    match connect(&Target::Direct(h.addr), "pw2345", &no_server()) {
        Err(ConnectError::Handshake(HsError::Declined)) => {}
        other => panic!("expected declined, got {:?}", other.err()),
    }
    assert_eq!(answer.join().unwrap(), "127.0.0.1", "the question says where the caller is");
    // Whoever was turned away cannot ask again at once: the answer stays no
    // and nobody at the host is bothered.
    match connect(&Target::Direct(h.addr), "pw2345", &no_server()) {
        Err(ConnectError::Handshake(HsError::Declined)) => {}
        other => panic!("expected declined again, got {:?}", other.err()),
    }
    assert!(h.state.pending_ask().is_none());
    let declined = HostEvent::Declined { from: "127.0.0.1".into(), via_server: false };
    assert_eq!(*h.events.lock().unwrap(), vec![declined; 2], "a no is on record, and not as a wrong password");
    assert!(h.state.active().is_none());

    // A yes lets the caller in.
    let h = host("pw2345");
    h.state.ask_before.store(true, Ordering::SeqCst);
    let answer = answer_next(&h.state, true);
    let mut v = Viewer::new(connect(&Target::Direct(h.addr), "pw2345", &no_server()).unwrap());
    v.until("picture after a yes", |v| v.frames >= 1);
    answer.join().unwrap();
    assert!(matches!(h.events.lock().unwrap()[0], HostEvent::Started { .. }));
}

#[test]
fn a_one_time_password_lets_in_once_and_a_permanent_one_replaces_it() {
    let world = Arc::new(Shared::default());
    let state = HostState::new("test-host".into(), Box::new(|| {}), Box::new(|_| {}), Box::new(|_| {}));
    let platform: Arc<dyn Platform> = Arc::new(FakePlatform { s: world, waits: false, dir: temp_dir("otp") });
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let std::net::SocketAddr::V4(addr) = listener.local_addr().unwrap() else { unreachable!() };
    let stop = Arc::new(AtomicBool::new(false));
    {
        let (s, p, st) = (state.clone(), platform.clone(), stop.clone());
        std::thread::spawn(move || run_listener(listener, s, p, st));
    }
    let try_with = |password: &str| match connect(&Target::Direct(addr), password, &no_server()) {
        Ok(conn) => {
            let mut v = Viewer::new(conn);
            v.until("first picture", |v| v.frames >= 1);
            v.session.close();
            wait_for("the session ends", || state.active().is_none());
            true
        }
        Err(ConnectError::Handshake(HsError::BadPassword)) => false,
        Err(e) => panic!("unexpected error: {e:?}"),
    };
    // The password on show after the one given has been used up.
    let after = |used: &str| {
        wait_for("a new password is on show", || state.one_time() != used);
        state.one_time()
    };
    let first = state.one_time();
    assert!(try_with(&first));
    // That session is over, and with it the password that opened it.
    let second = after(&first);
    assert!(!try_with(&first));
    assert!(try_with(&second));
    let third = after(&second);
    // A new one on request replaces it at once.
    state.new_one_time();
    let fourth = state.one_time();
    assert_ne!(third, fourth);
    assert!(!try_with(&third));
    // With a permanent password the one-time one is out of force, and the
    // permanent one stays what it is, session after session.
    state.set_permanent(Some(Access::from_password("a permanent one")));
    assert!(!try_with(&fourth));
    assert!(try_with("a permanent one"));
    assert!(try_with("a permanent one"));
    assert_eq!(state.one_time(), fourth);
    // Without it there is a one-time password again: a new one.
    state.set_permanent(None);
    let fifth = state.one_time();
    assert_ne!(fifth, fourth);
    assert!(!try_with(&fourth));
    assert!(!try_with("a permanent one"));
    assert!(try_with(&fifth));
    let sixth = after(&fifth);

    // A caller the person here turns away knew the password: it is replaced.
    state.ask_before.store(true, Ordering::SeqCst);
    let answer = answer_next(&state, false);
    assert!(matches!(connect(&Target::Direct(addr), &sixth, &no_server()), Err(ConnectError::Handshake(HsError::Declined))));
    answer.join().unwrap();
    let seventh = after(&sixth);
    state.ask_before.store(false, Ordering::SeqCst);
    assert!(!try_with(&sixth));
    assert!(try_with(&seventh));
    stop.store(true, Ordering::SeqCst);
}

/// A computer that lets the viewer in and then says whatever the test wants.
fn hostile_host(password: &'static str, say: impl FnOnce(&mut vitro_core::crypto::SecureWriter) + Send + 'static) -> std::net::SocketAddrV4 {
    use vitro_core::crypto::{host_handshake, Role};
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let std::net::SocketAddr::V4(addr) = listener.local_addr().unwrap() else { unreachable!() };
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let keys = host_handshake(&mut stream, &Access::from_password(password), &mut || true).unwrap();
        let mut conn = secure_tcp(stream, &keys, Role::Host).unwrap();
        let mut reader = conn.reader;
        // Whatever the viewer says is read and dropped.
        std::thread::spawn(move || while reader.recv().is_ok() {});
        say(&mut conn.writer);
        std::thread::sleep(Duration::from_secs(3));
    });
    addr
}

#[test]
fn a_host_cannot_fill_the_memory_of_the_viewer() {
    use vitro_core::codec::Encoder;
    let screen = |w: usize, h: usize| Msg::Screen { width: w as u32, height: h as u32, host_name: "hostile".into() };
    let whole = |w: usize, h: usize| Encoder::new().encode(&vec![7u8; w * h * 4], w, h, 80);

    // Far too much text, and a list of folders far too long, are passed
    // over; the session goes on and honest messages still arrive.
    let addr = hostile_host("pw2345", move |out| {
        out.send(&screen(64, 64).encode()).unwrap();
        out.send(&Msg::Clipboard { text: "x".repeat(1_000_001) }.encode()).unwrap();
        let entry = FsEntry { name: "n".repeat(600), path: "p".repeat(600), dir: false, size: 1 };
        out.send(&Msg::FsListing { path: "a".into(), parent: String::new(), ok: true, entries: vec![entry; 3700] }.encode()).unwrap();
        out.send(&Msg::Clipboard { text: "honest".into() }.encode()).unwrap();
        out.send(&Msg::Frame { id: 1, rects: whole(64, 64) }.encode()).unwrap();
    });
    let mut v = Viewer::new(connect(&Target::Direct(addr), "pw2345", &no_server()).unwrap());
    v.until("the honest picture", |v| v.frames >= 1);
    assert_eq!(v.clipboard, ["honest"]);
    assert!(v.listing.is_none() && v.closed.is_none());

    // The same piece of the screen sent again and again in one picture
    // would unpack to any amount of memory: the session ends instead.
    let addr = hostile_host("pw2345", move |out| {
        out.send(&screen(64, 64).encode()).unwrap();
        let once = whole(64, 64);
        let mut rects = Vec::new();
        for _ in 0..3 {
            rects.extend(once.iter().cloned());
        }
        out.send(&Msg::Frame { id: 1, rects }.encode()).unwrap();
    });
    let mut v = Viewer::new(connect(&Target::Direct(addr), "pw2345", &no_server()).unwrap());
    v.until("the session is given up", |v| v.closed.is_some());
    assert_eq!(v.frames, 0);

    // A file comes under the name the person chose and not much larger
    // than the list said, whatever the host calls it.
    let addr = hostile_host("pw2345", move |out| {
        out.send(&screen(64, 64).encode()).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        out.send(&Msg::FileOffer { id: 1, name: "run-me.exe".into(), size: 5 }.encode()).unwrap();
        out.send(&Msg::FileData { id: 1, data: b"hello".to_vec() }.encode()).unwrap();
        out.send(&Msg::FileEnd { id: 1, ok: true }.encode()).unwrap();
        out.send(&Msg::FileOffer { id: 2, name: "notes2.txt".into(), size: 1 << 40 }.encode()).unwrap();
        // And one nobody asked for.
        out.send(&Msg::FileOffer { id: 77, name: "surprise.exe".into(), size: 5 }.encode()).unwrap();
        out.send(&Msg::FileData { id: 77, data: b"hello".to_vec() }.encode()).unwrap();
        out.send(&Msg::FileEnd { id: 77, ok: true }.encode()).unwrap();
    });
    let mut v = Viewer::new(connect(&Target::Direct(addr), "pw2345", &no_server()).unwrap());
    let first = v.session.download("C:\\notes.txt".into(), "notes.txt".into(), 5);
    let second = v.session.download("C:\\notes2.txt".into(), "notes2.txt".into(), 5);
    assert_eq!((first, second), (1, 2));
    v.until("both downloads end", |v| [first, second].iter().all(|id| v.transfer(*id, false).state != TransferState::Running));
    assert_eq!(v.transfer(first, false).state, TransferState::Saved(v.dir.join("notes.txt").display().to_string()));
    assert_eq!(v.transfer(second, false).state, TransferState::Failed);
    std::thread::sleep(Duration::from_millis(200));
    let mut saved: Vec<String> = std::fs::read_dir(&v.dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
    saved.sort();
    assert_eq!(saved, ["notes.txt"], "nothing but the file that was asked for, under the name it was asked for");
}

#[test]
fn a_session_through_the_rendezvous_server() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let server_addr = listener.local_addr().unwrap().to_string();
    let server_stop = Arc::new(AtomicBool::new(false));
    {
        let stop = server_stop.clone();
        std::thread::spawn(move || serve(listener, ServerConfig { key: "srv-key".into(), max_connections: 64 }, stop, Arc::new(|_| {})));
    }
    let h = host("pw2345");
    let status = Arc::new(Mutex::new(RelayStatus::Connecting));
    {
        let (addr, st, p, stop, status) = (server_addr.clone(), h.state.clone(), h.platform.clone(), h.stop.clone(), status.clone());
        std::thread::spawn(move || run_relay(addr, "srv-key".into(), "123456789".into(), [9; 16], st, p, stop, status));
    }
    wait_for("the host registers", || *status.lock().unwrap() == RelayStatus::Online);

    let server = ServerSettings { addr: server_addr.clone(), key: "srv-key".into() };
    let id = Target::Id("123456789".into());
    assert!(matches!(connect(&id, "pw2345", &no_server()), Err(ConnectError::NoServer)));
    assert!(matches!(connect(&Target::Id("987654321".into()), "pw2345", &server), Err(ConnectError::Relay(RelayError::NotFound))));
    let bad_key = ServerSettings { addr: server_addr.clone(), key: "nope".into() };
    assert!(matches!(connect(&id, "pw2345", &bad_key), Err(ConnectError::Relay(RelayError::Denied))));
    assert!(matches!(connect(&id, "wrong1", &server), Err(ConnectError::Handshake(HsError::BadPassword))));

    let mut v = Viewer::new(connect(&id, "pw2345", &server).expect("connect through the server"));
    v.until("picture through the server", |v| v.frames >= 5);
    v.session.send(Msg::Key { code: 13, down: true });
    wait_for("input through the server", || h.world.lock().unwrap().events.contains(&"key 13 true".to_string()));
    v.session.close();
    wait_for("the session ends", || h.state.active().is_none());
    // The record says that the call came through the server and from where.
    let events = h.events.lock().unwrap().clone();
    assert_eq!(events[0], HostEvent::WrongPassword { from: "127.0.0.1".into(), via_server: true });
    assert_eq!(events[1], HostEvent::Started { peer: String::new(), from: "127.0.0.1".into(), via_server: true });

    // The registration survives a session and the host can be reached again.
    let mut v2 = Viewer::new(connect(&id, "pw2345", &server).expect("second connect"));
    v2.until("second session", |v| v.frames >= 1);
    server_stop.store(true, Ordering::SeqCst);
}

#[test]
fn a_viewer_that_stops_drawing_stops_the_host_from_sending() {
    let h = host("pw2345");
    let conn = connect(&Target::Direct(h.addr), "pw2345", &no_server()).unwrap();
    let mut v = Viewer::new(conn);
    v.until("first picture", |v| v.frames >= 3);
    // Stop pumping events: the window is "minimised".
    std::thread::sleep(Duration::from_millis(800));
    let c0 = h.world.lock().unwrap().captures;
    std::thread::sleep(Duration::from_millis(700));
    let c1 = h.world.lock().unwrap().captures;
    assert!(c1 - c0 <= 3, "the host kept capturing ({}) while nobody was watching", c1 - c0);
    assert!(h.state.active().is_some(), "the session itself stays alive");
    // Drawing again brings the picture back.
    let f = v.frames;
    v.until("pictures resume", |v| v.frames > f + 10);
}

#[test]
fn nothing_listens_means_unreachable() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = match l.local_addr().unwrap() {
        std::net::SocketAddr::V4(a) => a,
        _ => unreachable!(),
    };
    drop(l);
    assert!(matches!(connect(&Target::Direct(addr), "x", &no_server()), Err(ConnectError::Unreachable(_))));
    let _: IpAddr = "127.0.0.1".parse().unwrap();
}

#[test]
fn files_go_both_ways() {
    let h = host("pw2345");
    let home = h.dir.join("home");
    std::fs::create_dir_all(home.join("Docs")).unwrap();
    let report = pattern(300_000, 1);
    std::fs::write(home.join("Docs").join("report.bin"), &report).unwrap();
    std::fs::write(home.join("note.txt"), b"hello").unwrap();
    std::fs::write(home.join("Docs").join("empty.txt"), b"").unwrap();
    let mut v = Viewer::new(connect(&Target::Direct(h.addr), "pw2345", &no_server()).unwrap());
    v.until("first picture", |v| v.frames >= 1);

    // To the host: the file lands in its inbox, and never on top of another.
    let sent = pattern(200_000, 2);
    let local = v.dir.join("to-send.bin");
    std::fs::write(&local, &sent).unwrap();
    let first = v.session.upload(local.clone());
    v.until("the first upload is saved", |v| matches!(v.transfer(first, true).state, TransferState::Saved(_)));
    let second = v.session.upload(local.clone());
    v.until("the second upload is saved", |v| matches!(v.transfer(second, true).state, TransferState::Saved(_)));
    let inbox = h.dir.join("inbox");
    assert_eq!(std::fs::read(inbox.join("to-send.bin")).unwrap(), sent);
    assert_eq!(std::fs::read(inbox.join("to-send (2).bin")).unwrap(), sent);
    let t = v.transfer(second, true);
    assert_eq!((t.done, t.size), (200_000, 200_000));
    assert_eq!(t.state, TransferState::Saved(inbox.join("to-send (2).bin").display().to_string()), "the host says where it put the file");

    // The folders of the host can be walked through.
    let (parent, ok, entries) = v.list("");
    assert!(ok && parent.is_empty());
    assert_eq!(entries, [FsEntry { name: "Home".into(), path: home.display().to_string(), dir: true, size: 0 }]);
    let (parent, ok, entries) = v.list(&entries[0].path);
    assert!(ok && parent.is_empty(), "from a starting point the way back leads to the starting points");
    assert_eq!(entries.iter().map(|e| (e.name.as_str(), e.dir, e.size)).collect::<Vec<_>>(), [("Docs", true, 0), ("note.txt", false, 5)]);
    let (parent, ok, docs) = v.list(&entries[0].path);
    assert!(ok);
    assert_eq!(parent, home.display().to_string());
    assert_eq!(docs.iter().map(|e| (e.name.as_str(), e.size)).collect::<Vec<_>>(), [("empty.txt", 0), ("report.bin", 300_000)]);
    let (_, ok, none) = v.list(&home.join("no such folder").display().to_string());
    assert!(!ok && none.is_empty());

    // From the host: a large file, an empty one, and one that is not there.
    let got = v.session.download(docs[1].path.clone(), docs[1].name.clone(), docs[1].size);
    let empty = v.session.download(docs[0].path.clone(), docs[0].name.clone(), 0);
    let missing = v.session.download(home.join("nope.bin").display().to_string(), "nope.bin".into(), 10);
    v.until("the downloads end", |v| [got, empty, missing].iter().all(|id| v.transfer(*id, false).state != TransferState::Running));
    assert_eq!(v.transfer(got, false).state, TransferState::Saved(v.dir.join("report.bin").display().to_string()));
    assert_eq!(std::fs::read(v.dir.join("report.bin")).unwrap(), report);
    assert_eq!(std::fs::read(v.dir.join("empty.txt")).unwrap(), b"");
    assert_eq!(v.transfer(missing, false).state, TransferState::Failed);

    // A download that is called off leaves nothing behind.
    // (A file of a size that takes seconds to send, without filling the disk.)
    const HUGE: u64 = 2_000_000_000;
    std::fs::File::create(home.join("big.bin")).unwrap().set_len(HUGE).unwrap();
    let big = v.session.download(home.join("big.bin").display().to_string(), "big.bin".into(), HUGE);
    v.until("the large download starts", |v| v.transfer(big, false).done > 0);
    v.session.cancel(big, false);
    assert_eq!(v.transfer(big, false).state, TransferState::Failed);
    // The host stops sending: the picture and the keys work as before.
    v.session.send(Msg::Key { code: 77, down: true });
    wait_for("input after a cancelled transfer", || h.world.lock().unwrap().events.contains(&"key 77 true".to_string()));
    std::thread::sleep(Duration::from_millis(200));
    let left: Vec<String> = std::fs::read_dir(&v.dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
    assert!(!left.iter().any(|n| n.starts_with("big")), "left behind: {left:?}");

    // An upload called off on its way leaves nothing behind on the host either.
    let large = v.dir.join("large.bin");
    std::fs::File::create(&large).unwrap().set_len(HUGE).unwrap();
    let up = v.session.upload(large);
    v.until("the large upload starts", |v| v.transfer(up, true).done > 0);
    v.session.cancel(up, true);
    v.until("the upload is marked as failed", |v| v.transfer(up, true).state == TransferState::Failed);
    wait_for("the host removes the unfinished file", || {
        !std::fs::read_dir(&inbox).unwrap().any(|e| e.unwrap().file_name().to_string_lossy().starts_with("large"))
    });

    // The finished ones can be taken off the list.
    v.session.forget_finished();
    assert!(v.session.transfers().1.is_empty());

    // While files are off at the host (nobody is signed in there, say),
    // nothing is taken and nothing is given, and the viewer is told why.
    h.world.lock().unwrap().files_off = true;
    let refused = v.session.upload(local);
    v.until("the upload is refused", |v| v.transfer(refused, true).state == TransferState::Failed);
    let (_, ok, _) = v.list("");
    assert!(!ok);
    let refused = v.session.download(home.join("note.txt").display().to_string(), "note.txt".into(), 5);
    v.until("the download is refused", |v| v.transfer(refused, false).state == TransferState::Failed);
    assert!(v.notices.contains(&NOTE_FILES_OFF));
    assert!(!inbox.join("to-send (3).bin").exists() && !v.dir.join("note.txt").exists());
    assert!(v.closed.is_none());

    // The record at the host names what came and what was taken, a file
    // that was taken in part included, and the session's end sums it up.
    v.session.close();
    wait_for("the end of the session is on record", || h.events.lock().unwrap().iter().any(|e| matches!(e, HostEvent::Ended { .. })));
    let events = h.events.lock().unwrap().clone();
    let mut came: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            HostEvent::File { name, taken: false } => Some(name.as_str()),
            _ => None,
        })
        .collect();
    let mut taken: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            HostEvent::File { name, taken: true } => Some(name.as_str()),
            _ => None,
        })
        .collect();
    came.sort();
    taken.sort();
    assert_eq!(came, ["to-send (2).bin", "to-send.bin"]);
    assert_eq!(taken, ["big.bin", "empty.txt", "report.bin"]);
    assert!(matches!(events.last(), Some(HostEvent::Ended { files_in: 2, files_out: 3, .. })), "the last record is {:?}", events.last());
}

/// Strength of one frequency in one channel of interleaved 48 kHz stereo.
fn level(pcm: &[i16], channel: usize, hz: f64) -> f64 {
    let (mut re, mut im) = (0f64, 0f64);
    let n = pcm.len() / 2;
    for i in 0..n {
        let a = i as f64 * hz * std::f64::consts::TAU / 48_000.0;
        let s = pcm[i * 2 + channel] as f64 / 32768.0;
        re += s * a.cos();
        im += s * a.sin();
    }
    2.0 * (re * re + im * im).sqrt() / n as f64
}

#[test]
fn sound_comes_only_when_asked_for() {
    let h = host("pw2345");
    let mut v = Viewer::new(connect(&Target::Direct(h.addr), "pw2345", &no_server()).unwrap());
    v.until("first picture", |v| v.frames >= 1);
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(h.world.lock().unwrap().sound_reads, 0, "nobody listens to the host's sound unasked");

    v.session.send(Msg::Sound { on: true });
    wait_for("sound arrives", || v.session.sound.lock().unwrap().len_ms() >= 150);
    let mut heard = vec![0i16; 4800 * 2];
    v.session.sound.lock().unwrap().pull(&mut heard);
    assert!((level(&heard, 0, 440.0) - 0.3).abs() < 0.04, "left tone {}", level(&heard, 0, 440.0));
    assert!((level(&heard, 1, 1000.0) - 0.2).abs() < 0.04, "right tone {}", level(&heard, 1, 1000.0));
    // The picture is not held up by it.
    let f = v.frames;
    v.until("pictures beside the sound", |v| v.frames >= f + 10);

    v.session.send(Msg::Sound { on: false });
    std::thread::sleep(Duration::from_millis(200));
    let reads = h.world.lock().unwrap().sound_reads;
    let mut rest = vec![0i16; 48_000 * 2];
    v.session.sound.lock().unwrap().pull(&mut rest);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(h.world.lock().unwrap().sound_reads, reads, "the capture stops when the viewer says so");
    assert_eq!(v.session.sound.lock().unwrap().len_ms(), 0);

    // A computer without a sound card says so, once, and the session goes on.
    h.world.lock().unwrap().no_sound = true;
    v.session.send(Msg::Sound { on: true });
    v.until("word that there is no sound", |v| v.notices == [NOTE_NO_SOUND]);
    std::thread::sleep(Duration::from_millis(200));
    v.pump();
    assert_eq!(v.notices, [NOTE_NO_SOUND]);
    assert!(v.closed.is_none());
}

#[test]
fn the_pointer_of_the_other_computer_and_its_monitors() {
    let h = host("pw2345");
    {
        let mut w = h.world.lock().unwrap();
        w.monitors = 2;
        w.cursor = Some((7, 1000, 2000));
    }
    let mut v = Viewer::new(connect(&Target::Direct(h.addr), "pw2345", &no_server()).unwrap());
    let both =
        vec![MonitorInfo { width: W as u32, height: H as u32, primary: true }, MonitorInfo { width: W2 as u32, height: H2 as u32, primary: false }];
    v.until("the list of monitors", |v| v.monitors == Some((0, both.clone())));

    // What the pointer looks like, and where it is while nobody here moves it.
    v.until("the look of the pointer", |v| v.cursor.is_some_and(|id| id != 0 && v.shapes.contains_key(&id)));
    let arrow = v.cursor.unwrap();
    assert_eq!(v.shapes[&arrow], CursorImage { width: 16, height: 16, hot_x: 1, hot_y: 2, rgba: [7, 0, 0, 255].repeat(256) });
    v.until("the place of the pointer", |v| v.pointer == Some((1000, 2000)));

    // The viewer's own moves are not echoed back to it...
    v.session.send(Msg::Mouse { x: 30000, y: 30000 });
    wait_for("the move arrives", || h.world.lock().unwrap().cursor == Some((7, 30000, 30000)));
    std::thread::sleep(Duration::from_millis(120));
    v.pump();
    assert_eq!(v.pointer, Some((1000, 2000)));
    // ...a move made at the host is told.
    h.world.lock().unwrap().cursor = Some((7, 50000, 10000));
    v.until("a move made at the host", |v| v.pointer == Some((50000, 10000)));

    // Another look is sent once and then only named.
    h.world.lock().unwrap().cursor = Some((8, 50000, 10000));
    v.until("the second look", |v| v.cursor.is_some_and(|id| id != arrow && id != 0));
    let hand = v.cursor.unwrap();
    assert_eq!(v.shapes[&hand].rgba[0], 8);
    h.world.lock().unwrap().cursor = Some((7, 50000, 10000));
    v.until("the first look again", |v| v.cursor == Some(arrow));
    assert_eq!(v.shapes_told, 2, "a look the viewer has is not sent again");
    // A hidden pointer, and a picture that cannot be used, both show as none.
    h.world.lock().unwrap().cursor = Some((0, 50000, 10000));
    v.until("the hidden pointer", |v| v.cursor == Some(0));
    h.world.lock().unwrap().cursor = Some((8, 50000, 10000));
    v.until("the second look once more", |v| v.cursor == Some(hand));
    h.world.lock().unwrap().cursor = Some((99, 50000, 10000));
    v.until("the unusable look", |v| v.cursor == Some(0));
    assert_eq!(v.shapes_told, 2);

    // The other monitor: the list says which one is shown and the picture has its size.
    v.session.send(Msg::SelectMonitor { index: 1 });
    v.until("the second monitor", |v| v.monitors == Some((1, both.clone())) && v.size == (W2, H2));
    let f = v.frames;
    v.until("pictures of the second monitor", |v| v.frames > f + 3);
    // A monitor that is not there changes nothing.
    v.session.send(Msg::SelectMonitor { index: 5 });
    v.session.send(Msg::SelectMonitor { index: 200 });
    std::thread::sleep(Duration::from_millis(150));
    v.pump();
    assert_eq!((v.monitors.as_ref().map(|m| m.0), v.size), (Some(1), (W2, H2)));
    v.session.send(Msg::SelectMonitor { index: 0 });
    v.until("back to the first monitor", |v| v.monitors == Some((0, both.clone())) && v.size == (W, H));
    assert!(v.closed.is_none());
}

#[test]
fn ctrl_alt_del_is_pressed_or_refused_aloud() {
    let h = host("pw2345");
    let mut v = Viewer::new(connect(&Target::Direct(h.addr), "pw2345", &no_server()).unwrap());
    v.until("first picture", |v| v.frames >= 1);
    v.session.send(Msg::Sas);
    v.until("word that this host cannot do it", |v| v.notices == [NOTE_NO_SAS]);
    h.world.lock().unwrap().can_sas = true;
    v.session.send(Msg::Sas);
    wait_for("the keys are pressed", || h.world.lock().unwrap().sas == 1);
    assert_eq!(v.notices, [NOTE_NO_SAS]);
}

/// Time from a key press on the viewer to the changed picture on its screen,
/// in milliseconds: (median, worst) of forty presses at odd moments.
fn key_to_picture(waits: bool, fps: u8) -> (f64, f64) {
    let h = host_with("pw2345", waits);
    h.world.lock().unwrap().still = true;
    let mut v = Viewer::new(connect(&Target::Direct(h.addr), "pw2345", &no_server()).unwrap());
    v.session.send(Msg::Settings { quality: 1, fps });
    v.until("first picture", |v| v.frames >= 1);
    std::thread::sleep(Duration::from_millis(300));
    v.pump();
    let mut times = Vec::new();
    for i in 0..40u64 {
        // Not in step with the frame clock of the host.
        std::thread::sleep(Duration::from_micros(41_000 + i * 7919 % 37_000));
        v.pump();
        let lit = v.pixel(LAMP_AT.0, LAMP_AT.1) == BLUE;
        let t = Instant::now();
        v.session.send(Msg::Key { code: LAMP_KEY, down: true });
        v.until("the lamp changes", |v| (v.pixel(LAMP_AT.0, LAMP_AT.1) == BLUE) != lit);
        times.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    times.sort_by(|a, b| a.total_cmp(b));
    (times[times.len() / 2], times[times.len() - 1])
}

/// Pictures a second that reach the viewer while the screen keeps moving.
fn moving_rate(waits: bool, fps: u8, delay: Duration) -> f64 {
    let h = host_with("pw2345", waits);
    let addr = if delay.is_zero() { h.addr } else { far_away(h.addr, delay) };
    let mut v = Viewer::new(connect(&Target::Direct(addr), "pw2345", &no_server()).unwrap());
    v.session.send(Msg::Settings { quality: 1, fps });
    v.until("first picture", |v| v.frames >= 1);
    // Something on the screen moves all the time, faster than any frame rate.
    let (world, done) = (h.world.clone(), Arc::new(AtomicBool::new(false)));
    let over = done.clone();
    let mover = std::thread::spawn(move || {
        while !over.load(Ordering::SeqCst) {
            world.change(|_| {});
            std::thread::sleep(Duration::from_millis(2));
        }
    });
    // The rate that was asked for is in force after a moment.
    let quiet = Instant::now();
    while quiet.elapsed() < Duration::from_millis(300) {
        v.pump();
        let _ = v.woken.recv_timeout(Duration::from_millis(2));
    }
    let (from, t) = (v.session.stats.frames.load(Ordering::Relaxed), Instant::now());
    while t.elapsed() < Duration::from_millis(1500) {
        v.pump();
        let _ = v.woken.recv_timeout(Duration::from_millis(2));
    }
    let rate = v.session.stats.frames.load(Ordering::Relaxed).wrapping_sub(from) as f64 / t.elapsed().as_secs_f64();
    done.store(true, Ordering::SeqCst);
    mover.join().unwrap();
    assert!(v.closed.is_none());
    rate
}

#[test]
fn a_moving_screen_comes_at_the_rate_that_was_asked_for() {
    for fps in [30u8, 60, 120] {
        let (told, asked) = (moving_rate(true, fps, Duration::ZERO), moving_rate(false, fps, Duration::ZERO));
        println!("{fps} a second asked: a screen that tells sent {told:.1}, a screen that is asked sent {asked:.1}");
        for (kind, rate) in [("reports its changes", told), ("has to be asked", asked)] {
            assert!(rate > fps as f64 * 0.9 && rate < fps as f64 * 1.05, "{fps} a second from a screen that {kind}: {rate:.1}");
        }
    }
    // More than the most is not given, whatever is asked.
    let most = moving_rate(true, 250, Duration::ZERO);
    assert!(most > 108.0 && most < 126.0, "250 a second asked: {most:.1}");
}

#[test]
fn a_long_way_does_not_lower_the_rate() {
    // 25 ms there and 25 ms back: two pictures on the way at a time would
    // make 40 a second of it.
    let far = moving_rate(true, 120, Duration::from_millis(25));
    println!("120 a second asked over a way of 50 ms there and back: {far:.1} came");
    assert!(far > 105.0 && far < 126.0, "120 a second over a long way: {far:.1}");
}

#[test]
fn a_key_press_shows_on_the_picture_without_waiting_for_the_frame_clock() {
    // The slower the frame clock, the more a wait for its next tick would
    // show: at 15 frames a second a tick is 67 ms apart.
    for fps in [15u8, 30, 60, 120] {
        let tick = 1000.0 / fps as f64;
        let (asked, asked_worst) = key_to_picture(false, fps);
        let (told, told_worst) = key_to_picture(true, fps);
        println!("{fps} fps: a screen that is asked {asked:.1} ms (worst {asked_worst:.1}), a screen that tells {told:.1} ms (worst {told_worst:.1}); one tick is {tick:.1} ms");
        assert!(told < 12.0, "{fps} fps: a screen that reports its changes took {told:.1} ms");
        assert!(asked < 30.0, "{fps} fps: a screen that has to be asked took {asked:.1} ms");
    }
}
