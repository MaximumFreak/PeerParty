//! Save-file isolation, VFS, registry, and screen-preference redirection layer for PeerParty.

#![deny(
    missing_docs,
    clippy::undocumented_unsafe_blocks,
    clippy::missing_safety_doc
)]

pub(crate) use peerparty_hook_input as input;
pub(crate) use peerparty_hook_rt::host::screen_prefs;

/// Cross-SDK bridge wired by `peerparty_hook` for Demonware storage harvesting.
#[derive(Clone, Copy)]
pub struct DemonwareStorageBridge {
    /// Returns whether Demonware LPC storage harvesting is currently requested.
    pub harvest_wanted: fn() -> bool,
    /// Records a Demonware LPC file write and whether it has been finalized.
    pub note_lpc_write: fn(&str, bool),
}

/// Cross-SDK bridge wired by `peerparty_hook` for GFWL XUID lookups.
#[derive(Clone, Copy)]
pub struct GfwlBridge {
    /// Returns whether the GFWL stand-in is currently active.
    pub active: fn() -> bool,
    /// Resolves a PeerParty [`peerparty_core::PeerId`] to its GFWL XUID.
    pub peer_xuid: fn(peerparty_core::PeerId) -> u64,
}

/// Cross-SDK bridge wired by `peerparty_hook` for PlayFab entity ID lookups.
#[derive(Clone, Copy)]
pub struct PlayFabBridge {
    /// Resolves a PeerParty [`peerparty_core::PeerId`] to its PlayFab entity ID string.
    pub entity_of: fn(peerparty_core::PeerId) -> String,
}

/// Cross-SDK bridge wired by `peerparty_hook` for Steam LAN ID lookups.
#[derive(Clone, Copy)]
pub struct SteamBridge {
    /// Resolves a PeerParty [`peerparty_core::PeerId`] to its synthetic LAN Steam ID.
    pub lan_steam_id: fn(peerparty_core::PeerId) -> u64,
}

pub(crate) mod demonware {
    pub mod storage {
        pub fn harvest_wanted() -> bool {
            peerparty_hook_rt::host::bridge::<super::super::DemonwareStorageBridge>()
                .is_some_and(|b| (b.harvest_wanted)())
        }

        pub fn note_lpc_write(path: &str, finalized: bool) {
            if let Some(b) =
                peerparty_hook_rt::host::bridge::<super::super::DemonwareStorageBridge>()
            {
                (b.note_lpc_write)(path, finalized);
            }
        }
    }
}

pub(crate) mod gfwl {
    pub fn active() -> bool {
        peerparty_hook_rt::host::bridge::<super::GfwlBridge>().is_some_and(|b| (b.active)())
    }

    pub mod state {
        use peerparty_core::PeerId;

        pub fn peer_xuid(peer: PeerId) -> u64 {
            peerparty_hook_rt::host::bridge::<super::super::GfwlBridge>().map_or_else(
                || {
                    let low =
                        u32::from_le_bytes([peer.0[0], peer.0[1], peer.0[2], peer.0[3]]) as u64;
                    0x0009_0000_0000_0000 | low.max(1)
                },
                |b| (b.peer_xuid)(peer),
            )
        }
    }
}

pub(crate) mod playfab {
    use peerparty_core::PeerId;

    const HEX_UPPER: &[u8; 16] = b"0123456789ABCDEF";

    fn fallback_entity_of(peer: PeerId) -> String {
        let mut out = String::with_capacity(16);
        for &b in &peer.0[..8] {
            out.push(HEX_UPPER[usize::from(b >> 4)] as char);
            out.push(HEX_UPPER[usize::from(b & 0x0F)] as char);
        }
        out
    }

    pub fn entity_of(peer: PeerId) -> String {
        peerparty_hook_rt::host::bridge::<super::PlayFabBridge>()
            .map_or_else(|| fallback_entity_of(peer), |b| (b.entity_of)(peer))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn fallback_entity_of_matches_uppercase_hex_for_all_bytes() {
            for start in (0..=u8::MAX).step_by(8) {
                let mut raw = [0u8; 16];
                for (i, slot) in raw[..8].iter_mut().enumerate() {
                    *slot = start.wrapping_add(i as u8);
                }
                let peer = PeerId(raw);
                let expected: String = peer.0[..8].iter().map(|b| format!("{b:02X}")).collect();
                let got = fallback_entity_of(peer);
                assert_eq!(got, expected);
                assert_eq!(got.len(), 16);
            }
            let sample = PeerId([
                0x00, 0x12, 0x34, 0x56, 0x78, 0x9A, 0xBC, 0xEF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
                0xFF, 0xFF,
            ]);
            assert_eq!(fallback_entity_of(sample), "00123456789ABCEF");
        }
    }
}

pub(crate) mod steam {
    pub mod ids {
        use peerparty_core::PeerId;

        pub fn lan_steam_id(peer: PeerId) -> u64 {
            peerparty_hook_rt::host::bridge::<super::super::SteamBridge>().map_or_else(
                || {
                    let b = [peer.0[0], peer.0[1], peer.0[2], peer.0[3]];
                    let account = (u32::from_le_bytes(b) & 0x07FF_FFFF) | 0x7800_0000;
                    (1u64 << 56) | (1u64 << 52) | (1u64 << 32) | u64::from(account)
                },
                |b| (b.lan_steam_id)(peer),
            )
        }

        pub fn legacy_lan_steam_id(peer: PeerId) -> u64 {
            let b = [peer.0[0], peer.0[1], peer.0[2], peer.0[3]];
            let account = u32::from_le_bytes(b) | 0x8000_0000;
            (1u64 << 56) | (1u64 << 52) | (1u64 << 32) | u64::from(account)
        }
    }
}
pub(crate) use peerparty_hook_rt::{config, log, log_throttled, sys, util};
pub(crate) use peerparty_hook_window as window;

pub mod saves;

pub use peerparty_hook_rt::host::{HostServices as SavesHost, set_host};
