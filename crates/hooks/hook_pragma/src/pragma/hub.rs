//! Leaf hub for Pragma Engine WebSocket socket registry, search waiters, and notifications.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, OnceLock};

use peerparty_core::Lobby;
use peerparty_core::sync::traced::Mutex;

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::baas::{SearchHub, SearchWaiter};
use crate::util::json::Json;

use super::auth::rpc_notification;

pub(crate) const MAX_SOCKETS: usize = 32;
pub(crate) const OUT_QUEUE_CAP: usize = 256;

#[derive(Default)]
struct WsState {
    sockets: HashMap<u64, SyncSender<Arc<str>>>,
}

fn state() -> &'static Mutex<WsState> {
    static STATE: OnceLock<Mutex<WsState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("pragma.ws", WsState::default()))
}

fn searches() -> &'static SearchHub {
    static HUB: OnceLock<SearchHub> = OnceLock::new();
    HUB.get_or_init(|| SearchHub::new("pragma.ws.search"))
}

fn next_conn_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

pub(crate) type SocketReg = (u64, SyncSender<Arc<str>>, Receiver<Arc<str>>);

/// Registers a WebSocket connection sender if under `MAX_SOCKETS`.
pub(crate) fn register_socket() -> Option<SocketReg> {
    let conn_id = next_conn_id();
    let (tx, rx) = mpsc::sync_channel::<Arc<str>>(OUT_QUEUE_CAP);
    let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.ws");
    if st.sockets.len() >= MAX_SOCKETS {
        return None;
    }
    st.sockets.insert(conn_id, tx.clone());
    Some((conn_id, tx, rx))
}

/// Removes a previously registered WebSocket connection sender.
pub(crate) fn remove_socket(conn_id: u64) {
    lock_ordered(state(), LockLevel::SdkState, "pragma.ws")
        .sockets
        .remove(&conn_id);
}

pub(crate) fn broadcast_to_sockets(txs: &[SyncSender<Arc<str>>], notif_type: &str, payload: Json) {
    if txs.is_empty() {
        return;
    }
    let text: Arc<str> = Arc::from(rpc_notification(notif_type, payload));
    for tx in txs {
        let _ = tx.try_send(Arc::clone(&text));
    }
}

/// Broadcasts a Pragma JSON-RPC notification to all connected local WebSocket clients.
pub fn broadcast_notification(notif_type: &str, payload: Json) {
    let txs: Vec<SyncSender<Arc<str>>> = {
        let st = lock_ordered(state(), LockLevel::SdkState, "pragma.ws");
        st.sockets.values().cloned().collect()
    };
    broadcast_to_sockets(&txs, notif_type, payload);
}

/// Registers a bounded one-shot waiter for `Event::SearchDone` on `search_id`.
pub fn register_search_waiter(search_id: u64) -> SearchWaiter {
    searches().register(search_id)
}

/// Completes a pending LAN lobby search waiter.
pub(crate) fn complete_search(search_id: u64, results: Vec<Lobby>) {
    searches().complete(search_id, results);
}
