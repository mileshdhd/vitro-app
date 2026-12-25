//! Vitro Direct is the interactive, point-to-point mode. All candidates
//! originate on this host or its configured gateway. Never publish a VPN
//! adapter or put a private address inside an Internet code.
use crate::config::Settings;
use crate::service::{Adapter, Network, Shown, Status};
use std::net::{IpAddr, SocketAddrV4};
use vitro_core::code::{self, Target};
use vitro_core::reach::{self, Reach, Via};

pub const NAME: &str = "Vitro Direct";

/// The service may already own both the configured TCP port and its router
/// lease. Do not advertise that other listener as the interactive desktop.
pub fn companion(s: &Settings, reserved: Option<u16>) -> Settings {
    let mut window = s.clone();
    window.accept_incoming = s.vitro_direct && s.accepts_tcp();
    if reserved.is_none() || reserved == Some(s.port) {
        window.port = if s.port == 47049 { 47050 } else { 47049 };
        // A manually forwarded port belongs to the other program. Preserve
        // the opt-out of automatic mapping and report only local addresses.
        if s.manual_forward {
            window.upnp = false;
            window.manual_forward = false;
            window.external_address.clear();
        }
    }
    window
}

pub fn literal(target: &Target) -> bool {
    match target {
        Target::Direct(_) | Target::Direct6(_) | Target::Dual(..) => true,
        Target::Address(name, _) => name.parse::<IpAddr>().is_ok(),
        Target::Id(_) | Target::Internet(_) => false,
    }
}

pub fn best(status: &Status) -> Shown {
    if status.private {
        return Shown::Private;
    }
    if status.silent {
        return Shown::Silent;
    }
    let Some(port) = status.port else {
        return Shown::Nothing;
    };
    let physical = |ip| status.adapters.contains(&Adapter { kind: Network::Physical, ip });
    let v4 = match &status.reach {
        Some(Reach::Internet { addr, via })
            if addr.port() != 0
                && !reach::is_unroutable(*addr.ip())
                && (*via != Via::Direct || physical(*addr.ip()))
                && !status.adapters.iter().any(|a| a.kind != Network::Physical && a.ip == *addr.ip()) =>
        {
            Some(*addr)
        }
        _ => None,
    };
    let v6 = status.ipv6.iter().find(|a| a.port() > 0 && reach::global_ipv6(*a.ip())).copied();
    match (v4, v6) {
        (Some(a), Some(b)) => return Shown::Dual(a, b),
        (Some(a), None) => return Shown::Internet(a),
        (None, Some(b)) => return Shown::V6(b),
        _ => {}
    }
    let preferred = match &status.reach {
        Some(Reach::Lan { addr: Some(a), .. }) if physical(*a.ip()) => Some(*a.ip()),
        _ => None,
    };
    if let Some(ip) = preferred.or_else(|| status.adapters.iter().find(|a| a.kind == Network::Physical).map(|a| a.ip)) {
        return Shown::Adapter(Network::Physical, SocketAddrV4::new(ip, port));
    }
    match &status.reach {
        None => Shown::Checking,
        Some(Reach::Lan { why, .. }) => Shown::Unavailable(*why),
        _ => Shown::Nothing,
    }
}

pub fn code_for(what: &Shown) -> Option<String> {
    match what {
        Shown::Auto(vitro_core::internet::Status::Ready(id)) => Some(id.clone()),
        Shown::Dual(a, b) => Some(code::dual_code(*a, *b)),
        Shown::Internet(a) => Some(code::internet_code(*a)),
        Shown::V6(a) => Some(code::ipv6_code(*a)),
        Shown::Adapter(_, a) => Some(code::direct_code(*a)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vitro_core::reach::Why;
    #[test]
    fn dual_prefers_internet_but_lan_is_ready_during_discovery() {
        let private = "192.168.14.20:49100".parse::<SocketAddrV4>().unwrap();
        let vpn = "26.0.0.1".parse().unwrap();
        let mut s = Status {
            port: Some(private.port()),
            adapters: vec![Adapter { kind: Network::Radmin, ip: vpn }, Adapter { kind: Network::Other, ip: "10.0.0.1".parse().unwrap() }],
            ..Status::default()
        };
        assert_eq!(best(&s), Shown::Checking);
        s.reach = Some(Reach::Internet { addr: SocketAddrV4::new(vpn, private.port()), via: Via::Direct });
        assert_eq!(code_for(&best(&s)), None);
        s.reach = None;
        s.adapters.push(Adapter { kind: Network::Physical, ip: *private.ip() });
        assert_eq!(best(&s), Shown::Adapter(Network::Physical, private));
        s.reach = Some(Reach::Lan { addr: Some(private), public_ip: None, why: Why::SharedAddress });
        assert_eq!(code_for(&best(&s)), Some(code::direct_code(private)));
        let six = "[2600::123]:49100".parse().unwrap();
        s.ipv6.push(six);
        assert_eq!(best(&s), Shown::V6(six));
        let external = "8.7.6.5:49600".parse().unwrap();
        s.reach = Some(Reach::Internet { addr: external, via: Via::Upnp });
        assert_eq!(code::parse_target(&code_for(&best(&s)).unwrap()), Ok(Target::Dual(external, six)));
        s.ipv6.clear();
        assert_eq!(best(&s), Shown::Internet(external));
        s.private = true;
        assert!(code_for(&best(&s)).is_none());
    }

    #[test]
    fn direct_accepts_no_external_directory_or_hostname() {
        for target in ["100000000008", "123456789", "example.org:47047"] {
            assert!(!literal(&code::parse_target(target).unwrap()));
        }
        for target in ["192.168.45.5", "[2600::a]:49000"] {
            assert!(literal(&code::parse_target(target).unwrap()));
        }
    }

    #[test]
    fn interactive_port_never_inherits_a_service_mapping() {
        let mut s = Settings { manual_forward: true, external_address: "8.7.6.5:47047".into(), ..Settings::default() };
        assert!(!companion(&s, Some(s.port)).accepts_tcp());
        s.vitro_direct = true;
        let window = companion(&s, Some(s.port));
        assert_ne!(window.port, s.port);
        assert!(window.accepts_tcp() && !window.upnp && !window.manual_forward && window.external_address.is_empty());
        assert_eq!(companion(&s, Some(49999)).port, s.port);
        s.accept_incoming = false;
        assert!(!companion(&s, None).accepts_tcp());
    }
}
