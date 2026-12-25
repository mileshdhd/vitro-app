//! Numeric Internet addresses for attended sessions.
//!
//! The directory is public and untrusted. It returns only a 32-byte public
//! endpoint ID. Even somebody running a replacement directory cannot learn
//! the session password from it. The real listener has its own independent,
//! randomly generated identity and requires Vitro authentication and consent.
use crate::crypto::{channel, Keys, Role};
use crate::hostsvc::{serve_stream, HostState, ListenerScope, Platform};
use crate::session::{Closer, Conn};
use crate::transport::Transport;
use iroh::defaults::prod;
use iroh::endpoint::{presets, Connection, Incoming, RecvStream, SendStream};
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayMode, RelayUrl, SecretKey, Watcher};
use sha2::{Digest, Sha256};
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::runtime::{Builder, Runtime};
use tokio::sync::Semaphore;
use tokio::time::timeout;

const ALPN: &[u8] = b"vitro/desktop/2";
const VPN_ALPN: &[u8] = b"vitro/ip/1";
const DIRECTORY: &[u8] = b"vitro/public-directory/1";
const CONNECT_WAIT: Duration = Duration::from_secs(15);
// Internet clients share a single rate-limit bucket, regardless of how
// often a client changes its endpoint ID.
const GUEST: IpAddr = IpAddr::V4(Ipv4Addr::UNSPECIFIED);

fn runtime() -> &'static Runtime {
    static RUNTIME: OnceLock<Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| Builder::new_multi_thread().worker_threads(2).enable_all().build().expect("Vitro Internet runtime"))
}

// Stable wire ordering, independent of RelayMap iteration order. Nothing
// typed or pasted into the code field can supply a custom relay URL.
fn regions() -> &'static [RelayUrl; 4] {
    static URLS: OnceLock<[RelayUrl; 4]> = OnceLock::new();
    URLS.get_or_init(|| {
        [prod::default_eu_relay().url, prod::default_na_east_relay().url, prod::default_na_west_relay().url, prod::default_ap_relay().url]
    })
}

fn number(id: EndpointId, region: usize) -> String {
    let digest = Sha256::new().chain_update(b"vitro/address/v1").chain_update(id.as_bytes()).finalize();
    let n = u64::from_be_bytes(digest[..8].try_into().unwrap()) % 10_000_000_000;
    let body = format!("{}{n:010}", region + 1);
    let digits: Vec<_> = body.bytes().map(|v| v - b'0').collect();
    format!("{body}{}", crate::code::luhn_digit(&digits))
}

/// The region that a valid code names.
fn region_in(code: &str) -> usize {
    (code.as_bytes()[0] - b'1') as usize
}

/// Where a listener tries next after it lost its region or could not reach
/// it: `last` is the region of its code.
fn next_region(last: Option<usize>, pinned: bool) -> Option<usize> {
    last.filter(|_| pinned)
}

// A well-known public mailbox for the number. This is a naming convention,
// not a credential. It has no private data and cannot speak desktop ALPN.
fn mailbox(code: &str) -> SecretKey {
    let name = Sha256::new().chain_update(DIRECTORY).chain_update(code.as_bytes()).finalize();
    SecretKey::from_bytes(&name.into())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Waiting,
    Ready(String),
    Offline,
}

/// A warm endpoint can place calls too. Reusing the host's socket means
/// the first click need not establish another relay session or query NAT.
#[derive(Clone)]
pub struct Dialer(Endpoint);

struct State {
    status: Status,
    dialer: Option<Dialer>,
    /// The region of the last code that worked.
    region: Option<usize>,
}

// A numeric mailbox advertises a single endpoint with one protocol. A
// virtual network never registers a desktop listener, even temporarily.
enum Destination {
    Host { host: Arc<HostState>, platform: Arc<dyn Platform>, scope: ListenerScope },
    Vpn { accept: Arc<dyn Fn(Peer) + Send + Sync>, permits: Arc<Semaphore> },
    Inactive,
}

