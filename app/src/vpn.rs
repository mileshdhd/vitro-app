//! A consent-based, per-session IPv4 hub. The sole owner of the adapter
//! makes all routing and membership decisions. Socket threads only move
//! bounded, authenticated frames to and from their own queues.

pub use crate::vpn_window::parent_closed;
use crate::{
    config::{hex, Lang},
    vpn_adapter,
};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, VecDeque},
    io,
    net::Ipv4Addr,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
        mpsc::{sync_channel, Receiver, SyncSender, TryRecvError},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use vitro_core::{
    crypto::{random_bytes, Verifier},
    internet::{Internet, Status},
    msg::clean_name,
    session::Closer,
    tunnel::{self, Conn},
};

const MTU: usize = 1380;
const LAST: u8 = 7;
const APPROVAL: Duration = Duration::from_secs(30);
const PING_INTERVAL: Duration = Duration::from_secs(7);
const IDLE: Duration = Duration::from_secs(30);
const BURST: usize = 32;
// Encrypted frame types. Data frames start with the IPv4 header itself.
const HELLO: u8 = 1;
const ACCEPT: u8 = 2;
const REFUSE: u8 = 3;
const ROSTER: u8 = 4;
const PING: u8 = 5;
const IPV4: u8 = 0x45;

pub fn valid_driver(bytes: &[u8]) -> bool {
    hex(&Sha256::digest(bytes)) == "e5da8447dc2c320edc0fc52fa01885c103de8c118481f683643cacc3220dafce"
}

#[derive(Clone, Default)]
pub struct Snapshot {
    pub ip: Option<Ipv4Addr>,
    pub code: Option<String>,
    pub password: Option<String>,
    pub error: Option<String>,
    pub online: bool,
    pub members: Vec<(u8, String)>,
    pub pending: Vec<(u64, String)>,
}

enum Command {
    Answer(u64, bool),
    Remove(u8),
}

struct Shared {
    view: Mutex<Snapshot>,
    stop: AtomicBool,
    opening: AtomicBool,
    cancel: vitro_core::client::Cancel,
    parent_closed: fn() -> bool,
    lang: Lang,
}

impl Shared {
    fn t(&self, ru: &str, en: &str) -> String {
        if self.lang == Lang::Ru {
            ru.into()
        } else {
            en.into()
        }
    }

    fn stopped(&self) -> bool {
        self.stop.load(SeqCst) || (self.parent_closed)()
    }

    fn open<D>(&self, factory: impl FnOnce(Ipv4Addr) -> Result<D, String>, ip: Ipv4Addr) -> Result<D, String> {
        // Once adapter creation begins the UI must join this worker on exit.
        // If cancellation won the race, never create an adapter afterwards.
        self.opening.store(true, SeqCst);
        if self.stopped() {
            return Err(String::new());
        }
        factory(ip).map_err(|e| self.t(&e, &format!("Cannot open Vitro Network. {e}")))
    }

    fn fail(&self, error: String) {
        *self.view.lock().unwrap() = Snapshot { error: Some(error), ..Default::default() };
    }
}

pub struct Network {
    state: Arc<Shared>,
    command: SyncSender<Command>,
    worker: Option<JoinHandle<()>>,
}

// A cancelled dial can still be waiting for the transport timeout. Bound
// that work across rapid cancel/retry attempts in the same process.
static WORKERS: AtomicUsize = AtomicUsize::new(0);
struct Slot;
impl Drop for Slot {
    fn drop(&mut self) {
        WORKERS.fetch_sub(1, SeqCst);
    }
}

impl Network {
    pub fn host(lang: Lang, name: String) -> Self {
        Self::launch(lang, name, None, vpn_adapter::open, parent_closed)
    }

    pub fn join(lang: Lang, name: String, code: String, password: String) -> Self {
        Self::launch(lang, name, Some((code, password)), vpn_adapter::open, parent_closed)
    }

