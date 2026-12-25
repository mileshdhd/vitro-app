//! Direct TCP listeners and local router discovery. No public rendezvous.
// The status file the Windows service writes is read on Windows only.
#![cfg_attr(not(windows), allow(dead_code))]
use crate::config::Settings;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddrV4, SocketAddrV6, TcpListener};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use vitro_core::hostsvc::{run_listener, run_room_listener, HostState, Platform, RelayStatus};
use vitro_core::reach::{self, Reach, ReachOptions, Via, Why};
use vitro_core::relay::RelayError;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Network {
    Radmin,
    Vitro,
    Physical,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Adapter {
    pub kind: Network,
    pub ip: Ipv4Addr,
}

fn networks(port6: Option<u16>) -> (Vec<Adapter>, Vec<SocketAddrV6>, Option<reach::NetworkPath>) {
    let mut all = Vec::new();
    let mut globals = Vec::new();
    let mut paths = Vec::new();
    let preferred = reach::lan_ipv4();
    for nic in netdev::get_interfaces() {
        if !nic.is_up() || nic.is_loopback() {
            continue;
        }
        let name = format!("{} {} {}", nic.name, nic.friendly_name.as_deref().unwrap_or(""), nic.description.as_deref().unwrap_or("")).to_lowercase();
        let kind = if name.contains("vitro network") {
            Network::Vitro
        } else if name.contains("radmin vpn") {
            Network::Radmin
        } else if nic.is_physical() && !nic.is_tun() && !["virtual", "hyper-v", "vpn", "tunnel", "wintun"].iter().any(|s| name.contains(s)) {
            Network::Physical
        } else {
            Network::Other
        };
        if let Some(port) = port6.filter(|_| kind == Network::Physical) {
            for (i, ip) in nic.ipv6_addrs().into_iter().enumerate().filter(|(_, ip)| reach::global_ipv6(*ip)) {
                let passing = nic.ipv6_addr_flags.get(i).is_some_and(|flags| flags.temporary);
                globals.push((passing, SocketAddrV6::new(ip, port, 0, 0)));
            }
        }
        let router = nic.gateway.as_ref().and_then(|g| g.ipv4.iter().copied().find(|ip| !ip.is_unspecified()));
        for ip in nic.ipv4_addrs() {
            if !ip.is_loopback() && !ip.is_unspecified() && !ip.is_link_local() {
                all.push(Adapter { kind, ip });
                if kind == Network::Physical {
                    paths.push(reach::NetworkPath { local: ip, router });
                }
            }
        }
    }
    all.sort_unstable();
    all.dedup();
    // Windows gives itself a new temporary address every day. A code made of
    // one would be good for a day only, so the lasting address comes first.
    globals.sort_unstable();
    let mut globals: Vec<_> = globals.into_iter().map(|(_, address)| address).collect();
    globals.dedup();
    paths.sort_by_key(|p| (preferred != Some(p.local), p.router.is_none(), p.local));
    (all, globals, paths.first().copied())
}

#[derive(Clone, Debug, Default)]
pub struct Status {
    /// Port the program actually listens on; `None` if no port could be opened.
    pub port: Option<u16>,
    pub adapters: Vec<Adapter>,
    pub ipv6: Vec<SocketAddrV6>,
    /// `None` while the first check is still running.
    pub reach: Option<Reach>,
    /// `None` when no rendezvous server is configured.
    pub relay: Option<RelayStatus>,
    /// Who is connected right now: name and address. Filled in only by the
    /// helper of the Windows service, for the window to show.
    pub visitor: Option<(String, String)>,
    /// The Windows service keeps the door but tells nothing about itself:
    /// most likely nobody can connect right now. Set by the window alone.
    pub silent: bool,
    /// The Windows service keeps the door and its report is not for this
    /// account to read. Set by the window alone.
    pub private: bool,
}

impl Status {
    /// The status as a few lines of text, the way the helper of the Windows
    /// service leaves it for the window to read.
    pub fn to_text(&self) -> String {
        let reach = match &self.reach {
            None => "checking".to_string(),
            Some(Reach::Internet { addr, via }) => format!("internet {addr} {}", via_word(*via)),
            Some(Reach::Lan { addr, public_ip, why }) => {
                let or_dash = |v: Option<String>| v.unwrap_or_else(|| "-".into());
                format!("lan {} {} {}", or_dash(addr.map(|a| a.to_string())), or_dash(public_ip.map(|a| a.to_string())), why_word(*why))
            }
        };
        let relay = match &self.relay {
            None => "none".to_string(),
            Some(RelayStatus::Connecting) => "connecting".to_string(),
            Some(RelayStatus::Online) => "online".to_string(),
            Some(RelayStatus::Error(e)) => format!("error {}", relay_word(*e)),
        };
        let mut text = format!("port={}\nreach={reach}\nrelay={relay}\n", self.port.unwrap_or(0));
        for a in &self.ipv6 {
            text.push_str(&format!("ipv6={a}\n"));
        }
        for adapter in &self.adapters {
            let kind = match adapter.kind {
                Network::Physical => "lan",
                Network::Radmin => "radmin",
                Network::Vitro => "vitro",
                Network::Other => "other",
            };
            text.push_str(&format!("adapter={kind} {}\n", adapter.ip));
        }
        if let Some((name, from)) = &self.visitor {
            let plain = |s: &str| s.replace(['\n', '\r', '\t'], " ");
            text.push_str(&format!("visitor={}\t{}\n", plain(name), plain(from)));
        }
        text
    }

    pub fn from_text(text: &str) -> Status {
        let mut status = Status::default();
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else { continue };
            let words: Vec<&str> = value.split(' ').collect();
            match (key, words.as_slice()) {
                ("port", [port]) => status.port = port.parse().ok().filter(|p| *p != 0),
                ("ipv6", [addr]) => {
                    if let Ok(a) = addr.parse() {
                        status.ipv6.push(a);
                    }
                }
                ("adapter", [name, ip]) => {
                    let kind = match *name {
                        "lan" => Network::Physical,
                        "radmin" => Network::Radmin,
                        "vitro" => Network::Vitro,
                        _ => Network::Other,
                    };
                    if let Ok(ip) = ip.parse() {
                        status.adapters.push(Adapter { kind, ip });
                    }
                }
                ("reach", ["internet", addr, via]) => {
                    if let (Ok(addr), Some(via)) = (addr.parse(), VIAS.iter().find(|v| via_word(**v) == *via)) {
                        status.reach = Some(Reach::Internet { addr, via: *via });
                    }
                }
                ("reach", ["lan", addr, public_ip, why]) => {
                    if let Some(why) = WHYS.iter().find(|w| why_word(**w) == *why) {
                        status.reach = Some(Reach::Lan { addr: addr.parse().ok(), public_ip: public_ip.parse().ok(), why: *why });
                    }
                }
                ("relay", ["connecting"]) => status.relay = Some(RelayStatus::Connecting),
                ("relay", ["online"]) => status.relay = Some(RelayStatus::Online),
                ("relay", ["error", e]) => status.relay = RELAY_ERRORS.iter().find(|r| relay_word(**r) == *e).map(|r| RelayStatus::Error(*r)),
                ("visitor", _) => status.visitor = value.split_once('\t').map(|(name, from)| (name.to_string(), from.to_string())),
                _ => {}
            }
        }
        status
    }
}