impl ListenerScope {
    fn valid_for(&self, host: &HostState) -> bool {
        match self {
            Self::Any => true,
            Self::Desktop => host.room().is_none(),
            Self::Room(room) => !room.stopped() && host.room().is_some_and(|r| Arc::ptr_eq(&r, room)),
        }
    }
}

impl Destination {
    fn vpn(accept: Arc<dyn Fn(Peer) + Send + Sync>) -> Self {
        Self::Vpn { accept, permits: Arc::new(Semaphore::new(10)) }
    }

    fn valid(&self) -> bool {
        match self {
            Self::Host { host, scope, .. } => scope.valid_for(host),
            Self::Vpn { .. } => true,
            Self::Inactive => false,
        }
    }

    fn alpn(&self) -> &'static [u8] {
        match self {
            Self::Vpn { .. } => VPN_ALPN,
            _ => ALPN,
        }
    }
}

struct Listener {
    destination: Destination,
    stop: AtomicBool,
    /// The code must stay the same: see `Internet::keep_code`.
    pinned: AtomicBool,
}

impl Listener {
    fn new(destination: Destination) -> Arc<Self> {
        Arc::new(Self { destination, stop: AtomicBool::new(false), pinned: AtomicBool::new(false) })
    }

    fn active(&self) -> bool {
        if self.stop.load(Ordering::SeqCst) {
            return false;
        }
        if !self.destination.valid() {
            self.stop.store(true, Ordering::SeqCst);
            return false;
        }
        true
    }

    // Reserve before starting a QUIC handshake. Retain the same budget
    // over relay reconnections and until the blocking callback returns.
    fn reserve(self: &Arc<Self>) -> Option<Box<dyn FnOnce(Peer) + Send>> {
        if !self.active() {
            return None;
        }
        let listener = self.clone();
        match &self.destination {
            Destination::Host { host, .. } => {
                let place = host.admit(GUEST)?;
                Some(Box::new(move |peer| {
                    if let Destination::Host { host, platform, scope } = &listener.destination {
                        // HostState rechecks this exact scope while holding
                        // its lock, together with the credentials it selects.
                        if listener.active() {
                            serve_stream(peer, GUEST, false, host, platform, &listener.stop, true, scope);
                        }
                    }
                    drop(place);
                }))
            }
            Destination::Vpn { accept, permits } => {
                let permit = permits.clone().try_acquire_owned().ok()?;
                let accept = accept.clone();
                Some(Box::new(move |peer| {
                    if listener.active() {
                        accept(peer);
                    }
                    drop(permit);
                }))
            }
            Destination::Inactive => None,
        }
    }
}

pub struct Internet {
    listener: Arc<Listener>,
    state: Arc<Mutex<State>>,
    task: tokio::task::JoinHandle<()>,
}

impl Internet {
    pub fn start(
        identity: [u8; 32],
        preferred: Option<usize>,
        host: Arc<HostState>,
        platform: Arc<dyn Platform>,
        notify: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        Self::spawn(identity, preferred, Destination::Host { host, platform, scope: ListenerScope::Any }, notify)
    }

    /// A persistent desktop address cannot be reused to enter a room.
    pub fn start_desktop(
        identity: [u8; 32],
        preferred: Option<usize>,
        host: Arc<HostState>,
        platform: Arc<dyn Platform>,
        notify: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        Self::spawn(identity, preferred, Destination::Host { host, platform, scope: ListenerScope::Desktop }, notify)
    }

    /// An ephemeral room address dies with this room. It is never a way
    /// to reach the owner's ordinary credentials or another room.
    pub fn start_room(preferred: Option<usize>, host: Arc<HostState>, platform: Arc<dyn Platform>, notify: Arc<dyn Fn() + Send + Sync>) -> Self {
        let destination = match host.room() {
            Some(room) => Destination::Host { host, platform, scope: ListenerScope::Room(room) },
            None => Destination::Inactive,
        };
        Self::spawn(crate::crypto::random_bytes(), preferred, destination, notify)
    }

