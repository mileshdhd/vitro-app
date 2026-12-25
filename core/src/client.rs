//! Viewer side: turning what the person typed into an open, authenticated
//! connection.
use crate::code::{split_host_port, Target, DEFAULT_SERVER_PORT};
use crate::crypto::{known_handshake, sharing_handshake, DeviceKey, HsError, Role};
use crate::relay::{self, RelayError};
use crate::session::Conn;
use crate::transport::Transport;
use std::io;
use std::net::{SocketAddr, TcpStream};
use std::sync::mpsc;
use std::time::{Duration, Instant};

#[derive(Debug)]
pub enum ConnectError {
    /// A nine-digit ID was typed but no rendezvous server is configured.
    NoServer,
    /// The rendezvous server address in the settings is malformed.
    BadServerAddress,
    /// Nothing answered at the address.
    Unreachable(String),
    Relay(RelayError),
    Handshake(HsError),
    NotTrusted,
    DeviceUnavailable,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServerSettings {
    pub addr: String,
    pub key: String,
}

impl ServerSettings {
    pub fn is_set(&self) -> bool {
        !self.addr.trim().is_empty()
    }
    /// "host" or "host:port" from the settings as "host:port" for dialling.
    pub fn dial_addr(&self) -> Result<String, ConnectError> {
        let (host, port) = split_host_port(&self.addr, DEFAULT_SERVER_PORT).map_err(|_| ConnectError::BadServerAddress)?;
        Ok(join_host_port(&host, port))
    }
}

pub fn join_host_port(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

/// How this computer introduces itself to one that keeps a list of those
/// that connected: the key and the name on its card.
#[derive(Clone, Copy)]
pub struct Introduction<'a> {
    pub key: &'a DeviceKey,
    pub name: &'a str,
}

/// Opens a connection to the computer named by `target` and proves the
/// password. Blocks for as long as the network needs (up to about a minute
/// when the person at the other side is asked for permission).
pub fn connect(target: &Target, password: &str, server: &ServerSettings) -> Result<Conn, ConnectError> {
    connect_as(target, password, server, false, None)
}

/// The same for a computer that wants to be recognized the next time.
pub fn connect_introduced(target: &Target, password: &str, server: &ServerSettings, me: Introduction) -> Result<Conn, ConnectError> {
    connect_as(target, password, server, false, Some(me))
}

/// An explicit request from the person sharing this desktop. It can
/// connect to a direct address or an online peer and requires the receiver's approval.
pub fn offer_screen(target: &Target, password: &str) -> Result<Conn, ConnectError> {
    connect_as(target, password, &ServerSettings::default(), true, None)
}

/// Connect with the active Auto-P2P listener when possible. If the local
/// directory is still starting, a guest endpoint can place the call.
#[cfg(feature = "internet")]
pub fn connect_p2p(code: &str, password: &str, sharing: bool, ready: Option<crate::internet::Dialer>) -> Result<Conn, ConnectError> {
    let stream = crate::internet::dial(code, ready).map_err(|e| ConnectError::Unreachable(e.to_string()))?;
    authenticate(stream, password, sharing, None)
}

const DIAL_TIMEOUT: Duration = Duration::from_secs(8);

fn tcp(addr: SocketAddr, timeout: Duration) -> io::Result<TcpStream> {
    let socket = TcpStream::connect_timeout(&addr, timeout)?;
    socket.set_nodelay(true)?;
    Ok(socket)
}

/// Race the two literal IPs in a VD code. Both socket opens share one
/// deadline. Only the winner ever leaves this function for authentication.
/// The caller never waits for a blocked alternative to time out.
fn race_tcp(endpoints: [SocketAddr; 2]) -> io::Result<TcpStream> {
    let deadline = Instant::now() + DIAL_TIMEOUT;
    let (tx, rx) = mpsc::sync_channel(2);
    let mut last = io::Error::from(io::ErrorKind::TimedOut);
    for addr in endpoints {
        let sender = tx.clone();
        let worker = std::thread::Builder::new().spawn(move || {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if !remaining.is_zero() {
                // After the other socket wins the receiver is dropped, so a
                // late success immediately closes its unused connection.
                let _ = sender.send(tcp(addr, remaining));
            }
        });
        if let Err(error) = worker {
            last = error;
        }
    }
    drop(tx);
    while let Ok(attempt) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        match attempt {
            Ok(stream) => return Ok(stream),
            Err(error) => last = error,
        }
    }
    Err(last)
}

