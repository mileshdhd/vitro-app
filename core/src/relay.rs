//! Optional rendezvous server ("сервер связи").
//!
//! A computer behind a provider's NAT cannot be reached directly, so it keeps
//! an outgoing connection to a server that both sides can reach. The server
//! pairs a viewer with the host by its nine-digit ID and then only copies
//! bytes: the session inside is encrypted end to end and the server cannot
//! read or change it.
use crate::crypto::random_bytes;
use crate::wire::{bad, read_frame, write_frame, Rd, Wr, MAX_CONTROL};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::collections::HashMap;
use std::io::{self};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq;

const R_CHALLENGE: u8 = 1;
const R_HELLO: u8 = 2;
const R_RESULT: u8 = 3;
const R_INCOMING: u8 = 4;
const R_KEEPALIVE: u8 = 5;

const KIND_REGISTER: u8 = 1;
const KIND_CONNECT: u8 = 2;
const KIND_ACCEPT: u8 = 3;

const RES_OK: u8 = 0;
const RES_NOT_FOUND: u8 = 1;
const RES_DENIED: u8 = 2;
const RES_TAKEN: u8 = 3;
const RES_TIMEOUT: u8 = 4;
const RES_BUSY: u8 = 5;

/// Said by a host when it registers: it wants to be told where each viewer
/// calls from.
const CAP_VIEWER_ADDRESS: u8 = 1;
/// Calls one address may place through the server within a minute.
const CALLS_PER_MINUTE: u32 = 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelayError {
    /// The server did not answer.
    Unreachable,
    /// No computer with this ID is connected to the server right now.
    NotFound,
    /// The server key is wrong.
    Denied,
    /// Another computer holds this ID.
    Taken,
    /// The host did not pick up in time.
    Timeout,
    /// Too many calls from this address; the server asks to wait a minute.
    Busy,
    Protocol,
}

impl From<io::Error> for RelayError {
    fn from(_: io::Error) -> Self {
        RelayError::Unreachable
    }
}

fn mac(key: &str, nonce: &[u8], kind: u8, payload: &[u8]) -> [u8; 32] {
    let mut m = <Hmac<Sha256> as Mac>::new_from_slice(key.as_bytes()).expect("HMAC takes any key length");
    m.update(nonce);
    m.update(&[kind]);
    m.update(payload);
    m.finalize().into_bytes().into()
}

/// Connects to `host:port`, trying every address the name resolves to.
pub fn dial(addr: &str, timeout: Duration) -> io::Result<TcpStream> {
    let mut last = io::Error::new(io::ErrorKind::NotFound, "address did not resolve");
    for a in addr.to_socket_addrs()? {
        match TcpStream::connect_timeout(&a, timeout) {
            Ok(s) => {
                let _ = s.set_nodelay(true);
                return Ok(s);
            }
            Err(e) => last = e,
        }
    }
    Err(last)
}

fn hello(s: &mut TcpStream, key: &str, kind: u8, payload: &[u8]) -> Result<(), RelayError> {
    let ch = read_frame(s, MAX_CONTROL)?;
    if ch.len() != 17 || ch[0] != R_CHALLENGE {
        return Err(RelayError::Protocol);
    }
    let mut w = Wr::new(R_HELLO);
    w.u8(kind).bytes(payload).raw(&mac(key, &ch[1..], kind, payload));
    write_frame(s, &w.0)?;
    Ok(())
}

fn result(s: &mut TcpStream) -> Result<(), RelayError> {
    let r = read_frame(s, MAX_CONTROL)?;
    if r.len() != 2 || r[0] != R_RESULT {
        return Err(RelayError::Protocol);
    }
    match r[1] {
        RES_OK => Ok(()),
        RES_NOT_FOUND => Err(RelayError::NotFound),
        RES_DENIED => Err(RelayError::Denied),
        RES_TAKEN => Err(RelayError::Taken),
        RES_TIMEOUT => Err(RelayError::Timeout),
        RES_BUSY => Err(RelayError::Busy),
        _ => Err(RelayError::Protocol),
    }
}