    /// Dedicated VPN transport. The caller must authenticate and approve
    /// each peer before admitting packets to the virtual network.
    pub fn start_vpn(accept: Arc<dyn Fn(Peer) + Send + Sync>, notify: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self::spawn(crate::crypto::random_bytes(), None, Destination::vpn(accept), notify)
    }

    fn spawn(identity: [u8; 32], preferred: Option<usize>, destination: Destination, notify: Arc<dyn Fn() + Send + Sync>) -> Self {
        let listener = Listener::new(destination);
        let preferred = preferred.filter(|&n| n < regions().len());
        let state = Arc::new(Mutex::new(State { status: Status::Waiting, dialer: None, region: preferred }));
        let (live, shared) = (listener.clone(), state.clone());
        let task = runtime().spawn(async move {
            let update = |new, ep: Option<&Endpoint>| {
                let mut old = shared.lock().unwrap();
                if new != old.status {
                    if let Status::Ready(code) = &new {
                        old.region = Some(region_in(code));
                    }
                    old.status = new;
                    old.dialer = ep.cloned().map(Dialer);
                    drop(old);
                    notify();
                }
            };
            if !live.active() {
                return;
            }
            // The last region that worked comes first.
            let mut region = preferred;
            while live.active() {
                let _ = listen(&identity, region, &live, &update).await;
                let before = region;
                region = next_region(shared.lock().unwrap().region, live.pinned.load(Ordering::SeqCst));
                if before.is_some() && region.is_none() {
                    update(Status::Waiting, None);
                    continue;
                }
                update(Status::Offline, None);
                if live.active() {
                    tokio::time::sleep(Duration::from_secs(4)).await;
                }
            }
            update(Status::Offline, None);
        });
        Self { listener, state, task }
    }

    /// With `on` the code stays the same whatever happens: after a break the
    /// listener comes back in the region of the code and never moves to
    /// another one, since those who have the code would not find it there.
    /// Otherwise it looks for the nearest region again.
    pub fn keep_code(&self, on: bool) {
        self.listener.pinned.store(on, Ordering::SeqCst);
    }

    pub fn connected_region(&self) -> Option<usize> {
        match self.status() {
            Status::Ready(code) => Some(region_in(&code)),
            _ => None,
        }
    }

    pub fn status(&self) -> Status {
        if !self.listener.active() {
            return Status::Offline;
        }
        self.state.lock().unwrap().status.clone()
    }

    pub fn dialer(&self) -> Option<Dialer> {
        if !self.listener.active() || self.listener.destination.alpn() != ALPN {
            return None;
        }
        self.state.lock().unwrap().dialer.clone()
    }
}

impl Drop for Internet {
    fn drop(&mut self) {
        self.listener.stop.store(true, Ordering::SeqCst);
        self.task.abort();
    }
}

async fn endpoint(identity: &[u8; 32], preferred: Option<usize>, alpn: &[u8]) -> io::Result<Endpoint> {
    let mode = preferred.map_or(RelayMode::Default, |n| RelayMode::Custom(regions()[n].clone().into()));
    Endpoint::builder(presets::Minimal)
        .secret_key(SecretKey::from_bytes(identity))
        .relay_mode(mode)
        .alpns(vec![alpn.to_vec()])
        .bind()
        .await
        .map_err(io::Error::other)
}

fn region_of(ep: &Endpoint) -> Option<usize> {
    let available = ep.home_relay_status().get();
    let relay = available.iter().find(|r| r.is_connected())?;
    regions().iter().position(|url| url == relay.url())
}

async fn directory(code: &str, region: usize) -> io::Result<Endpoint> {
    Endpoint::builder(presets::Minimal)
        .clear_ip_transports()
        .secret_key(mailbox(code))
        .relay_mode(RelayMode::Custom(regions()[region].clone().into()))
        .alpns(vec![DIRECTORY.to_vec()])
        .bind()
        .await
        .map_err(io::Error::other)
}

