//! Finds out how this computer can be reached: straight from the internet
//! (public address, port opened on the router) or only inside its own network.
use igd_next::{search_gateway, PortMappingProtocol, SearchOptions};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Via {
    /// The router assigned a temporary TCP port (NAT-PMP or UPnP).
    Upnp,
    /// The person says the port is forwarded by hand.
    Manual,
    /// The computer itself holds the public address.
    Direct,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// No network connection was found.
    NoNetwork,
    /// The router did not answer a UPnP request (or UPnP is switched off).
    NoRouterHelp,
    /// The router answered but refused to open the port.
    RouterRefused,
    /// The provider shares one public address among many customers (CGNAT),
    /// or there is a second router in the way.
    SharedAddress,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reach {
    Internet { addr: SocketAddrV4, via: Via },
    Lan { addr: Option<SocketAddrV4>, public_ip: Option<Ipv4Addr>, why: Why },
}

/// Locally discovered gateway and the physical interface that leads to it.
/// Nothing in this module queries an Internet service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NetworkPath {
    pub local: Ipv4Addr,
    pub router: Option<Ipv4Addr>,
}

pub struct ReachOptions {
    pub port: u16,
    pub automatic: bool,
    pub manual: bool,
    pub external: Option<SocketAddrV4>,
}

pub fn manual_address(text: &str, port: u16) -> Option<SocketAddrV4> {
    let text = text.trim();
    let addr = text.parse::<SocketAddrV4>().ok().or_else(|| text.parse().ok().map(|ip| SocketAddrV4::new(ip, port)))?;
    (addr.port() > 0 && !is_unroutable(*addr.ip())).then_some(addr)
}

/// Connecting a UDP socket here selects a local route without sending a packet.
pub fn lan_ipv4() -> Option<Ipv4Addr> {
    let s = UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("192.0.2.1:9").ok()?;
    match s.local_addr().ok()? {
        SocketAddr::V4(a) if !a.ip().is_unspecified() && !a.ip().is_loopback() => Some(*a.ip()),
        _ => None,
    }
}

pub fn is_unroutable(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_documentation()
        || a == 0
        || a >= 224
        || (a == 100 && (64..128).contains(&b))
        || (a == 198 && (b == 18 || b == 19))
        || (a == 192 && b == 0 && c == 0)
}

pub fn global_ipv6(ip: std::net::Ipv6Addr) -> bool {
    let s = ip.segments();
    (s[0] & 0xe000 == 0x2000) && !(s[0] == 0x2001 && matches!(s[1], 0 | 0xdb8)) && s[0] != 0x2002
}

// RFC 6886. Only the operating system's gateway for the chosen physical
// interface is contacted. A connected socket ignores other sources.
fn pmp_request(local: Ipv4Addr, router: SocketAddrV4, request: &[u8], len: usize) -> Option<[u8; 16]> {
    let socket = UdpSocket::bind((local, 0)).ok()?;
    socket.connect(router).ok()?;
    for ms in [250, 500] {
        socket.set_read_timeout(Some(Duration::from_millis(ms))).ok()?;
        socket.send(request).ok()?;
        let mut reply = [0u8; 16];
        if let Ok(n) = socket.recv(&mut reply) {
            if n == len && reply[..4] == [0, 128 + request[1], 0, 0] {
                return Some(reply);
            }
            return None;
        }
    }
    None
}

fn pmp_address(local: Ipv4Addr, router: SocketAddrV4) -> Option<Ipv4Addr> {
    let r = pmp_request(local, router, &[0, 0], 12)?;
    Some(Ipv4Addr::new(r[8], r[9], r[10], r[11]))
}

const LEASE_SECONDS: u32 = 180;
fn pmp_port(local: SocketAddrV4, router: SocketAddrV4, requested: u16, seconds: u32) -> Option<(u16, u32)> {
    if local.port() == 0 {
        return None;
    }
    let mut req = [0u8; 12];
    req[1] = 2; // TCP
    req[4..6].copy_from_slice(&local.port().to_be_bytes());
    req[6..8].copy_from_slice(&requested.to_be_bytes());
    req[8..].copy_from_slice(&seconds.to_be_bytes());
    let r = pmp_request(*local.ip(), router, &req, 16)?;
    if r[8..10] != req[4..6] {
        return None;
    }
    let port = u16::from_be_bytes([r[10], r[11]]);
    let ttl = u32::from_be_bytes(r[12..16].try_into().ok()?);
    Some((port, ttl))
}

