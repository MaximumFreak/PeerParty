//! STUN binding requests (RFC 5389): asking a public server which address and port our
//! UDP socket shows up as on the internet. Comparing two servers' answers tells whether
//! the NAT keeps one mapping for every destination (hole punching works) or picks a new
//! port per destination (symmetric: punching between two of those mostly fails).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

/// RFC 5389 STUN magic cookie bytes.
pub const COOKIE: [u8; 4] = [0x21, 0x12, 0xA4, 0x42];
const BINDING_REQUEST: u16 = 0x0001;
const BINDING_RESPONSE: u16 = 0x0101;
const MAPPED_ADDRESS: u16 = 0x0001;
const XOR_MAPPED_ADDRESS: u16 = 0x0020;
/// The pre-RFC 5389 number some old servers still use.
const XOR_MAPPED_ADDRESS_OLD: u16 = 0x8020;

/// Default public STUN servers queried to discover our mapped address and NAT type.
pub const SERVERS: &[&str] = &[
    "stun.l.google.com:19302",
    "stun1.l.google.com:19302",
    "stun.cloudflare.com:3478",
];

/// Encodes a 20-byte STUN Binding Request with transaction id `txid`.
pub fn request(txid: &[u8; 12]) -> Vec<u8> {
    let mut b = Vec::with_capacity(20);
    b.extend_from_slice(&BINDING_REQUEST.to_be_bytes());
    b.extend_from_slice(&0u16.to_be_bytes());
    b.extend_from_slice(&COOKIE);
    b.extend_from_slice(txid);
    b
}

/// Whether a datagram looks like STUN (and so isn't ours or the DHT's).
pub fn is_stun(d: &[u8]) -> bool {
    d.len() >= 20 && d.first().is_some_and(|&b| b & 0xC0 == 0) && d.get(4..8) == Some(&COOKIE)
}

/// A binding response's transaction id and the address it reports.
pub fn parse_response(d: &[u8]) -> Option<([u8; 12], SocketAddr)> {
    if !is_stun(d) {
        return None;
    }
    let [h0, h1, h2, h3, ..] = *d.get(..4)? else {
        return None;
    };
    if u16::from_be_bytes([h0, h1]) != BINDING_RESPONSE {
        return None;
    }
    let len = u16::from_be_bytes([h2, h3]) as usize;
    if !len.is_multiple_of(4) || d.len() != 20 + len {
        return None;
    }
    let body = d.get(20..20 + len)?;
    let xor_key = d.get(4..20)?;
    let txid: [u8; 12] = d.get(8..20)?.try_into().ok()?;
    let (mut plain, mut xored) = (None, None);
    let mut i = 0;
    while let Some([k0, k1, l0, l1]) = body.get(i..i + 4).and_then(|s| <[u8; 4]>::try_from(s).ok())
    {
        let kind = u16::from_be_bytes([k0, k1]);
        let alen = u16::from_be_bytes([l0, l1]) as usize;
        let v = body.get(i + 4..i + 4 + alen)?;
        match kind {
            MAPPED_ADDRESS => {
                if let Some(a) = address(v, None) {
                    plain = Some(a);
                }
            }
            XOR_MAPPED_ADDRESS => {
                if let Some(a) = address(v, Some(xor_key)) {
                    xored = Some(a);
                }
            }
            XOR_MAPPED_ADDRESS_OLD => {
                if xored.is_none()
                    && let Some(a) = address(v, Some(xor_key))
                {
                    xored = Some(a);
                }
            }
            _ => {}
        }
        i += 4 + alen.div_ceil(4) * 4;
    }
    Some((txid, xored.or(plain)?))
}

/// A (XOR-)MAPPED-ADDRESS value; `xor` is the cookie and transaction id.
fn address(v: &[u8], xor: Option<&[u8]>) -> Option<SocketAddr> {
    let family = *v.get(1)?;
    let mut port = u16::from_be_bytes([*v.get(2)?, *v.get(3)?]);
    if let Some(x) = xor {
        port ^= u16::from_be_bytes([*x.first()?, *x.get(1)?]);
    }
    let ip = match family {
        1 => {
            if v.len() != 8 {
                return None;
            }
            let mut octets: [u8; 4] = v.get(4..8)?.try_into().ok()?;
            if let Some(x) = xor {
                for (b, k) in octets.iter_mut().zip(x) {
                    *b ^= k;
                }
            }
            IpAddr::V4(Ipv4Addr::from(octets))
        }
        2 => {
            if v.len() != 20 {
                return None;
            }
            let mut octets: [u8; 16] = v.get(4..20)?.try_into().ok()?;
            if let Some(x) = xor {
                for (b, k) in octets.iter_mut().zip(x) {
                    *b ^= k;
                }
            }
            IpAddr::V6(Ipv6Addr::from(octets))
        }
        _ => return None,
    };
    Some(SocketAddr::new(ip, port))
}

