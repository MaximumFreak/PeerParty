//! Leaf hub for brainCloud RTT WebSocket socket registry, search waiters, and broadcasts.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};

use peerparty_core::Lobby;
use peerparty_core::sync::traced::Mutex;

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::baas::{SearchHub, SearchWaiter};
use crate::util::json::Json;

pub(crate) const MAX_SOCKETS: usize = 32;
pub(crate) const MAX_OUTGOING_QUEUE: usize = 64;

#[derive(Default)]
struct WsState {
    sockets: HashMap<u64, SyncSender<String>>,
}

fn state() -> &'static Mutex<WsState> {
    static STATE: OnceLock<Mutex<WsState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("braincloud.ws", WsState::default()))
}

fn searches() -> &'static SearchHub {
    static HUB: OnceLock<SearchHub> = OnceLock::new();
    HUB.get_or_init(|| SearchHub::new("braincloud.ws.search"))
}

fn next_conn_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

pub(crate) type SocketReg = (u64, SyncSender<String>, Receiver<String>);

/// Registers a WebSocket connection sender if under `MAX_SOCKETS`.
pub(crate) fn register_socket() -> Option<SocketReg> {
    let conn_id = next_conn_id();
    let (tx, rx) = mpsc::sync_channel::<String>(MAX_OUTGOING_QUEUE);
    let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.ws");
    if st.sockets.len() >= MAX_SOCKETS {
        return None;
    }
    st.sockets.insert(conn_id, tx.clone());
    Some((conn_id, tx, rx))
}

/// Removes a previously registered WebSocket connection sender.
pub(crate) fn remove_socket(conn_id: u64) {
    lock_ordered(state(), LockLevel::SdkState, "braincloud.ws")
        .sockets
        .remove(&conn_id);
}

/// Broadcasts a brainCloud RTT event (`{ "service", "operation", "data" }`) to all
/// connected local RTT WebSocket clients.
pub fn broadcast_rtt(service: &str, operation: &str, data: Json) {
    let text = Json::obj(vec![
        ("service", Json::str(service)),
        ("operation", Json::str(operation)),
        ("data", data),
    ])
    .to_string();
    let txs: Vec<(u64, SyncSender<String>)> = {
        let st = lock_ordered(state(), LockLevel::SdkState, "braincloud.ws");
        st.sockets
            .iter()
            .map(|(id, tx)| (*id, tx.clone()))
            .collect()
    };
    let mut stalled = Vec::new();
    for (id, tx) in txs {
        match tx.try_send(text.clone()) {
            Ok(()) | Err(mpsc::TrySendError::Full(_)) => {}
            Err(mpsc::TrySendError::Disconnected(_)) => {
                stalled.push(id);
            }
        }
    }
    if !stalled.is_empty() {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.ws");
        for id in stalled {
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

#[cfg(test)]
pub(crate) fn has_search_waiter(search_id: u64) -> bool {
    searches().has_waiter(search_id)
}

#[cfg(test)]
pub(crate) fn insert_test_socket(conn_id: u64, tx: SyncSender<String>) {
    let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.ws");
    st.sockets.insert(conn_id, tx);
}

#[cfg(test)]
pub(crate) fn take_test_socket(conn_id: u64) -> Option<SyncSender<String>> {
    let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.ws");
    st.sockets.remove(&conn_id)
}
