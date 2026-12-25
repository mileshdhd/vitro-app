use crate::display::Display;
use std::{
    io,
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{
        atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicUsize, Ordering::SeqCst},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError},
        Arc, Mutex, TryLockError,
    },
    thread,
    time::{Duration, Instant},
};
use vitro_core::{
    client::{self, ConnectError, ServerSettings},
    code::{parse_target, Target},
    crypto::{HsError, SecureReader, SecureWriter},
    msg::{Msg, BYE_USER},
    session::{Closer, Conn},
};
use zeroize::Zeroizing;

pub const INVALID_TARGET: i32 = -1;
pub const INVALID_PASSWORD: i32 = -2;
const NETWORK: i32 = -3;
const WRONG_PASSWORD: i32 = -4;
const BUSY: i32 = -5;
const LOCKED: i32 = -6;
const VERSION: i32 = -7;
const DECLINED: i32 = -8;
pub const CANCELLED: i32 = -9;
const CLOSED: i32 = -10;
pub const BAD_STREAM: i32 = -11;
pub const INTERNAL: i32 = -12;
const NOT_TRUSTED: i32 = -13;
pub const DEVICE_UNAVAILABLE: i32 = -14;
pub const DIRECT_UNREACHABLE: i32 = -15;
const CONNECTING: i32 = 1;
const LIVE: i32 = 0;
const PACKET_LIMIT: usize = 12 * 1024 * 1024;
const PING_INTERVAL: Duration = Duration::from_secs(2);

fn error_code(target: &Target, error: ConnectError) -> i32 {
    match error {
        ConnectError::Unreachable(_) if matches!(target, Target::Direct(_) | Target::Direct6(_) | Target::Dual(..)) => DIRECT_UNREACHABLE,
        ConnectError::NoServer | ConnectError::BadServerAddress => INVALID_TARGET,
        ConnectError::Handshake(HsError::BadPassword) => WRONG_PASSWORD,
        ConnectError::Handshake(HsError::Busy) => BUSY,
        ConnectError::Handshake(HsError::Locked) => LOCKED,
        ConnectError::Handshake(HsError::Version) => VERSION,
        ConnectError::Handshake(HsError::Declined) => DECLINED,
        ConnectError::Handshake(HsError::Protocol(_)) => BAD_STREAM,
        ConnectError::NotTrusted => NOT_TRUSTED,
        ConnectError::DeviceUnavailable => DEVICE_UNAVAILABLE,
        _ => NETWORK,
    }
}

fn io_error(e: io::Error) -> i32 {
    if e.kind() == io::ErrorKind::InvalidData {
        BAD_STREAM
    } else {
        NETWORK
    }
}

pub fn input(kind: i32, a: i32, b: i32, text: String) -> Option<Msg> {
    match kind {
        0 => Some(Msg::Mouse { x: a.clamp(0, 65535) as u16, y: b.clamp(0, 65535) as u16 }),
        1 if (0..=1).contains(&a) && (0..=1).contains(&b) => Some(Msg::Button { button: a as u8, down: b == 1 }),
        2 => Some(Msg::Wheel { dx: a.clamp(-32768, 32767) as i16, dy: b.clamp(-32768, 32767) as i16 }),
        3 if (1..=255).contains(&a) && (0..=1).contains(&b) => Some(Msg::Key { code: a as u16, down: b == 1 }),
        4 if !text.is_empty() && text.len() <= 4096 => Some(Msg::Text { text }),
        5 => Some(Msg::ReleaseAll),
        _ => None,
    }
}

// A connection owns its framebuffer, input queue and cancellation flag.
// A late completion has no way to replace or close a subsequent connection.
pub struct Bridge(Mutex<Option<Arc<Session>>>);

impl Bridge {
    pub const fn new() -> Self {
        Self(Mutex::new(None))
    }

    pub fn connect(&self, target: &str, password: Zeroizing<Vec<u8>>) -> i32 {
        self.connect_with(target, password, |target, pass, _| client::connect(target, pass, &ServerSettings::default()))
    }

