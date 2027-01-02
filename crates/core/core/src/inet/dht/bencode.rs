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
            B::Int(i) => push_int(*i, out),
            B::Bytes(b) => push_bytes(b, out),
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
                    push_bytes(k, out);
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
            let s = std::str::from_utf8(d.get(1..end)?).ok()?;
            if s.is_empty()
                || s == "-0"
                || s.starts_with('+')
                || s.starts_with("-0")
                || (s.starts_with('0') && s.len() > 1)
            {
                return None;
            }
            Some((B::Int(s.parse().ok()?), d.get(end + 1..)?))
        }
        b'l' => {
            let mut rest = d.get(1..)?;
            let mut l = Vec::new();
            loop {
                if rest.first() == Some(&b'e') {
                    return Some((B::List(l), rest.get(1..)?));
                }
                let (v, r) = parse(rest, depth + 1)?;
                l.push(v);
                rest = r;
            }
        }
        b'd' => {
            let mut rest = d.get(1..)?;
            let mut m = BTreeMap::new();
            loop {
                if rest.first() == Some(&b'e') {
                    return Some((B::Dict(m), rest.get(1..)?));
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
            let len: usize = std::str::from_utf8(d.get(..colon)?).ok()?.parse().ok()?;
            // A huge length must not wrap around (found by the fuzz tests).
            let end = colon.checked_add(1)?.checked_add(len)?;
            let body = d.get(colon + 1..end)?;
            Some((B::Bytes(body.to_vec()), d.get(end..)?))
        }
        _ => None,
    }
}

/// A compact IPv4 address and port (BEP 5's 6-byte form).
pub fn compact(addr: &[u8]) -> Option<SocketAddr> {
    let [a0, a1, a2, a3, a4, a5] = <[u8; 6]>::try_from(addr).ok()?;
    let port = u16::from_be_bytes([a4, a5]);
    let ip = Ipv4Addr::new(a0, a1, a2, a3);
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

fn push_u64(mut n: u64, out: &mut Vec<u8>) {
    let mut buf = [0u8; 20];
    let mut i = buf.len();
    loop {
        i -= 1;
        if let Some(slot) = buf.get_mut(i) {
            *slot = b'0' + (n % 10) as u8;
        }
        n /= 10;
        if n == 0 {
            break;
        }
    }
    if let Some(tail) = buf.get(i..) {
        out.extend_from_slice(tail);
    }
}

fn push_int(i: i64, out: &mut Vec<u8>) {
    out.push(b'i');
    if i < 0 {
        out.push(b'-');
    }
    push_u64(i.unsigned_abs(), out);
    out.push(b'e');
}

fn push_bytes(b: &[u8], out: &mut Vec<u8>) {
    push_u64(b.len() as u64, out);
    out.push(b':');
    out.extend_from_slice(b);
}

/// Encodes a read-only BEP 5 `get_peers` query directly into a pre-sized buffer without
/// allocating an intermediate `BTreeMap`.
pub(super) fn encode_get_peers_query(
    id: &[u8; 20],
    info_hash: &[u8; 20],
    txn: &[u8; 2],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(80);
    out.extend_from_slice(b"d1:ad2:id20:");
    out.extend_from_slice(id);
    out.extend_from_slice(b"9:info_hash20:");
    out.extend_from_slice(info_hash);
    out.extend_from_slice(b"e1:q9:get_peers2:roi1e1:t2:");
    out.extend_from_slice(txn);
    out.extend_from_slice(b"1:y1:qe");
    out
}

/// Encodes a read-only BEP 5 `announce_peer` query directly into a pre-sized buffer
/// without allocating an intermediate `BTreeMap`.
pub(super) fn encode_announce_peer_query(
    id: &[u8; 20],
    implied_port: i64,
    info_hash: &[u8; 20],
    port: i64,
    token: &[u8],
    txn: &[u8; 2],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(128 + token.len());
    out.extend_from_slice(b"d1:ad2:id20:");
    out.extend_from_slice(id);
    out.extend_from_slice(b"12:implied_port");
    push_int(implied_port, &mut out);
    out.extend_from_slice(b"9:info_hash20:");
    out.extend_from_slice(info_hash);
    out.extend_from_slice(b"4:port");
    push_int(port, &mut out);
    out.extend_from_slice(b"5:token");
    push_bytes(token, &mut out);
    out.extend_from_slice(b"e1:q13:announce_peer2:roi1e1:t2:");
    out.extend_from_slice(txn);
    out.extend_from_slice(b"1:y1:qe");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ref_encode(b: &B, out: &mut Vec<u8>) {
        match b {
            B::Int(i) => out.extend_from_slice(format!("i{i}e").as_bytes()),
            B::Bytes(data) => {
                out.extend_from_slice(format!("{}:", data.len()).as_bytes());
                out.extend_from_slice(data);
            }
            B::List(l) => {
                out.push(b'l');
                for v in l {
                    ref_encode(v, out);
                }
                out.push(b'e');
            }
            B::Dict(d) => {
                out.push(b'd');
                for (k, v) in d {
                    ref_encode(&B::Bytes(k.clone()), out);
                    ref_encode(v, out);
                }
                out.push(b'e');
            }
        }
    }

    fn assert_parity_and_roundtrip(val: &B) {
        let mut got = Vec::new();
        val.encode(&mut got);
        let mut expected = Vec::new();
        ref_encode(val, &mut expected);
        assert_eq!(got, expected);
        assert_eq!(B::decode(&got).as_ref(), Some(val));
    }

    #[test]
    fn encode_ints_edge_cases() {
        for i in [
            i64::MIN,
            i64::MIN + 1,
            -1,
            0,
            1,
            9,
            10,
            99,
            100,
            i64::MAX - 1,
            i64::MAX,
        ] {
            assert_parity_and_roundtrip(&B::Int(i));
        }
    }

    #[test]
    fn encode_empty_containers_and_bytes() {
        assert_parity_and_roundtrip(&B::Bytes(Vec::new()));
        assert_parity_and_roundtrip(&B::List(Vec::new()));
        assert_parity_and_roundtrip(&B::Dict(BTreeMap::new()));
        assert_parity_and_roundtrip(&B::Bytes(b"hello world".to_vec()));
        assert_parity_and_roundtrip(&B::Bytes(vec![0u8; 256]));
    }

    #[test]
    fn encode_nested_dicts_depth_32() {
        let mut v = B::Int(42);
        for d in 0..32 {
            let mut m = BTreeMap::new();
            m.insert(format!("k{d}").into_bytes(), v);
            v = B::Dict(m);
        }
        assert_parity_and_roundtrip(&v);
    }

    #[test]
    fn encode_append_preserves_existing_prefix() {
        let mut out = b"prefix:".to_vec();
        let val = dict(vec![("a", B::Int(-1)), ("b", bytes(b"xyz"))]);
        val.encode(&mut out);
        let mut expected = b"prefix:".to_vec();
        ref_encode(&val, &mut expected);
        assert_eq!(out, expected);
    }
}
