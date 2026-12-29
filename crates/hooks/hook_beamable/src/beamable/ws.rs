//! Beamable WebSocket notification gateway (`wss://<host>/connect`) and background
//! `Front::Beamable` LAN event/packet pump.
//!
//! Notification frames use Beamable's standard JSON envelope:
//! `{"context": "<topic>", "messageFull": "<json-encoded payload>"}`.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, OnceLock};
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

use super::auth::gamer_tag_of;
use super::{CHAT_SOCK, INVITE_SOCK, SIG_SOCK, social};

/// Read timeout poll interval for Beamable WebSocket streams.
pub const POLL: Duration = Duration::from_millis(25);
const PUMP_POLL: Duration = Duration::from_millis(20);
const MESSAGE_MAX: usize = 1 << 20;
const MAX_SOCKETS: usize = 32;
const SOCKET_QUEUE_CAP: usize = 128;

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

/// Formats a Beamable notification WebSocket text frame.
pub fn format_notification(context: &str, message_full: &str) -> String {
    Json::obj(vec![
        ("context", Json::str(context)),
        ("messageFull", Json::str(message_full)),
    ])
    .to_string()
}

fn broadcast_to_sockets(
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

/// Starts the background `Front::Beamable` LAN event/packet pump once.
pub fn ensure_pump() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        if let Err(err) = std::thread::Builder::new()
            .name("beamable-lan-pump".into())
            .spawn(pump_loop)
        {
            crate::log!("beamable: failed to spawn beamable-lan-pump thread: {err}");
        }
    });
}

fn pump_loop() {
    crate::net::subscribe(Front::Beamable);
    loop {
        let mut had_work = false;
        if let Some(lan) = crate::net::lan_if_started() {
            for ev in crate::net::take(Front::Beamable) {
                had_work = true;
                handle_lan_event(lan, ev);
            }
            while let Some(pkt) = lan.receive_where(None, |s| {
                s == INVITE_SOCK || s == CHAT_SOCK || s == SIG_SOCK
            }) {
                had_work = true;
                handle_lan_packet(lan, pkt.peer, &pkt.socket, &pkt.data);
            }
        }
        if !had_work {
            crate::net::wait_events(Front::Beamable, PUMP_POLL);
        }
    }
}

fn handle_lan_event(lan: &Lan, ev: Event) {
    match ev {
        Event::ChanRequest { peer, socket } => {
            if socket == INVITE_SOCK || socket == CHAT_SOCK || socket == SIG_SOCK {
                lan.accept(peer, &socket);
            }
        }
        Event::SearchDone { search, results } => {
            searches().complete(search, results);
        }
        Event::PeerJoined(peer_id) | Event::PresenceChanged(peer_id) => {
            social::on_lan_peer_presence(gamer_tag_of(peer_id), true);
        }
        Event::PeerLeft(peer_id) => {
            social::on_lan_peer_presence(gamer_tag_of(peer_id), false);
        }
        Event::LobbyUpdated { lobby: lobby_id } => {
            if let Some(lobby) = lan.lobby(&lobby_id) {
                if let Some(lid) = lobby.attrs.iter().find(|a| a.key == "beam_lobby_id") {
                    if let peerparty_core::Value::Str(id) = &lid.value {
                        let payload = Json::obj(vec![
                            ("Event", Json::str("DataChanged")),
                            ("Id", Json::str(id)),
                        ])
                        .to_string();
                        broadcast_notification("lobby.update", &payload);
                    }
                } else if let Some(pid) = lobby.attrs.iter().find(|a| a.key == "beam_party_id")
                    && let peerparty_core::Value::Str(id) = &pid.value
                {
                    let payload = Json::obj(vec![
                        ("Event", Json::str("PartyUpdated")),
                        ("Id", Json::str(id)),
                    ])
                    .to_string();
                    broadcast_notification("party.update", &payload);
                }
            }
        }
        _ => {}
    }
}

const MAX_LAN_RELAY_BYTES: usize = 64 * 1024;
const MAX_SIG_CONTEXT_LEN: usize = 128;