    // Each attempt chooses exactly one authentication method. A device error
    // must never initiate another connection using only the password.
    pub fn connect_with(
        &self,
        target: &str,
        password: Zeroizing<Vec<u8>>,
        dial: impl FnOnce(&Target, &str, &dyn Fn() -> bool) -> Result<Conn, ConnectError> + Send + 'static,
    ) -> i32 {
        if target.len() > 1024 || target.contains('\0') {
            return INVALID_TARGET;
        }
        let target = match parse_target(target) {
            Err(_) | Ok(Target::Id(_)) => return INVALID_TARGET,
            Ok(target) => target,
        };
        if password.is_empty() || password.len() > 1024 || std::str::from_utf8(&password).is_err() {
            return INVALID_PASSWORD;
        }
        let (tx, rx) = mpsc::sync_channel(128);
        let s = Arc::new(Session {
            status: AtomicI32::new(CONNECTING),
            closer: Mutex::new(None),
            display: Mutex::new(Display::default()),
            position: AtomicU64::new(u64::MAX),
            hidden: AtomicBool::new(false),
            tx,
        });
        let permit;
        {
            let mut slot = self.0.lock().unwrap();
            if slot.as_ref().is_some_and(|v| v.status.load(SeqCst) >= 0) {
                return BUSY;
            }
            let Some(p) = DialPermit::acquire() else { return BUSY };
            permit = p;
            *slot = Some(s.clone());
        }
        // The existing authenticated dial is blocking. Return to Java promptly
        // on cancellation, then close any late socket without starting a session.
        let dialing = s.clone();
        let started = thread::Builder::new().name("vitro-dial".into()).spawn(move || {
            let _permit = permit;
            let run = || -> Result<(), i32> {
                if dialing.status.load(SeqCst) != CONNECTING {
                    return Err(CANCELLED);
                }
                let pass = std::str::from_utf8(&password).map_err(|_| INVALID_PASSWORD)?;
                let conn = dial(&target, pass, &|| dialing.status.load(SeqCst) == CONNECTING).map_err(|e| error_code(&target, e))?;
                drop(password);
                dialing.attach(conn, rx)
            };
            if let Err(code) = catch_unwind(AssertUnwindSafe(run)).unwrap_or(Err(INTERNAL)) {
                dialing.stop(code);
            }
        });
        if started.is_err() {
            s.stop(INTERNAL);
        }
        loop {
            let status = s.status.load(SeqCst);
            if status != CONNECTING {
                return status;
            }
            thread::sleep(Duration::from_millis(15));
        }
    }

    pub fn close(&self) {
        let current = self.0.lock().unwrap().take();
        if let Some(s) = current {
            s.stop(CANCELLED);
        }
    }

    pub fn send(&self, msg: Msg) {
        let Some(s) = self.0.lock().unwrap().clone() else { return };
        if s.status.load(SeqCst) != LIVE || (s.hidden.load(SeqCst) && !matches!(msg, Msg::ReleaseAll)) {
            return;
        }
        if let Msg::Mouse { x, y } = msg {
            s.point(x, y);
        }
        s.queue(msg);
    }

    pub fn poll(&self) -> Option<Vec<i32>> {
        let s = self.0.lock().unwrap().clone()?;
        match s.status.load(SeqCst) {
            CONNECTING => return None,
            LIVE => (),
            error => return Some(vec![error]),
        }
        let p = s.position.load(SeqCst);
        let pointer = (p != u64::MAX).then_some(((p >> 16) as u16, p as u16));
        let (frame, ack) = match s.display.try_lock() {
            Ok(mut display) => display.take(pointer),
            Err(TryLockError::WouldBlock) => return None,
            Err(TryLockError::Poisoned(_)) => {
                s.stop(INTERNAL);
                return Some(vec![INTERNAL]);
            }
        };
        if let Some(id) = ack {
            s.queue(Msg::Ack { id });
        }
        let status = s.status.load(SeqCst);
        if status == LIVE {
            frame
        } else {
            Some(vec![status])
        }
    }
}

// Bound background handshakes during rapid cancel/reconnect even when DNS stalls.
static DIALS: AtomicUsize = AtomicUsize::new(0);
struct DialPermit;
impl DialPermit {
    fn acquire() -> Option<Self> {
        // A refused permit drops immediately, undoing the increment.
        (DIALS.fetch_add(1, SeqCst) < 3).then_some(Self)
    }
}
impl Drop for DialPermit {
    fn drop(&mut self) {
        DIALS.fetch_sub(1, SeqCst);
    }
}

struct Session {
    status: AtomicI32,
    closer: Mutex<Option<Closer>>,
    display: Mutex<Display>,
    position: AtomicU64,
    hidden: AtomicBool,
    tx: SyncSender<Msg>,
}

