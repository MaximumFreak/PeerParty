//! PlayFab web API, Multiplayer (Lobby & Matchmaking), and Party interception layer
//! for PeerParty.

pub(crate) use peerparty_hook_rt::{config, log, sys, util};
pub(crate) use peerparty_hook_voice as voice;

pub(crate) use peerparty_hook_rt::host::{https, hub, ipc, modes, net, saves, swap};

/// Cross-SDK bridge wired by `peerparty_hook` for Xbox Live XUID lookups.
#[derive(Clone, Copy)]
pub struct XboxLiveBridge {
    pub learn: fn(u64),
    pub my_xuid: fn() -> Option<u64>,
    pub peer_of: fn(u64) -> Option<peerparty_core::PeerId>,
}

pub(crate) mod xboxlive {
    use std::sync::atomic::{AtomicU64, Ordering};

    use peerparty_core::PeerId;

    static FALLBACK_XUID: AtomicU64 = AtomicU64::new(0);

    pub fn learn(xuid: u64) {
        if let Some(b) = peerparty_hook_rt::host::bridge::<super::XboxLiveBridge>() {
            (b.learn)(xuid);
        } else if xuid != 0 {
            FALLBACK_XUID.store(xuid, Ordering::Relaxed);
        }
    }

    pub fn my_xuid() -> Option<u64> {
        if let Some(b) = peerparty_hook_rt::host::bridge::<super::XboxLiveBridge>() {
            (b.my_xuid)()
        } else {
            let v = FALLBACK_XUID.load(Ordering::Relaxed);
            (v != 0).then_some(v)
        }
    }

    pub fn peer_of(xuid: u64) -> Option<PeerId> {
        peerparty_hook_rt::host::bridge::<super::XboxLiveBridge>().and_then(|b| (b.peer_of)(xuid))
    }
}

mod playfab;

pub use peerparty_hook_rt::host::https::server::Request;
pub use peerparty_hook_rt::host::{HostServices as PlayFabHost, set_host};
pub use playfab::{
    HOST_SUFFIX, core_loaded, entity_id, entity_of, game_wants, is_host, redirect, wanted,
};

pub mod api {
    pub use crate::playfab::api::{handle, lobby_address};
}

pub mod mp {
    pub use crate::playfab::mp::{CONNECT_PREFIX, NS, attach, current_connect};
}

pub mod party {
    pub use crate::playfab::party::{NS, attach};

    pub mod xbl {
        pub use crate::playfab::party::xbl::attach;
    }
}