/// Shared by desktop, screen offers, phones and rooms. Only an explicitly
/// typed host name can require name resolution.
fn direct_stream(target: &Target) -> Result<TcpStream, ConnectError> {
    match target {
        Target::Direct(a) => tcp(SocketAddr::V4(*a), DIAL_TIMEOUT),
        Target::Direct6(a) => tcp(SocketAddr::V6(*a), DIAL_TIMEOUT),
        Target::Dual(v4, v6) => race_tcp([SocketAddr::V6(*v6), SocketAddr::V4(*v4)]),
        Target::Address(host, port) => relay::dial(&join_host_port(host, *port), DIAL_TIMEOUT),
        Target::Id(_) => return Err(ConnectError::NoServer),
        #[cfg(feature = "internet")]
        Target::Internet(_) => return Err(ConnectError::NoServer),
    }
    .map_err(|e| ConnectError::Unreachable(e.to_string()))
}

fn desktop_stream(target: &Target, server: &ServerSettings) -> Result<TcpStream, ConnectError> {
    if let Target::Id(id) = target {
        if !server.is_set() {
            return Err(ConnectError::NoServer);
        }
        return relay::connect(&server.dial_addr()?, &server.key, id).map_err(ConnectError::Relay);
    }
    direct_stream(target)
}

fn connect_as(target: &Target, password: &str, server: &ServerSettings, sharing: bool, me: Option<Introduction>) -> Result<Conn, ConnectError> {
    #[cfg(feature = "internet")]
    if let Target::Internet(code) = target {
        let stream = crate::internet::dial(code, None).map_err(|e| ConnectError::Unreachable(e.to_string()))?;
        return authenticate(stream, password, sharing, me);
    }
    authenticate(desktop_stream(target, server)?, password, sharing, me)
}

#[cfg(feature = "internet")]
pub use cancellable::{connect_cancellable, join_room_cancellable, offer_screen_cancellable, Cancel};

#[cfg(feature = "internet")]
mod cancellable {
    use super::*;
    use crate::internet::Dialer;
    use crate::session::Closer;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use tokio::sync::watch;

