//! PlayFab web API, Multiplayer (Lobby & Matchmaking), and Party interception layer
//! for PeerParty.

pub(crate) use peerparty_hook_rt::{config, log, sys, util};
pub(crate) use peerparty_hook_voice as voice;

pub(crate) use peerparty_hook_rt::host::{https, hub, ipc, modes, net, saves, swap, xboxlive};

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
