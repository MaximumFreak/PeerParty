//! Save-file isolation, VFS, registry, and screen-preference redirection layer for PeerParty.

#![deny(
    missing_docs,
    clippy::undocumented_unsafe_blocks,
    clippy::missing_safety_doc
)]
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable)
)]

pub(crate) use peerparty_hook_input as input;
pub(crate) use peerparty_hook_rt::host::screen_prefs;

/// Narrow backend callbacks wired by the Tier 3 composition root.
pub struct PeerHooks {
    /// Returns whether cloud-storage write harvesting is currently requested.
    pub storage_harvest_wanted: fn() -> bool,
    /// Records a cloud-storage file write and whether it has been finalized.
    pub storage_note_write: fn(&str, bool),
    /// Returns whether the legacy live-service stand-in is currently active.
    pub legacy_live_active: fn() -> bool,
    /// Resolves a PeerParty [`peerparty_core::PeerId`] to its legacy live-service user ID.
    pub legacy_live_peer_id: fn(peerparty_core::PeerId) -> u64,
    /// Resolves a PeerParty [`peerparty_core::PeerId`] to its backend entity ID string.
    pub entity_id_of: fn(peerparty_core::PeerId) -> String,
    /// Resolves a PeerParty [`peerparty_core::PeerId`] to its synthetic LAN account ID.
    pub lan_account_id: fn(peerparty_core::PeerId) -> u64,
}

static PEER_HOOKS: std::sync::OnceLock<PeerHooks> = std::sync::OnceLock::new();

/// Registers backend callbacks from the Tier 3 composition root.
///
/// Only the first registration takes effect; subsequent calls are ignored with a warning log.
pub fn set_peer_hooks(hooks: PeerHooks) {
    if PEER_HOOKS.set(hooks).is_err() {
        crate::log!(
            "warning: hook_saves::set_peer_hooks called more than once; ignoring duplicate"
        );
    }
}

fn fallback_entity_id(peer: peerparty_core::PeerId) -> String {
    let mut hex = peer.hex();
    hex.truncate(16);
    hex.make_ascii_uppercase();
    hex
}

pub(crate) mod demonware {
    pub mod storage {
        pub fn harvest_wanted() -> bool {
            super::super::PEER_HOOKS
                .get()
                .is_some_and(|h| (h.storage_harvest_wanted)())
        }

        pub fn note_lpc_write(path: &str, finalized: bool) {
            if let Some(h) = super::super::PEER_HOOKS.get() {
                (h.storage_note_write)(path, finalized);
            }
        }
    }
}

pub(crate) mod gfwl {
    pub fn active() -> bool {
        super::PEER_HOOKS
            .get()
            .is_some_and(|h| (h.legacy_live_active)())
    }

    pub mod state {
        use peerparty_core::PeerId;

        pub fn peer_xuid(peer: PeerId) -> u64 {
            super::super::PEER_HOOKS.get().map_or_else(
                || peerparty_protocol::saves::lan_gfwl_xuid(&peer.0),
                |h| (h.legacy_live_peer_id)(peer),
            )
        }
    }
}

pub(crate) mod playfab {
    use peerparty_core::PeerId;

    pub fn entity_of(peer: PeerId) -> String {
        super::PEER_HOOKS.get().map_or_else(
            || super::fallback_entity_id(peer),
            |h| (h.entity_id_of)(peer),
        )
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn fallback_entity_id_matches_uppercase_hex_for_all_bytes() {
            for start in (0..=u8::MAX).step_by(8) {
                let mut raw = [0u8; 16];
                for (i, slot) in raw[..8].iter_mut().enumerate() {
                    *slot = start.wrapping_add(i as u8);
                }
                let peer = PeerId(raw);
                let expected: String = peer.0[..8].iter().map(|b| format!("{b:02X}")).collect();
                let got = super::super::fallback_entity_id(peer);
                assert_eq!(got, expected);
                assert_eq!(got.len(), 16);
            }
            let sample = PeerId([
                0x00, 0x12, 0x34, 0x56, 0x78, 0x9A, 0xBC, 0xEF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
                0xFF, 0xFF,
            ]);
            assert_eq!(super::super::fallback_entity_id(sample), "00123456789ABCEF");
        }
    }
}

pub(crate) mod steam {
    pub mod ids {
        use peerparty_core::PeerId;

        pub fn lan_steam_id(peer: PeerId) -> u64 {
            super::super::PEER_HOOKS.get().map_or_else(
                || peerparty_protocol::saves::lan_steam_id(&peer.0),
                |h| (h.lan_account_id)(peer),
            )
        }

        pub fn legacy_lan_steam_id(peer: PeerId) -> u64 {
            peerparty_protocol::saves::legacy_lan_steam_id(&peer.0)
        }
    }
}
pub(crate) use peerparty_hook_rt::{config, log, log_throttled, sys, util};
pub(crate) use peerparty_hook_window as window;

pub mod saves;

pub use peerparty_hook_rt::host::{SavesHost, set_host};
