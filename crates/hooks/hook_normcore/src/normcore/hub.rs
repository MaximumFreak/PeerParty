//! Leaf hub for Normcore WebSocket socket registry, search waiters, and background
//! `Front::Normcore` LAN event/packet pump.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use peerparty_core::sync::traced::Mutex;
use peerparty_core::{Event, Lan, PeerId};

use crate::net::Front;
use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::baas::{SearchHub, SearchWaiter};
use crate::util::json::Json;

use super::{AUDIO_SOCK, DATA_SOCK, ROOM_NS, SIG_SOCK};

const PUMP_POLL: Duration = Duration::from_millis(20);
pub(crate) const MESSAGE_MAX: usize = 1 << 20;
pub(crate) const MAX_SOCKETS: usize = 32;
pub(crate) const OUT_QUEUE_CAP: usize = 256;

#[derive(Default)]
struct WsState {
    sockets: BTreeMap<u64, SyncSender<Arc<str>>>,
}

fn state() -> &'static Mutex<WsState> {
    static STATE: OnceLock<Mutex<WsState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("normcore.ws", WsState::default()))
}

fn searches() -> &'static SearchHub {
    static HUB: OnceLock<SearchHub> = OnceLock::new();
    HUB.get_or_init(|| SearchHub::new("normcore.ws.search"))
}

fn next_conn_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

static DATA_HANDLER: OnceLock<fn(PeerId, &[u8])> = OnceLock::new();

/// Registers the callback invoked when a `DATA_SOCK` packet arrives from LAN.
pub(crate) fn register_data_handler(handler: fn(PeerId, &[u8])) {
    let _ = DATA_HANDLER.set(handler);
}

/// Registers a new WebSocket connection sender and returns `(conn_id, rx)`.
pub(crate) fn register_socket() -> (u64, Receiver<Arc<str>>) {
    let conn_id = next_conn_id();
    let (tx, rx) = mpsc::sync_channel::<Arc<str>>(OUT_QUEUE_CAP);
    let mut st = lock_ordered(state(), LockLevel::SdkState, "normcore.ws");
    if st.sockets.len() >= MAX_SOCKETS {
        st.sockets.pop_first();
    }
    st.sockets.insert(conn_id, tx);
    (conn_id, rx)
}

/// Removes a previously registered WebSocket connection sender.
pub(crate) fn remove_socket(conn_id: u64) {
    let mut st = lock_ordered(state(), LockLevel::SdkState, "normcore.ws");
    st.sockets.remove(&conn_id);
}

pub(crate) fn broadcast_to_sockets(senders: &[SyncSender<Arc<str>>], text: &str) {
    if senders.is_empty() {
        return;
    }
    let payload: Arc<str> = Arc::from(text);
    for tx in senders {
        if let Err(TrySendError::Full(_)) = tx.try_send(Arc::clone(&payload)) {
            crate::log!("normcore ws: outbound queue full, dropping frame");
        }
    }
}

/// Broadcasts a text frame to all active Normcore Matcher WebSocket connections.
pub fn broadcast(text: &str) {
    let senders: Vec<SyncSender<Arc<str>>> = {
        let st = lock_ordered(state(), LockLevel::SdkState, "normcore.ws");
        st.sockets.values().cloned().collect()
    };
    broadcast_to_sockets(&senders, text);
}

/// Registers a bounded one-shot waiter for `Event::SearchDone` on `search_id`.
pub fn register_search_waiter(search_id: u64) -> SearchWaiter {
    searches().register(search_id)
}

/// Ensures the background `Front::Normcore` LAN event/packet pump thread is running.
pub fn ensure_pump() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        if let Err(e) = std::thread::Builder::new()
            .name("peerparty-normcore-pump".into())
            .spawn(pump_loop)
        {
            crate::log!("normcore: failed to spawn pump thread: {e}");
        }
    });
}

fn pump_loop() {
    crate::net::subscribe(Front::Normcore);
    loop {
        let mut had_work = false;
        if let Some(lan) = crate::net::lan() {
            for ev in crate::net::take(Front::Normcore) {
                had_work = true;
                handle_lan_event(lan, ev);
            }
            while let Some(pkt) =
                lan.receive_where(None, |s| s == SIG_SOCK || s == DATA_SOCK || s == AUDIO_SOCK)
            {
                had_work = true;
                let known_peer = lan.peers().iter().any(|(p, _)| *p == pkt.peer);
                handle_lan_packet(pkt.peer, known_peer, &pkt.socket, &pkt.data);
            }
        }
        if !had_work {
            crate::net::wait_events(Front::Normcore, PUMP_POLL);
        }
    }
}

fn handle_lan_event(lan: &Lan, ev: Event) {
    match ev {
        Event::ChanRequest { peer, socket } => {
            if socket == SIG_SOCK || socket == DATA_SOCK || socket == AUDIO_SOCK {
                lan.accept(peer, &socket);
            }
        }
        Event::SearchDone { search, results } => {
            searches().complete(search, results);
        }
        Event::LobbyUpdated { lobby: lobby_id } => {
            if let Some(lobby) = lan.lobby(&lobby_id)
                && lobby.namespace == ROOM_NS
            {
                let msg = Json::obj(vec![
                    ("event", Json::str("RoomUpdated")),
                    ("lanId", Json::str(&lobby.id)),
                ])
                .to_string();
                broadcast(&msg);
            }
        }
        _ => {}
    }
}

fn handle_lan_packet(from: PeerId, known_peer: bool, socket: &str, data: &[u8]) {
    if socket == DATA_SOCK {
        if let Some(handler) = DATA_HANDLER.get() {
            handler(from, data);
        }
    } else if socket == SIG_SOCK
        && known_peer
        && !data.is_empty()
        && data.len() <= MESSAGE_MAX
        && let Ok(text) = std::str::from_utf8(data)
        && Json::parse(text).is_some()
    {
        broadcast(text);
    }
}
