//! Bencode encoding/decoding and compact IPv4 address helpers for BEP 5 DHT messages.

use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};

/// A bencoded value.
#[derive(Clone, Debug, PartialEq)]
pub enum B {
    /// Bencoded signed integer.
    Int(i64),
    /// Bencoded byte string.
    Bytes(Vec<u8>),
    /// Bencoded list.
    List(Vec<B>),
    /// Bencoded dictionary with lexicographically ordered keys.
    Dict(BTreeMap<Vec<u8>, B>),
}

impl B {
    /// Appends the bencoded representation of `self` to `out`.
    pub fn encode(&self, out: &mut Vec<u8>) {
        match self {
            B::Int(i) => out.extend_from_slice(format!("i{i}e").as_bytes()),
            B::Bytes(b) => {
                out.extend_from_slice(format!("{}:", b.len()).as_bytes());
                out.extend_from_slice(b);
            }
            B::List(l) => {
                out.push(b'l');
                for v in l {
                    v.encode(out);
                }
                out.push(b'e');
            }
            B::Dict(d) => {
                out.push(b'd');
                for (k, v) in d {
                    B::Bytes(k.clone()).encode(out);
                    v.encode(out);
                }
                out.push(b'e');
            }
        }
    }

    /// Encodes `self` into a newly allocated byte vector.
    pub fn to_vec(&self) -> Vec<u8> {
        let mut v = Vec::new();
        self.encode(&mut v);
        v
    }

    /// One whole value: trailing bytes, more than 32 levels or a malformed field are
    /// `None`.
    pub fn decode(d: &[u8]) -> Option<B> {
        let (v, rest) = parse(d, 0)?;
        rest.is_empty().then_some(v)
    }

    /// Looks up `key` if `self` is a bencoded dictionary.
    pub fn get(&self, key: &str) -> Option<&B> {
        match self {
            B::Dict(d) => d.get(key.as_bytes()),
            _ => None,
        }
    }

    /// Returns the inner byte slice if `self` is a bencoded byte string.
    pub fn bytes(&self) -> Option<&[u8]> {
        match self {
            B::Bytes(b) => Some(b),
            _ => None,
        }
    }
}

/// Constructs a bencoded dictionary from string-keyed pairs.
pub fn dict(pairs: Vec<(&str, B)>) -> B {
    B::Dict(
        pairs
            .into_iter()
            .map(|(k, v)| (k.as_bytes().to_vec(), v))
            .collect(),
    )
}

pub(super) fn bytes(b: &[u8]) -> B {
    B::Bytes(b.to_vec())
}

fn parse(d: &[u8], depth: usize) -> Option<(B, &[u8])> {
    if depth > 32 {
        return None;
    }
    match *d.first()? {
        b'i' => {
            let end = d.iter().position(|&c| c == b'e')?;
            let s = std::str::from_utf8(&d[1..end]).ok()?;
            Some((B::Int(s.parse().ok()?), &d[end + 1..]))
        }
        b'l' => {
            let mut rest = &d[1..];
            let mut l = Vec::new();
            loop {
                if rest.first() == Some(&b'e') {
                    return Some((B::List(l), &rest[1..]));
                }
                let (v, r) = parse(rest, depth + 1)?;
                l.push(v);
                rest = r;
            }
        }
        b'd' => {
            let mut rest = &d[1..];
            let mut m = BTreeMap::new();
            loop {
                if rest.first() == Some(&b'e') {
                    return Some((B::Dict(m), &rest[1..]));
                }
                let (B::Bytes(k), r) = parse(rest, depth + 1)? else {
                    return None;
                };
                let (v, r) = parse(r, depth + 1)?;
                m.insert(k, v);
                rest = r;
            }
        }
        b'0'..=b'9' => {
            let colon = d.iter().position(|&c| c == b':')?;
            let len: usize = std::str::from_utf8(&d[..colon]).ok()?.parse().ok()?;
            // A huge length must not wrap around (found by the fuzz tests).
            let end = colon.checked_add(1)?.checked_add(len)?;
            let body = d.get(colon + 1..end)?;
            Some((B::Bytes(body.to_vec()), &d[end..]))
        }
        _ => None,
    }
}

/// A compact IPv4 address and port (BEP 5's 6-byte form).
pub fn compact(addr: &[u8]) -> Option<SocketAddr> {
    let a: [u8; 6] = addr.try_into().ok()?;
    let port = u16::from_be_bytes([a[4], a[5]]);
    let ip = Ipv4Addr::new(a[0], a[1], a[2], a[3]);
    (port != 0 && !ip.is_unspecified()).then(|| SocketAddr::V4(SocketAddrV4::new(ip, port)))
}

/// Encodes an IPv4 socket address in BEP 5's 6-byte compact form.
pub fn to_compact(addr: SocketAddrV4) -> [u8; 6] {
    let mut c = [0u8; 6];
    c[..4].copy_from_slice(&addr.ip().octets());
    c[4..].copy_from_slice(&addr.port().to_be_bytes());
    c
}

/// Whether a DHT packet: a bencoded dictionary.
pub fn is_dht(d: &[u8]) -> bool {
    d.first() == Some(&b'd') && d.last() == Some(&b'e')
}