fn open(server: &str, key: &str, kind: u8, payload: &[u8], wait: Duration) -> Result<TcpStream, RelayError> {
    let mut s = dial(server, Duration::from_secs(8))?;
    s.set_read_timeout(Some(Duration::from_secs(10)))?;
    s.set_write_timeout(Some(Duration::from_secs(10)))?;
    hello(&mut s, key, kind, payload)?;
    s.set_read_timeout(Some(wait))?;
    result(&mut s)?;
    Ok(s)
}

/// Viewer: asks the server for a connection to the host with this ID. The
/// returned stream leads straight to the host.
pub fn connect(server: &str, key: &str, id: &str) -> Result<TcpStream, RelayError> {
    open(server, key, KIND_CONNECT, id.as_bytes(), Duration::from_secs(25))
}

/// Host: picks up the connection the server announced with `token`.
pub fn accept(server: &str, key: &str, token: &[u8; 16]) -> Result<TcpStream, RelayError> {
    open(server, key, KIND_ACCEPT, token, Duration::from_secs(20))
}

/// A host's standing registration on the server.
pub struct Registration {
    stream: TcpStream,
    alive: Arc<AtomicBool>,
}

/// Host: registers `id`. `owner` is a random value the host keeps; it lets
/// the same computer take its ID back after a dropped connection and keeps
/// others from taking it.
pub fn register(server: &str, key: &str, id: &str, owner: &[u8; 16]) -> Result<Registration, RelayError> {
    let mut payload = id.as_bytes().to_vec();
    payload.extend_from_slice(owner);
    payload.push(CAP_VIEWER_ADDRESS);
    let stream = match open(server, key, KIND_REGISTER, &payload, Duration::from_secs(10)) {
        Ok(s) => s,
        // A server of version 0.1 hangs up on the longer request: ask the old way.
        Err(RelayError::Unreachable | RelayError::Protocol) => {
            payload.pop();
            open(server, key, KIND_REGISTER, &payload, Duration::from_secs(10))?
        }
        Err(e) => return Err(e),
    };
    stream.set_read_timeout(Some(Duration::from_secs(70)))?;
    let alive = Arc::new(AtomicBool::new(true));
    let mut ping = stream.try_clone()?;
    let flag = alive.clone();
    std::thread::spawn(move || {
        while flag.load(Ordering::SeqCst) {
            for _ in 0..40 {
                std::thread::sleep(Duration::from_millis(500));
                if !flag.load(Ordering::SeqCst) {
                    return;
                }
            }
            if write_frame(&mut ping, &[R_KEEPALIVE]).is_err() {
                return;
            }
        }
    });
    Ok(Registration { stream, alive })
}

impl Registration {
    /// Waits for the server to announce a viewer: the token to pick the
    /// connection up with and, if the server tells, the viewer's address.
    /// An error means the registration is gone and must be made again.
    pub fn next_incoming(&mut self) -> io::Result<([u8; 16], Option<IpAddr>)> {
        loop {
            let f = read_frame(&mut self.stream, MAX_CONTROL)?;
            match f.first() {
                Some(&R_INCOMING) if f.len() >= 17 => {
                    let token: [u8; 16] = f[1..17].try_into().unwrap();
                    let viewer = match f.len() - 17 {
                        4 => Some(IpAddr::V4(Ipv4Addr::from(<[u8; 4]>::try_from(&f[17..]).unwrap()))),
                        16 => Some(IpAddr::V6(Ipv6Addr::from(<[u8; 16]>::try_from(&f[17..]).unwrap()))),
                        _ => None,
                    };
                    return Ok((token, viewer));
                }
                Some(&R_KEEPALIVE) => continue,
                _ => return Err(bad("unexpected message from the server")),
            }
        }
    }

    /// A handle that ends the registration from another thread.
    pub fn closer(&self) -> impl Fn() + Send + Sync + 'static {
        let s = self.stream.try_clone();
        let alive = self.alive.clone();
        move || {
            alive.store(false, Ordering::SeqCst);
            if let Ok(s) = &s {
                let _ = s.shutdown(Shutdown::Both);
            }
        }
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::SeqCst);
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

// ─────────────────────────────── server ───────────────────────────────

pub struct ServerConfig {
    /// Shared key the programs must know to use this server; empty = open.
    pub key: String,
    pub max_connections: usize,
}