    fn launch<D: Device>(
        lang: Lang,
        name: String,
        guest: Option<(String, String)>,
        factory: impl FnOnce(Ipv4Addr) -> Result<D, String> + Send + 'static,
        closed: fn() -> bool,
    ) -> Self {
        let (command, commands) = sync_channel(32);
        let state = Arc::new(Shared {
            view: Mutex::new(Snapshot::default()),
            stop: AtomicBool::new(false),
            opening: AtomicBool::new(false),
            cancel: Default::default(),
            parent_closed: closed,
            lang,
        });
        let mut network = Self { state: state.clone(), command, worker: None };
        let name = clean_name(&name, 22);
        if name.is_empty() {
            state.fail(state.t("Введите имя для сети.", "Enter a network name."));
            return network;
        }
        if WORKERS.try_update(SeqCst, SeqCst, |n| (n < 4).then_some(n + 1)).is_err() {
            state.fail(state.t("Дождитесь завершения предыдущего подключения.", "Wait for the previous connection to close."));
            return network;
        }
        let slot = Slot;
        let task = state.clone();
        match thread::Builder::new().name("vitro-network".into()).spawn(move || {
            let _slot = slot;
            let result = match guest {
                Some((code, password)) => join(&task, name, code, password, factory),
                None => host(&task, name, commands, factory),
            };
            if let Err(e) = result {
                task.fail(e);
            }
        }) {
            Ok(handle) => network.worker = Some(handle),
            Err(e) => state.fail(e.to_string()),
        }
        network
    }

    pub fn snapshot(&self) -> Snapshot {
        self.state.view.lock().unwrap().clone()
    }
    /// A network that only shows `view`, for the tests of the window.
    #[cfg(test)]
    pub(crate) fn preset(view: Snapshot) -> Self {
        let state = Shared {
            view: Mutex::new(view),
            stop: AtomicBool::new(false),
            opening: AtomicBool::new(false),
            cancel: Default::default(),
            parent_closed: || false,
            lang: Lang::Ru,
        };
        Self { state: Arc::new(state), command: sync_channel(1).0, worker: None }
    }
    pub fn answer(&self, id: u64, allow: bool) {
        let _ = self.command.try_send(Command::Answer(id, allow));
    }
    pub fn remove(&self, last: u8) {
        let _ = self.command.try_send(Command::Remove(last));
    }
}

impl Drop for Network {
    fn drop(&mut self) {
        self.state.stop.store(true, SeqCst);
        self.state.cancel.cancel();
        if self.state.opening.load(SeqCst) {
            if let Some(worker) = self.worker.take() {
                let _ = worker.join();
            }
        }
    }
}

trait Device {
    fn read(&self, timeout_ms: u32) -> io::Result<Option<Vec<u8>>>;
    fn write(&self, packet: &[u8]) -> io::Result<()>;
}

impl Device for vpn_adapter::Adapter {
    fn read(&self, timeout_ms: u32) -> io::Result<Option<Vec<u8>>> {
        self.read(timeout_ms)
    }
    fn write(&self, packet: &[u8]) -> io::Result<()> {
        self.write(packet)
    }
}

fn deliver(dev: &impl Device, packet: &[u8]) -> Result<(), String> {
    match dev.write(packet) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(()), // Full receive ring, drop this datagram.
        Err(e) => Err(e.to_string()),
    }
}

// Each peer has independent backpressure. Never block the hub on a slow guest.
struct Remote {
    input: Receiver<Vec<u8>>,
    output: SyncSender<Vec<u8>>,
    closer: Closer,
    last: Instant,
}

impl Remote {
    fn start(conn: Conn) -> io::Result<Self> {
        let Conn { mut reader, mut writer, closer, .. } = conn;
        let (inbox, input) = sync_channel(128);
        let (output, outbox) = sync_channel::<Vec<u8>>(128);
        let remote = Self { input, output, closer: closer.clone(), last: Instant::now() };
        thread::Builder::new().name("vpn-receive".into()).spawn(move || {
            while let Ok(data) = reader.recv_limited(MTU + 16) {
                if inbox.send(data).is_err() {
                    break;
                }
            }
        })?;
        thread::Builder::new().name("vpn-send".into()).spawn(move || {
            for data in outbox {
                if writer.send(&data).is_err() {
                    closer.close();
                    break;
                }
            }
        })?;
        Ok(remote)
    }

