//! Steamworks SDK interception, LAN stand-in, game server, and Web API layer for PeerParty.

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
pub(crate) use peerparty_hook_rt::host::{https, invite, ipc, net, overlay};
pub(crate) use peerparty_hook_rt::{config, log, log_throttled, sys, util};
pub(crate) use peerparty_hook_window as window;

/// Narrow cross-SDK callbacks wired by the Tier 3 composition root.
pub struct PeerHooks {
    /// Returns the address advertised by a player's PlayFab lobby for the given game port.
    pub playfab_lobby_address: fn(peerparty_core::PeerId, u16) -> Option<String>,
    /// Returns whether the Demonware stand-in is currently active.
    pub demonware_active: fn() -> bool,
    /// Generates or retrieves a Demonware auth app ticket for the given Steam ID and payload.
    pub demonware_app_ticket: fn(u64, &[u8]) -> Vec<u8>,
}

static PEER_HOOKS: std::sync::OnceLock<PeerHooks> = std::sync::OnceLock::new();

/// Registers cross-SDK callbacks from the Tier 3 composition root.
///
/// Only the first registration takes effect; subsequent calls are ignored with a warning log.
pub fn set_peer_hooks(hooks: PeerHooks) {
    if PEER_HOOKS.set(hooks).is_err() {
        crate::log!(
            "warning: hook_steam::set_peer_hooks called more than once; ignoring duplicate"
        );
    }
}

pub(crate) mod playfab {
    pub mod api {
        pub fn lobby_address(owner: peerparty_core::PeerId, port: u16) -> Option<String> {
            super::super::PEER_HOOKS
                .get()
                .and_then(|h| (h.playfab_lobby_address)(owner, port))
        }
    }
}

pub(crate) mod demonware {
    pub fn active() -> bool {
        super::PEER_HOOKS
            .get()
            .is_some_and(|h| (h.demonware_active)())
    }

    pub mod auth {
        pub fn app_ticket(steam_id: u64, included: &[u8]) -> Vec<u8> {
            super::super::PEER_HOOKS
                .get()
                .map_or_else(Vec::new, |h| (h.demonware_app_ticket)(steam_id, included))
        }
    }
}

pub(crate) mod saves {
    use std::path::PathBuf;

    pub(crate) use peerparty_hook_rt::host::saves::{
        adopt_legacy_steam, adopt_steam, earlier_own_steam_ids, first_slot, learn, own_saves,
        vfs_note_steam_remote, watching, write_whole,
    };

    #[cfg(test)]
    static TEST_VFS: peerparty_core::sync::traced::Mutex<Option<(u32, PathBuf)>> =
        peerparty_core::sync::traced::Mutex::new("steam.test_vfs", None);

    #[cfg(test)]
    pub(crate) fn set_test_vfs(slot_dir: Option<(u32, PathBuf)>) {
        *peerparty_hook_rt::sys::lock(&TEST_VFS) = slot_dir;
    }

    pub(crate) fn vfs_slot_player_dir() -> Option<(u32, PathBuf)> {
        #[cfg(test)]
        if let Some(v) = peerparty_hook_rt::sys::lock(&TEST_VFS).clone() {
            return Some(v);
        }
        peerparty_hook_rt::host::saves::vfs_slot_player_dir()
    }
}

mod steam;

pub use peerparty_hook_rt::host::{InviteDecision, Request, Waits, set_host};
pub use steam::{SteamSdk, Typed, attach, client_started, note_call};

/// Steam game server hooks and server invite helpers.
pub mod gs {
    pub use crate::steam::gs::{
        is_server_invite, join_server, note_join_socket, server_invite, server_started,
    };
}

/// Steam ID mapping and rewrite helpers.
pub mod ids {
    pub use crate::steam::ids::{
        Swapped, find_ids, hex_head, lan_steam_id, legacy_lan_steam_id, rewrite,
    };
}

/// Steam LAN stand-in integration helpers.
pub mod lan {
    pub use crate::steam::lan::{
        my_connect, my_steam_id, on, overlay_activated, peer_of, steam_id, takes_joins,
    };
    pub use crate::steam::pump::attach;
}

/// Steam matchmaking namespace and lobby helpers.
pub mod mm {
    pub use crate::steam::mm::{NS, current_lobby};
}

/// Steam object wrapper and invite diagnosis helpers.
pub mod obj {
    pub use crate::steam::obj::{attach, invite_diagnosis, is_stand_in};
}

/// Steam Web API stand-in handler and host helpers.
pub mod web {
    pub use crate::steam::web::{HOST, decided_early, handle, is_host, redirect};
}

/// Test utilities exposed under the `test-util` feature.
#[cfg(feature = "test-util")]
pub mod test_util {
    pub use crate::steam::injected;
    pub use crate::steam::lan::REAL;
    pub use crate::steam::lan::input::{input_analog, input_digital};
    pub use crate::steam::lan::user::{encrypted_ticket, encrypted_ticket_requested};
    pub use crate::steam::obj::{layout_len, slot, wrap_for_test as wrap};
}