    // On Windows, shutdown on a cloned socket does not necessarily wake
    // a synchronous recv already in progress. Bound the wait during login,
    // including encrypted room approval. Restore ordinary blocking I/O
    // before handing an established session to the viewer.
    struct PendingTcp {
        stream: TcpStream,
        stop: Cancel,
        complete: Arc<AtomicBool>,
        limit: Duration,
        restored: bool,
    }
    impl io::Read for PendingTcp {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.restored {
                return self.stream.read(buf);
            }
            if self.complete.load(Ordering::Acquire) {
                self.stream.set_read_timeout(Some(self.limit))?;
                self.restored = true;
                return self.stream.read(buf);
            }
            let start = Instant::now();
            loop {
                if self.stop.is_cancelled() {
                    return Err(io::ErrorKind::ConnectionAborted.into());
                }
                match self.stream.read(buf) {
                    Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) && start.elapsed() < self.limit => continue,
                    r => return r,
                }
            }
        }
    }
    impl io::Write for PendingTcp {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if self.stop.is_cancelled() {
                return Err(io::ErrorKind::ConnectionAborted.into());
            }
            self.stream.write(buf)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.stream.flush()
        }
    }
    impl Transport for PendingTcp {
        fn read_limit(&mut self, wait: Duration) -> io::Result<()> {
            self.limit = wait;
            self.stream.set_read_timeout(Some(wait.min(Duration::from_millis(200))))
        }
        fn write_limit(&mut self, wait: Duration) -> io::Result<()> {
            self.stream.set_write_timeout(Some(wait))
        }
        fn secure(self, keys: &crate::crypto::Keys, role: Role) -> io::Result<Conn> {
            let w = self.stream.try_clone()?;
            let stop = self.stop.clone();
            let (reader, writer) = crate::crypto::channel(keys, role, Box::new(self), Box::new(w));
            Ok(Conn { link: crate::session::Link::Tcp, reader, writer, closer: Closer(Arc::new(move || stop.cancel())) })
        }
    }

    /// One handle per user-initiated attempt. Clones share cancellation.
    /// Dropping it after a successful handoff leaves the session running.
    #[derive(Clone)]
    pub struct Cancel(Arc<Attempt>);

    struct Attempt {
        stopped: watch::Sender<bool>,
        socket: Mutex<Option<Closer>>,
    }

    impl Default for Cancel {
        fn default() -> Self {
            Self(Arc::new(Attempt { stopped: watch::channel(false).0, socket: Mutex::new(None) }))
        }
    }

    impl Cancel {
        pub fn cancel(&self) {
            self.0.stopped.send_replace(true);
            let socket = self.0.socket.lock().unwrap().take();
            if let Some(socket) = socket {
                socket.close();
            }
        }

        pub fn is_cancelled(&self) -> bool {
            *self.0.stopped.borrow()
        }

        pub(crate) async fn cancelled(&self) {
            let mut rx = self.0.stopped.subscribe();
            let _ = rx.wait_for(|stopped| *stopped).await;
        }

        // The same lock covers the end of dialing and the beginning of
        // blocking authentication. A cancellation racing this handoff
        // closes the new socket even if cancel() ran before it existed.
        pub(crate) fn attach(&self, closer: Closer) -> io::Result<()> {
            let mut slot = self.0.socket.lock().unwrap();
            if self.is_cancelled() || slot.is_some() {
                drop(slot);
                closer.close();
                return Err(io::ErrorKind::Interrupted.into());
            }
            *slot = Some(closer);
            Ok(())
        }

        fn tcp(
            &self,
            dial: impl FnOnce() -> Result<TcpStream, ConnectError>,
            login: impl FnOnce(PendingTcp) -> Result<Conn, ConnectError>,
        ) -> Result<Conn, ConnectError> {
            if self.is_cancelled() {
                return Err(unreachable(io::ErrorKind::Interrupted.into()));
            }
            let stream = dial()?;
            let socket = stream.try_clone().map_err(unreachable)?;
            self.attach(Closer(Arc::new(move || {
                let _ = socket.shutdown(std::net::Shutdown::Both);
            })))
            .map_err(unreachable)?;
            let complete = Arc::new(AtomicBool::new(false));
            let conn = login(PendingTcp { stream, stop: self.clone(), complete: complete.clone(), limit: Duration::from_secs(45), restored: false })?;
            if self.is_cancelled() {
                return Err(unreachable(io::ErrorKind::Interrupted.into()));
            }
            complete.store(true, Ordering::Release);
            Ok(conn)
        }
    }

    fn unreachable(error: io::Error) -> ConnectError {
        ConnectError::Unreachable(error.to_string())
    }

    /// `ready` is the active Auto-P2P listener, which can place the call to
    /// a twelve-digit code.
    pub fn connect_cancellable(
        target: &Target,
        password: &str,
        server: &ServerSettings,
        ready: Option<Dialer>,
        me: Option<Introduction>,
        cancel: &Cancel,
    ) -> Result<Conn, ConnectError> {
        if let Target::Internet(code) = target {
            let stream = crate::internet::dial_cancellable(code, ready, cancel).map_err(unreachable)?;
            return authenticate(stream, password, false, me);
        }
        cancel.tcp(|| desktop_stream(target, server), |s| authenticate(s, password, false, me))
    }

    pub fn offer_screen_cancellable(target: &Target, password: &str, ready: Option<Dialer>, cancel: &Cancel) -> Result<Conn, ConnectError> {
        if let Target::Internet(code) = target {
            let stream = crate::internet::dial_cancellable(code, ready, cancel).map_err(unreachable)?;
            return authenticate(stream, password, true, None);
        }
        cancel.tcp(|| direct_stream(target), |s| authenticate(s, password, true, None))
    }

    pub fn join_room_cancellable(target: &Target, password: &str, name: &str, ready: Option<Dialer>, cancel: &Cancel) -> Result<Conn, ConnectError> {
        if let Target::Internet(code) = target {
            let stream = crate::internet::dial_cancellable(code, ready, cancel).map_err(unreachable)?;
            return room_login(stream, password, name);
        }
        cancel.tcp(|| direct_stream(target), |s| room_login(s, password, name))
    }
}