async fn publish(incoming: Incoming, id: EndpointId, active: impl FnOnce() -> bool) -> io::Result<()> {
    let conn = incoming.await.map_err(io::Error::other)?;
    let mut tx = conn.open_uni().await.map_err(io::Error::other)?;
    if !active() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    tx.write_all(id.as_bytes()).await.map_err(io::Error::other)?;
    tx.finish().map_err(io::Error::other)?;
    let _ = tx.stopped().await;
    Ok(())
}

async fn listen(identity: &[u8; 32], preferred: Option<usize>, live: &Arc<Listener>, update: &impl Fn(Status, Option<&Endpoint>)) -> io::Result<()> {
    let ep = timeout(CONNECT_WAIT, endpoint(identity, preferred, live.destination.alpn())).await??;
    // With a saved region the directory and data connections warm up in
    // parallel. The code is shown only after both are online.
    let region = match preferred {
        Some(n) => n,
        None => {
            timeout(CONNECT_WAIT, ep.online()).await?;
            region_of(&ep).ok_or(io::ErrorKind::NotConnected)?
        }
    };
    if !live.active() {
        return Ok(());
    }
    let code = number(ep.id(), region);
    let book = timeout(CONNECT_WAIT, directory(&code, region)).await??;
    let permits = Arc::new(Semaphore::new(8));
    let mut last_online = Instant::now();
    let mut last_tick = Instant::now();
    let mut patience = if preferred.is_some() { Duration::from_secs(7) } else { CONNECT_WAIT };
    let mut heartbeat = tokio::time::interval(Duration::from_millis(350));
    while live.active() {
        tokio::select! {
            _ = heartbeat.tick() => {
                if !live.active() {return Ok(());}
                if last_tick.elapsed() >= Duration::from_secs(20) {
                    if let Destination::Host {host,..}=&live.destination {host.tick();}
                    last_tick = Instant::now();
                }
                let current = region_of(&ep);
                if current == Some(region) && region_of(&book) == Some(region) {
                    last_online = Instant::now();
                    patience = CONNECT_WAIT;
                    update(Status::Ready(code.clone()), Some(&ep));
                } else if last_online.elapsed() >= patience || current.is_some_and(|n| n != region) {
                    return Err(io::ErrorKind::NotConnected.into());
                } else {
                    update(Status::Waiting, None);
                }
            }
            incoming = book.accept() => {
                let incoming = incoming.ok_or(io::ErrorKind::NotConnected)?;
                let Ok(permit) = permits.clone().try_acquire_owned() else {
                    incoming.refuse();
                    continue;
                };
                let id = ep.id();
                let live = live.clone();
                tokio::spawn(async move {
                    let _ = timeout(Duration::from_secs(5), publish(incoming, id, || live.active())).await;
                    drop(permit);
                });
            }
            incoming = ep.accept() => {
                let incoming = incoming.ok_or(io::ErrorKind::NotConnected)?;
                let Some(serve) = live.reserve() else {
                    incoming.refuse();
                    continue;
                };
                let ep = ep.clone();
                tokio::spawn(async move {
                    let accept = async {
                        let conn = incoming.await.ok()?;
                        let (tx, rx) = conn.accept_bi().await.ok()?;
                        Some(Peer::new(ep, conn, tx, rx))
                    };
                    if let Ok(Some(peer)) = timeout(CONNECT_WAIT, accept).await {
                        let _ = std::thread::Builder::new().spawn(move || serve(peer));
                    }
                });
            }
        }
    }
    Ok(())
}

