//! One-time initialization of virtual LAN state and shared-memory board registration.

use peerparty_core::{Identity, PeerId, redact};

use super::board::{claim_slot, open_board, register_in_board};
use super::caller::{public_synthetic_hostname, real_hostname};
use super::state::*;

pub(super) fn peer_id_for_slot(dir: &std::path::Path, slot: u32, dedicated: bool) -> PeerId {
    if dedicated {
        let server_idx = ((MAX_SLOTS - 1) as u32).saturating_sub(slot);
        Identity::server_peer_id(dir, server_idx)
    } else {
        Identity::slot_peer_id(dir, slot)
    }
}

/// Initializes virtual LAN state (once) if enabled. Safe to call multiple times.
pub fn init() -> bool {
    if !enabled() {
        return false;
    }
    RUNTIME
        .state
        .get_or_init(|| {
            let _bypass = BypassGuard::enter();
            let game_key = crate::net::game_key();
            let board = open_board(&game_key);
            let dedicated = crate::net::dedicated_by_process();
            let preferred = (!dedicated)
                .then(|| {
                    crate::config::HookConfig::global()
                        .split
                        .player_slot
                        .filter(|&s| (s as usize) < MAX_SLOTS)
                })
                .flatten();
            let slot = claim_slot(board.as_ref(), preferred, dedicated);
            let dir = Identity::default_dir();
            let peer_id = peer_id_for_slot(&dir, slot, dedicated);
            let virtual_ip = redact::vlan_ip(&peer_id.0);
            let virtual_mac = redact::vlan_mac(&peer_id.0);
            let backing_ip = backing_for_slot(slot);
            let (loopback_base, loopback_span) = slot_loopback_range(slot);
            let hostname_lower = real_hostname().to_ascii_lowercase();
            let synthetic_hostname = public_synthetic_hostname(&peer_id);
            if let Some(b) = &board {
                register_in_board(b, slot as usize, peer_id, virtual_ip, backing_ip);
            }
            let st = State {
                slot,
                peer_id,
                virtual_ip,
                virtual_mac,
                backing_ip,
                loopback_base,
                loopback_span,
                hostname_lower,
                synthetic_hostname,
                real_ifaces: OnceLock::new(),
                board,
                snap: traced::Mutex::new("vlan.snap", (None, Vec::new())),
            };
            log!(
                "vlan: slot {slot} virtual={virtual_ip}/12 mac={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} backing={backing_ip} loopback_base=127.{loopback_base}.0.0 (span {loopback_span})",
                virtual_mac[0],
                virtual_mac[1],
                virtual_mac[2],
                virtual_mac[3],
                virtual_mac[4],
                virtual_mac[5]
            );
            Some(st)
        })
        .is_some()
}
