//! Leaf hub for Beamable WebSocket socket registry, search waiters, and notifications.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, OnceLock};

use peerparty_core::Lobby;
use peerparty_core::sync::traced::Mutex;

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::baas::{SearchHub, SearchWaiter};
use crate::util::json::Json;

pub(crate) const MAX_SOCKETS: usize = 32;
pub(crate) const SOCKET_QUEUE_CAP: usize = 128;

#[derive(Default)]
struct WsState {
    sockets: HashMap<u64, SyncSender<Arc<str>>>,
}

fn state() -> &'static Mutex<WsState> {
    static STATE: OnceLock<Mutex<WsState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("beamable.ws", WsState::default()))
}

fn searches() -> &'static SearchHub {
    static HUB: OnceLock<SearchHub> = OnceLock::new();
    HUB.get_or_init(|| SearchHub::new("beamable.ws.search"))
}

fn next_conn_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

pub(crate) type SocketReg = (u64, SyncSender<Arc<str>>, Receiver<Arc<str>>);

/// Registers a WebSocket connection sender if under `MAX_SOCKETS`.
pub(crate) fn register_socket() -> Option<SocketReg> {
    let conn_id = next_conn_id();
    let (tx, rx) = mpsc::sync_channel::<Arc<str>>(SOCKET_QUEUE_CAP);
    let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.ws");
    if st.sockets.len() >= MAX_SOCKETS {
        return None;
    }
    st.sockets.insert(conn_id, tx.clone());
    Some((conn_id, tx, rx))
}

/// Removes a previously registered WebSocket connection sender.
pub(crate) fn remove_socket(conn_id: u64) {
    lock_ordered(state(), LockLevel::SdkState, "beamable.ws")
        .sockets
        .remove(&conn_id);
}

/// Formats a Beamable notification WebSocket text frame.
pub fn format_notification(context: &str, message_full: &str) -> String {
    Json::obj(vec![
        ("context", Json::str(context)),
        ("messageFull", Json::str(message_full)),
    ])
    .to_string()
}

pub(crate) fn broadcast_to_sockets(
    txs: &[(u64, SyncSender<Arc<str>>)],
    context: &str,
    message_full: &str,
) -> Vec<u64> {
    if txs.is_empty() {
        return Vec::new();
    }
    let text: Arc<str> = Arc::from(format_notification(context, message_full));
    let mut dead = Vec::new();
    for (id, tx) in txs {
        match tx.try_send(Arc::clone(&text)) {
            Ok(()) | Err(TrySendError::Full(_)) => {}
            Err(TrySendError::Disconnected(_)) => dead.push(*id),
        }
    }
    dead
}

/// Broadcasts a Beamable notification event to all connected local WebSocket clients.
pub fn broadcast_notification(context: &str, message_full: &str) {
    let txs: Vec<(u64, SyncSender<Arc<str>>)> = {
        let st = lock_ordered(state(), LockLevel::SdkState, "beamable.ws");
        st.sockets
            .iter()
            .map(|(&id, tx)| (id, tx.clone()))
            .collect()
    };
    let dead = broadcast_to_sockets(&txs, context, message_full);
    if !dead.is_empty() {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.ws");
        for id in dead {
            st.sockets.remove(&id);
        }
    }
}

/// Registers a bounded one-shot waiter for `Event::SearchDone` on `search_id`.
pub fn register_search_waiter(search_id: u64) -> SearchWaiter {
    searches().register(search_id)
}

/// Completes a pending LAN lobby search waiter.
pub(crate) fn complete_search(search_id: u64, results: Vec<Lobby>) {
    searches().complete(search_id, results);
}