/// First authenticate the desktop and the permanent password as usual.
/// Only then send a proof made by the phone's per-PC Keystore key.
pub fn connect_device(
    target: &Target,
    password: &str,
    public: &[u8; 65],
    enroll: bool,
    sign: &mut dyn FnMut(&[u8; 32]) -> std::io::Result<Vec<u8>>,
) -> Result<Conn, ConnectError> {
    #[cfg(feature = "internet")]
    if let Target::Internet(code) = target {
        let stream = crate::internet::dial(code, None).map_err(|e| ConnectError::Unreachable(e.to_string()))?;
        return device_login(stream, password, public, enroll, sign);
    }
    device_login(direct_stream(target)?, password, public, enroll, sign)
}

fn device_login(
    mut stream: impl Transport,
    password: &str,
    public: &[u8; 65],
    enroll: bool,
    sign: &mut dyn FnMut(&[u8; 32]) -> std::io::Result<Vec<u8>>,
) -> Result<Conn, ConnectError> {
    use crate::crypto::{ST_BUSY, ST_DECLINED, ST_OK, ST_VERSION};
    let io = |e| ConnectError::Handshake(HsError::Io(e));
    stream.read_limit(Duration::from_secs(45)).map_err(io)?;
    stream.write_limit(Duration::from_secs(15)).map_err(io)?;
    let keys = crate::crypto::device_handshake(&mut stream, password).map_err(ConnectError::Handshake)?;
    let mut conn = stream.secure(&keys, Role::Client).map_err(io)?;
    let signature = sign(&keys.device_challenge(public, enroll)).map_err(|_| ConnectError::DeviceUnavailable)?;
    if !(8..=72).contains(&signature.len()) {
        return Err(ConnectError::NotTrusted);
    }
    let mut proof = vec![u8::from(enroll)];
    proof.extend_from_slice(public);
    proof.extend_from_slice(&signature);
    conn.writer.send(&proof).map_err(io)?;
    match conn.reader.recv_limited(17).map_err(io)?.as_slice() {
        [ST_OK] => Ok(conn),
        [ST_BUSY] => Err(ConnectError::Handshake(HsError::Busy)),
        [ST_DECLINED] => Err(ConnectError::Handshake(HsError::Declined)),
        [ST_VERSION] => Err(ConnectError::DeviceUnavailable),
        _ => Err(ConnectError::NotTrusted),
    }
}

/// The same addresses and encrypted transport as the desktop mode,
/// with an independent room password and a separate authenticated purpose.
pub fn join_room(
    target: &Target,
    password: &str,
    name: &str,
    #[cfg(feature = "internet")] ready: Option<crate::internet::Dialer>,
) -> Result<Conn, ConnectError> {
    #[cfg(feature = "internet")]
    if let Target::Internet(code) = target {
        let transport = crate::internet::dial(code, ready).map_err(|e| ConnectError::Unreachable(e.to_string()))?;
        return room_login(transport, password, name);
    }
    room_login(direct_stream(target)?, password, name)
}

fn room_login(mut stream: impl Transport, password: &str, name: &str) -> Result<Conn, ConnectError> {
    let io = |e: std::io::Error| ConnectError::Handshake(HsError::Io(e));
    stream.read_limit(Duration::from_secs(45)).map_err(io)?;
    stream.write_limit(Duration::from_secs(15)).map_err(io)?;
    let keys = crate::crypto::room_handshake(&mut stream, password).map_err(ConnectError::Handshake)?;
    let mut conn = stream.secure(&keys, Role::Client).map_err(io)?;
    conn.writer.send(crate::msg::clean_name(name, 32).as_bytes()).map_err(io)?;
    match conn.reader.recv_limited(64).map_err(io)?.as_slice() {
        [crate::crypto::ST_OK] => Ok(conn),
        [crate::crypto::ST_BUSY] => Err(ConnectError::Handshake(HsError::Busy)),
        _ => Err(ConnectError::Handshake(HsError::Declined)),
    }
}