    fn send(&self, packet: &[u8]) -> bool {
        self.output.try_send(packet.to_vec()).is_ok()
    }

    fn poll(&mut self) -> Result<Option<Vec<u8>>, ()> {
        match self.input.try_recv() {
            Ok(data) => {
                self.last = Instant::now();
                Ok(Some(data))
            }
            Err(TryRecvError::Empty) if self.last.elapsed() < IDLE => Ok(None),
            _ => Err(()),
        }
    }
}

impl Drop for Remote {
    fn drop(&mut self) {
        self.closer.close();
    }
}

fn name_frame(name: &str) -> Vec<u8> {
    let mut data = vec![HELLO];
    data.extend_from_slice(name.as_bytes());
    data
}

fn parse_name(frame: &[u8]) -> Option<String> {
    let [HELLO, bytes @ ..] = frame else { return None };
    let name = clean_name(std::str::from_utf8(bytes).ok()?, 22);
    (!name.is_empty()).then_some(name)
}

// A source must match its assigned endpoint. No IPv4 options (including
// source routing), multicast, arbitrary private LANs, or default routing.
fn destination(packet: &[u8], net: u8, source: u8) -> Option<u8> {
    if !(20..=MTU).contains(&packet.len())
        || packet[0] != IPV4
        || u16::from_be_bytes([packet[2], packet[3]]) as usize != packet.len()
        || !(1..=LAST).contains(&source)
        || packet[12..16] != [10, 201, net, source]
    {
        return None;
    }
    match packet[16..20] {
        [255, 255, 255, 255] => Some(255),
        [10, 201, n, dst @ (1..=LAST | 255)] if n == net && dst != source => Some(dst),
        _ => None,
    }
}

fn roster(frame: &[u8], me: u8) -> Option<Vec<(u8, String)>> {
    let [ROSTER, bytes @ ..] = frame else { return None };
    let list: Vec<(u8, String)> = serde_json::from_slice(bytes).ok()?;
    let mut seen = [false; 8];
    for (id, name) in &list {
        if !(1..=LAST).contains(id) || seen[*id as usize] || name.is_empty() || clean_name(name, 22) != *name {
            return None;
        }
        seen[*id as usize] = true;
    }
    (seen[1] && seen[me as usize]).then_some(list)
}

struct Request {
    name: String,
    remote: Remote,
    at: Instant,
}

struct Member {
    name: String,
    remote: Remote,
}

fn listener(password: &str, incoming: SyncSender<Request>, state: Arc<Shared>) -> Internet {
    let verifier = Verifier::from_password(password);
    let attempts = Mutex::new(VecDeque::<Instant>::new());
    // Internet::start_vpn retains a ten-connection permit for the entire
    // callback. Apply a shared rate limit before the password exchange too.
    Internet::start_vpn(
        Arc::new(move |peer| {
            if state.stopped() {
                return;
            }
            {
                let mut times = attempts.lock().unwrap();
                times.retain(|at| at.elapsed() < Duration::from_secs(30));
                if times.len() >= 16 {
                    return;
                }
                times.push_back(Instant::now());
            }
            let Ok(mut conn) = tunnel::accept(peer, &verifier) else { return };
            let Ok(frame) = conn.reader.recv_limited(1 + 22 * 4 + 16) else { return };
            let Some(name) = parse_name(&frame) else { return };
            if state.stopped() {
                return;
            }
            if let Ok(remote) = Remote::start(conn) {
                let _ = incoming.try_send(Request { name, remote, at: Instant::now() });
            }
        }),
        Arc::new(|| {}),
    )
}

struct Hub {
    owner: String,
    net: u8,
    active: BTreeMap<u8, Member>,
    pending: BTreeMap<u64, Request>,
    serial: u64,
    changed: bool,
}

