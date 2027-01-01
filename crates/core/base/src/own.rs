//! The ports PeerParty's own sockets hold in the game's process: the mesh's listener and
//! sockets, the internet tunnels' sockets and bridges, the forwarder's own ends, a local
//! stand-in service.
//!
//! The typed-IP forwarder (`fwd`) hands a peer's traffic to "ports the game has open",
//! which it tells by the process that owns them, and these belong to the game's process
//! too. Without this list a peer could ask the forwarder for the mesh's own listener: it
//! would arrive there from loopback, where a player on this PC arrives, and be trusted
//! as one (a public stranger as a LAN player, or under a friend's id). So every socket
//! of ours that listens says so here, and the forwarder never delivers to one.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::sync::Mutex;

const BITSET_WORDS: usize = 1024;

static TCP_BITS: [AtomicU64; BITSET_WORDS] = [const { AtomicU64::new(0) }; BITSET_WORDS];
static UDP_BITS: [AtomicU64; BITSET_WORDS] = [const { AtomicU64::new(0) }; BITSET_WORDS];
static COUNTS: OnceLock<Mutex<HashMap<(bool, u16), usize>>> = OnceLock::new();

fn bits_for(tcp: bool) -> &'static [AtomicU64; BITSET_WORDS] {
    if tcp { &TCP_BITS } else { &UDP_BITS }
}

fn counts() -> &'static Mutex<HashMap<(bool, u16), usize>> {
    COUNTS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn bit_pos(port: u16) -> (usize, u64) {
    (usize::from(port >> 6), 1u64 << (port & 63))
}

/// A port of ours, off limits to the forwarder until this is dropped (with its socket).
#[derive(Debug)]
pub struct Held {
    tcp: bool,
    port: u16,
}

impl Held {
    /// For a socket that lives as long as the process.
    pub fn forever(self) {
        std::mem::forget(self);
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        let mut counts = counts().lock();
        let Some(entry) = counts.get_mut(&(self.tcp, self.port)) else {
            return;
        };
        if *entry <= 1 {
            counts.remove(&(self.tcp, self.port));
            let (word, mask) = bit_pos(self.port);
            if let Some(slot) = bits_for(self.tcp).get(word) {
                slot.fetch_and(!mask, Ordering::Release);
            }
        } else {
            *entry -= 1;
        }
    }
}

fn hold(tcp: bool, port: u16) -> Held {
    let mut counts = counts().lock();
    let entry = counts.entry((tcp, port)).or_insert(0);
    *entry = entry.saturating_add(1);
    if *entry == 1 {
        let (word, mask) = bit_pos(port);
        if let Some(slot) = bits_for(tcp).get(word) {
            slot.fetch_or(mask, Ordering::Release);
        }
    }
    Held { tcp, port }
}

/// A TCP port one of our listeners has.
pub fn tcp(port: u16) -> Held {
    hold(true, port)
}

/// A UDP port one of our sockets has.
pub fn udp(port: u16) -> Held {
    hold(false, port)
}

/// Whether a port is one of ours (the forwarder then leaves it alone).
pub fn is_held(tcp: bool, port: u16) -> bool {
    let (word, mask) = bit_pos(port);
    bits_for(tcp)
        .get(word)
        .is_some_and(|slot| (slot.load(Ordering::Acquire) & mask) != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ports_are_held_until_every_holder_lets_go() {
        // Ports no other test's sockets get (below the ephemeral range, unused here).
        let (a, b) = (tcp(7), tcp(7));
        let u = udp(9);
        assert!(is_held(true, 7) && is_held(false, 9));
        assert!(
            !is_held(false, 7) && !is_held(true, 9),
            "TCP and UDP ports are apart"
        );
        drop(a);
        assert!(is_held(true, 7), "a second holder still has it");
        drop(b);
        assert!(!is_held(true, 7));
        u.forever();
        assert!(is_held(false, 9));
    }

    #[test]
    fn bitset_refcounts_boundary_and_duplicate_ports() {
        for (is_tcp, port) in [(true, 0), (false, 0), (true, 65535), (false, 65535)] {
            assert!(!is_held(is_tcp, port));
            let h1 = if is_tcp { tcp(port) } else { udp(port) };
            assert!(is_held(is_tcp, port));
            assert!(!is_held(!is_tcp, port));
            let h2 = if is_tcp { tcp(port) } else { udp(port) };
            assert!(is_held(is_tcp, port));
            drop(h1);
            assert!(is_held(is_tcp, port));
            drop(h2);
            assert!(!is_held(is_tcp, port));
        }
    }
}
