//! Codes, IDs and passwords the person sees and types.
use rand::Rng;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddrV4, SocketAddrV6};

/// Port a computer listens on for direct connections.
pub const DEFAULT_PORT: u16 = 47047;
/// Port of the optional rendezvous server.
pub const DEFAULT_SERVER_PORT: u16 = 47048;

/// What the person typed into the "code" field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// Nine digits: an ID to look up on the rendezvous server.
    Id(String),
    /// Twelve digits beginning with 1..4, requiring explicit network opt-in.
    #[cfg(feature = "internet")]
    Internet(String),
    /// Sixteen digits: an address packed into a code.
    Direct(SocketAddrV4),
    /// A host name or IP address typed as is, with the port to use.
    Address(String, u16),
    Direct6(SocketAddrV6),
    /// One public IPv4 and one public IPv6 endpoint for the same host.
    Dual(SocketAddrV4, SocketAddrV6),
}

pub(crate) fn luhn_digit(digits: &[u8]) -> u8 {
    // Standard Luhn check digit over the given digits (most significant first).
    let mut sum = 0u32;
    for (i, d) in digits.iter().rev().enumerate() {
        let mut v = *d as u32;
        if i % 2 == 0 {
            v *= 2;
            if v > 9 {
                v -= 9;
            }
        }
        sum += v;
    }
    ((10 - (sum % 10)) % 10) as u8
}

/// Packs an IPv4 address and port into 16 digits: 15 for the number and a
/// check digit that catches a mistyped digit or two swapped neighbours.
pub fn direct_code(addr: SocketAddrV4) -> String {
    let n = ((u32::from(*addr.ip()) as u64) << 16) | addr.port() as u64;
    let body = format!("{n:015}");
    let digits: Vec<u8> = body.bytes().map(|b| b - b'0').collect();
    format!("{body}{}", luhn_digit(&digits))
}

/// Direct IPv4 with the default port needs only ten address digits,
/// a format marker and a check digit. Custom ports use the older 16 digits.
pub fn internet_code(addr: SocketAddrV4) -> String {
    if addr.port() != DEFAULT_PORT {
        return direct_code(addr);
    }
    let body = format!("5{:010}", u32::from(*addr.ip()));
    let digits: Vec<_> = body.bytes().map(|b| b - b'0').collect();
    format!("{body}{}", luhn_digit(&digits))
}

// Compact, case-insensitive address codes. No address book or network lookup.
const ABC: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

fn symbol(bytes: &[u8], index: usize) -> u8 {
    let mut n = 0;
    for k in index * 5..index * 5 + 5 {
        n = n * 2 + ((bytes.get(k / 8).copied().unwrap_or(0) >> (7 - k % 8)) & 1);
    }
    n
}

fn unpack<const N: usize>(symbols: &[u8]) -> Result<[u8; N], &'static str> {
    let mut payload = [0u8; N];
    for (i, c) in symbols.iter().enumerate() {
        let n = ABC.iter().position(|b| b == c).ok_or("check digit")? as u8;
        for j in 0..5 {
            let bit = 5 * i + j;
            if bit < 8 * N {
                payload[bit / 8] |= ((n >> (4 - j)) & 1) << (7 - bit % 8);
            }
        }
    }
    Ok(payload)
}

pub fn ipv6_code(a: SocketAddrV6) -> String {
    let mut bytes = a.ip().octets().to_vec();
    bytes.extend(a.port().to_be_bytes());
    let mut result = String::from("V6");
    let mut check = 0u8;
    for i in 0..29 {
        if i % 5 == 0 {
            result.push('-');
        }
        let n = symbol(&bytes, i);
        check = (check.wrapping_mul(3) ^ n) & 31;
        result.push(ABC[n as usize] as char);
    }
    result.push(ABC[check as usize] as char);
    result
}

fn parse_ipv6_code(code: &str) -> Result<Target, &'static str> {
    if code.len() != 32 || !code.is_ascii() {
        return Err("check digit");
    }
    let payload = unpack::<18>(&code.as_bytes()[2..31])?;
    let ip = Ipv6Addr::from(<[u8; 16]>::try_from(&payload[..16]).unwrap());
    let port = u16::from_be_bytes([payload[16], payload[17]]);
    let addr = SocketAddrV6::new(ip, port, 0, 0);
    if port == 0 || ip.is_multicast() || ip.is_unspecified() || ip.to_ipv4_mapped().is_some() || ipv6_code(addr).replace('-', "") != code {
        return Err("check digit");
    }
    Ok(Target::Direct6(addr))
}