/// What the answers say about our NAT.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Nat {
    /// Not enough STUN responses to classify the NAT.
    #[default]
    Unknown,
    /// The internet sees our own address: no NAT in the way.
    Open,
    /// One public port for every destination: hole punching should work.
    Friendly,
    /// A different public port per destination: punching works only with a friendly peer
    /// (and not always then).
    Symmetric,
}

impl Nat {
    /// From the mapped addresses two or more servers reported, and our socket's address.
    pub fn classify(local: Option<SocketAddr>, mapped: &[SocketAddr]) -> Nat {
        let Some(first) = mapped.first() else {
            return Nat::Unknown;
        };
        if local.is_some_and(|l| mapped.iter().all(|m| *m == l)) {
            return Nat::Open;
        }
        if mapped.len() < 2 {
            return Nat::Unknown;
        }
        if mapped.iter().all(|m| m == first) {
            Nat::Friendly
        } else {
            Nat::Symmetric
        }
    }

    /// When STUN servers report different ports on the same IPv4 address with a small
    /// step (`1..=64`), returns that port stride so hole punching can predict the next
    /// NAT mapping. Returns `None` for open/friendly NATs or large/unpredictable jumps.
    pub fn stride(
        mapped: impl IntoIterator<Item = impl std::borrow::Borrow<SocketAddr>>,
    ) -> Option<i32> {
        let mut iter = mapped
            .into_iter()
            .map(|a| *a.borrow())
            .filter(SocketAddr::is_ipv4);
        let first = iter.next()?;
        for other in iter {
            if other.ip() == first.ip() && other.port() != first.port() {
                let delta = other.port() as i32 - first.port() as i32;
                if (1..=64).contains(&delta.abs()) {
                    return Some(delta);
                }
                return None;
            }
        }
        None
    }

    /// Generates up to `max_ports` unique candidate ports around `base` in `1..=65535`
    /// (excluding `base` itself) for symmetric-NAT port-prediction punching.
    pub fn predict_ports(base: u16, stride: Option<i32>, max_ports: usize) -> Vec<u16> {
        let mut out = Vec::with_capacity(max_ports);
        let mut push = |p: i32| {
            if out.len() < max_ports && (1..=65535).contains(&p) {
                let u = p as u16;
                if u != base && !out.contains(&u) {
                    out.push(u);
                }
            }
        };
        let b = base as i32;
        if let Some(s) = stride.filter(|&s| s != 0 && s.abs() <= 64) {
            for k in [1, 2, 3, -1, 4] {
                push(b + k * s);
            }
        }
        for d in [1, -1, 2, -2, 3, -3, 4, -4] {
            push(b + d);
        }
        out
    }