impl Hub {
    fn request(&mut self, req: Request) {
        // Names are display labels only. Prevent simultaneous duplicates
        // so the host can distinguish people when deciding whom to admit.
        let key = req.name.to_lowercase();
        if self.active.len() + self.pending.len() >= usize::from(LAST - 1)
            || self.owner.to_lowercase() == key
            || self.active.values().any(|m| m.name.to_lowercase() == key)
            || self.pending.values().any(|m| m.name.to_lowercase() == key)
        {
            req.remote.send(&[REFUSE]);
            return;
        }
        self.serial += 1;
        self.pending.insert(self.serial, req);
        self.changed = true;
    }

    fn command(&mut self, command: Command) {
        match command {
            Command::Answer(id, allow) => {
                let Some(request) = self.pending.remove(&id) else { return };
                self.changed = true;
                let Some(last) = (2..=LAST).find(|n| !self.active.contains_key(n)) else { return };
                if !allow || request.at.elapsed() >= APPROVAL {
                    request.remote.send(&[REFUSE]);
                    return;
                }
                if request.remote.send(&[ACCEPT, 10, 201, self.net, last]) {
                    self.active.insert(last, Member { name: request.name, remote: request.remote });
                }
            }
            Command::Remove(id) => {
                self.changed |= self.active.remove(&id).is_some();
            }
        }
    }

    fn update(&mut self, state: &Shared) {
        let count = self.pending.len();
        self.pending.retain(|_, req| {
            if req.at.elapsed() >= APPROVAL {
                req.remote.send(&[REFUSE]);
                return false;
            }
            // A pending guest may not send any packets or control messages.
            matches!(req.remote.input.try_recv(), Err(TryRecvError::Empty))
        });
        if !self.changed && count == self.pending.len() {
            return;
        }
        let mut members = vec![(1, self.owner.clone())];
        members.extend(self.active.iter().map(|(&id, member)| (id, member.name.clone())));
        let mut list = vec![ROSTER];
        serde_json::to_writer(&mut list, &members).expect("bounded VPN roster");
        let before = self.active.len();
        self.active.retain(|_, m| m.remote.send(&list));
        self.changed = before != self.active.len();
        let mut view = state.view.lock().unwrap();
        view.members = members;
        view.pending = self.pending.iter().map(|(&id, req)| (id, req.name.clone())).collect();
    }

    fn forward(&self, dev: &impl Device, src: u8, packet: &[u8]) -> Result<(), String> {
        let Some(dst) = destination(packet, self.net, src) else { return Ok(()) };
        if src != 1 && (dst == 1 || dst == 255) {
            deliver(dev, packet)?;
        }
        for (&id, member) in &self.active {
            if src != id && (dst == id || dst == 255) {
                member.remote.send(packet);
            }
        }
        Ok(())
    }

    fn pump(&mut self, dev: &impl Device, ping: bool) -> Result<(), String> {
        let mut busy = false;
        for id in 2..=LAST {
            if !self.active.contains_key(&id) {
                continue;
            }
            if ping {
                self.active[&id].remote.send(&[PING]);
            }
            for _ in 0..BURST {
                match self.active.get_mut(&id).unwrap().remote.poll() {
                    Ok(None) => break,
                    Ok(Some(data)) if data == [PING] => {}
                    Ok(Some(data)) if data.first() == Some(&IPV4) => self.forward(dev, id, &data)?,
                    _ => {
                        // Only the owner can publish a roster or assign an address.
                        self.active.remove(&id);
                        self.changed = true;
                        break;
                    }
                }
                busy = true;
            }
        }
        read_local(dev, busy, |packet| self.forward(dev, 1, packet))
    }
}

fn read_local(dev: &impl Device, busy: bool, mut route: impl FnMut(&[u8]) -> Result<(), String>) -> Result<(), String> {
    for index in 0..BURST {
        let wait = if !busy && index == 0 { 2 } else { 0 };
        let Some(packet) = dev.read(wait).map_err(|e| e.to_string())? else { break };
        route(&packet)?;
    }
    Ok(())
}