const VIAS: [Via; 3] = [Via::Upnp, Via::Manual, Via::Direct];
const WHYS: [Why; 4] = [Why::NoNetwork, Why::NoRouterHelp, Why::RouterRefused, Why::SharedAddress];
const RELAY_ERRORS: [RelayError; 7] = [
    RelayError::Unreachable,
    RelayError::NotFound,
    RelayError::Denied,
    RelayError::Taken,
    RelayError::Timeout,
    RelayError::Busy,
    RelayError::Protocol,
];

fn via_word(via: Via) -> &'static str {
    match via {
        Via::Upnp => "upnp",
        Via::Manual => "manual",
        Via::Direct => "direct",
    }
}

fn why_word(why: Why) -> &'static str {
    match why {
        Why::NoNetwork => "no-network",
        Why::NoRouterHelp => "no-router-help",
        Why::RouterRefused => "router-refused",
        Why::SharedAddress => "shared-address",
    }
}

fn relay_word(e: RelayError) -> &'static str {
    match e {
        RelayError::Unreachable => "unreachable",
        RelayError::NotFound => "not-found",
        RelayError::Denied => "denied",
        RelayError::Taken => "taken",
        RelayError::Timeout => "timeout",
        RelayError::Busy => "busy",
        RelayError::Protocol => "protocol",
    }
}