struct HostEntry {
    conn: u64,
    owner: [u8; 16],
    stream: Option<Arc<Mutex<TcpStream>>>,
    /// The host asked to be told where viewers call from.
    wants_address: bool,
    seen: Instant,
}

struct State {
    cfg: ServerConfig,
    hosts: Mutex<HashMap<String, HostEntry>>,
    pending: Mutex<HashMap<[u8; 16], SyncSender<TcpStream>>>,
    /// Calls placed lately, by address: when the count began and the count.
    calls: Mutex<HashMap<IpAddr, (Instant, u32)>>,
    live: AtomicUsize,
    next_conn: AtomicU64,
    log: Arc<dyn Fn(String) + Send + Sync>,
}

/// How long an ID stays reserved for its owner after it went offline.
const RESERVE: Duration = Duration::from_secs(30 * 24 * 3600);

/// Runs the server on `listener` until `stop` is set. Blocks.
pub fn serve(listener: TcpListener, cfg: ServerConfig, stop: Arc<AtomicBool>, log: Arc<dyn Fn(String) + Send + Sync>) {
    let state = Arc::new(State {
        cfg,
        hosts: Mutex::new(HashMap::new()),
        pending: Mutex::new(HashMap::new()),
        calls: Mutex::new(HashMap::new()),
        live: AtomicUsize::new(0),
        next_conn: AtomicU64::new(1),
        log,
    });
    let _ = listener.set_nonblocking(true);
    let mut ready = crate::transport::AcceptWait::new(&listener);
    while !stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, peer)) => {
                let _ = stream.set_nonblocking(false);
                if state.live.load(Ordering::SeqCst) >= state.cfg.max_connections {
                    continue; // dropped: the server is full
                }
                state.live.fetch_add(1, Ordering::SeqCst);
                let st = state.clone();
                std::thread::spawn(move || {
                    let _ = handle(stream, &st, peer.ip());
                    st.live.fetch_sub(1, Ordering::SeqCst);
                });
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => ready.wait(),
            Err(_) => std::thread::sleep(Duration::from_millis(200)),
        }
    }
}

fn send_result(s: &mut TcpStream, code: u8) -> io::Result<()> {
    write_frame(s, &[R_RESULT, code])
}

fn valid_id(id: &str) -> bool {
    id.len() == 9 && id.bytes().all(|b| b.is_ascii_digit())
}

/// An IPv4 address that arrived over an IPv6 socket, in its plain form.
fn plain(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        v4 => v4,
    }
}

