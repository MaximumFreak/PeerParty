//! PlayFab web API, Multiplayer (Lobby & Matchmaking), and Party interception layer
//! for PeerParty.

#![deny(
    missing_docs,
    clippy::undocumented_unsafe_blocks,
    clippy::missing_safety_doc
)]
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable)
)]

pub(crate) use peerparty_hook_rt::{config, log, sys, util};
pub(crate) use peerparty_hook_voice as voice;

pub(crate) use peerparty_hook_rt::host::{https, hub, ipc, modes, net, saves, swap};

/// Narrow Xbox Live identity callbacks wired by the Tier 3 composition root.
pub struct XboxLiveHooks {
    /// Records an observed Xbox Live XUID for the local player.
    pub learn: fn(u64),
    /// Returns the local player's Xbox Live XUID, if known.
    pub my_xuid: fn() -> Option<u64>,
    /// Resolves an Xbox Live XUID to its PeerParty [`peerparty_core::PeerId`], if known.
    pub peer_of: fn(u64) -> Option<peerparty_core::PeerId>,
}

static XBOXLIVE_HOOKS: std::sync::OnceLock<XboxLiveHooks> = std::sync::OnceLock::new();

/// Registers Xbox Live identity callbacks from the Tier 3 composition root.
///
/// Only the first registration takes effect; subsequent calls are ignored with a warning log.
pub fn set_xboxlive_hooks(hooks: XboxLiveHooks) {
    if XBOXLIVE_HOOKS.set(hooks).is_err() {
        crate::log!(
            "warning: hook_playfab::set_xboxlive_hooks called more than once; ignoring duplicate"
        );
    }
}

pub(crate) mod xboxlive {
    #[cfg(not(test))]
    use std::sync::atomic::{AtomicU64, Ordering};

    use peerparty_core::PeerId;

    #[cfg(not(test))]
    static FALLBACK_XUID: AtomicU64 = AtomicU64::new(0);

    #[cfg(test)]
    std::thread_local! {
        static TEST_FALLBACK_XUID: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }

    pub fn learn(xuid: u64) {
        if let Some(h) = super::XBOXLIVE_HOOKS.get() {
            (h.learn)(xuid);
        } else if xuid != 0 {
            #[cfg(not(test))]
            FALLBACK_XUID.store(xuid, Ordering::Relaxed);
            #[cfg(test)]
            let _ = TEST_FALLBACK_XUID.try_with(|slot| slot.set(xuid));
        }
    }

    pub fn my_xuid() -> Option<u64> {
        if let Some(h) = super::XBOXLIVE_HOOKS.get() {
            (h.my_xuid)()
        } else {
            #[cfg(not(test))]
            let v = FALLBACK_XUID.load(Ordering::Relaxed);
            #[cfg(test)]
            let v = TEST_FALLBACK_XUID
                .try_with(std::cell::Cell::get)
                .unwrap_or(0);
            (v != 0).then_some(v)
        }
    }

    pub fn peer_of(xuid: u64) -> Option<PeerId> {
        super::XBOXLIVE_HOOKS.get().and_then(|h| (h.peer_of)(xuid))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn fallback_xuid_is_isolated_across_threads() {
        let _outer = peerparty_hook_rt::host::without_test_host();
        assert_eq!(super::xboxlive::my_xuid(), None);
        super::xboxlive::learn(1001);
        assert_eq!(super::xboxlive::my_xuid(), Some(1001));

        // Zero must not overwrite an already-learned fallback XUID.
        super::xboxlive::learn(0);
        assert_eq!(super::xboxlive::my_xuid(), Some(1001));

        let other_thread = std::thread::spawn(|| {
            let _g = peerparty_hook_rt::host::without_test_host();
            assert_eq!(super::xboxlive::my_xuid(), None);
            super::xboxlive::learn(2002);
            super::xboxlive::my_xuid()
        })
        .join()
        .expect("spawned thread should not panic");
        assert_eq!(other_thread, Some(2002));
        assert_eq!(super::xboxlive::my_xuid(), Some(1001));
    }
}

mod playfab;

pub use peerparty_hook_rt::host::https::server::Request;
pub use peerparty_hook_rt::host::set_host;
pub use playfab::{
    HOST_SUFFIX, core_loaded, entity_id, entity_of, game_wants, is_host, redirect, wanted,
};

/// PlayFab HTTP web API handlers.
pub mod api {
    pub use crate::playfab::api::{handle, lobby_address};
}

/// PlayFab Multiplayer (Lobby & Matchmaking) hooks.
pub mod mp {
    pub use crate::playfab::mp::{CONNECT_PREFIX, NS, attach, current_connect};
}

/// PlayFab Party hooks.
pub mod party {
    pub use crate::playfab::party::{NS, attach};

    /// PlayFab Party Xbox Live integration hooks.
    pub mod xbl {
        pub use crate::playfab::party::xbl::attach;
    }
}