#[derive(Default)]
pub struct Service {
    pub status: Arc<Mutex<Status>>,
    stop: Arc<AtomicBool>,
    lease: Arc<Mutex<Option<reach::Lease>>>,
    listeners: Mutex<Vec<std::thread::JoinHandle<()>>>,
}

pub fn network_key(s: &Settings) -> (u16, bool, bool, String) {
    (s.port, s.upnp, s.manual_forward, s.external_address.trim().to_owned())
}

fn ipv6_listener(port: u16) -> std::io::Result<TcpListener> {
    use socket2::{Domain, Protocol, Socket, Type};
    let socket = Socket::new(Domain::IPV6, Type::STREAM, Some(Protocol::TCP))?;
    socket.set_only_v6(true)?;
    socket.bind(&std::net::SocketAddr::from((Ipv6Addr::UNSPECIFIED, port)).into())?;
    socket.listen(32)?;
    Ok(socket.into())
}

// Shutdown and a subsequent startup must not interleave old and new
// mappings for the same port.
static ROUTER: Mutex<()> = Mutex::new(());
static RELEASING: Mutex<Vec<std::thread::JoinHandle<()>>> = Mutex::new(Vec::new());

impl Service {
    pub fn start_local_room(host: Arc<HostState>, platform: Arc<dyn Platform>, notify: Arc<dyn Fn() + Send + Sync>) -> Service {
        // Never reuse the Windows service port, manual route or router lease.
        let settings =
            Settings { port: 0, accept_incoming: true, auto_p2p: false, upnp: false, manual_forward: false, stun: false, ..Default::default() };
        Self::start_room_bound(&settings, host, platform, notify)
    }

    /// Pin both IP families to the same room before creating any sockets or
    /// threads. A missing or closed room must not fall back to desktop access.
    pub fn start_room_bound(s: &Settings, host: Arc<HostState>, platform: Arc<dyn Platform>, notify: Arc<dyn Fn() + Send + Sync>) -> Service {
        let Some(room) = host.room().filter(|room| !room.stopped()) else { return Service::default() };
        Self::start_inner(s, host, platform, notify, Some(room))
    }

    pub fn start(s: &Settings, host: Arc<HostState>, platform: Arc<dyn Platform>, notify: Arc<dyn Fn() + Send + Sync>) -> Service {
        Self::start_inner(s, host, platform, notify, None)
    }

