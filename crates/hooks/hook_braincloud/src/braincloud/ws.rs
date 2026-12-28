//! brainCloud RTT WebSocket gateway and background `Front::BrainCloud` LAN event/packet pump.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::time::Duration;

use peerparty_core::sync::traced::Mutex;
use peerparty_core::{Event, Lan};

use crate::https::Request;
use crate::net::Front;
use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::baas::{SearchHub, SearchWaiter};
use crate::util::json::Json;
use crate::util::ws::{
    FrameAction, OP_BINARY, OP_CLOSE, OP_TEXT, frame, handshake_response, serve_frames,
    write_text_frame,
};

use super::auth::{is_refused_http_path, local_cx_id, profile_id_of};
use super::{CHAT_SOCK, SIGNAL_SOCK, lobbies, social};

const POLL: Duration = Duration::from_millis(25);
const PUMP_POLL: Duration = Duration::from_millis(20);
/// Maximum WebSocket message payload size accepted on a brainCloud RTT socket.
pub const MESSAGE_MAX: usize = 1 << 20;
const MAX_SOCKETS: usize = 32;
const MAX_OUTGOING_QUEUE: usize = 64;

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

/// Starts the background `Front::BrainCloud` LAN event/packet pump once.
pub fn ensure_pump() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        if let Err(e) = std::thread::Builder::new()
            .name("braincloud-lan-pump".into())
            .spawn(pump_loop)
        {
            peerparty_hook_rt::log!("braincloud ws: failed to spawn lan pump: {e}");
        }
    });
}

fn pump_loop() {
    crate::net::subscribe(Front::BrainCloud);
    loop {
        let mut had_work = false;
        if let Some(lan) = crate::net::lan_if_started() {
            for ev in crate::net::take(Front::BrainCloud) {
                had_work = true;
                handle_lan_event(lan, ev);
            }
            while let Some(pkt) = lan.receive_where(None, |s| s == SIGNAL_SOCK) {
                had_work = true;
                lobbies::on_lan_signal(pkt.peer, &pkt.data);
            }
            while let Some(pkt) = lan.receive_where(None, |s| s == CHAT_SOCK) {
                had_work = true;
                social::on_lan_chat_packet(pkt.peer, &pkt.data);
            }
        }
        if !had_work {
            crate::net::wait_events(Front::BrainCloud, PUMP_POLL);
        }
    }
}

fn handle_lan_event(lan: &Lan, ev: Event) {
    match ev {
        Event::ChanRequest { peer, socket } => {
            if socket == SIGNAL_SOCK || socket == CHAT_SOCK {
                lan.accept(peer, &socket);
            }
        }
        Event::SearchDone { search, results } => {
            searches().complete(search, results);
        }
        Event::PeerJoined(peer_id) | Event::PresenceChanged(peer_id) => {
            social::on_lan_peer_presence(profile_id_of(peer_id), true);
        }
        Event::PeerLeft(peer_id) => {
            social::on_lan_peer_presence(profile_id_of(peer_id), false);
        }
        Event::LobbyUpdated { lobby: lobby_id } => {
            if let Some(lobby) = lan.lobby(&lobby_id) {
                lobbies::on_lan_lobby_updated(&lobby);
            }
        }
        _ => {}
    }
}

/// Handles a single incoming brainCloud RTT WebSocket JSON text frame.
/// Returns `Some(reply_json)` if a response should be sent, or `None` if no reply is needed.
pub fn handle_rtt_text_frame(text: &str) -> Option<String> {
    if text.len() > MESSAGE_MAX {
        return Some(
            Json::obj(vec![
                ("service", Json::str("rtt")),
                ("operation", Json::str("ERROR")),
                (
                    "data",
                    Json::obj(vec![("message", Json::str("frame exceeds limit"))]),
                ),
            ])
            .to_string(),
        );
    }
    let msg = Json::parse(text)?;
    let svc = msg.get_str("service").unwrap_or("");
    let op = msg.get_str("operation").unwrap_or("").to_ascii_uppercase();

    if svc.eq_ignore_ascii_case("rtt") {
        match op.as_str() {
            "CONNECT" => {
                let cx_id = local_cx_id();
                return Some(
                    Json::obj(vec![
                        ("service", Json::str("rtt")),
                        ("operation", Json::str("CONNECT")),
                        (
                            "data",
                            Json::obj(vec![
                                ("cxId", Json::str(&cx_id)),
                                ("heartbeatSeconds", Json::int(30)),
                                ("maxKillCount", Json::int(5)),
                            ]),
                        ),
                    ])
                    .to_string(),
                );
            }
            "HEARTBEAT" => {
                return Some(
                    Json::obj(vec![
                        ("service", Json::str("rtt")),
                        ("operation", Json::str("HEARTBEAT")),
                        ("data", Json::Null),
                    ])
                    .to_string(),
                );
            }
            _ => return None,
        }
    }
    None
}