async fn resolve(ep: &Endpoint, code: &str, region: usize) -> io::Result<EndpointId> {
    let addr = EndpointAddr::new(mailbox(code).public()).with_relay_url(regions()[region].clone());
    let conn = ep.connect(addr, DIRECTORY).await.map_err(io::Error::other)?;
    let mut rx = conn.accept_uni().await.map_err(io::Error::other)?;
    let bytes = rx.read_to_end(32).await.map_err(io::Error::other)?;
    let raw = bytes.try_into().map_err(|_| io::ErrorKind::InvalidData)?;
    let id = EndpointId::from_bytes(&raw).map_err(io::Error::other)?;
    if number(id, region) != code {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(id)
}

async fn call(ep: Endpoint, code: &str, alpn: &[u8]) -> io::Result<Peer> {
    let Ok(crate::code::Target::Internet(canonical)) = crate::code::parse_target(code) else {
        return Err(io::ErrorKind::InvalidInput.into());
    };
    let region = region_in(&canonical);
    let id = resolve(&ep, &canonical, region).await?;
    let addr = EndpointAddr::new(id).with_relay_url(regions()[region].clone());
    let conn = ep.connect(addr, alpn).await.map_err(io::Error::other)?;
    let (tx, rx) = conn.open_bi().await.map_err(io::Error::other)?;
    Ok(Peer::new(ep, conn, tx, rx))
}

pub(crate) fn dial(code: &str, ready: Option<Dialer>) -> io::Result<Peer> {
    dial_as(code, ready, ALPN, None)
}

pub(crate) fn dial_cancellable(code: &str, ready: Option<Dialer>, cancel: &crate::client::Cancel) -> io::Result<Peer> {
    dial_as(code, ready, ALPN, Some(cancel))
}

/// Opens only the virtual-network protocol, never a desktop session.
pub(crate) fn dial_vpn(code: &str, cancel: &crate::client::Cancel) -> io::Result<Peer> {
    dial_as(code, None, VPN_ALPN, Some(cancel))
}

fn dial_as(code: &str, ready: Option<Dialer>, alpn: &[u8], cancel: Option<&crate::client::Cancel>) -> io::Result<Peer> {
    if !matches!(crate::code::parse_target(code), Ok(crate::code::Target::Internet(_))) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    runtime().block_on(async {
        let dial = timeout(CONNECT_WAIT, async {
            let ep = match ready {
                Some(Dialer(ep)) => ep,
                None => Endpoint::builder(presets::Minimal).relay_mode(RelayMode::Default).bind().await.map_err(io::Error::other)?,
            };
            call(ep, code, alpn).await
        });
        let Some(cancel) = cancel else {
            return dial.await?;
        };
        // Stop before binding, during directory lookup, or in the QUIC
        // handshake. Never close an endpoint shared with another session.
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(io::ErrorKind::Interrupted.into()),
            result = dial => {
                let peer = result??;
                let conn = peer.writer.conn.clone();
                cancel.attach(Closer(Arc::new(move || conn.close(0u8.into(), b"cancelled"))))?;
                Ok(peer)
            }
        }
    })
}

/// The synchronous session already has independent reader and writer
/// threads. Drive a single ordered QUIC stream on them without buffering
/// whole frames in a second queue.
pub struct Peer {
    reader: Reader,
    writer: Writer,
}

struct Reader {
    rx: RecvStream,
    limit: Duration,
}

struct Writer {
    tx: SendStream,
    limit: Duration,
    endpoint: Endpoint,
    conn: Connection,
}

impl Peer {
    fn new(endpoint: Endpoint, conn: Connection, tx: SendStream, rx: RecvStream) -> Self {
        let limit = CONNECT_WAIT;
        Self { reader: Reader { rx, limit }, writer: Writer { tx, limit, endpoint, conn } }
    }
}

impl Read for Reader {
    fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
        runtime().block_on(async { timeout(self.limit, AsyncReadExt::read(&mut self.rx, data)).await? })
    }
}

impl Write for Writer {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        runtime().block_on(async { timeout(self.limit, AsyncWriteExt::write(&mut self.tx, data)).await? })
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        // Allow the last handshake result (e.g. declined) to reach the caller.
        if self.tx.finish().is_ok() {
            let (ep, conn, stopped) = (self.endpoint.clone(), self.conn.clone(), self.tx.stopped());
            runtime().spawn(async move {
                let _ = timeout(Duration::from_secs(2), stopped).await;
                drop((ep, conn));
            });
        }
    }
}

