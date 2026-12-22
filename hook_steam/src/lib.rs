//! Steamworks SDK interception, LAN stand-in, game server, and Web API layer for PeerParty.

#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

pub(crate) use peerparty_hook_input as input;
pub(crate) use peerparty_hook_playfab as playfab;
pub(crate) use peerparty_hook_rt::{config, log, log_throttled, sys, util};

mod host;
pub(crate) use host::{demonware, https, invite, ipc, net, overlay, saves, window};

mod steam;

pub use host::{DemonwareBridge, InviteDecision, Request, SteamHost, Waits, set_host};
pub use steam::{SteamSdk, Typed, attach, client_started, note_call};

pub mod gs {
    pub use crate::steam::gs::{
        is_server_invite, join_server, note_join_socket, server_invite, server_started,
    };
}

pub mod ids {
    pub use crate::steam::ids::{
        Swapped, find_ids, hex_head, lan_steam_id, legacy_lan_steam_id, rewrite,
    };
}

pub mod lan {
    pub use crate::steam::lan::{
        attach, my_connect, my_steam_id, on, overlay_activated, peer_of, steam_id, takes_joins,
    };
}

pub mod mm {
    pub use crate::steam::mm::{NS, current_lobby};
}

pub mod obj {
    pub use crate::steam::obj::{attach, invite_diagnosis, is_stand_in};
}

pub mod web {
    pub use crate::steam::web::{HOST, decided_early, handle, is_host, redirect};
}

#[cfg(feature = "test-util")]
pub mod test_util {
    pub use crate::steam::injected;
    pub use crate::steam::lan::REAL;
    pub use crate::steam::lan::input::{input_analog, input_digital};
    pub use crate::steam::lan::user::{encrypted_ticket, encrypted_ticket_requested};
    pub use crate::steam::obj::{layout_len, slot, wrap_for_test as wrap};
}
