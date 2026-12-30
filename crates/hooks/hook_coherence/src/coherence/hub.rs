//! Leaf hub for coherence Cloud WebSocket socket registry, search waiters, and push frames.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};

use peerparty_core::Lobby;
use peerparty_core::sync::traced::Mutex;

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::baas::{SearchHub, SearchWaiter};
use crate::util::json::Json;
use crate::util::time::unix_ms;

pub(crate) const MAX_SOCKETS: usize = 32;
pub(crate) const OUT_QUEUE_CAP: usize = 256;

#[derive(Default)]
struct WsState {
    sockets: HashMap<u64, SyncSender<String>>,
}

fn state() -> &'static Mutex<WsState> {
    static STATE: OnceLock<Mutex<WsState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("coherence.ws", WsState::default()))
}

fn searches() -> &'static SearchHub {
    static HUB: OnceLock<SearchHub> = OnceLock::new();
    HUB.get_or_init(|| SearchHub::new("coherence.ws.search"))
}

fn next_conn_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

pub(crate) fn next_resume_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed).to_string()
}

pub(crate) type SocketReg = (u64, SyncSender<String>, Receiver<String>);

/// Registers a WebSocket connection sender if under `MAX_SOCKETS`.
pub(crate) fn register_socket() -> Option<SocketReg> {
    let conn_id = next_conn_id();
    let (tx, rx) = mpsc::sync_channel::<String>(OUT_QUEUE_CAP);
    let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.ws");
    if st.sockets.len() >= MAX_SOCKETS {
        return None;
    }
    st.sockets.insert(conn_id, tx.clone());
    Some((conn_id, tx, rx))
}

/// Removes a previously registered WebSocket connection sender.
pub(crate) fn remove_socket(conn_id: u64) {
    lock_ordered(state(), LockLevel::SdkState, "coherence.ws")
        .sockets
        .remove(&conn_id);
}

/// Formats a coherence Cloud WebSocket text frame (`<ResponseMeta>\n<body>`).
pub fn format_ws_frame(id: i64, request_id: &str, code: u16, body: &str) -> String {
    let mut meta = Json::obj(vec![
        ("id", Json::int(id)),
        ("requestId", Json::str(request_id)),
        ("code", Json::int(i64::from(code))),
        ("ts", Json::int(unix_ms())),
        ("resume_id", Json::str(next_resume_id())),
    ])
    .to_string();
    meta.reserve(1 + body.len());
    meta.push('\n');
    meta.push_str(body);
    meta
}

/// Broadcasts a server push notification (`id: 0`, `requestId: topic`) to all connected
/// coherence Cloud WebSocket sessions.
pub fn broadcast_push(topic: &str, body_json: &str) {
    let text = format_ws_frame(0, topic, 200, body_json);
    let dropped = {
        let st = lock_ordered(state(), LockLevel::SdkState, "coherence.ws");
        let mut dropped = 0usize;
        for tx in st.sockets.values() {
            if let Err(TrySendError::Full(_)) = tx.try_send(text.clone()) {
                dropped += 1;
            }
        }
        dropped
    };
    for _ in 0..dropped {
        crate::log!("coherence ws: outbound queue full, dropping push");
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
