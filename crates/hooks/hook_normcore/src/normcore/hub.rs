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
/// Maximum packets drained per `receive_batch_where_channel` call.
const PACKET_BATCH_LIMIT: usize = 256;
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

fn is_normcore_socket(socket: &str) -> bool {
    socket == SIG_SOCK || socket == DATA_SOCK || socket == AUDIO_SOCK
}

fn drain_batches<T>(
    batch: &mut Vec<T>,
    mut recv: impl FnMut(&mut Vec<T>) -> usize,
    mut on_batch: impl FnMut(&mut Vec<T>),
) -> bool {
    let mut had_work = false;
    loop {
        batch.clear();
        if recv(batch) == 0 {
            break;
        }
        had_work = true;
        on_batch(batch);
    }
    had_work
}

fn pump_loop() {
    crate::net::subscribe(Front::Normcore);
    let mut batch = Vec::new();
    loop {
        let mut had_work = false;
        if let Some(lan) = crate::net::lan() {
            for ev in crate::net::take(Front::Normcore) {
                had_work = true;
                handle_lan_event(lan, ev);
            }
            if drain_batches(
                &mut batch,
                |out| {
                    lan.receive_batch_where_channel(
                        PACKET_BATCH_LIMIT,
                        |_, s| is_normcore_socket(s),
                        out,
                    )
                },
                |pkts| {
                    let peer_ids = lan.peer_ids();
                    for pkt in pkts.drain(..) {
                        let known_peer = peer_ids.contains(&pkt.peer);
                        handle_lan_packet(pkt.peer, known_peer, &pkt.socket, &pkt.data);
                    }
                },
            ) {
                had_work = true;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drain_batches_invokes_callback_once_per_nonempty_batch() {
        let mut chunks = vec![vec![1u8, 2], vec![3u8]];
        let mut batch = Vec::new();
        let mut calls = 0usize;
        let mut seen = Vec::new();
        let had_work = drain_batches(
            &mut batch,
            |out| {
                if chunks.is_empty() {
                    0
                } else {
                    let next = chunks.remove(0);
                    let len = next.len();
                    out.extend(next);
                    len
                }
            },
            |pkts| {
                calls += 1;
                seen.extend(pkts.drain(..));
            },
        );
        assert!(had_work);
        assert_eq!(calls, 2);
        assert_eq!(seen, vec![1, 2, 3]);
        assert!(batch.is_empty());

        let idle = drain_batches(&mut batch, |_| 0, |_| calls += 1);
        assert!(!idle);
        assert_eq!(calls, 2);
    }

    #[test]
    fn normcore_socket_filter_accepts_only_declared_channels() {
        assert!(is_normcore_socket(SIG_SOCK));
        assert!(is_normcore_socket(DATA_SOCK));
        assert!(is_normcore_socket(AUDIO_SOCK));
        assert!(!is_normcore_socket("normcore:other"));
    }

    #[test]
    fn peer_ids_contains_distinguishes_known_and_unknown_peers() {
        let p1 = PeerId([1u8; 16]);
        let p2 = PeerId([2u8; 16]);
        let p3 = PeerId([3u8; 16]);
        let peer_ids = [p1, p2];
        assert!(peer_ids.contains(&p1));
        assert!(peer_ids.contains(&p2));
        assert!(!peer_ids.contains(&p3));
    }
}
