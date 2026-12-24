//! In-memory BEP 5 DHT node used by tests and `test-util` callers.

use std::collections::HashMap;
use std::net::{SocketAddr, SocketAddrV4};

use super::bencode::{B, bytes, dict, to_compact};

/// A tiny DHT node for tests: answers `get_peers` with every node it knows and the
/// peers announced so far, and records `announce_peer` (with `implied_port`). One node
/// is the whole DHT, so lookups settle after one round.
pub struct TestNode {
    /// Synthetic 20-byte node identifier returned in DHT replies.
    pub id: [u8; 20],
    peers: HashMap<[u8; 20], Vec<SocketAddr>>,
}

impl Default for TestNode {
    fn default() -> Self {
        TestNode {
            id: super::super::crypto::random_array(),
            peers: HashMap::new(),
        }
    }
}

impl TestNode {
    /// The reply to one datagram, if it's a query we answer.
    pub fn answer(&mut self, from: SocketAddr, d: &[u8]) -> Option<Vec<u8>> {
        let msg = B::decode(d)?;
        if msg.get("y").and_then(B::bytes) != Some(b"q") {
            return None;
        }
        let t = msg.get("t")?.clone();
        let a = msg.get("a")?;
        let hash: [u8; 20] = a.get("info_hash").and_then(B::bytes)?.try_into().ok()?;
        let SocketAddr::V4(from4) = from else {
            return None;
        };
        let mut r = vec![("id", bytes(&self.id))];
        match msg.get("q").and_then(B::bytes)? {
            b"get_peers" => {
                r.push(("token", bytes(b"tok")));
                let values: Vec<B> = self
                    .peers
                    .get(&hash)
                    .map(|v| {
                        v.iter()
                            .filter_map(|p| match p {
                                SocketAddr::V4(p) => Some(bytes(&to_compact(*p))),
                                _ => None,
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                if !values.is_empty() {
                    r.push(("values", B::List(values)));
                }
            }
            b"announce_peer" => {
                if a.get("token").and_then(B::bytes) != Some(b"tok") {
                    return None;
                }
                let port = match a.get("implied_port") {
                    Some(B::Int(1)) => from.port(),
                    _ => match a.get("port") {
                        Some(B::Int(p)) => *p as u16,
                        _ => return None,
                    },
                };
                let p = SocketAddr::V4(SocketAddrV4::new(*from4.ip(), port));
                let list = self.peers.entry(hash).or_default();
                if !list.contains(&p) {
                    list.push(p);
                }
            }
            _ => return None,
        }
        Some(
            dict(vec![
                ("ip", bytes(&to_compact(from4))),
                ("r", dict(r)),
                ("t", t),
                ("y", bytes(b"r")),
            ])
            .to_vec(),
        )
    }
}