    /// Human-readable description of the classified NAT behavior.
    pub fn describe(self) -> &'static str {
        match self {
            Nat::Unknown => "unknown",
            Nat::Open => "open (no NAT)",
            Nat::Friendly => "hole-punch friendly",
            Nat::Symmetric => "symmetric (hole punching may fail)",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A binding response as a server sends it, XOR-MAPPED-ADDRESS first.
    fn response(txid: &[u8; 12], addr: SocketAddr) -> Vec<u8> {
        let SocketAddr::V4(a) = addr else { panic!() };
        let mut attr = vec![0, 1];
        attr.extend_from_slice(&(a.port() ^ 0x2112).to_be_bytes());
        for (b, k) in a.ip().octets().iter().zip(COOKIE) {
            attr.push(b ^ k);
        }
        let mut d = Vec::new();
        d.extend_from_slice(&BINDING_RESPONSE.to_be_bytes());
        d.extend_from_slice(&((4 + attr.len()) as u16).to_be_bytes());
        d.extend_from_slice(&COOKIE);
        d.extend_from_slice(txid);
        d.extend_from_slice(&XOR_MAPPED_ADDRESS.to_be_bytes());
        d.extend_from_slice(&(attr.len() as u16).to_be_bytes());
        d.extend_from_slice(&attr);
        d
    }

    #[test]
    fn parses_a_binding_response() {
        let txid = [7u8; 12];
        let req = request(&txid);
        assert_eq!(req.len(), 20);
        assert!(is_stun(&req));
        let addr: SocketAddr = "203.0.113.9:54321".parse().unwrap();
        assert_eq!(parse_response(&response(&txid, addr)), Some((txid, addr)));
        assert_eq!(parse_response(&req), None, "a request isn't a response");
        let r = response(&txid, addr);
        assert_eq!(parse_response(&r[..r.len() - 2]), None, "truncated");
        let mut with_trailing = r.clone();
        with_trailing.push(0);
        assert_eq!(parse_response(&with_trailing), None, "trailing bytes");
        let mut bad_align = r;
        bad_align[2..4].copy_from_slice(&13u16.to_be_bytes());
        bad_align.push(0);
        assert_eq!(parse_response(&bad_align), None, "len not multiple of 4");
        assert!(!is_stun(b"d1:rd2:id20:aaaaaaaaaaaaaaaaaaaaee"));
    }

    #[test]
    fn classifies_nats() {
        let a: SocketAddr = "203.0.113.9:1000".parse().unwrap();
        let b: SocketAddr = "203.0.113.9:1001".parse().unwrap();
        let c: SocketAddr = "203.0.113.9:5000".parse().unwrap();
        assert_eq!(Nat::classify(None, &[a, a]), Nat::Friendly);
        assert_eq!(Nat::classify(None, &[a, b]), Nat::Symmetric);
        assert_eq!(Nat::classify(Some(a), &[a]), Nat::Open);
        assert_eq!(Nat::classify(Some(a), &[a, a]), Nat::Open);
        assert_eq!(Nat::classify(Some(a), &[a, b]), Nat::Symmetric);
        assert_eq!(Nat::classify(None, &[a]), Nat::Unknown);
        assert_eq!(Nat::classify(None, &[]), Nat::Unknown);
        assert_eq!(Nat::stride([a, b]), Some(1));
        assert_eq!(Nat::stride([b, a]), Some(-1));
        assert_eq!(Nat::stride([a, a]), None);
        assert_eq!(Nat::stride([a, c]), None);
    }

    #[test]
    fn predicts_bounded_ports() {
        let with_stride = Nat::predict_ports(40000, Some(3), 8);
        assert_eq!(with_stride.len(), 8);
        assert!(!with_stride.contains(&40000));
        assert_eq!(&with_stride[..4], &[40003, 40006, 40009, 39997]);

        let clamped = Nat::predict_ports(65535, Some(2), 4);
        assert!(clamped.iter().all(|&p| p < 65535 && p > 0));
    }

    #[test]
    fn malformed_or_legacy_trailing_attr_does_not_clobber_valid_xor_mapped() {
        let txid = [9u8; 12];
        let valid: SocketAddr = "203.0.113.9:54321".parse().unwrap();
        let legacy: SocketAddr = "198.51.100.2:12345".parse().unwrap();
        let mut pkt = response(&txid, valid);
        // Append a legacy XOR_MAPPED_ADDRESS_OLD attribute with a different address,
        // followed by a malformed XOR_MAPPED_ADDRESS with an unknown family (0x99).
        let legacy_pkt = response(&txid, legacy);
        let legacy_val = &legacy_pkt[24..];
        pkt.extend_from_slice(&XOR_MAPPED_ADDRESS_OLD.to_be_bytes());
        pkt.extend_from_slice(&(legacy_val.len() as u16).to_be_bytes());
        pkt.extend_from_slice(legacy_val);
        let bad_val = [0u8, 0x99, 0, 0, 0, 0, 0, 0];
        pkt.extend_from_slice(&XOR_MAPPED_ADDRESS.to_be_bytes());
        pkt.extend_from_slice(&(bad_val.len() as u16).to_be_bytes());
        pkt.extend_from_slice(&bad_val);
        let body_len = (pkt.len() - 20) as u16;
        pkt[2..4].copy_from_slice(&body_len.to_be_bytes());

        assert_eq!(parse_response(&pkt), Some((txid, valid)));
    }

    #[test]
    fn address_rejects_trailing_bytes_and_parses_ipv6() {
        let mut xor_key = [0u8; 16];
        xor_key[..4].copy_from_slice(&COOKIE);
        xor_key[4..].copy_from_slice(&[3u8; 12]);

        let v4_ok = [0, 1, 0x00, 0x50, 203, 0, 113, 9];
        assert_eq!(
            address(&v4_ok, None),
            Some("203.0.113.9:80".parse().unwrap())
        );
        let v4_trailing = [0, 1, 0x00, 0x50, 203, 0, 113, 9, 0xFF];
        assert_eq!(address(&v4_trailing, None), None);

        let ip6: Ipv6Addr = "2001:db8::1".parse().unwrap();
        let port: u16 = 45678;
        let mut v6_xored = [0u8; 20];
        v6_xored[1] = 2;
        v6_xored[2..4].copy_from_slice(&(port ^ 0x2112).to_be_bytes());
        for (i, b) in ip6.octets().iter().enumerate() {
            v6_xored[4 + i] = b ^ xor_key[i];
        }
        assert_eq!(
            address(&v6_xored, Some(&xor_key)),
            Some(SocketAddr::new(IpAddr::V6(ip6), port))
        );
        let mut v6_trailing = [0u8; 21];
        v6_trailing[..20].copy_from_slice(&v6_xored);
        assert_eq!(address(&v6_trailing, Some(&xor_key)), None);
    }
}