/// Runs a brainCloud RTT WebSocket session on an upgraded stream until it closes.
pub fn serve_stream<S: Read + Write>(
    mut stream: S,
    req: &Request,
    initial: Vec<u8>,
    set_timeout: impl Fn(&S, Option<Duration>),
) {
    ensure_pump();

    if is_refused_http_path(&req.path) {
        let _ = stream.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n");
        let _ = stream.flush();
        return;
    }

    let Some(handshake) = handshake_response(req, false) else {
        let _ = stream.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n");
        let _ = stream.flush();
        return;
    };
    if stream.write_all(handshake.as_bytes()).is_err() || stream.flush().is_err() {
        return;
    }

    let conn_id = next_conn_id();
    let (tx, rx) = mpsc::sync_channel::<String>(MAX_OUTGOING_QUEUE);

    let registered = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.ws");
        if st.sockets.len() >= MAX_SOCKETS {
            false
        } else {
            st.sockets.insert(conn_id, tx.clone());
            true
        }
    };
    if !registered {
        let _ = stream.write_all(&frame(OP_CLOSE, &1013u16.to_be_bytes()));
        let _ = stream.flush();
        return;
    }

    set_timeout(&stream, Some(POLL));

    serve_frames(
        &mut stream,
        initial,
        &rx,
        MESSAGE_MAX,
        |s, text| write_text_frame(s, &text),
        |_, op, data| {
            if (op == OP_TEXT || op == OP_BINARY)
                && let Ok(text) = std::str::from_utf8(data)
                && let Some(reply) = handle_rtt_text_frame(text)
            {
                match tx.try_send(reply) {
                    Ok(()) | Err(mpsc::TrySendError::Full(_)) => {}
                    Err(mpsc::TrySendError::Disconnected(_)) => {
                        return FrameAction::Stop;
                    }
                }
            }
            FrameAction::Continue
        },
    );

    lock_ordered(state(), LockLevel::SdkState, "braincloud.ws")
        .sockets
        .remove(&conn_id);
}

