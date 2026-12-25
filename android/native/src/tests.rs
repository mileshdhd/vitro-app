use crate::{
    display::Display,
    viewer::{input, Bridge, BAD_STREAM, CANCELLED, DEVICE_UNAVAILABLE, DIRECT_UNREACHABLE, INVALID_PASSWORD, INVALID_TARGET},
};
use std::{
    net::TcpListener,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};
use vitro_core::{
    client::ConnectError,
    code::Target,
    codec::Encoder,
    crypto::{host_handshake, Role, Verifier},
    msg::{EncRect, Msg},
    session::secure_tcp,
};
use zeroize::Zeroizing;

// These fixtures imitate separate app instances but share the process-wide
// limit on simultaneous handshakes.
static DIAL_TEST: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn screen(width: u32, height: u32) -> Msg {
    Msg::Screen { width, height, host_name: "Synthetic test display".into() }
}

fn accept(listener: &TcpListener) -> std::net::TcpStream {
    listener.set_nonblocking(true).unwrap();
    let start = Instant::now();
    loop {
        match listener.accept() {
            Ok((socket, _)) => {
                socket.set_nonblocking(false).unwrap();
                return socket;
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && start.elapsed() < Duration::from_secs(10) => {
                thread::sleep(Duration::from_millis(5));
            }
            Err(e) => panic!("loopback accept: {e}"),
        }
    }
}

fn sample(id: u32) -> Msg {
    let mut enc = Encoder::new();
    let pixels = [4, 27, 219, 255].repeat(64 * 64); // BGRA
    Msg::Frame { id, rects: enc.encode(&pixels, 64, 64, 80) }
}

fn wait_image(bridge: &Bridge) -> Vec<i32> {
    let start = Instant::now();
    loop {
        if let Some(frame) = bridge.poll() {
            return frame;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "waiting for Android poll");
        thread::sleep(Duration::from_millis(3));
    }
}

#[test]
fn encrypted_loopback_delivers_pixels_input_acks_and_bounded_errors() {
    let _guard = DIAL_TEST.lock().unwrap();
    // A test-only Vitro peer on loopback. Never access a real desktop.
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    let target = socket.local_addr().unwrap().to_string();
    let pass = "local fixture Я";
    let verifier = Verifier::from_password(pass);
    let host = thread::spawn(move || {
        let mut stream = accept(&socket);
        stream.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        let keys = host_handshake(&mut stream, &verifier, &mut || true).unwrap();
        let mut conn = secure_tcp(stream, &keys, Role::Host).unwrap();
        let mut get = || Msg::decode(&conn.reader.recv().unwrap()).unwrap();
        assert!(matches!(get(), Msg::Hello { .. }));
        assert!(matches!(get(), Msg::Settings { fps: 30, .. }));
        assert_eq!(get(), Msg::Sound { on: false });
        conn.writer.send(&screen(64, 64).encode()).unwrap();
        conn.writer.send(&sample(1).encode()).unwrap();
        let mut ack = false;
        let mut events = Vec::new();
        while !ack || events.len() < 4 {
            match get() {
                Msg::Ping { t } => conn.writer.send(&Msg::Pong { t }.encode()).unwrap(),
                Msg::Ack { id: 1 } => ack = true,
                msg => events.push(msg),
            }
        }
        assert_eq!(
            events,
            [Msg::Mouse { x: 65535, y: 0 }, Msg::Button { button: 0, down: true }, Msg::Text { text: "Привет 😀".into() }, Msg::ReleaseAll,]
        );
        conn.writer.send(&screen(40_000, 40_000).encode()).unwrap();
    });
    let bridge = Bridge::new();
    assert_eq!(bridge.connect(&target, Zeroizing::new(pass.as_bytes().to_vec())), 0);
    let pixels = wait_image(&bridge);
    assert_eq!(pixels.len(), 2 + 64 * 64);
    assert_eq!(&pixels[..2], &[64, 64]);
    assert_eq!(pixels[2].to_be_bytes(), [255, 219, 27, 4]);
    assert!(bridge.poll().is_none());
    bridge.send(input(0, 100_000, -1, String::new()).unwrap());
    bridge.send(input(1, 0, 1, String::new()).unwrap());
    bridge.send(input(4, 0, 0, "Привет 😀".into()).unwrap());
    bridge.send(input(5, 0, 0, String::new()).unwrap());
    host.join().unwrap();
    assert_eq!(wait_image(&bridge), [BAD_STREAM]);
    bridge.close();
    assert!(bridge.poll().is_none());
}

#[test]
fn close_cancels_an_outstanding_handshake() {
    let _guard = DIAL_TEST.lock().unwrap();
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    let target = socket.local_addr().unwrap().to_string();
    let bridge = Arc::new(Bridge::new());
    let caller = bridge.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    let call = thread::spawn(move || {
        let result = caller.connect(&target, Zeroizing::new(b"test".to_vec()));
        tx.send(result).unwrap();
    });
    let _pending = accept(&socket);
    bridge.close();
    assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), CANCELLED);
    call.join().unwrap();
    assert!(bridge.poll().is_none());
}