fn handle(mut stream: TcpStream, st: &Arc<State>, peer_ip: IpAddr) -> io::Result<()> {
    let peer_ip = plain(peer_ip);
    let peer = peer_ip.to_string();
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(Duration::from_secs(15)))?;
    stream.set_write_timeout(Some(Duration::from_secs(15)))?;
    let nonce = random_bytes::<16>();
    let mut ch = Wr::new(R_CHALLENGE);
    ch.raw(&nonce);
    write_frame(&mut stream, &ch.0)?;

    let frame = read_frame(&mut stream, MAX_CONTROL)?;
    let mut rd = Rd::new(&frame);
    if rd.u8()? != R_HELLO {
        return Err(bad("expected hello"));
    }
    let kind = rd.u8()?;
    let payload = rd.bytes()?.to_vec();
    let their_mac: [u8; 32] = rd.array()?;
    if !st.cfg.key.is_empty() && !bool::from(their_mac.ct_eq(&mac(&st.cfg.key, &nonce, kind, &payload))) {
        (st.log)(format!("{peer}: wrong server key"));
        return send_result(&mut stream, RES_DENIED);
    }

    match kind {
        KIND_REGISTER => {
            if payload.len() != 25 && payload.len() != 26 {
                return Err(bad("bad registration"));
            }
            let id = String::from_utf8_lossy(&payload[..9]).to_string();
            let owner: [u8; 16] = payload[9..25].try_into().unwrap();
            let wants_address = payload.get(25).is_some_and(|caps| caps & CAP_VIEWER_ADDRESS != 0);
            if !valid_id(&id) {
                return Err(bad("bad id"));
            }
            let conn = st.next_conn.fetch_add(1, Ordering::SeqCst);
            let shared = Arc::new(Mutex::new(stream.try_clone()?));
            {
                let mut hosts = st.hosts.lock().unwrap();
                hosts.retain(|_, e| e.stream.is_some() || e.seen.elapsed() < RESERVE);
                if let Some(old) = hosts.get(&id) {
                    if !bool::from(old.owner.ct_eq(&owner)) {
                        drop(hosts);
                        (st.log)(format!("{peer}: ID {id} belongs to another computer"));
                        return send_result(&mut stream, RES_TAKEN);
                    }
                    // The same computer came back: drop its stale connection.
                    if let Some(s) = &old.stream {
                        let _ = s.lock().unwrap().shutdown(Shutdown::Both);
                    }
                }
                hosts.insert(id.clone(), HostEntry { conn, owner, stream: Some(shared.clone()), wants_address, seen: Instant::now() });
            }
            send_result(&mut stream, RES_OK)?;
            (st.log)(format!("{peer}: host {id} is online"));
            stream.set_read_timeout(Some(Duration::from_secs(90)))?;
            loop {
                match read_frame(&mut stream, MAX_CONTROL) {
                    Ok(f) if f.first() == Some(&R_KEEPALIVE) => {
                        if write_frame(&mut *shared.lock().unwrap(), &[R_KEEPALIVE]).is_err() {
                            break;
                        }
                    }
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
            let mut hosts = st.hosts.lock().unwrap();
            if let Some(e) = hosts.get_mut(&id) {
                if e.conn == conn {
                    e.stream = None;
                    e.seen = Instant::now();
                    (st.log)(format!("host {id} went offline"));
                }
            }
            Ok(())
        }
        KIND_CONNECT => {
            let id = String::from_utf8_lossy(&payload).to_string();
            {
                // One address cannot keep a host busy answering its calls.
                let mut calls = st.calls.lock().unwrap();
                let now = Instant::now();
                if calls.len() > 10_000 {
                    calls.retain(|_, (since, _)| now.duration_since(*since) < Duration::from_secs(60));
                }
                let entry = calls.entry(peer_ip).or_insert((now, 0));
                if now.duration_since(entry.0) >= Duration::from_secs(60) {
                    *entry = (now, 0);
                }
                entry.1 += 1;
                if entry.1 > CALLS_PER_MINUTE {
                    drop(calls);
                    return send_result(&mut stream, RES_BUSY);
                }
            }
            let host = st.hosts.lock().unwrap().get(&id).and_then(|e| e.stream.clone().map(|s| (s, e.wants_address)));
            let Some((host, wants_address)) = host else {
                return send_result(&mut stream, RES_NOT_FOUND);
            };
            let token = random_bytes::<16>();
            let (tx, rx) = sync_channel::<TcpStream>(1);
            st.pending.lock().unwrap().insert(token, tx);
            let mut inc = Wr::new(R_INCOMING);
            inc.raw(&token);
            if wants_address {
                match peer_ip {
                    IpAddr::V4(a) => inc.raw(&a.octets()),
                    IpAddr::V6(a) => inc.raw(&a.octets()),
                };
            }
            if write_frame(&mut *host.lock().unwrap(), &inc.0).is_err() {
                st.pending.lock().unwrap().remove(&token);
                return send_result(&mut stream, RES_NOT_FOUND);
            }
            let got = rx.recv_timeout(Duration::from_secs(15));
            st.pending.lock().unwrap().remove(&token);
            let Ok(mut host_stream) = got else {
                return send_result(&mut stream, RES_TIMEOUT);
            };
            send_result(&mut host_stream, RES_OK)?;
            send_result(&mut stream, RES_OK)?;
            (st.log)(format!("{peer}: session with host {id} started"));
            splice(stream, host_stream);
            (st.log)(format!("{peer}: session with host {id} ended"));
            Ok(())
        }
        KIND_ACCEPT => {
            let Ok(token) = <[u8; 16]>::try_from(&payload[..]) else {
                return Err(bad("bad token"));
            };
            let tx = st.pending.lock().unwrap().remove(&token);
            match tx {
                Some(tx) => {
                    let _ = tx.send(stream);
                    Ok(())
                }
                None => send_result(&mut stream, RES_NOT_FOUND),
            }
        }
        _ => Err(bad("unknown request")),
    }
}

/// Copies bytes both ways until either side closes.
fn splice(a: TcpStream, b: TcpStream) {
    for s in [&a, &b] {
        let _ = s.set_read_timeout(None);
        let _ = s.set_write_timeout(Some(Duration::from_secs(60)));
    }
    let (Ok(a2), Ok(b2)) = (a.try_clone(), b.try_clone()) else {
        return;
    };
    let t = std::thread::spawn(move || {
        let _ = io::copy(&mut &a2, &mut &b2);
        let _ = a2.shutdown(Shutdown::Both);
        let _ = b2.shutdown(Shutdown::Both);
    });
    let _ = io::copy(&mut &b, &mut &a);
    let _ = a.shutdown(Shutdown::Both);
    let _ = b.shutdown(Shutdown::Both);
    let _ = t.join();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    fn start(key: &str) -> (String, Arc<AtomicBool>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap().to_string();
        let stop = Arc::new(AtomicBool::new(false));
        let cfg = ServerConfig { key: key.into(), max_connections: 64 };
        let s = stop.clone();
        std::thread::spawn(move || serve(l, cfg, s, Arc::new(|_| {})));
        (addr, stop)
    }

    #[test]
    fn viewer_reaches_host_through_the_server() {
        let (addr, stop) = start("secret");
        let owner = [7u8; 16];
        let mut reg = register(&addr, "secret", "123456789", &owner).unwrap();
        let a2 = addr.clone();
        let host = std::thread::spawn(move || {
            let (token, viewer) = reg.next_incoming().unwrap();
            assert_eq!(viewer, Some(IpAddr::V4(Ipv4Addr::LOCALHOST)), "the host is told where the viewer calls from");
            let mut s = accept(&a2, "secret", &token).unwrap();
            let mut buf = [0u8; 5];
            s.read_exact(&mut buf).unwrap();
            assert_eq!(&buf, b"hello");
            s.write_all(b"world").unwrap();
        });
        let mut v = connect(&addr, "secret", "123456789").unwrap();
        v.write_all(b"hello").unwrap();
        let mut buf = [0u8; 5];
        v.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"world");
        host.join().unwrap();
        stop.store(true, Ordering::SeqCst);
    }

    #[test]
    fn errors_are_told_apart() {
        let (addr, stop) = start("secret");
        assert_eq!(connect(&addr, "secret", "111111111").err(), Some(RelayError::NotFound));
        assert_eq!(connect(&addr, "wrong", "111111111").err(), Some(RelayError::Denied));
        assert_eq!(register(&addr, "wrong", "123456789", &[1; 16]).err(), Some(RelayError::Denied));
        let _reg = register(&addr, "secret", "123456789", &[1; 16]).unwrap();
        // Another computer cannot take the ID, the same one can come back.
        assert_eq!(register(&addr, "secret", "123456789", &[2; 16]).err(), Some(RelayError::Taken));
        let _again = register(&addr, "secret", "123456789", &[1; 16]).unwrap();
        assert_eq!(connect("127.0.0.1:1", "secret", "123456789").err(), Some(RelayError::Unreachable));
        stop.store(true, Ordering::SeqCst);
    }

    #[test]
    fn one_address_cannot_call_without_end() {
        let (addr, stop) = start("");
        for _ in 0..CALLS_PER_MINUTE {
            assert_eq!(connect(&addr, "", "333333333").err(), Some(RelayError::NotFound));
        }
        assert_eq!(connect(&addr, "", "333333333").err(), Some(RelayError::Busy));
        stop.store(true, Ordering::SeqCst);
    }

    #[test]
    fn id_stays_reserved_while_the_owner_is_offline() {
        let (addr, stop) = start("");
        drop(register(&addr, "", "222222222", &[5; 16]).unwrap());
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(connect(&addr, "", "222222222").err(), Some(RelayError::NotFound));
        assert_eq!(register(&addr, "", "222222222", &[6; 16]).err(), Some(RelayError::Taken));
        assert!(register(&addr, "any key works on an open server", "222222222", &[5; 16]).is_ok());
        stop.store(true, Ordering::SeqCst);
    }
}