impl Session {
    fn attach(self: &Arc<Self>, conn: Conn, rx: Receiver<Msg>) -> Result<(), i32> {
        let Conn { reader, writer, closer, .. } = conn;
        {
            let mut slot = self.closer.lock().unwrap();
            if self.status.compare_exchange(CONNECTING, LIVE, SeqCst, SeqCst).is_err() {
                drop(slot);
                closer.close();
                return Err(CANCELLED);
            }
            *slot = Some(closer);
        }
        let output = self.clone();
        thread::Builder::new()
            .name("vitro-input".into())
            .spawn(move || {
                let result = catch_unwind(AssertUnwindSafe(|| output.write(writer, rx)));
                output.stop(match result {
                    Ok(Err(e)) => io_error(e),
                    Ok(Ok(())) => CLOSED,
                    Err(_) => INTERNAL,
                });
            })
            .map_err(|_| INTERNAL)?;
        let input = self.clone();
        thread::Builder::new()
            .name("vitro-display".into())
            .spawn(move || {
                let reason = catch_unwind(AssertUnwindSafe(|| input.read(reader))).unwrap_or(INTERNAL);
                input.stop(reason);
            })
            .map_err(|_| INTERNAL)?;
        Ok(())
    }

    fn stop(&self, code: i32) {
        // Status moves only from CONNECTING to LIVE to a terminal code.
        // If the dial completed concurrently, cancel the resulting live session.
        if self.status.compare_exchange(CONNECTING, code, SeqCst, SeqCst).is_ok() || self.status.compare_exchange(LIVE, code, SeqCst, SeqCst).is_ok()
        {
            let closer = self.closer.lock().unwrap().take();
            let _ = self.tx.try_send(Msg::Bye { reason: BYE_USER });
            if let Some(c) = closer {
                c.close();
            }
        }
    }

    fn point(&self, x: u16, y: u16) {
        self.position.store(((x as u64) << 16) | y as u64, SeqCst);
    }

    fn queue(&self, msg: Msg) {
        match self.tx.try_send(msg) {
            Ok(()) | Err(TrySendError::Full(Msg::Mouse { .. })) => (),
            // Never drop a key-up or ACK and leave the peer in a stuck state.
            Err(_) => self.stop(NETWORK),
        }
    }

    fn write(&self, mut writer: SecureWriter, rx: Receiver<Msg>) -> io::Result<()> {
        let mut send = |msg: Msg| writer.send(&msg.encode());
        send(Msg::Hello { name: "Vitro Android".into() })?;
        send(Msg::Settings { quality: 1, fps: 30 })?;
        send(Msg::Sound { on: false })?;
        let mut last = Instant::now();
        let mut held = None;
        while self.status.load(SeqCst) == LIVE {
            if last.elapsed() >= PING_INTERVAL {
                send(Msg::Ping { t: 0 })?;
                last = Instant::now();
            }
            let mut msg = match held.take() {
                Some(m) => m,
                None => match rx.recv_timeout(PING_INTERVAL.saturating_sub(last.elapsed())) {
                    Ok(m) => m,
                    Err(RecvTimeoutError::Timeout) => continue,
                    Err(_) => break,
                },
            };
            if matches!(msg, Msg::Mouse { .. }) {
                while let Ok(next) = rx.try_recv() {
                    if matches!(next, Msg::Mouse { .. }) {
                        msg = next;
                    } else {
                        held = Some(next);
                        break;
                    }
                }
            }
            send(msg)?;
        }
        Ok(())
    }

    fn read(&self, mut reader: SecureReader) -> i32 {
        while self.status.load(SeqCst) == LIVE {
            let bytes = match reader.recv_limited(PACKET_LIMIT) {
                Ok(buf) => buf,
                Err(e) => return io_error(e),
            };
            let Ok(msg) = Msg::decode(&bytes) else { return BAD_STREAM };
            drop(bytes);
            match msg {
                Msg::Bye { .. } => return CLOSED,
                Msg::Pong { .. } | Msg::Info { .. } | Msg::Monitors { .. } | Msg::Notice { .. } | Msg::Clipboard { .. } | Msg::Audio { .. } => {
                    continue
                }
                Msg::Pointer { x, y } => {
                    self.point(x, y);
                    continue;
                }
                Msg::Hidden { hidden } => {
                    self.hidden.store(hidden, SeqCst);
                    self.queue(if hidden { Msg::ReleaseAll } else { Msg::Refresh });
                }
                _ => {}
            }
            if self.display.lock().unwrap().apply(msg).is_err() {
                return BAD_STREAM;
            }
        }
        CANCELLED
    }
}