fn heartbeat(last: &mut Instant) -> bool {
    if last.elapsed() < PING_INTERVAL {
        return false;
    }
    *last = Instant::now();
    true
}

fn host<D: Device>(
    state: &Arc<Shared>,
    owner: String,
    commands: Receiver<Command>,
    factory: impl FnOnce(Ipv4Addr) -> Result<D, String>,
) -> Result<(), String> {
    if state.stopped() {
        return Ok(());
    }
    let net = random_bytes::<1>()[0] % 254 + 1;
    let ip = Ipv4Addr::new(10, 201, net, 1);
    let password = hex(&random_bytes::<16>());
    let (tx, requests) = sync_channel(6);
    let internet = listener(&password, tx, state.clone());
    let start = Instant::now();
    let code = loop {
        if state.stopped() {
            return Ok(());
        }
        if let Status::Ready(code) = internet.status() {
            break code;
        }
        if start.elapsed() > Duration::from_secs(38) {
            return Err(state.t(
                "Не удалось зарегистрировать код сети. Проверьте доступ к iroh.",
                "Could not register a network code. Check the connection to iroh.",
            ));
        }
        thread::sleep(Duration::from_millis(80));
    };
    let device = state.open(factory, ip)?;
    let mut hub = Hub { owner, net, active: BTreeMap::new(), pending: BTreeMap::new(), serial: 0, changed: true };
    *state.view.lock().unwrap() = Snapshot { online: true, ip: Some(ip), code: Some(code), password: Some(password), ..Default::default() };
    let mut status = Instant::now();
    let mut ping = Instant::now();
    while !state.stopped() {
        // Existing QUIC links can still be direct if the directory goes away.
        if status.elapsed() >= Duration::from_millis(300) {
            status = Instant::now();
            state.view.lock().unwrap().code = match internet.status() {
                Status::Ready(code) => Some(code),
                _ => None,
            };
        }
        for req in requests.try_iter().take(6) {
            hub.request(req);
        }
        hub.update(state);
        for command in commands.try_iter().take(32) {
            hub.command(command);
        }
        hub.update(state);
        hub.pump(&device, heartbeat(&mut ping))?;
    }
    Ok(())
}