// CRC-8/SMBUS for transcription errors only. Password authentication is
// still mandatory, and happens once on whichever TCP connection wins.
fn checksum(bytes: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &byte in bytes {
        crc ^= byte;
        for _ in 0..8 {
            crc = if crc & 0x80 != 0 { (crc << 1) ^ 7 } else { crc << 1 };
        }
    }
    crc
}

/// IPv4:port, IPv6:port (network order) and one check byte fit in exactly
/// 40 base32 symbols. A mapped IPv4 port can differ from the IPv6 port.
pub fn dual_code(v4: SocketAddrV4, v6: SocketAddrV6) -> String {
    let mut data = [0u8; 25];
    data[..4].copy_from_slice(&v4.ip().octets());
    data[4..6].copy_from_slice(&v4.port().to_be_bytes());
    data[6..22].copy_from_slice(&v6.ip().octets());
    data[22..24].copy_from_slice(&v6.port().to_be_bytes());
    data[24] = checksum(&data[..24]);
    let mut code = String::with_capacity(50);
    code.push_str("VD");
    for i in 0..40 {
        if i % 5 == 0 {
            code.push('-');
        }
        code.push(ABC[symbol(&data, i) as usize] as char);
    }
    code
}

fn parse_dual_code(code: &str) -> Result<Target, &'static str> {
    if code.len() != 42 || !code.starts_with("VD") {
        return Err("check digit");
    }
    let bytes = unpack::<25>(&code.as_bytes()[2..])?;
    if checksum(&bytes[..24]) != bytes[24] {
        return Err("check digit");
    }
    let v4 = Ipv4Addr::from(<[u8; 4]>::try_from(&bytes[..4]).unwrap());
    let port4 = u16::from_be_bytes([bytes[4], bytes[5]]);
    let v6 = Ipv6Addr::from(<[u8; 16]>::try_from(&bytes[6..22]).unwrap());
    let port6 = u16::from_be_bytes([bytes[22], bytes[23]]);
    if port4 == 0 || port6 == 0 || crate::reach::is_unroutable(v4) || !crate::reach::global_ipv6(v6) {
        return Err("address");
    }
    Ok(Target::Dual(SocketAddrV4::new(v4, port4), SocketAddrV6::new(v6, port6, 0, 0)))
}

/// "1234567890123456" -> "1234 5678 9012 3456"; "123456789" -> "123 456 789".
pub fn group_digits(code: &str) -> String {
    let size = if code.len() == 16 { 4 } else { 3 };
    let mut out = String::new();
    for (i, c) in code.chars().enumerate() {
        if i > 0 && i % size == 0 {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

/// Reads what was typed: an ID, a direct code or a plain address.
pub fn parse_target(input: &str) -> Result<Target, &'static str> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("empty");
    }
    if trimmed.starts_with("vitro:") {
        return Err("old version");
    }
    let compact: String = trimmed.chars().filter(|c| !c.is_whitespace() && *c != '-').collect();
    let upper = compact.to_ascii_uppercase();
    // Never turn a mistyped direct code into a DNS request. Include one
    // damaged prefix character when the rest has the exact VD shape.
    if trimmed.get(..3).is_some_and(|s| s.eq_ignore_ascii_case("VD-"))
        || (upper.starts_with("VD") && (upper.len() >= 36 || !upper.contains(['.', ':'])))
        || (upper.len() == 42 && (upper.starts_with('V') || upper.as_bytes()[1] == b'D') && upper.as_bytes()[2..].iter().all(|c| ABC.contains(c)))
    {
        return parse_dual_code(&upper);
    }
    if trimmed.get(..3).is_some_and(|s| s.eq_ignore_ascii_case("V6-")) || (upper.len() == 32 && upper.starts_with("V6")) {
        return parse_ipv6_code(&upper);
    }
    if compact.bytes().all(|b| b.is_ascii_digit()) {
        return match compact.len() {
            9 => Ok(Target::Id(compact)),
            12 => {
                let digits: Vec<u8> = compact.bytes().map(|b| b - b'0').collect();
                if luhn_digit(&digits[..11]) != digits[11] {
                    return Err("check digit");
                }
                match compact.as_bytes()[0] {
                    #[cfg(feature = "internet")]
                    b'1'..=b'4' => return Ok(Target::Internet(compact)),
                    b'5' => (),
                    _ => return Err("old version"),
                }
                let n: u32 = compact[1..11].parse().map_err(|_| "number")?;
                let ip = Ipv4Addr::from(n);
                if ip.is_unspecified() || ip.is_multicast() || ip.is_broadcast() {
                    return Err("number");
                }
                Ok(Target::Direct(SocketAddrV4::new(ip, DEFAULT_PORT)))
            }
            16 => {
                let digits: Vec<u8> = compact.bytes().map(|b| b - b'0').collect();
                if luhn_digit(&digits[..15]) != digits[15] {
                    return Err("check digit");
                }
                let n: u64 = compact[..15].parse().map_err(|_| "number")?;
                if n >> 48 != 0 {
                    return Err("number");
                }
                let port = (n & 0xffff) as u16;
                if port == 0 {
                    return Err("number");
                }
                Ok(Target::Direct(SocketAddrV4::new(Ipv4Addr::from((n >> 16) as u32), port)))
            }
            _ => Err("length"),
        };
    }
    // A literal address: "host", "host:port", "1.2.3.4:5".
    let (host, port) = split_host_port(trimmed, DEFAULT_PORT)?;
    Ok(Target::Address(host, port))
}

/// Splits "host[:port]"; IPv6 literals need brackets to carry a port.
pub fn split_host_port(s: &str, default_port: u16) -> Result<(String, u16), &'static str> {
    let s = s.trim();
    if s.is_empty() || s.contains(|c: char| c.is_whitespace() || c == '/' || c == '@') {
        return Err("address");
    }
    if let Some(rest) = s.strip_prefix('[') {
        let end = rest.find(']').ok_or("address")?;
        let host = &rest[..end];
        let tail = &rest[end + 1..];
        let port = match tail.strip_prefix(':') {
            Some(p) => p.parse().map_err(|_| "port")?,
            None if tail.is_empty() => default_port,
            None => return Err("address"),
        };
        if host.parse::<std::net::Ipv6Addr>().is_err() || port == 0 {
            return Err("address");
        }
        return Ok((host.to_string(), port));
    }
    match s.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') => {
            let port: u16 = p.parse().map_err(|_| "port")?;
            if h.is_empty() || port == 0 {
                return Err("address");
            }
            Ok((h.to_string(), port))
        }
        Some(_) => Ok((s.to_string(), default_port)), // bare IPv6
        None => Ok((s.to_string(), default_port)),
    }
}