impl Read for Peer {
    fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
        self.reader.read(data)
    }
}

impl Write for Peer {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.writer.write(data)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.writer.flush()
    }
}

impl Transport for Peer {
    fn read_limit(&mut self, wait: Duration) -> io::Result<()> {
        self.reader.limit = wait;
        Ok(())
    }
    fn write_limit(&mut self, wait: Duration) -> io::Result<()> {
        self.writer.limit = wait;
        Ok(())
    }
    fn secure(self, keys: &Keys, role: Role) -> io::Result<Conn> {
        let conn = self.writer.conn.clone();
        let link = crate::session::Link::Auto(conn.clone());
        let (reader, writer) = channel(keys, role, Box::new(self.reader), Box::new(self.writer));
        let closed = AtomicBool::new(false);
        let closer = Closer(Arc::new(move || {
            if !closed.swap(true, Ordering::SeqCst) {
                let conn = conn.clone();
                runtime().spawn(async move {
                    // Give a final Bye a chance to arrive before waking the reader.
                    tokio::time::sleep(Duration::from_millis(180)).await;
                    conn.close(0u8.into(), b"done");
                });
            }
        }));
        Ok(Conn { reader, writer, closer, link })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelled_dial_stops_before_network_startup() {
        let cancel = crate::client::Cancel::default();
        cancel.cancel();
        let code = number(SecretKey::from_bytes(&crate::crypto::random_bytes()).public(), 0);
        assert!(matches!(dial_cancellable(&code, None, &cancel), Err(e) if e.kind() == io::ErrorKind::Interrupted));
    }

    #[test]
    #[ignore = "requires the public iroh test network"]
    fn numeric_code_works_even_without_a_direct_route() {
        // The viewer has no UDP transport, so loopback cannot accidentally
        // make the test succeed. Exchange only a small synthetic payload.
        let (mut sender, mut receiver) = runtime().block_on(async {
            timeout(Duration::from_secs(35), async {
                let host = endpoint(&crate::crypto::random_bytes(), None, ALPN).await.unwrap();
                host.online().await;
                let region = region_of(&host).unwrap();
                let code = number(host.id(), region);
                let book = directory(&code, region).await.unwrap();
                book.online().await;
                let client = Endpoint::builder(presets::Minimal).clear_ip_transports().relay_mode(RelayMode::Default).bind().await.unwrap();
                let dial = async {
                    let mut peer = call(client, &code, ALPN).await.unwrap();
                    peer.writer.tx.write_all(b"test").await.unwrap();
                    peer
                };
                let accept = async {
                    let incoming = book.accept().await.unwrap();
                    tokio::spawn(publish(incoming, host.id(), || true));
                    let conn = host.accept().await.unwrap().await.unwrap();
                    let (tx, mut rx) = conn.accept_bi().await.unwrap();
                    let mut hello = [0; 4];
                    rx.read_exact(&mut hello).await.unwrap();
                    assert_eq!(&hello, b"test");
                    Peer::new(host, conn, tx, rx)
                };
                tokio::join!(dial, accept)
            })
            .await
            .expect("relay connection")
        });
        // Keep the production password exchange and encrypted Vitro
        // messages in this test, using only generated pixels and input.
        use crate::crypto::{client_handshake, host_handshake, Verifier};
        use crate::msg::Msg;
        use crate::session::PathKind;
        let expected = Msg::Key { code: 65, down: true };
        let frame = Msg::Frame { id: 1, rects: crate::codec::Encoder::new().encode(&[0xA5; 4096], 32, 32, 66) };
        let sent = frame.clone();
        let host = std::thread::spawn(move || {
            let verifier = Verifier::from_password("test-only");
            let keys = host_handshake(&mut receiver, &verifier, &mut || true).unwrap();
            let mut conn = receiver.secure(&keys, Role::Host).unwrap();
            assert_eq!(conn.link.path(), PathKind::Relayed);
            conn.writer.send(&sent.encode()).unwrap();
            Msg::decode(&conn.reader.recv().unwrap()).unwrap()
        });
        let keys = client_handshake(&mut sender, "test-only").unwrap();
        let mut conn = sender.secure(&keys, Role::Client).unwrap();
        assert_eq!(conn.link.path(), PathKind::Relayed);
        assert_eq!(Msg::decode(&conn.reader.recv().unwrap()).unwrap(), frame);
        conn.writer.send(&expected.encode()).unwrap();
        assert_eq!(host.join().unwrap(), expected);
        println!("Relay-only test passed with encrypted frame and input");
    }

    #[test]
    fn vpn_acceptance_is_separate_and_bounded() {
        let listener = Listener::new(Destination::vpn(Arc::new(|_| {})));
        assert_ne!(listener.destination.alpn(), ALPN);
        assert_ne!(listener.destination.alpn(), DIRECTORY);
        let mut pending: Vec<_> = (0..10).map(|_| listener.reserve().unwrap()).collect();
        assert!(listener.reserve().is_none());
        drop(pending.pop());
        assert!(listener.reserve().is_some());
        listener.stop.store(true, Ordering::SeqCst);
        assert!(listener.reserve().is_none());
        assert!(matches!(dial_vpn("127.0.0.1:47047", &crate::client::Cancel::default()),Err(e) if e.kind()==io::ErrorKind::InvalidInput));
    }

    #[test]
    fn room_scope_expires_and_cannot_reach_another_room() {
        let host = HostState::new("test".into(), Box::new(|| {}), Box::new(|_| {}), Box::new(|_| {}));
        let first = crate::room::Room::native("owner");
        let scope = ListenerScope::Room(first.clone());
        assert!(!scope.valid_for(&host));
        host.start_room(first).unwrap();
        assert!(scope.valid_for(&host));
        assert!(!ListenerScope::Desktop.valid_for(&host));
        host.stop_room();
        assert!(!scope.valid_for(&host));
        assert!(ListenerScope::Desktop.valid_for(&host));
        host.start_room(crate::room::Room::native("owner")).unwrap();
        assert!(!scope.valid_for(&host));
        assert!(ListenerScope::Any.valid_for(&host));
        host.stop_room();
    }

    #[test]
    fn numbers_are_checked_and_stable_per_region() {
        use crate::code::{group_digits, parse_target, Target};
        let id = SecretKey::from_bytes(&crate::crypto::random_bytes()).public();
        for r in 0..regions().len() {
            let code = number(id, r);
            assert_eq!(code.len(), 12);
            assert_eq!(code, number(id, r));
            assert_ne!(mailbox(&code).public(), id);
            assert_eq!(parse_target(&group_digits(&code)), Ok(Target::Internet(code.clone())));
            assert_eq!(parse_target(&group_digits(&code).replace(' ', "-")), Ok(Target::Internet(code.clone())));
            for (i, b) in code.bytes().enumerate() {
                let mut bad = code.clone();
                bad.replace_range(i..=i, &((b - b'0' + 1) % 10).to_string());
                assert!(parse_target(&bad).is_err());
            }
        }
        assert!(parse_target("000 000 000 000").is_err());
        assert!(parse_target("vitro:old").is_err());
    }

    #[test]
    fn a_code_that_is_kept_stays_in_its_region() {
        let id = SecretKey::from_bytes(&crate::crypto::random_bytes()).public();
        for r in 0..regions().len() {
            assert_eq!(region_in(&number(id, r)), r);
            assert_eq!(next_region(Some(r), true), Some(r));
            // Otherwise the nearest one is looked for again.
            assert_eq!(next_region(Some(r), false), None);
        }
        assert_eq!(next_region(None, true), None, "there is no code to keep yet");
    }
}