fn gateway(local: Ipv4Addr, router: Ipv4Addr) -> Option<igd_next::Gateway> {
    // A unicast answer is normally immediate. Give routers responding only
    // to SSDP multicast a longer window without paying both full timeouts.
    for (dest, ms) in [(router, 480), (Ipv4Addr::new(239, 255, 255, 250), 1300)] {
        let timeout = Duration::from_millis(ms);
        let options = SearchOptions {
            bind_addr: (local, 0).into(),
            broadcast_address: (dest, 1900).into(),
            timeout: Some(timeout),
            single_search_timeout: Some(timeout),
        };
        if let Ok(gw) = search_gateway(options) {
            if gw.addr.ip() == IpAddr::V4(router) {
                return Some(gw);
            }
        }
    }
    None
}

enum Method {
    Pmp(SocketAddrV4),
    Upnp(Box<igd_next::Gateway>),
}
impl Method {
    fn router(&self) -> IpAddr {
        match self {
            Self::Pmp(peer) => IpAddr::V4(*peer.ip()),
            Self::Upnp(gw) => gw.addr.ip(),
        }
    }

    fn address(&self, local: Ipv4Addr) -> Option<Ipv4Addr> {
        match self {
            Self::Pmp(peer) => pmp_address(local, *peer),
            Self::Upnp(gw) => match gw.get_external_ip() {
                Ok(IpAddr::V4(ip)) => Some(ip),
                _ => None,
            },
        }
    }
}

pub struct Lease {
    method: Method,
    local: SocketAddrV4,
    external: SocketAddrV4,
    pub renew_after: Duration,
}
impl Lease {
    fn renew(&mut self) -> bool {
        let Some(ip) = self.method.address(*self.local.ip()) else { return false };
        self.map(ip)
    }

    // An initial mapping can use the address already returned by discovery.
    // On renewal always recheck since a public WAN may have become shared.
    fn map(&mut self, ip: Ipv4Addr) -> bool {
        if is_unroutable(ip) || self.local.port() == 0 {
            return false;
        }
        let want = self.external.port();
        let (port, ttl) = match &self.method {
            Method::Pmp(peer) => {
                let Some(mapped) = pmp_port(self.local, *peer, want, LEASE_SECONDS) else { return false };
                mapped
            }
            Method::Upnp(gw) => {
                if gw.add_port(PortMappingProtocol::TCP, want, SocketAddr::V4(self.local), LEASE_SECONDS, "Vitro").is_err() {
                    return false;
                }
                (want, LEASE_SECONDS)
            }
        };
        if ttl == 0 || port == 0 {
            return false;
        }
        self.external = SocketAddrV4::new(ip, port);
        self.renew_after = Duration::from_secs((ttl / 2).clamp(1, 60) as u64);
        true
    }
    pub fn release(self) {
        match self.method {
            Method::Pmp(peer) => {
                let _ = pmp_port(self.local, peer, 0, 0);
            }
            Method::Upnp(gw) => {
                let _ = gw.remove_port(PortMappingProtocol::TCP, self.external.port());
            }
        }
    }
}

// Only read-only discovery is concurrent. Neither worker can map a port,
// even if it wakes up long after a mode change or a faster router reply.
type Answer = (Method, Option<Ipv4Addr>);

fn discover(local: Ipv4Addr, router: Ipv4Addr, results: mpsc::Sender<Answer>, cancel: Receiver<()>) {
    let pmp = results.clone();
    std::thread::spawn(move || {
        let method = Method::Pmp(SocketAddrV4::new(router, 5351));
        if let Some(ip) = method.address(local) {
            let _ = pmp.send((method, Some(ip)));
        }
    });
    std::thread::spawn(move || {
        // Skip UPnP entirely when NAT-PMP answers immediately. Dropping
        // the caller's sender signals completion, including on an error.
        if cancel.recv_timeout(Duration::from_millis(40)) != Err(RecvTimeoutError::Timeout) {
            return;
        }
        // A stalled router HTTP request must not lead to a growing stack
        // of background discovery workers after repeated mode switches.
        static SEARCH: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let Ok(_guard) = SEARCH.try_lock() else { return };
        if let Some(gw) = gateway(local, router) {
            let method = Method::Upnp(Box::new(gw));
            let ip = method.address(local);
            let _ = results.send((method, ip));
        }
    });
}