fn join<D: Device>(
    state: &Shared,
    name: String,
    code: String,
    password: String,
    factory: impl FnOnce(Ipv4Addr) -> Result<D, String>,
) -> Result<(), String> {
    if state.stopped() {
        return Ok(());
    }
    let mut conn = tunnel::join(&code, &password, &state.cancel).map_err(|e| match e.kind() {
        io::ErrorKind::PermissionDenied => state.t("Проверьте пароль сети.", "Check the network password."),
        _ => state.t(
            "Не удалось найти сеть. Проверьте код и подключение к интернету.",
            "Cannot reach the network. Check the code and your Internet connection.",
        ),
    })?;
    if state.stopped() {
        conn.closer.close();
        return Ok(());
    }
    let lost = || state.t("Соединение с владельцем сети закрыто.", "The connection to the host closed.");
    conn.writer.send(&name_frame(&name)).map_err(|_| lost())?;
    let mut remote = Remote::start(conn).map_err(|e| e.to_string())?;
    let (net, me) = loop {
        if state.stopped() {
            return Ok(());
        }
        if remote.last.elapsed() >= Duration::from_secs(45) {
            return Err(state.t("Время ожидания разрешения истекло.", "The approval request timed out."));
        }
        match remote.input.recv_timeout(Duration::from_millis(100)) {
            Ok(frame) => match frame.as_slice() {
                [ACCEPT, 10, 201, net @ 1..=254, me @ 2..=LAST] => break (*net, *me),
                [REFUSE] => {
                    return Err(state.t(
                        "Вход не разрешён. Убедитесь, что ваше имя свободно и в сети есть место.",
                        "Access was denied. Check that your name is unique and the network has room.",
                    ))
                }
                _ => return Err(lost()),
            },
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(_) => return Err(lost()),
        }
    };
    let ip = Ipv4Addr::new(10, 201, net, me);
    let device = state.open(factory, ip)?;
    remote.last = Instant::now();
    let mut ping = Instant::now();
    let mut allowed = [false; 8];
    while !state.stopped() {
        if heartbeat(&mut ping) {
            remote.send(&[PING]);
        }
        let mut busy = false;
        for _ in 0..BURST {
            let Some(packet) = remote.poll().map_err(|_| lost())? else { break };
            busy = true;
            match packet.as_slice() {
                [PING] => {}
                [ROSTER, ..] => {
                    let members = roster(&packet, me).ok_or_else(&lost)?;
                    allowed.fill(false);
                    for &(id, _) in &members {
                        allowed[id as usize] = true;
                    }
                    *state.view.lock().unwrap() = Snapshot { online: true, ip: Some(ip), members, ..Default::default() };
                }
                [IPV4, ..] if packet.len() >= 20 => {
                    let src = packet[15];
                    if src != me && src <= LAST && allowed[src as usize] && matches!(destination(&packet,net,src),Some(dst) if dst==me || dst==255) {
                        deliver(&device, &packet)?;
                    }
                }
                _ => return Err(lost()),
            }
        }
        read_local(&device, busy, |packet| {
            if allowed[me as usize] && matches!(destination(packet,net,me),Some(dst) if dst==255 || allowed[dst as usize]) {
                remote.send(packet);
            }
            Ok(())
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(src: Ipv4Addr, dst: Ipv4Addr) -> Vec<u8> {
        let mut packet = vec![0; 28];
        packet[0] = IPV4;
        packet[3] = 28;
        packet[8] = 64;
        packet[9] = 17;
        packet[12..16].copy_from_slice(&src.octets());
        packet[16..20].copy_from_slice(&dst.octets());
        packet[20..28].copy_from_slice(&[0xc0, 1, 0xc0, 2, 0, 8, 0, 0]);
        packet
    }

    #[test]
    fn routes_only_member_addresses_and_local_broadcasts() {
        let src = Ipv4Addr::new(10, 201, 11, 2);
        for (dst, expected) in [
            ([10, 201, 11, 1], Some(1)),
            ([10, 201, 11, 7], Some(7)),
            ([10, 201, 11, 255], Some(255)),
            ([255; 4], Some(255)),
            ([10, 201, 11, 2], None),
            ([10, 201, 11, 8], None),
            ([10, 201, 10, 255], None),
            ([192, 168, 1, 5], None),
            ([224, 0, 0, 1], None),
            ([8, 8, 8, 8], None),
        ] {
            let data = packet(src, dst.into());
            assert_eq!(destination(&data, 11, 2), expected);
            assert_eq!(destination(&data, 11, 3), None);
        }
        let mut data = packet(src, Ipv4Addr::BROADCAST);
        assert_eq!(destination(&data[..27], 11, 2), None);
        data[0] = 0x46;
        assert_eq!(destination(&data, 11, 2), None);
        data.resize(MTU + 1, 0);
        data[0] = IPV4;
        data[2..4].copy_from_slice(&((MTU + 1) as u16).to_be_bytes());
        assert_eq!(destination(&data, 11, 2), None);
    }

    #[test]
    fn control_frames_validate_names_and_membership() {
        assert!(!valid_driver(b"untrusted"));
        assert_eq!(parse_name(&name_frame("И\u{202e}мя\n")), Some("Имя".into()));
        assert_eq!(parse_name(&name_frame(&"x".repeat(32))), Some("x".repeat(22)));
        assert_eq!(parse_name(&[HELLO, 0xff]), None);
        assert_eq!(parse_name(&[HELLO, 0]), None);
        let list = |text: &str| {
            let mut frame = vec![ROSTER];
            frame.extend_from_slice(text.as_bytes());
            roster(&frame, 2)
        };
        assert!(list(r#"[[1,"owner"],[2,"guest"]]"#).is_some());
        for bad in [
            r#"[[2,"guest"]]"#,
            r#"[[1,"owner"]]"#,
            r#"[[1,"owner"],[2,"guest"],[2,"other"]]"#,
            r#"[[1,"owner"],[2,"guest"],[8,"guest"]]"#,
            r#"[[1,"owner"],[2,""]]"#,
        ] {
            assert!(list(bad).is_none());
        }
    }

    struct Fake {
        outbound: Receiver<Vec<u8>>,
        inbound: SyncSender<Vec<u8>>,
    }

    impl Device for Fake {
        fn read(&self, timeout_ms: u32) -> io::Result<Option<Vec<u8>>> {
            Ok(self.outbound.recv_timeout(Duration::from_millis(timeout_ms.into())).ok())
        }
        fn write(&self, packet: &[u8]) -> io::Result<()> {
            self.inbound.try_send(packet.to_vec()).map_err(|_| io::ErrorKind::WouldBlock.into())
        }
    }

    struct Station {
        network: Network,
        inject: SyncSender<Vec<u8>>,
        received: Receiver<Vec<u8>>,
        opened: Arc<AtomicBool>,
    }

    impl Station {
        fn start(name: &str, credentials: Option<(String, String)>) -> Self {
            let (inject, outbound) = sync_channel(8);
            let (inbound, received) = sync_channel(8);
            let opened = Arc::new(AtomicBool::new(false));
            let flag = opened.clone();
            let network = Network::launch(
                Lang::En,
                name.into(),
                credentials,
                move |_| {
                    flag.store(true, SeqCst);
                    Ok(Fake { outbound, inbound })
                },
                || false,
            );
            Self { network, inject, received, opened }
        }

        fn wait(&self, ready: impl Fn(&Snapshot) -> bool) -> Snapshot {
            let start = Instant::now();
            loop {
                let s = self.network.snapshot();
                if ready(&s) {
                    return s;
                }
                assert!(s.error.is_none(), "VPN failed: {:?}", s.error);
                assert!(start.elapsed() < Duration::from_secs(45), "VPN timeout");
                thread::sleep(Duration::from_millis(25));
            }
        }
    }

    #[test]
    #[ignore = "requires the public iroh network, uses only synthetic IPv4 packets"]
    fn iroh_approval_and_packet_exchange() {
        let host = Station::start("owner", None);
        let ready = host.wait(|s| s.online && s.code.is_some());
        let ip = ready.ip.unwrap();
        let credentials = (ready.code.unwrap(), ready.password.unwrap());
        let guest = Station::start("friend", Some(credentials));
        let request = host.wait(|s| s.pending.len() == 1);
        assert_eq!(request.pending[0].1, "friend");
        assert!(!guest.opened.load(SeqCst));
        assert!(!guest.network.snapshot().online);
        host.network.answer(request.pending[0].0, true);
        let joined = guest.wait(|s| s.online && s.members.len() == 2);
        let peer = joined.ip.unwrap();
        assert_eq!(peer.octets()[3], 2);
        assert!(guest.opened.load(SeqCst));
        let receive = Duration::from_secs(10);
        let forward = packet(ip, peer);
        host.inject.send(forward.clone()).unwrap();
        assert_eq!(guest.received.recv_timeout(receive).unwrap(), forward);
        // Attempt source spoofing before a valid message on the same ordered stream.
        let other = Ipv4Addr::new(10, 201, ip.octets()[2], 3);
        guest.inject.send(packet(other, ip)).unwrap();
        let reply = packet(peer, ip);
        guest.inject.send(reply.clone()).unwrap();
        assert_eq!(host.received.recv_timeout(receive).unwrap(), reply);
        let broadcast = packet(peer, Ipv4Addr::BROADCAST);
        guest.inject.send(broadcast.clone()).unwrap();
        assert_eq!(host.received.recv_timeout(receive).unwrap(), broadcast);
        host.network.remove(2);
        host.wait(|s| s.members.len() == 1);
        let closed = guest.wait(|s| s.error.is_some());
        assert!(!closed.online);
        assert!(guest.inject.try_send(reply).is_err());
    }
}