    fn start_inner(
        s: &Settings,
        host: Arc<HostState>,
        platform: Arc<dyn Platform>,
        notify: Arc<dyn Fn() + Send + Sync>,
        room: Option<Arc<vitro_core::room::Room>>,
    ) -> Service {
        // The empty service keeps the interactive window in charge. A
        // missing service would mean that the Windows agent is in charge.
        if !s.accepts_tcp() {
            let reason = if s.accept_incoming { "Auto-P2P mode, direct TCP server disabled" } else { "Outgoing only, listeners disabled" };
            crate::log(reason.to_string());
            return Service::default();
        }
        let stop = Arc::new(AtomicBool::new(false));
        let status = Arc::new(Mutex::new(Status::default()));
        let lease = Arc::new(Mutex::new(None::<reach::Lease>));
        let v4 = TcpListener::bind((Ipv4Addr::UNSPECIFIED, s.port)).or_else(|_| TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0))).ok();
        let port4 = v4.as_ref().and_then(|s| s.local_addr().ok()).map(|a| a.port());
        let v6 = ipv6_listener(port4.unwrap_or(s.port)).or_else(|_| ipv6_listener(0)).ok();
        let port6 = v6.as_ref().and_then(|s| s.local_addr().ok()).map(|a| a.port());
        let port = port4.or(port6);
        status.lock().unwrap().port = port;
        let mut listeners = Vec::new();
        for socket in [v4, v6].into_iter().flatten() {
            let (h, p, st, room) = (host.clone(), platform.clone(), stop.clone(), room.clone());
            listeners.push(std::thread::spawn(move || match room {
                Some(room) => run_room_listener(socket, h, p, st, room),
                None => run_listener(socket, h, p, st),
            }));
        }
        if let Some(port) = port {
            crate::log(format!("TCP listener ready on port {} (requested {})", port, s.port));
            let opts = ReachOptions {
                port,
                automatic: s.upnp && !s.manual_forward,
                manual: s.manual_forward
                    && s.port == port
                    && (s.external_address.trim().is_empty() || reach::manual_address(&s.external_address, port).is_some()),
                external: reach::manual_address(&s.external_address, port),
            };
            let (status, stop, lease) = (status.clone(), stop.clone(), lease.clone());
            std::thread::spawn(move || {
                // The TCP listeners are live already. Finish releasing any
                // old lease before asking for a new one on the same port.
                let previous_jobs = std::mem::take(&mut *RELEASING.lock().unwrap());
                for job in previous_jobs {
                    let _ = job.join();
                }
                let mut previous = None;
                let mut checked = None;
                let mut interval = Duration::from_secs(60);
                while !stop.load(Ordering::SeqCst) {
                    let now = networks(port6);
                    let changed = previous.as_ref() != Some(&now);
                    if changed {
                        let mut st = status.lock().unwrap();
                        st.adapters = if port4.is_some() { now.0.clone() } else { Vec::new() };
                        st.ipv6 = now.1.clone();
                        st.reach = None;
                        drop(st);
                        previous = Some(now.clone());
                        checked = None;
                        notify();
                    }
                    if checked.is_none_or(|t: Instant| t.elapsed() >= interval) {
                        let _serial = ROUTER.lock().unwrap_or_else(|p| p.into_inner());
                        if stop.load(Ordering::SeqCst) {
                            break;
                        }
                        let mut held = lease.lock().unwrap().take();
                        if changed {
                            if let Some(old) = held.take() {
                                old.release();
                            }
                        }
                        let result = if port4.is_some() {
                            reach::probe(now.2, &opts, &mut held)
                        } else {
                            Reach::Lan { addr: None, public_ip: None, why: Why::NoNetwork }
                        };
                        interval = held.as_ref().map_or(Duration::from_secs(60), |m| m.renew_after);
                        let mut slot = lease.lock().unwrap();
                        if stop.load(Ordering::SeqCst) {
                            drop(slot);
                            if let Some(l) = held {
                                l.release();
                            }
                            break;
                        }
                        *slot = held;
                        drop(slot);
                        let mut st = status.lock().unwrap();
                        let updated = st.reach.as_ref() != Some(&result);
                        st.reach = Some(result);
                        drop(st);
                        if updated {
                            notify();
                        }
                        checked = Some(Instant::now());
                    }
                    std::thread::sleep(Duration::from_secs(2).min(interval));
                }
            });
        } else {
            status.lock().unwrap().reach = Some(Reach::Lan { addr: None, public_ip: None, why: Why::NoNetwork });
        }
        Service { status, stop, lease, listeners: Mutex::new(listeners) }
    }

    pub fn status(&self) -> Status {
        self.status.lock().unwrap().clone()
    }

    pub fn stop(&self, wait_for_router: bool) {
        self.stop.store(true, Ordering::SeqCst);
        for t in self.listeners.lock().unwrap().drain(..) {
            let _ = t.join();
        }
        let held = self.lease.lock().unwrap().take();
        if let Some(held) = held {
            let t = std::thread::spawn(move || {
                let _serial = ROUTER.lock().unwrap_or_else(|p| p.into_inner());
                held.release();
            });
            if wait_for_router {
                // Only temporary leases are requested. A crashed router
                // cannot hold the UI open indefinitely during shutdown.
                let deadline = Instant::now() + Duration::from_millis(1200);
                while !t.is_finished() && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
            RELEASING.lock().unwrap().push(t);
        }
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        self.stop(false);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Shown {
    Auto(vitro_core::internet::Status),
    Checking,
    Silent,
    Private,
    Internet(SocketAddrV4),
    Dual(SocketAddrV4, SocketAddrV6),
    V6(SocketAddrV6),
    Unavailable(Why),
    Adapter(Network, SocketAddrV4),
    Nothing,
}

pub fn routes(status: &Status) -> Vec<Shown> {
    if status.private {
        return vec![Shown::Private];
    }
    if status.silent {
        return vec![Shown::Silent];
    }
    let Some(port) = status.port else { return vec![Shown::Nothing] };
    let mut routes = Vec::new();
    if let Some(Reach::Internet { addr, via }) = &status.reach {
        if *via != Via::Direct || !status.adapters.iter().any(|a| a.ip == *addr.ip() && a.kind != Network::Physical) {
            routes.push(Shown::Internet(*addr));
        }
    }
    routes.extend(status.ipv6.iter().copied().map(Shown::V6));
    if routes.is_empty() {
        routes.push(match &status.reach {
            None => Shown::Checking,
            Some(Reach::Lan { why, .. }) => Shown::Unavailable(*why),
            _ => Shown::Unavailable(Why::NoRouterHelp),
        });
    }
    for kind in [Network::Physical, Network::Radmin, Network::Vitro, Network::Other] {
        routes.extend(status.adapters.iter().filter(|a| a.kind == kind).map(|a| Shown::Adapter(kind, SocketAddrV4::new(a.ip, port))));
    }
    routes
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[test]
    fn network_choice_tracks_the_real_port_and_does_not_advertise_a_vpn_as_public() {
        let radmin = Ipv4Addr::new(26, 12, 34, 56);
        let wifi = Ipv4Addr::new(192, 168, 1, 25);
        let tunnel = Ipv4Addr::new(172, 30, 1, 1);
        let mut s = Status {
            port: Some(52800),
            adapters: vec![
                Adapter { ip: tunnel, kind: Network::Other },
                Adapter { ip: wifi, kind: Network::Physical },
                Adapter { ip: radmin, kind: Network::Radmin },
            ],
            ..Status::default()
        };
        let choices = routes(&s);
        assert_eq!(choices[0], Shown::Checking);
        assert_eq!(crate::network_menu::Method::Lan.resolve(&s, None), Some(choices[1].clone()));
        assert_eq!(choices[1], Shown::Adapter(Network::Physical, SocketAddrV4::new(wifi, 52800)));
        s.reach = Some(Reach::Internet { addr: SocketAddrV4::new(radmin, 52800), via: Via::Direct });
        assert_eq!(routes(&s)[0], Shown::Unavailable(Why::NoRouterHelp));
        assert_eq!(crate::network_menu::Method::Lan.resolve(&s, None), Some(choices[1].clone()));
        s.relay = Some(RelayStatus::Online);
        let ip = SocketAddrV4::new(Ipv4Addr::new(12, 34, 56, 78), 52800);
        s.reach = Some(Reach::Internet { addr: ip, via: Via::Upnp });
        assert_eq!(routes(&s)[0], Shown::Internet(ip));
        let six: SocketAddrV6 = "[2600::1]:47047".parse().unwrap();
        s.ipv6.push(six);
        s.reach = Some(Reach::Lan { addr: None, public_ip: None, why: Why::SharedAddress });
        assert_eq!(routes(&s)[0], Shown::V6(six));
        s.private = true;
        assert_eq!(routes(&s), [Shown::Private]);
    }

    #[test]
    fn the_desktop_reports_live_adapters_without_waiting_for_router_discovery() {
        let (links, _, path) = networks(None);
        println!("Physical route selected: {}, gateway known: {}", path.is_some(), path.is_some_and(|p| p.router.is_some()));
        for link in &links {
            println!("Detected {:?} IPv4 adapter", link.kind);
            assert!(!link.ip.is_loopback() && !link.ip.is_unspecified());
        }
    }

    #[test]
    fn auto_p2p_does_not_expose_an_additional_tcp_listener_or_map_a_port() {
        let settings = Settings { auto_p2p: true, upnp: true, ..Default::default() };
        let state = HostState::new("test".into(), Box::new(|| {}), Box::new(|_| {}), Box::new(|_| {}));
        let service = Service::start(&settings, state, Arc::new(crate::platform::Native::new(false)), Arc::new(|| {}));
        assert!(service.status().port.is_none());
        assert!(service.listeners.lock().unwrap().is_empty());
        assert!(service.lease.lock().unwrap().is_none());
        service.stop(true);
    }

    #[test]
    fn outgoing_only_never_binds_tcp_or_requests_a_router_lease() {
        for auto_p2p in [false, true] {
            let settings = Settings { accept_incoming: false, auto_p2p, upnp: true, tray: true, ..Default::default() };
            let state = HostState::new("test".into(), Box::new(|| {}), Box::new(|_| {}), Box::new(|_| {}));
            let service =
                Service::start(&settings, state, Arc::new(crate::platform::Native::new(false)), Arc::new(|| panic!("unexpected discovery")));
            assert!(service.status().port.is_none());
            assert!(service.status().reach.is_none());
            assert!(service.listeners.lock().unwrap().is_empty() && service.lease.lock().unwrap().is_none());
            service.stop(true);
        }
    }

    #[test]
    fn a_companion_listener_requires_a_room_and_uses_a_separate_temporary_port() {
        let state = HostState::new("test".into(), Box::new(|| {}), Box::new(|_| {}), Box::new(|_| {}));
        let platform = Arc::new(crate::platform::Native::new(false));
        let start = || Service::start_local_room(state.clone(), platform.clone(), Arc::new(|| {}));
        assert!(start().status().port.is_none());
        let original = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let room = vitro_core::room::Room::native("Owner");
        state.start_room(room).unwrap();
        let service = start();
        let port = service.status().port.unwrap();
        assert_ne!(port, original.local_addr().unwrap().port());
        assert!(service.lease.lock().unwrap().is_none());
        drop(service);
        state.stop_room();
        assert!(TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).is_ok());
        assert!(start().status().port.is_none());
    }

    #[test]
    fn a_retained_room_port_cannot_switch_to_desktop_or_the_next_room() {
        use vitro_core::client::{join_room, ConnectError};
        use vitro_core::code::Target;
        use vitro_core::crypto::{client_handshake, HsError};
        use vitro_core::room::Room;

        let state = HostState::new("test".into(), Box::new(|| {}), Box::new(|_| {}), Box::new(|_| {}));
        let first = Room::native("Owner");
        state.start_room(first.clone()).unwrap();
        let start = || Service::start_local_room(state.clone(), Arc::new(crate::platform::Native::new(false)), Arc::new(|| {}));
        let service = start();
        let addr = SocketAddrV4::new(Ipv4Addr::LOCALHOST, service.status().port.unwrap());
        let desktop = || {
            let mut tcp = std::net::TcpStream::connect(addr).unwrap();
            tcp.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            client_handshake(&mut tcp, "unused")
        };
        assert!(matches!(desktop(), Err(HsError::Version)));
        first.stop();
        assert!(start().status().port.is_none());
        state.stop_room();
        // Keep the old listener alive across both changes, as can happen
        // when a connection races the GUI tearing down its workspace.
        assert!(matches!(desktop(), Err(HsError::Busy)));
        state.start_room(Room::native("Owner")).unwrap();
        let result = join_room(&Target::Direct(addr), "unused", "Guest", None);
        assert!(matches!(result, Err(ConnectError::Handshake(HsError::Busy))));
        assert!(state.pending_ask().is_none() && state.active().is_none());
        state.stop_room();
    }

    #[test]
    fn service_falls_back_when_the_port_is_busy_and_releases_the_socket_on_exit() {
        let occupied = TcpListener::bind("0.0.0.0:0").unwrap();
        let settings = Settings { port: occupied.local_addr().unwrap().port(), upnp: false, manual_forward: true, ..Default::default() };
        let state = HostState::new("test".into(), Box::new(|| {}), Box::new(|_| {}), Box::new(|_| {}));
        state.ask_before.store(true, Ordering::SeqCst);
        let service = Service::start(&settings, state, Arc::new(crate::platform::Native::new(false)), Arc::new(|| {}));
        let port = service.status().port.expect("fallback port");
        assert_ne!(port, settings.port);
        let tcp = std::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port)).expect("ready immediately");
        drop(tcp);
        service.stop(true);
        assert!(TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).is_ok());
    }

    #[test]
    fn the_status_the_service_leaves_for_the_window_reads_back_the_same() {
        let addr = SocketAddrV4::new(Ipv4Addr::new(203, 0, 113, 7), 47047);
        let lan = SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 20), 47047);
        let mut all = vec![Status::default()];
        for via in VIAS {
            all.push(Status {
                port: Some(47047),
                adapters: vec![Adapter { kind: Network::Radmin, ip: Ipv4Addr::new(26, 1, 2, 3) }],
                reach: Some(Reach::Internet { addr, via }),
                relay: Some(RelayStatus::Online),
                visitor: None,
                silent: false,
                private: false,
                ipv6: vec!["[2600::1]:47047".parse().unwrap()],
            });
        }
        for why in WHYS {
            all.push(Status {
                port: Some(1),
                adapters: vec![],
                reach: Some(Reach::Lan { addr: Some(lan), public_ip: Some(*addr.ip()), why }),
                relay: None,
                visitor: None,
                silent: false,
                private: false,
                ipv6: vec!["[2600::1]:47047".parse().unwrap()],
            });
            all.push(Status {
                port: None,
                adapters: vec![],
                reach: Some(Reach::Lan { addr: None, public_ip: None, why }),
                relay: Some(RelayStatus::Connecting),
                visitor: None,
                silent: false,
                private: false,
                ipv6: vec!["[2600::1]:47047".parse().unwrap()],
            });
        }
        for e in RELAY_ERRORS {
            all.push(Status {
                port: Some(47047),
                adapters: vec![],
                reach: None,
                relay: Some(RelayStatus::Error(e)),
                visitor: Some(("Рабочий ноутбук".into(), "203.0.113.7".into())),
                silent: false,
                private: false,
                ipv6: vec!["[2600::1]:47047".parse().unwrap()],
            });
        }
        for status in all {
            let back = Status::from_text(&status.to_text());
            assert_eq!(format!("{back:?}"), format!("{status:?}"));
        }
        // A name cannot smuggle in a line of its own.
        let odd = Status { visitor: Some(("a\nport=9\tb".into(), "c".into())), ..Default::default() };
        let back = Status::from_text(&odd.to_text());
        assert_eq!(back.port, None);
        assert_eq!(back.visitor, Some(("a port=9 b".into(), "c".into())));
        // Rubbish is read as nothing.
        assert_eq!(format!("{:?}", Status::from_text("reach=internet x y\nrelay=error what\nport=abc\n\0\n")), format!("{:?}", Status::default()));
    }
}
