//! Leaf hub for Pragma Engine WebSocket socket registry, search waiters, and notifications.

use std::sync::{Arc, OnceLock};

use peerparty_core::Lobby;

use crate::util::baas::{SearchHub, SearchWaiter};
use crate::util::json::Json;
use crate::util::ws::{WsSocketReg, WsSocketRegistry};

use super::auth::rpc_notification;

pub(crate) const MAX_SOCKETS: usize = 32;
pub(crate) const OUT_QUEUE_CAP: usize = 256;

fn sockets() -> &'static WsSocketRegistry<Arc<str>> {
    static REG: OnceLock<WsSocketRegistry<Arc<str>>> = OnceLock::new();
    REG.get_or_init(|| WsSocketRegistry::new("pragma.ws", MAX_SOCKETS, OUT_QUEUE_CAP))
}

fn searches() -> &'static SearchHub {
    static HUB: OnceLock<SearchHub> = OnceLock::new();
    HUB.get_or_init(|| SearchHub::new("pragma.ws.search"))
}

pub(crate) type SocketReg = WsSocketReg<Arc<str>>;

/// Registers a WebSocket connection sender if under `MAX_SOCKETS`.
pub(crate) fn register_socket() -> Option<SocketReg> {
    sockets().register()
}

/// Removes a previously registered WebSocket connection sender.
pub(crate) fn remove_socket(conn_id: u64) {
    sockets().remove(conn_id);
}

#[cfg(test)]
pub(crate) fn broadcast_to_sockets(
    txs: &[std::sync::mpsc::SyncSender<Arc<str>>],
    notif_type: &str,
    payload: Json,
) {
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
    let text = rpc_notification(notif_type, payload);
    sockets().broadcast_pruning(&text);
}

/// Registers a bounded one-shot waiter for `Event::SearchDone` on `search_id`.
pub fn register_search_waiter(search_id: u64) -> SearchWaiter {
    searches().register(search_id)
}

/// Completes a pending LAN lobby search waiter.
pub(crate) fn complete_search(search_id: u64, results: Vec<Lobby>) {
    searches().complete(search_id, results);
}
