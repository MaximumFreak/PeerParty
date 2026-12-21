//! Photon Realtime, PUN, Chat, Voice, Bolt, and Fusion LAN server layer for PeerParty.

#![forbid(unsafe_code)]

pub(crate) use peerparty_hook_rt::{config, log, log_throttled, sys, util};

pub(crate) use peerparty_hook_rt::host::{https, modes, net};

mod photon;

pub use peerparty_hook_rt::host::{HostServices as PhotonHost, set_host};
pub use photon::{
    RoomView, gave, in_use, is_photon_host, is_server_target, local_room, redirect, room_view,
    wanted,
};

pub mod wss {
    pub use crate::photon::wss::{
        PORTS, SpliceStream, cert_names, connect_upstream, connect_upstream_plain,
        is_plain_ws_target, is_wss_host, is_wss_target, reads_root_early, request_bytes, splice,
        tcp_target, ws_port,
    };
}

#[cfg(feature = "test-util")]
pub use crate::photon::{enet, fusion, gp16, gp18, message, value, ws};
