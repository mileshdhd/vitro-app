//! Loopback-only test peer for android/tests/BridgeSmoke.java.
use std::{
    io,
    net::{TcpListener, TcpStream},
    process::{Child, Command},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};
use vitro_core::{
    codec::Encoder,
    crypto::{host_handshake, Role, Verifier},
    hostsvc::{self, DeviceTrust, HostState},
    msg::{Msg, BYE_USER},
    session::{secure_tcp, ClipboardPort, Frame, InputSink, Platform, ScreenSource},
};

const PASSWORD: &str = "test-password Я";

fn accept(socket: &TcpListener, child: &mut Child) -> TcpStream {
    let start = Instant::now();
    loop {
        if let Ok((stream, _)) = socket.accept() {
            stream.set_nonblocking(false).unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
            return stream;
        }
        assert!(child.try_wait().unwrap().is_none() && start.elapsed() < Duration::from_secs(20));
        thread::sleep(Duration::from_millis(10));
    }
}

fn main() {
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    let debug = std::env::current_exe().unwrap().parent().unwrap().parent().unwrap().to_owned();
    let mut child = Command::new("java")
        .arg("-ea")
        .arg("-Xcheck:jni")
        .arg(format!("-Djava.library.path={}", debug.display()))
        .arg("-cp")
        .arg(debug.join("smoke"))
        .arg("app.vitro.mobile.BridgeSmoke")
        .arg(socket.local_addr().unwrap().to_string())
        .spawn()
        .unwrap();
    socket.set_nonblocking(true).unwrap();
    let mut tcp = accept(&socket, &mut child);
    let verifier = Verifier::from_password(PASSWORD);
    let keys = host_handshake(&mut tcp, &verifier, &mut || true).unwrap();
    let mut conn = secure_tcp(tcp, &keys, Role::Host).unwrap();
    let mut read = || Msg::decode(&conn.reader.recv().unwrap()).unwrap();
    assert!(matches!(read(), Msg::Hello { .. }));
    assert!(matches!(read(), Msg::Settings { .. }));
    assert_eq!(read(), Msg::Sound { on: false });
    conn.writer.send(&Msg::Screen { width: 64, height: 64, host_name: "Local JVM Test".into() }.encode()).unwrap();
    let rects = Encoder::new().encode(&[4, 27, 219, 255].repeat(4096), 64, 64, 80);
    conn.writer.send(&Msg::Frame { id: 1, rects }.encode()).unwrap();
    let mut events = Vec::new();
    while events.len() < 7 {
        match read() {
            Msg::Ping { t } => conn.writer.send(&Msg::Pong { t }.encode()).unwrap(),
            event => events.push(event),
        }
    }
    assert_eq!(
        events,
        [
            Msg::Ack { id: 1 },
            Msg::Mouse { x: 45000, y: 60000 },
            Msg::Button { button: 0, down: true },
            Msg::Button { button: 0, down: false },
            Msg::Key { code: 13, down: true },
            Msg::Key { code: 13, down: false },
            Msg::Text { text: "Привет 😀".into() },
        ]
    );
    conn.writer.send(&Msg::Bye { reason: BYE_USER }.encode()).unwrap();
    drop(conn);
    devices(&socket, &mut child, verifier);
    assert!(child.wait().unwrap().success());
}

fn devices(socket: &TcpListener, child: &mut Child, verifier: Verifier) {
    let state = HostState::new("JNI demo".into(), Box::new(|| {}), Box::new(|_| {}), Box::new(|_| {}));
    let store = Arc::new(Store::default());
    state.set_permanent(Some(verifier));
    state.enable_device_trust(store.clone());
    let mut approved = false;
    // Enroll once, reconnect, reject a different key, then fail inside the provider.
    for attempt in 0..4 {
        let tcp = accept(socket, child);
        let peer = tcp.peer_addr().unwrap().ip();
        assert!(peer.is_loopback());
        let st = state.clone();
        let host = thread::spawn(move || {
            let platform: Arc<dyn Platform> = Arc::new(Synthetic);
            hostsvc::serve_connection(tcp, peer, false, &st, &platform);
        });
        let start = Instant::now();
        while !host.is_finished() {
            if let Some((id, from)) = state.pending_ask() {
                assert!(attempt == 0 && !approved && from.starts_with("device:"));
                state.approve_device(id);
                approved = true;
            }
            assert!(start.elapsed() < Duration::from_secs(30));
            thread::sleep(Duration::from_millis(5));
        }
        host.join().unwrap();
        assert!(approved && store.0.lock().unwrap().is_some());
    }
}

#[derive(Default)]
struct Store(Mutex<Option<[u8; 65]>>);

impl DeviceTrust for Store {
    fn trusted(&self, public: &[u8; 65]) -> bool {
        self.0.lock().unwrap().as_ref() == Some(public)
    }
    fn remember(&self, public: &[u8; 65]) -> bool {
        *self.0.lock().unwrap() = Some(*public);
        true
    }
    fn forget(&self, public: &[u8; 65]) -> bool {
        let mut key = self.0.lock().unwrap();
        if key.as_ref() != Some(public) {
            return false;
        }
        *key = None;
        true
    }
}

struct Synthetic;
struct Screen(Vec<u8>);
impl ScreenSource for Screen {
    fn capture(&mut self, _: Duration) -> io::Result<Option<Frame<'_>>> {
        Ok(Some(Frame { width: 64, height: 64, data: &self.0 }))
    }
}
impl Platform for Synthetic {
    fn open_screen(&self) -> io::Result<Box<dyn ScreenSource>> {
        Ok(Box::new(Screen([4, 27, 219, 255].repeat(4096))))
    }
    fn open_input(&self) -> io::Result<Box<dyn InputSink>> {
        Ok(Box::new(Synthetic))
    }
    fn open_clipboard(&self) -> Option<Box<dyn ClipboardPort>> {
        None
    }
}
impl InputSink for Synthetic {
    fn mouse_move(&mut self, _: u16, _: u16) {}
    fn button(&mut self, _: u8, _: bool) {}
    fn wheel(&mut self, _: i16, _: i16) {}
    fn key(&mut self, _: u16, _: bool) {}
    fn text(&mut self, _: &str) {}
    fn release_all(&mut self) {}
}