/// A new nine-digit ID that does not start with zero.
pub fn new_id() -> String {
    let mut rng = rand::rngs::OsRng;
    let n: u32 = rng.gen_range(100_000_000..1_000_000_000);
    n.to_string()
}

/// Letters and digits without look-alikes (no 0/o, 1/l/i).
const ALPHABET: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";

/// A one-time password of eight random characters.
pub fn new_password() -> String {
    let mut rng = rand::rngs::OsRng;
    (0..8).map(|_| ALPHABET[rng.gen_range(0..ALPHABET.len())] as char).collect()
}

/// A password to keep for good: twelve random characters in three groups,
/// "k7m2-x9qd-p4wz". Nobody guesses that, online or from a stolen verifier.
pub fn strong_password() -> String {
    let mut rng = rand::rngs::OsRng;
    let group = |rng: &mut rand::rngs::OsRng| -> String { (0..4).map(|_| ALPHABET[rng.gen_range(0..ALPHABET.len())] as char).collect() };
    format!("{}-{}-{}", group(&mut rng), group(&mut rng), group(&mut rng))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_code_round_trips() {
        for (ip, port) in [("203.0.113.7", 47047u16), ("0.0.0.1", 1), ("255.255.255.255", 65535), ("192.168.1.20", 5000)] {
            let addr = SocketAddrV4::new(ip.parse().unwrap(), port);
            let code = direct_code(addr);
            assert_eq!(code.len(), 16);
            assert_eq!(parse_target(&code).unwrap(), Target::Direct(addr));
            assert_eq!(parse_target(&group_digits(&code)).unwrap(), Target::Direct(addr));
        }
    }

    #[test]
    fn a_mistyped_digit_is_caught() {
        let code = direct_code(SocketAddrV4::new("203.0.113.7".parse().unwrap(), 47047));
        for i in 0..16 {
            let mut bytes = code.clone().into_bytes();
            bytes[i] = if bytes[i] == b'9' { b'0' } else { bytes[i] + 1 };
            let wrong = String::from_utf8(bytes).unwrap();
            assert!(parse_target(&wrong).is_err(), "digit {i} of {code} changed unnoticed");
        }
    }

    #[test]
    fn ids_addresses_and_rubbish() {
        assert_eq!(parse_target(" 123 456 789 ").unwrap(), Target::Id("123456789".into()));
        assert_eq!(parse_target("123-456-789").unwrap(), Target::Id("123456789".into()));
        assert_eq!(parse_target("pc.example.org").unwrap(), Target::Address("pc.example.org".into(), DEFAULT_PORT));
        assert_eq!(parse_target("my-pc:47891").unwrap(), Target::Address("my-pc".into(), 47891));
        assert!(parse_target("my pc:47047").is_err());
        assert!(parse_target("[::1]:0").is_err());
        assert_eq!(parse_target("192.168.1.5:5000").unwrap(), Target::Address("192.168.1.5".into(), 5000));
        assert_eq!(parse_target("[2001:db8::1]:5000").unwrap(), Target::Address("2001:db8::1".into(), 5000));
        assert!(parse_target("").is_err());
        assert!(parse_target("12345").is_err());
        assert!(parse_target("host:notaport").is_err());
        assert!(parse_target("http://x/y").is_err());
    }

    #[test]
    fn direct_codes_work_without_lookup() {
        for a in ["1.2.3.4:47047", "203.0.113.7:47047", "203.0.113.7:52341", "192.168.0.1:47047"] {
            let addr = a.parse().unwrap();
            let s = internet_code(addr);
            assert_eq!(s.len(), if addr.port() == DEFAULT_PORT { 12 } else { 16 });
            assert_eq!(parse_target(&group_digits(&s)), Ok(Target::Direct(addr)));
            let mut bad = s.clone();
            bad.pop();
            bad.push(if s.ends_with('0') { '1' } else { '0' });
            assert!(parse_target(&bad).is_err());
        }
        for a in ["[2001:db8::12]:47047", "[::1]:51438", "[2600:1f18:aaaa:1234:5:6:7:8]:65535"] {
            let addr = a.parse().unwrap();
            let code = ipv6_code(addr);
            assert_eq!(parse_target(&code.to_ascii_lowercase()), Ok(Target::Direct6(addr)));
            assert!(parse_target(&code[..code.len() - 1]).is_err());
        }
        #[cfg(not(feature = "internet"))]
        assert_eq!(parse_target("100000000008"), Err("old version"));
        #[cfg(feature = "internet")]
        assert_eq!(parse_target("100000000008"), Ok(Target::Internet("100000000008".into())));
    }

    #[test]
    fn dual_code_round_trips_both_ports_and_rejects_damaged_codes_without_dns() {
        let a = "1.2.3.4:47047".parse().unwrap();
        let b = "[2600:1f18:aaaa:1234:5:6:7:8]:65535".parse().unwrap();
        let code = dual_code(a, b);
        assert_eq!(code, "VD-04106-15QRW-K007R-RNAN1-4D000-M00C0-07004-FZZVD");
        let compact = code.replace('-', "");
        for text in [code.clone(), compact.clone(), code.to_ascii_lowercase().replace('-', " ")] {
            assert_eq!(parse_target(&text), Ok(Target::Dual(a, b)));
        }
        for i in 0..compact.len() {
            let mut bad = compact.as_bytes().to_vec();
            bad[i] = if bad[i] == b'0' { b'1' } else { b'0' };
            assert!(parse_target(std::str::from_utf8(&bad).unwrap()).is_err());
        }
        for bad in [&code[..code.len() - 1], &compact[..compact.len() - 1], "VD-xyz", "vd-", "vd-🔥🔥"] {
            assert!(parse_target(bad).is_err());
        }
        assert!(parse_target(&format!("{compact}A")).is_err());
    }

    #[test]
    fn dual_code_never_pairs_a_public_host_with_a_local_network() {
        let a = "1.2.3.4:123".parse().unwrap();
        let b = "[2600::1]:123".parse().unwrap();
        for ip in ["127.0.0.1:123", "10.0.0.1:123", "100.64.1.1:123", "192.0.2.1:123", "1.2.3.4:0", "224.0.0.1:123"] {
            assert!(parse_target(&dual_code(ip.parse().unwrap(), b)).is_err());
        }
        for ip in ["[::1]:123", "[::ffff:1.2.3.4]:123", "[fd00::1]:123", "[2001:db8::1]:123", "[2600::1]:0", "[ff02::1]:123"] {
            assert!(parse_target(&dual_code(a, ip.parse().unwrap())).is_err());
        }
    }

    #[test]
    fn grouping() {
        assert_eq!(group_digits("123456789"), "123 456 789");
        assert_eq!(group_digits("1234567890123456"), "1234 5678 9012 3456");
    }

    #[test]
    fn generated_values_have_the_right_shape() {
        for _ in 0..200 {
            let id = new_id();
            assert_eq!(id.len(), 9);
            assert!(!id.starts_with('0'));
            assert!(matches!(parse_target(&id), Ok(Target::Id(_))));
            let pw = new_password();
            assert_eq!(pw.len(), 8);
            assert!(!pw.contains(['0', 'o', '1', 'l', 'i']));
        }
    }
}
