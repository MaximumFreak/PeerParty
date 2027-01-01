//! Leaf hub for Beamable WebSocket socket registry, search waiters, and notifications.

use std::sync::{Arc, OnceLock};

use peerparty_core::Lobby;

use crate::util::baas::{SearchHub, SearchWaiter};
use crate::util::json::Json;
use crate::util::ws::{WsSocketReg, WsSocketRegistry};

pub(crate) const MAX_SOCKETS: usize = 32;
pub(crate) const SOCKET_QUEUE_CAP: usize = 128;

fn sockets() -> &'static WsSocketRegistry<Arc<str>> {
    static REG: OnceLock<WsSocketRegistry<Arc<str>>> = OnceLock::new();
    REG.get_or_init(|| WsSocketRegistry::new("beamable.ws", MAX_SOCKETS, SOCKET_QUEUE_CAP))
}

fn searches() -> &'static SearchHub {
    static HUB: OnceLock<SearchHub> = OnceLock::new();
    HUB.get_or_init(|| SearchHub::new("beamable.ws.search"))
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

/// Formats a Beamable notification WebSocket text frame.
pub fn format_notification(context: &str, message_full: &str) -> String {
    Json::obj(vec![
        ("context", Json::str(context)),
        ("messageFull", Json::str(message_full)),
    ])
    .to_string()
}

/// Broadcasts a Beamable notification event to all connected local WebSocket clients.
pub fn broadcast_notification(context: &str, message_full: &str) {
    let text = format_notification(context, message_full);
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
