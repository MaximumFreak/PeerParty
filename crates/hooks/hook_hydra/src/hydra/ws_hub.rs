//! Shared Hydra Realtime WebSocket fan-out registry (leaf module to keep `lobby` and `ws` acyclic).

use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::mpsc::{SyncSender, TrySendError};

use peerparty_core::sync::traced::Mutex;
use peerparty_core::{Lobby, PeerId};

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::json::Json;

use super::codec;

type LobbyCallbacks = (fn(PeerId, &[u8]), fn(&Lobby));

fn lobby_callbacks() -> &'static OnceLock<LobbyCallbacks> {
    static CB: OnceLock<LobbyCallbacks> = OnceLock::new();
    &CB
}

pub(super) fn register_lobby_callbacks(on_invite: fn(PeerId, &[u8]), on_lobby: fn(&Lobby)) {
    let _ = lobby_callbacks().set((on_invite, on_lobby));
}

#[cfg(test)]
pub(super) fn lobby_callbacks_registered() -> bool {
    lobby_callbacks().get().is_some()
}

pub(super) fn dispatch_invite_packet(peer: PeerId, data: &[u8]) {
    if let Some((on_invite, _)) = lobby_callbacks().get() {
        on_invite(peer, data);
    }
}

pub(super) fn dispatch_lobby_updated(lobby: &Lobby) {
    if let Some((_, on_lobby)) = lobby_callbacks().get() {
        on_lobby(lobby);
    }
}

const MAX_SOCKETS: usize = 32;

#[derive(Default)]
struct WsState {
    sockets: HashMap<u64, SyncSender<Vec<u8>>>,
}

fn state() -> &'static Mutex<WsState> {
    static STATE: OnceLock<Mutex<WsState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("hydra.ws", WsState::default()))
}

pub(super) fn register_socket(conn_id: u64, tx: SyncSender<Vec<u8>>) {
    let mut st = lock_ordered(state(), LockLevel::SdkState, "hydra.ws");
    if st.sockets.len() >= MAX_SOCKETS
        && let Some(oldest) = st.sockets.keys().copied().min()
    {
        st.sockets.remove(&oldest);
    }
    st.sockets.insert(conn_id, tx);
}

pub(super) fn remove_socket(conn_id: u64) {
    lock_ordered(state(), LockLevel::SdkState, "hydra.ws")
        .sockets
        .remove(&conn_id);
}

/// Broadcasts a Hydra JSON notification (encoded as `0x06`-framed Hydra binary) to all
/// connected local Realtime WebSocket clients.
pub fn push_notification(val: &Json) {
    let Some(bytes) = codec::encode_ws_push(val) else {
        return;
    };
    let mut dead = Vec::new();
    {
        let st = lock_ordered(state(), LockLevel::SdkState, "hydra.ws");
        for (&id, tx) in &st.sockets {
            match tx.try_send(bytes.clone()) {
                Ok(()) | Err(TrySendError::Full(_)) => {}
                Err(TrySendError::Disconnected(_)) => dead.push(id),
            }
        }
    }
    if !dead.is_empty() {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "hydra.ws");
        for id in dead {
            st.sockets.remove(&id);
        }
    }
}
