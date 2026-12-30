//! Leaf hub for brainCloud RTT WebSocket socket registry, search waiters, and broadcasts.

use std::sync::OnceLock;
#[cfg(test)]
use std::sync::mpsc::SyncSender;

use peerparty_core::Lobby;

use crate::util::baas::{SearchHub, SearchWaiter};
use crate::util::json::Json;
use crate::util::ws::{WsSocketReg, WsSocketRegistry};

pub(crate) const MAX_SOCKETS: usize = 32;
pub(crate) const MAX_OUTGOING_QUEUE: usize = 64;

fn sockets() -> &'static WsSocketRegistry {
    static REG: OnceLock<WsSocketRegistry> = OnceLock::new();
    REG.get_or_init(|| WsSocketRegistry::new("braincloud.ws", MAX_SOCKETS, MAX_OUTGOING_QUEUE))
}

fn searches() -> &'static SearchHub {
    static HUB: OnceLock<SearchHub> = OnceLock::new();
    HUB.get_or_init(|| SearchHub::new("braincloud.ws.search"))
}

pub(crate) type SocketReg = WsSocketReg;

/// Registers a WebSocket connection sender if under `MAX_SOCKETS`.
pub(crate) fn register_socket() -> Option<SocketReg> {
    sockets().register()
}

/// Removes a previously registered WebSocket connection sender.
pub(crate) fn remove_socket(conn_id: u64) {
    sockets().remove(conn_id);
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

#[cfg(test)]
pub(crate) fn has_search_waiter(search_id: u64) -> bool {
    searches().has_waiter(search_id)
}

#[cfg(test)]
pub(crate) fn insert_test_socket(conn_id: u64, tx: SyncSender<String>) {
    sockets().insert_test_socket(conn_id, tx);
}

#[cfg(test)]
pub(crate) fn take_test_socket(conn_id: u64) -> Option<SyncSender<String>> {
    sockets().take_test_socket(conn_id)
}
