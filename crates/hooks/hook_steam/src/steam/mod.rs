//! Typed hooks for the few Steam exports whose useful data is a return value
//! or an output struct. Everything else is a generic entry log.
//!
//! These hooks also let PeerParty hand the game Steam callbacks of its own (a LAN
//! friend's join request, a presence change), through whichever dispatch the game
//! uses: ManualDispatch (Steamworks.NET, Facepunch) gets them from
//! `GetNextCallback`, classic games through the `CCallbackBase` objects they
//! registered, after `SteamAPI_RunCallbacks`. PeerParty's own async calls (a LAN
//! lobby's `CreateLobby`) complete the same two ways: a `SteamAPICallCompleted_t` and
//! `GetAPICallResult`, or the `CCallResult` registered for the call.

pub(crate) mod abi;
pub(crate) mod active;
mod dispatch;
pub(crate) mod gns;
pub(crate) mod gs;
pub(crate) mod ids;
pub(crate) mod lan;
pub(crate) mod mm;
pub(crate) mod obj;
pub(crate) mod own;
pub(crate) mod p2p;
pub(crate) mod pump;
pub(crate) mod remote;
mod state;
#[cfg(test)]
mod tests;
mod utils;
pub(crate) mod vt;
pub(crate) mod web;

pub use dispatch::{attach, deliver_server, dispatch_swap, note_dispatch, run_callbacks_hooked};
pub(super) use state::RUN_CALLBACKS_ALIASES;
#[cfg(any(test, feature = "test-util"))]
pub use state::injected;
#[cfg(test)]
pub(crate) use state::is_client_init;
pub(crate) use state::lock_sdk;
#[cfg(test)]
use state::{MAX_COMPLETED, Pending, STATE, SteamCallbackState, store_completed};
pub use state::{
    clear_server_callbacks, client_started, complete, delivers, inject, inject_server, inject_to,
    new_call, note_call,
};
#[cfg(test)]
use std::sync::atomic::Ordering;
pub use utils::utils;

use std::collections::HashSet;

/// Which Steam module is being attached.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SteamSdk {
    /// `steam_api` / `steam_api64` client wrapper DLL.
    SteamApi,
    /// `steamclient` / `steamclient64` core DLL.
    SteamClient,
}

/// Summary of typed Steam hooks installed during attach.
pub struct Typed {
    /// Export addresses patched with typed detours and skipped by the generic pass.
    pub skip: HashSet<usize>,
    /// Number of typed hooks installed.
    pub hooked: usize,
}
