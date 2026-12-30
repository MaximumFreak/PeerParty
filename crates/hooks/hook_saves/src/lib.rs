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

pub(crate) mod demonware {
    pub mod storage {
        pub fn harvest_wanted() -> bool {
            peerparty_hook_rt::host::sdk::demonware_harvest_wanted()
        }

        pub fn note_lpc_write(path: &str, finalized: bool) {
            peerparty_hook_rt::host::sdk::demonware_note_lpc_write(path, finalized);
        }
    }
}

pub(crate) mod gfwl {
    pub fn active() -> bool {
        peerparty_hook_rt::host::sdk::gfwl_active()
    }

    pub mod state {
        use peerparty_core::PeerId;

        pub fn peer_xuid(peer: PeerId) -> u64 {
            peerparty_hook_rt::host::sdk::gfwl_peer_xuid(peer)
        }
    }
}

pub(crate) mod playfab {
    use peerparty_core::PeerId;

    pub fn entity_of(peer: PeerId) -> String {
        peerparty_hook_rt::host::sdk::playfab_entity_of(peer)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn fallback_entity_of_matches_uppercase_hex_for_all_bytes() {
            let _g = peerparty_hook_rt::host::without_test_host();
            for start in (0..=u8::MAX).step_by(8) {
                let mut raw = [0u8; 16];
                for (i, slot) in raw[..8].iter_mut().enumerate() {
                    *slot = start.wrapping_add(i as u8);
                }
                let peer = PeerId(raw);
                let expected: String = peer.0[..8].iter().map(|b| format!("{b:02X}")).collect();
                let got = entity_of(peer);
                assert_eq!(got, expected);
                assert_eq!(got.len(), 16);
            }
            let sample = PeerId([
                0x00, 0x12, 0x34, 0x56, 0x78, 0x9A, 0xBC, 0xEF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
                0xFF, 0xFF,
            ]);
            assert_eq!(entity_of(sample), "00123456789ABCEF");
        }
    }
}

pub(crate) mod steam {
    pub mod ids {
        use peerparty_core::PeerId;

        pub fn lan_steam_id(peer: PeerId) -> u64 {
            peerparty_hook_rt::host::sdk::steam_lan_steam_id(peer)
        }

        pub fn legacy_lan_steam_id(peer: PeerId) -> u64 {
            peerparty_protocol::saves::legacy_lan_steam_id(&peer.0)
        }
    }
}
pub(crate) use peerparty_hook_rt::{config, log, log_throttled, sys, util};
pub(crate) use peerparty_hook_window as window;

pub mod saves;

pub use peerparty_hook_rt::host::{HostServices as SavesHost, set_host};