fn authenticate(mut stream: impl Transport, password: &str, sharing: bool, me: Option<Introduction>) -> Result<Conn, ConnectError> {
    let io = |e: std::io::Error| ConnectError::Handshake(HsError::Io(e));
    stream.read_limit(Duration::from_secs(45)).map_err(io)?;
    stream.write_limit(Duration::from_secs(20)).map_err(io)?;
    let keys =
        if sharing { sharing_handshake(&mut stream, password) } else { known_handshake(&mut stream, password, me.map(|me| (me.key, me.name))) }
            .map_err(ConnectError::Handshake)?;
    stream.read_limit(Duration::from_secs(30)).map_err(io)?;
    stream.write_limit(Duration::from_secs(30)).map_err(io)?;
    stream.secure(&keys, Role::Client).map_err(io)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[cfg(feature = "internet")]
    #[test]
    fn cancel_interrupts_a_blocked_login_and_rejects_late_sockets() {
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        };
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let SocketAddr::V4(addr) = listener.local_addr().unwrap() else { unreachable!() };
        let cancel = Cancel::default();
        let worker = cancel.clone();
        let (sent, result) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            let failed = join_room_cancellable(&Target::Direct(addr), "test-only", "member", None, &worker).is_err();
            sent.send(failed).unwrap();
        });
        let (mut server, _) = listener.accept().unwrap();
        server.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        server.read_exact(&mut [0; 1]).unwrap();
        // Keep the server open and withhold its reply. A client ignoring
        // cancellation would stay blocked here for its full read timeout.
        cancel.cancel();
        cancel.cancel();
        assert!(result.recv_timeout(Duration::from_secs(3)).unwrap());
        thread.join().unwrap();
        let closed = Arc::new(AtomicBool::new(false));
        let flag = closed.clone();
        let late = crate::session::Closer(Arc::new(move || flag.store(true, Ordering::Release)));
        assert_eq!(cancel.attach(late).unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert!(closed.load(Ordering::Acquire));
    }

    #[test]
    fn dual_race_uses_one_stream_and_sends_nothing_to_the_loser() {
        let v4 = TcpListener::bind("127.0.0.1:0").unwrap();
        let v6 = TcpListener::bind("[::1]:0").unwrap();
        let SocketAddr::V4(a) = v4.local_addr().unwrap() else { unreachable!() };
        let SocketAddr::V6(b) = v6.local_addr().unwrap() else { unreachable!() };
        let mut winner = direct_stream(&Target::Dual(a, b)).unwrap();
        assert!(winner.nodelay().unwrap());
        let peer = winner.peer_addr().unwrap();
        winner.write_all(b"winner").unwrap();
        drop(winner);
        for listener in [v4, v6] {
            listener.set_nonblocking(true).unwrap();
            let deadline = Instant::now() + Duration::from_secs(3);
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(e) => panic!("missing local TCP attempt: {e}"),
                }
            };
            socket.set_nonblocking(false).unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let mut bytes = Vec::new();
            socket.read_to_end(&mut bytes).unwrap();
            if listener.local_addr().unwrap() == peer {
                assert_eq!(bytes, b"winner");
            } else {
                assert!(bytes.is_empty());
            }
        }
    }

    #[test]
    fn dual_race_can_win_on_either_ip_family_when_the_other_is_refused() {
        let v4 = TcpListener::bind("127.0.0.1:0").unwrap();
        let v6 = TcpListener::bind("[::1]:0").unwrap();
        let a = v4.local_addr().unwrap();
        let b = v6.local_addr().unwrap();
        drop(v4);
        assert_eq!(race_tcp([a, b]).unwrap().peer_addr().unwrap(), b);
        let v4 = TcpListener::bind("127.0.0.1:0").unwrap();
        let a = v4.local_addr().unwrap();
        drop(v6);
        assert_eq!(race_tcp([b, a]).unwrap().peer_addr().unwrap(), a);
    }
}