fn is_allowed_lan_signal_context(ctx: &str) -> bool {
    if ctx.is_empty() || ctx.len() > MAX_SIG_CONTEXT_LEN {
        return false;
    }
    let bytes = ctx.as_bytes();
    const PREFIXES: [&[u8]; 4] = [b"custom.", b"signal.", b"p2p.", b"relay."];
    PREFIXES.iter().any(|prefix| {
        bytes
            .get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
    })
}

fn overwrite_gamer_tag(raw_json: &str, sender_tag: i64) -> Option<String> {
    let Json::Obj(mut fields) = Json::parse(raw_json)? else {
        return None;
    };
    fields.retain(|(k, _)| k != "gamerTag");
    fields.push(("gamerTag".to_string(), Json::int(sender_tag)));
    Some(Json::Obj(fields).to_string())
}

fn sanitize_chat_payload(sender_tag: i64, data: &[u8]) -> Option<String> {
    if data.len() > MAX_LAN_RELAY_BYTES || social::is_blocked_gamer_tag(sender_tag) {
        return None;
    }
    let text = std::str::from_utf8(data).ok()?;
    let Json::Obj(mut fields) = Json::parse(text)? else {
        return None;
    };
    if fields.iter().any(|(k, v)| {
        k == "content" && matches!(v, Json::Str(c) if c.chars().count() > social::MAX_MESSAGE_LEN)
    }) {
        return None;
    }
    fields.retain(|(k, _)| k != "gamerTag");
    fields.push(("gamerTag".to_string(), Json::int(sender_tag)));
    Some(Json::Obj(fields).to_string())
}

fn handle_lan_packet(lan: &Lan, peer: peerparty_core::PeerId, sock: &str, data: &[u8]) {
    if !lan.peers().iter().any(|(p, _)| *p == peer) {
        return;
    }
    if sock == INVITE_SOCK {
        social::on_lan_party_invite(peer, data);
    } else if sock == CHAT_SOCK {
        let sender_tag = gamer_tag_of(peer);
        if let Some(sanitized) = sanitize_chat_payload(sender_tag, data) {
            broadcast_notification("chat.message", &sanitized);
        }
    } else if sock == SIG_SOCK
        && data.len() <= MAX_LAN_RELAY_BYTES
        && let Ok(text) = std::str::from_utf8(data)
        && let Some(j) = Json::parse(text)
        && let Some(ctx) = j.get_str("context")
        && is_allowed_lan_signal_context(ctx)
    {
        let sender_tag = gamer_tag_of(peer);
        if social::is_blocked_gamer_tag(sender_tag) {
            return;
        }
        let msg = j.get_str("messageFull").unwrap_or("{}");
        let Some(sanitized) = overwrite_gamer_tag(msg, sender_tag) else {
            return;
        };
        broadcast_notification(ctx, &sanitized);
    }
}

