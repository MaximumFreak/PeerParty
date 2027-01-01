//! Leaf hub for Normcore WebSocket socket registry, search waiters, and background
//! `Front::Normcore` LAN event/packet pump.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use peerparty_core::{Event, Lan, PeerId};

use crate::net::Front;
use crate::util::baas::{SearchHub, SearchWaiter};
use crate::util::json::Json;
use crate::util::ws::{WsSocketReg, WsSocketRegistry};

use super::{AUDIO_SOCK, DATA_SOCK, ROOM_NS, SIG_SOCK};

const PUMP_POLL: Duration = Duration::from_millis(20);
pub(crate) const MESSAGE_MAX: usize = 1 << 20;
pub(crate) const MAX_SOCKETS: usize = 32;
pub(crate) const OUT_QUEUE_CAP: usize = 256;

fn sockets() -> &'static WsSocketRegistry<Arc<str>> {
    static REG: OnceLock<WsSocketRegistry<Arc<str>>> = OnceLock::new();
    REG.get_or_init(|| WsSocketRegistry::new("normcore.ws", MAX_SOCKETS, OUT_QUEUE_CAP))
}

fn searches() -> &'static SearchHub {
    static HUB: OnceLock<SearchHub> = OnceLock::new();
    HUB.get_or_init(|| SearchHub::new("normcore.ws.search"))
}

static DATA_HANDLER: OnceLock<fn(PeerId, &[u8])> = OnceLock::new();

/// Registers the callback invoked when a `DATA_SOCK` packet arrives from LAN.
pub(crate) fn register_data_handler(handler: fn(PeerId, &[u8])) {
    let _ = DATA_HANDLER.set(handler);
}

/// Registers a new WebSocket connection sender if under `MAX_SOCKETS`.
pub(crate) fn register_socket() -> Option<WsSocketReg<Arc<str>>> {
    sockets().register()
}

/// Removes a previously registered WebSocket connection sender.
pub(crate) fn remove_socket(conn_id: u64) {
    sockets().remove(conn_id);
}

/// Broadcasts a text frame to all active Normcore Matcher WebSocket connections.
pub fn broadcast(text: &str) {
    let dropped = sockets().broadcast_pruning_counting_full(text);
    for _ in 0..dropped {
        crate::log!("normcore ws: outbound queue full, dropping frame");
    }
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