/// Upgrades a cleartext HTTP request to a brainCloud RTT WebSocket connection.
pub fn serve_plain(conn: TcpStream, req: &Request, initial: Vec<u8>) {
    serve_stream(conn, req, initial, |s, d| {
        let _ = s.set_read_timeout(d);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::ws::OP_PING;

    #[test]
    fn handles_rtt_connect_and_heartbeat() {
        let connect = handle_rtt_text_frame(
            r#"{"service":"rtt","operation":"CONNECT","data":{"appId":"12345","profileId":"p1","sessionId":"s1","auth":{"ticket":"t"}}}"#,
        )
        .expect("connect reply");
        let j = Json::parse(&connect).expect("json");
        assert_eq!(j.get_str("service"), Some("rtt"));
        assert_eq!(j.get_str("operation"), Some("CONNECT"));
        assert!(j.get("data").get_str("cxId").is_some());

        let hb = handle_rtt_text_frame(r#"{"service":"rtt","operation":"HEARTBEAT","data":null}"#)
            .expect("heartbeat reply");
        let j_hb = Json::parse(&hb).expect("json");
        assert_eq!(j_hb.get_str("operation"), Some("HEARTBEAT"));
    }

    #[test]
    fn rtt_text_frame_rejects_malformed_and_unknown_messages() {
        assert!(handle_rtt_text_frame("").is_none());
        assert!(handle_rtt_text_frame("not json").is_none());
        assert!(handle_rtt_text_frame("[]").is_none());
        assert!(handle_rtt_text_frame(r#"{"service":"other","operation":"CONNECT"}"#).is_none());
        assert!(handle_rtt_text_frame(r#"{"service":"rtt","operation":"NO_SUCH_OP"}"#).is_none());
    }

    use crate::util::ws::DuplexMock;

    #[test]
    fn serve_stream_handles_refused_path_missing_key_and_upgrade_roundtrip() {
        // Refused path -> 403
        let mut refused = DuplexMock {
            read_buf: std::io::Cursor::new(Vec::new()),
            written: Vec::new(),
        };
        serve_stream(
            &mut refused,
            &Request {
                method: "GET".to_string(),
                path: "/s2sdispatcher".to_string(),
                headers: vec![(
                    "Sec-WebSocket-Key".to_string(),
                    "dGhlIHNhbXBsZSBub25jZQ==".to_string(),
                )],
                body: Vec::new(),
            },
            Vec::new(),
            |_, _| {},
        );
        assert!(String::from_utf8_lossy(&refused.written).starts_with("HTTP/1.1 403"));

        // Missing Sec-WebSocket-Key -> 400
        let mut no_key = DuplexMock {
            read_buf: std::io::Cursor::new(Vec::new()),
            written: Vec::new(),
        };
        serve_stream(
            &mut no_key,
            &Request {
                method: "GET".to_string(),
                path: "/ws".to_string(),
                headers: Vec::new(),
                body: Vec::new(),
            },
            Vec::new(),
            |_, _| {},
        );
        assert!(String::from_utf8_lossy(&no_key.written).starts_with("HTTP/1.1 400"));

        // Valid upgrade + ping + heartbeat + close
        let mut incoming = Vec::new();
        incoming.extend_from_slice(&frame(OP_PING, b"hi"));
        incoming.extend_from_slice(&frame(
            OP_TEXT,
            br#"{"service":"rtt","operation":"HEARTBEAT","data":null}"#,
        ));
        incoming.extend_from_slice(&frame(OP_CLOSE, &[]));

        let mut ok_stream = DuplexMock {
            read_buf: std::io::Cursor::new(incoming),
            written: Vec::new(),
        };
        serve_stream(
            &mut ok_stream,
            &Request {
                method: "GET".to_string(),
                path: "/ws".to_string(),
                headers: vec![(
                    "Sec-WebSocket-Key".to_string(),
                    "dGhlIHNhbXBsZSBub25jZQ==".to_string(),
                )],
                body: Vec::new(),
            },
            Vec::new(),
            |_, _| {},
        );
        let out = String::from_utf8_lossy(&ok_stream.written);
        assert!(out.starts_with("HTTP/1.1 101 Switching Protocols"));
        assert!(out.contains("Sec-WebSocket-Accept:"));
    }

    #[test]
    fn register_search_waiter_cleans_up_on_drop() {
        let waiter = register_search_waiter(999_001);
        assert!(searches().has_waiter(999_001));
        drop(waiter);
        assert!(!searches().has_waiter(999_001));
    }

    #[test]
    fn broadcast_rtt_keeps_full_sockets_and_removes_disconnected() {
        let full_id = 900_001;
        let dead_id = 900_002;
        let (full_tx, full_rx) = mpsc::sync_channel::<String>(1);
        full_tx.try_send("already-full".to_string()).expect("fill");
        let (dead_tx, dead_rx) = mpsc::sync_channel::<String>(1);
        drop(dead_rx);
        {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.ws");
            st.sockets.insert(full_id, full_tx);
            st.sockets.insert(dead_id, dead_tx);
        }

        broadcast_rtt("test", "PING", Json::Null);

        let (has_full, has_dead) = {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.ws");
            let has_full = st.sockets.remove(&full_id).is_some();
            let has_dead = st.sockets.remove(&dead_id).is_some();
            (has_full, has_dead)
        };
        drop(full_rx);
        assert!(has_full, "Full socket must stay registered on burst");
        assert!(!has_dead, "Disconnected socket must be removed");
    }
}