fn use_router(local: SocketAddrV4, opts: &ReachOptions, lease: &mut Option<Lease>, results: Receiver<Answer>) -> Reach {
    let deadline = Instant::now() + Duration::from_millis(2100);
    let lan = |why, public_ip| Reach::Lan { addr: Some(local), public_ip, why };
    let mut why = Why::NoRouterHelp;
    let mut public_ip = None;
    while let Ok((method, answer)) = results.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        why = Why::RouterRefused;
        let Some(ip) = answer else { continue };
        if is_unroutable(ip) {
            return lan(Why::SharedAddress, None);
        }
        let external = SocketAddrV4::new(ip, local.port());
        if opts.manual {
            return Reach::Internet { addr: external, via: Via::Manual };
        }
        if !opts.automatic {
            return lan(Why::NoRouterHelp, Some(ip));
        }
        public_ip = Some(ip);
        let mut mapping = Lease { method, local, external, renew_after: Duration::ZERO };
        if mapping.map(ip) {
            let addr = mapping.external;
            *lease = Some(mapping);
            return Reach::Internet { addr, via: Via::Upnp };
        }
        // This router can report its WAN using one protocol yet support
        // temporary TCP mappings only through the other one.
    }
    lan(why, public_ip)
}

pub fn probe(path: Option<NetworkPath>, opts: &ReachOptions, lease: &mut Option<Lease>) -> Reach {
    let addr = path.map(|p| SocketAddrV4::new(p.local, opts.port));
    let lan = |why, public_ip| Reach::Lan { addr, public_ip, why };
    let router = path.and_then(|p| p.router.filter(|r| r.is_private() && *r != p.local));
    if let Some(mut old) = lease.take() {
        if opts.automatic && !opts.manual && Some(old.local) == addr && Some(old.method.router()) == router.map(IpAddr::V4) && old.renew() {
            let addr = old.external;
            *lease = Some(old);
            return Reach::Internet { addr, via: Via::Upnp };
        }
        old.release();
    }
    if opts.manual {
        if let Some(external) = opts.external.filter(|a| a.port() > 0 && !is_unroutable(*a.ip())) {
            return Reach::Internet { addr: external, via: Via::Manual };
        }
    }
    let Some(local) = addr else { return lan(Why::NoNetwork, None) };
    if !is_unroutable(*local.ip()) {
        return Reach::Internet { addr: local, via: Via::Direct };
    }
    let Some(router) = router else { return lan(Why::NoRouterHelp, None) };
    let (tx, rx) = mpsc::channel();
    let (_cancel_on_drop, cancel) = mpsc::channel();
    discover(*local.ip(), router, tx, cancel);
    use_router(local, opts, lease, rx)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn private_wan_is_not_an_internet_code() {
        for ip in [
            "10.1.2.3",
            "172.16.0.1",
            "172.31.255.1",
            "192.168.1.1",
            "100.64.0.1",
            "100.127.255.254",
            "127.0.0.1",
            "169.254.1.1",
            "0.0.0.0",
            "224.0.0.2",
            "203.0.113.1",
        ] {
            assert!(manual_address(ip, 47047).is_none());
        }
        assert_eq!(manual_address("12.34.56.78:55555", 47047).unwrap().port(), 55555);
        assert!(global_ipv6("2600::1".parse().unwrap()));
        for ip in ["::", "::1", "fd00::1", "2001:db8::1", "fe80::1"] {
            assert!(!global_ipv6(ip.parse().unwrap()));
        }
        let opts = ReachOptions { port: 47047, automatic: false, manual: true, external: manual_address("12.34.56.78", 47047) };
        assert!(matches!(probe(None, &opts, &mut None), Reach::Internet { via: Via::Manual, .. }));
    }

    #[test]
    fn discovery_reuses_the_winning_address_and_mode_changes_release_the_mapping() {
        let mock = UdpSocket::bind("127.0.0.1:0").unwrap();
        mock.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let SocketAddr::V4(gw) = mock.local_addr().unwrap() else { panic!() };
        let worker = std::thread::spawn(move || {
            // Exactly one new mapping and one release. A redundant IP
            // query, a losing worker mapping or a renewal would fail here.
            for lifetime in [LEASE_SECONDS, 0] {
                let mut req = [0u8; 16];
                let (len, from) = mock.recv_from(&mut req).unwrap();
                assert_eq!(len, 12);
                assert_eq!(&req[..4], &[0, 2, 0, 0]);
                assert_eq!(&req[4..6], &47047u16.to_be_bytes());
                assert_eq!(&req[8..12], &lifetime.to_be_bytes());
                let mut reply = [0u8; 16];
                reply[1] = 130;
                reply[8..10].copy_from_slice(&req[4..6]);
                reply[10..12].copy_from_slice(&52000u16.to_be_bytes());
                reply[12..].copy_from_slice(&lifetime.to_be_bytes());
                mock.send_to(&reply, from).unwrap();
            }
        });
        let local = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 47047);
        let public = Ipv4Addr::new(12, 34, 56, 78);
        let opts = ReachOptions { port: local.port(), automatic: true, manual: false, external: None };
        let mut lease = None;
        let (tx, rx) = mpsc::channel();
        for _ in 0..2 {
            tx.send((Method::Pmp(gw), Some(public))).unwrap();
        }
        drop(tx);
        assert_eq!(use_router(local, &opts, &mut lease, rx), Reach::Internet { addr: SocketAddrV4::new(public, 52000), via: Via::Upnp });
        assert!(lease.is_some());
        let manual = ReachOptions { automatic: false, manual: true, external: Some(SocketAddrV4::new(public, 55000)), ..opts };
        assert_eq!(probe(None, &manual, &mut lease), Reach::Internet { addr: manual.external.unwrap(), via: Via::Manual });
        assert!(lease.is_none());
        worker.join().unwrap();
    }

    #[test]
    fn shared_wan_manual_and_disabled_modes_never_request_mappings() {
        let mock = UdpSocket::bind("127.0.0.1:0").unwrap();
        mock.set_nonblocking(true).unwrap();
        let SocketAddr::V4(gw) = mock.local_addr().unwrap() else { panic!() };
        let local = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 47047);
        let public = Ipv4Addr::new(12, 34, 56, 78);
        let shared = Ipv4Addr::new(100, 72, 32, 21);
        for (ip, automatic, manual, expected) in [
            (shared, true, false, Reach::Lan { addr: Some(local), public_ip: None, why: Why::SharedAddress }),
            (public, true, true, Reach::Internet { addr: SocketAddrV4::new(public, local.port()), via: Via::Manual }),
            (public, false, false, Reach::Lan { addr: Some(local), public_ip: Some(public), why: Why::NoRouterHelp }),
        ] {
            let (tx, rx) = mpsc::channel();
            tx.send((Method::Pmp(gw), Some(ip))).unwrap();
            drop(tx);
            let opts = ReachOptions { port: local.port(), automatic, manual, external: None };
            let mut lease = None;
            assert_eq!(use_router(local, &opts, &mut lease, rx), expected);
            assert!(lease.is_none());
        }
        assert_eq!(mock.recv_from(&mut [0; 16]).unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    }

    #[test]
    fn mapping_uses_actual_assigned_port_and_releases_only_its_own_tcp_port() {
        let mock = UdpSocket::bind("127.0.0.1:0").unwrap();
        mock.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let SocketAddr::V4(gw) = mock.local_addr().unwrap() else { panic!() };
        let thread = std::thread::spawn(move || {
            let mut req = [0u8; 16];
            for i in 0..5 {
                let (n, src) = mock.recv_from(&mut req).unwrap();
                if i == 0 || i == 2 {
                    assert_eq!(&req[..n], &[0, 0]);
                    mock.send_to(&[0, 128, 0, 0, 0, 0, 0, 2, 12, 34, 56, 78], src).unwrap();
                    continue;
                }
                assert_eq!(n, 12);
                assert_eq!(req[1], 2);
                assert_eq!(&req[4..6], &47047u16.to_be_bytes());
                let expected = match i {
                    1 => 47047u16,
                    3 => 52000,
                    _ => 0,
                };
                assert_eq!(&req[6..8], &expected.to_be_bytes());
                assert_eq!(&req[8..12], &(if i == 4 { 0 } else { LEASE_SECONDS }).to_be_bytes());
                let mut r = [0u8; 16];
                r[1] = 130;
                r[8..10].copy_from_slice(&req[4..6]);
                if i != 4 {
                    r[10..12].copy_from_slice(&52000u16.to_be_bytes());
                    r[12..].copy_from_slice(&90u32.to_be_bytes());
                }
                mock.send_to(&r, src).unwrap();
            }
        });
        let local = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 47047);
        let mut lease = Lease { method: Method::Pmp(gw), local, external: local, renew_after: Duration::ZERO };
        assert!(lease.renew());
        assert_eq!(lease.external.port(), 52000);
        assert_eq!(lease.renew_after, Duration::from_secs(45));
        assert!(lease.renew());
        lease.release();
        thread.join().unwrap();
    }
}