/// Upgrades a WebSocket stream to a Beamable notification connection.
pub fn serve_stream<S: Read + Write>(mut tls: S, req: &Request, initial: Vec<u8>) {
    ensure_pump();

    let Some(handshake) = handshake_response(req, true) else {
        let _ = tls.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n");
        let _ = tls.flush();
        return;
    };
    if tls.write_all(handshake.as_bytes()).is_err() || tls.flush().is_err() {
        return;
    }

    let conn_id = next_conn_id();
    let (tx, rx) = mpsc::sync_channel::<Arc<str>>(SOCKET_QUEUE_CAP);

    let registered = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.ws");
        if st.sockets.len() >= MAX_SOCKETS {
            false
        } else {
            st.sockets.insert(conn_id, tx.clone());
            true
        }
    };
    if !registered {
        let _ = tls.write_all(&frame(OP_CLOSE, &1013u16.to_be_bytes()));
        let _ = tls.flush();
        return;
    }

    serve_frames(
        &mut tls,
        initial,
        &rx,
        MESSAGE_MAX,
        |s, text| write_text_frame(s, &text),
        |_, op, data| {
            if (op == OP_TEXT || op == OP_BINARY)
                && let Ok(text) = std::str::from_utf8(data)
                && text.trim().eq_ignore_ascii_case("ping")
            {
                let _ = tx.try_send(Arc::from("pong"));
            }
            FrameAction::Continue
        },
    );

    lock_ordered(state(), LockLevel::SdkState, "beamable.ws")
        .sockets
        .remove(&conn_id);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_beamable_notification_envelope() {
        let frame = format_notification("lobby.update", r#"{"Event":"LobbyCreated","Id":"123"}"#);
        let j = Json::parse(&frame).expect("valid json");
        assert_eq!(j.get_str("context"), Some("lobby.update"));
        assert_eq!(
            j.get_str("messageFull"),
            Some(r#"{"Event":"LobbyCreated","Id":"123"}"#)
        );
    }

    #[test]
    fn broadcast_notification_shares_arc_across_max_sockets_and_skips_dropped() {
        let mut txs = Vec::with_capacity(MAX_SOCKETS);
        let mut rxs = Vec::with_capacity(MAX_SOCKETS);
        for i in 0..MAX_SOCKETS {
            let (tx, rx) = mpsc::sync_channel(SOCKET_QUEUE_CAP);
            txs.push((i as u64, tx));
            rxs.push(rx);
        }

        let body = "a".repeat(4096);
        let expected = format_notification("lobby.update", &body);
        assert!(broadcast_to_sockets(&txs, "lobby.update", &body).is_empty());
        let mut first: Option<Arc<str>> = None;
        for rx in &rxs {
            let msg = rx.try_recv().expect("expected broadcast message");
            assert_eq!(&*msg, expected.as_str());
            if let Some(f) = &first {
                assert!(Arc::ptr_eq(f, &msg));
            } else {
                first = Some(msg);
            }
        }
        drop(first);

        // Drop half the receivers and verify active sockets still receive shared Arc<str>.
        let kept: Vec<_> = rxs
            .into_iter()
            .enumerate()
            .filter_map(|(i, rx)| if i % 2 == 0 { Some(rx) } else { None })
            .collect();
        let body2 = "b".repeat(4096);
        let expected2 = format_notification("lobby.update", &body2);
        let dead = broadcast_to_sockets(&txs, "lobby.update", &body2);
        assert_eq!(dead.len(), MAX_SOCKETS - kept.len());
        let mut delivered = Vec::with_capacity(kept.len());
        for rx in &kept {
            let msg = rx.try_recv().expect("active socket should receive msg");
            assert_eq!(&*msg, expected2.as_str());
            delivered.push(msg);
        }
        if let Some(f) = delivered.first() {
            assert_eq!(Arc::strong_count(f), kept.len());
            assert!(delivered.iter().all(|m| Arc::ptr_eq(f, m)));
        }
    }

    #[test]
    fn sanitizers_strip_duplicate_gamer_tags_and_check_all_content_fields() {
        let dup_sig = r#"{"gamerTag":1,"msg":"hi","gamerTag":999}"#;
        let out = overwrite_gamer_tag(dup_sig, 42).expect("valid object");
        assert_eq!(out.matches("\"gamerTag\"").count(), 1);
        let parsed = Json::parse(&out).expect("parsed");
        assert_eq!(parsed.get("gamerTag").as_i64(), Some(42));
        assert!(overwrite_gamer_tag("[1,2,3]", 42).is_none());
        assert!(overwrite_gamer_tag("not-json", 42).is_none());

        let dup_chat = r#"{"gamerTag":1,"content":"ok","gamerTag":999}"#;
        let chat_out = sanitize_chat_payload(42, dup_chat.as_bytes()).expect("valid chat");
        assert_eq!(chat_out.matches("\"gamerTag\"").count(), 1);
        let chat_parsed = Json::parse(&chat_out).expect("parsed chat");
        assert_eq!(chat_parsed.get("gamerTag").as_i64(), Some(42));

        let too_long = "x".repeat(social::MAX_MESSAGE_LEN + 1);
        let bypass_chat = format!(r#"{{"content":"ok","content":"{too_long}"}}"#);
        assert!(sanitize_chat_payload(42, bypass_chat.as_bytes()).is_none());
    }
}
