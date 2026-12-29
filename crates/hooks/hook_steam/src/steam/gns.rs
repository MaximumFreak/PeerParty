//! Steam's newer networking on the LAN: ISteamNetworkingSockets (connections to a
//! player's virtual port or to an IP:port, listen sockets, poll groups, socket pairs),
//! ISteamNetworkingMessages (connectionless messages by SteamID and channel) and the
//! relay / ping parts of ISteamNetworkingUtils, following Valve's Steamworks
//! documentation and headers for what each call returns and which callbacks follow.
//!
//! A connection is one LAN channel: socket `"steam:gns:p2p:<virtual port>:<nonce>"` or
//! `"steam:gns:ip:<port>:<nonce>"`, data on channels 0..=254 by GNS lane (reliable or not,
//! as sent) and a close reason on channel 255. Connecting asks for the channel; the other side sees a
//! Connecting connection on its listen socket until the game accepts it. IP listen
//! sockets are announced in our LAN presence, so `ConnectByIPAddress` finds the LAN
//! player listening on that port (preferring the one at that IP). Messages use socket
//! "steam:msg" with the game's channel number.
//!
//! Status changes reach the game the way it asked: a function set through
//! `k_ESteamNetworkingConfig_Callback_ConnectionStatusChanged` (globally, on the listen
//! socket or on the connection), called from the game's Steam dispatch or
//! `RunCallbacks`, else Steam's `SteamNetConnectionStatusChangedCallback_t`. The relay
//! network and authentication always report available.

#[cfg(test)]
pub(super) use peerparty_core::Lan;
#[cfg(test)]
pub(super) use peerparty_core::sync::traced::Mutex;
pub(super) use peerparty_core::{CloseReason, Event, PeerId};
pub(super) use std::collections::HashMap;
pub(super) use std::ffi::c_char;
#[cfg(test)]
pub(super) use std::sync::LazyLock;
pub(super) use std::sync::atomic::Ordering;

pub(super) use crate::log;
pub(super) use crate::net;
pub(super) use crate::steam::lan::{bytes, my_steam_id, steam_id};
pub(super) use crate::steam::obj::{call_real, vtable_group};

mod connect;
mod messages;
mod sockets;
mod state;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_sockets;
mod types;
mod utils_lan;

#[cfg(test)]
pub(super) use connect::{
    Listener, choose_listener, is_local_ip_with, lists_port, resolve_online_peer,
};
pub(super) use connect::{
    LoopbackConnectParams, connect, connect_loopback, find_ip_listener, find_local_listen,
    ip_listener_server, is_local_ip, ports_presence, retry_waiting,
};
pub use messages::messages;
pub use sockets::sockets;
pub(super) use state::{
    AUTH_STATUS, AVAILABLE, CB_AUTH, CB_RELAY, CB_SESSION_FAILED, CB_SESSION_REQUEST, CB_STATUS,
    CLOSED_BY_PEER, CONFIG_INT32, CONFIG_INT64, CONFIG_PTR, CONFIG_USER_DATA, CONNECTED,
    CONNECTING, CONTROL, END_APP_GENERIC, END_NO_CONNECTION, END_REMOTE_TIMEOUT, INVALID_PARAM,
    INVALID_STATE, LIMIT_EXCEEDED, MAX_LANES, MAX_MESSAGE, MSG_SOCKET, NO_CONNECTION, NONE, OK,
    PREFIX, PROBLEM, RELAY_STATUS, SCOPE_CONNECTION, SCOPE_GLOBAL, SCOPE_LISTEN, SEND_RELIABLE,
    SESSION_FAILED, SESSION_REQUEST,
};
use state::{
    CreateOpts, Listen, PENDING_AUTH_CLIENT, PENDING_AUTH_SERVER, PENDING_RELAY_CLIENT,
    PENDING_RELAY_SERVER, STATE, State, Wait, flush, info_of, lan, local_id, new_conn, new_handle,
    nonce, now_us, read_create_opts, remote_of, server_side, set_state, text_into,
};
#[cfg(test)]
use state::{
    KEY_GS_IP_PORTS, KEY_IP_PORTS, MAX_FLUSH_ROUNDS, STATUS_CHANGED, flush_state, init_gns_state,
};
#[cfg(test)]
use types::StatusChanged;
pub(super) use types::{
    ConfigValue, identity_steam_id, ip_addr, ipv4_of, peer_of_identity, steam_identity,
};
pub use types::{ConnInfo, Identity, IpAddr, Message, RealTimeStatus};
pub use utils_lan::{on_event, on_server_shutdown, tick, utils};