#[test]
fn dual_code_reaches_the_selected_dialer_without_a_directory_or_fallback() {
    let _guard = DIAL_TEST.lock().unwrap();
    let bridge = Bridge::new();
    // Grouped clipboard input and the exact compact key used for biometric logins.
    // Intercept both before any real connection to the fixture addresses.
    let grouped = "vd-04106-15qrw-k007r-rnan1-4d000-m00c0-07004-fzzvd";
    let saved = "VD0410615QRWK007RRNAN14D000M00C007004FZZVD";
    for (text, error, expected) in [(grouped, ConnectError::Unreachable(String::new()), DIRECT_UNREACHABLE), (saved, ConnectError::NotTrusted, -13)] {
        let result = bridge.connect_with(text, Zeroizing::new(b"fixture".to_vec()), move |target, _, active| {
            assert!(active());
            assert_eq!(target, &Target::Dual("1.2.3.4:47047".parse().unwrap(), "[2600:1f18:aaaa:1234:5:6:7:8]:65535".parse().unwrap()));
            Err(error)
        });
        assert_eq!(result, expected);
        bridge.close();
    }
    let damaged = saved.replace("04106", "04107");
    assert_eq!(bridge.connect_with(&damaged, Zeroizing::new(b"fixture".to_vec()), |_, _, _| panic!("invalid code dialed")), INVALID_TARGET);
}

#[test]
fn device_errors_are_terminal_without_password_retry() {
    let _guard = DIAL_TEST.lock().unwrap();
    let bridge = Bridge::new();
    for (error, status) in [(ConnectError::NotTrusted, -13), (ConnectError::DeviceUnavailable, DEVICE_UNAVAILABLE)] {
        let code = bridge.connect_with("127.0.0.1", Zeroizing::new(b"test".to_vec()), move |_, _, active| {
            assert!(active());
            Err(error)
        });
        assert_eq!(code, status);
        assert_eq!(bridge.poll(), Some(vec![status]));
        bridge.close();
    }
}

#[test]
fn cancelled_dial_does_not_regain_signing_permission_on_reconnect() {
    let _guard = DIAL_TEST.lock().unwrap();
    let bridge = Arc::new(Bridge::new());
    let caller = bridge.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    let (resume, wait) = std::sync::mpsc::channel();
    let call = thread::spawn(move || {
        caller.connect_with("127.0.0.1", Zeroizing::new(b"test".to_vec()), move |_, _, active| {
            tx.send(active()).unwrap();
            wait.recv_timeout(Duration::from_secs(3)).unwrap();
            tx.send(active()).unwrap();
            Err(ConnectError::DeviceUnavailable)
        })
    });
    assert!(rx.recv_timeout(Duration::from_secs(3)).unwrap());
    bridge.close();
    assert_eq!(call.join().unwrap(), CANCELLED);
    let code = bridge.connect_with("127.0.0.1", Zeroizing::new(b"test".to_vec()), move |_, _, active| {
        assert!(active());
        resume.send(()).unwrap();
        assert!(!rx.recv_timeout(Duration::from_secs(3)).unwrap());
        Err(ConnectError::NotTrusted)
    });
    assert_eq!(code, -13);
}

#[test]
fn resize_and_tiles_are_validated_before_decode() {
    let mut d = Display::default();
    assert!(d.apply(sample(1)).is_err());
    for (w, h) in [(0, 100), (8193, 1), (8192, 8192), (u32::MAX, u32::MAX)] {
        assert!(d.apply(screen(w, h)).is_err());
    }
    d.apply(screen(4096, 2160)).unwrap();
    d.apply(sample(1)).unwrap();
    let (buffer, ack) = d.take(None);
    let pixels = buffer.unwrap();
    assert_eq!(ack, Some(1));
    assert!(pixels.len() <= 2 + 2_097_152);
    assert_eq!(pixels.len(), 2 + (pixels[0] * pixels[1]) as usize);
    assert_eq!(pixels[2].to_be_bytes(), [255, 219, 27, 4]);
    assert_eq!(pixels[2 + pixels[0] as usize - 1].to_be_bytes(), [255, 0, 0, 0]);
    let bad = EncRect { x: 4095, y: 0, w: 2, h: 1, codec: 1, data: Vec::new() };
    assert!(d.apply(Msg::Frame { id: 2, rects: vec![bad] }).is_err());
    assert!(d.apply(Msg::Frame { id: 2, rects: Vec::new() }).is_err());
}

#[test]
fn pointer_compositing_and_hidden_screen_never_reuse_displayed_pixels() {
    let mut d = Display::default();
    d.apply(screen(64, 64)).unwrap();
    d.apply(sample(1)).unwrap();
    d.apply(Msg::CursorShape { id: 1, width: 1, height: 1, hot_x: 0, hot_y: 0, rgba: vec![255, 255, 255, 255] }).unwrap();
    d.apply(Msg::Cursor { id: 1 }).unwrap();
    assert_eq!(d.take(Some((0, 0))).0.unwrap()[2], -1);
    let moved = d.take(Some((65535, 65535))).0.unwrap();
    assert_eq!(moved[2].to_be_bytes(), [255, 219, 27, 4]);
    assert_eq!(moved.last(), Some(&-1));
    d.apply(Msg::Hidden { hidden: true }).unwrap();
    let hidden = d.take(None).0.unwrap();
    assert!(hidden[2..].iter().all(|p| p.to_be_bytes() == [255, 0, 0, 0]));
    assert!(d.take(None).0.is_none());
}

#[test]
fn unsupported_inputs_and_legacy_server_ids_never_connect() {
    let b = Bridge::new();
    assert_eq!(b.connect("123456789", Zeroizing::new(b"test".to_vec())), INVALID_TARGET);
    assert_eq!(b.connect("127.0.0.1", Zeroizing::new(Vec::new())), INVALID_PASSWORD);
    assert!(input(3, 256, 1, String::new()).is_none());
    assert!(input(1, 9, 1, String::new()).is_none());
    assert!(input(4, 0, 0, "x".repeat(4097)).is_none());
    assert!(input(6, 0, 0, String::new()).is_none());
    assert_eq!(input(2, -120, 120, String::new()), Some(Msg::Wheel { dx: -120, dy: 120 }));
    assert_eq!(input(3, 65, 0, String::new()), Some(Msg::Key { code: 65, down: false }));
}
