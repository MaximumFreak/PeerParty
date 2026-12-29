//! Xbox Live Real-Time Activity (`wss://rta.xboxlive.com/connect`) WebSocket server.
//!
//! XSAPI opens one WebSocket connection to `rta.xboxlive.com` with subprotocol
//! `rta.xboxlive.com.V2` and exchanges JSON arrays:
//! - Client Subscribe: `[1, client_seq, "<resource_uri>"]`
//! - Server SubscribeResponse: `[1, client_seq, 0, service_sub_id, <initial_data>]`
//! - Client Unsubscribe: `[2, client_seq, service_sub_id]`
//! - Server UnsubscribeResponse: `[2, client_seq, 0]`
//! - Server Event: `[3, service_sub_id, <event_data>]`
//! - Server Resync: `[4]`
//!
//! Subscribing to `https://sessiondirectory.xboxlive.com/connections/` yields
//! `{"ConnectionId":"<uuid>"}` and registers the socket to receive MPSD `shoulderTaps`
//! whenever a LAN-backed session changes.
//!
//! Wire format: XSAPI's RealTimeActivityManager (`github.com/microsoft/xbox-live-api`,
//! MIT; `Source/Services/RealTimeActivityManager/real_time_activity_connection.cpp` and
//! `Source/Services/Multiplayer/multiplayer_subscription.cpp`).

use peerparty_core::sync::traced::Mutex;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::time::Duration;

use crate::https::server::Request;
use crate::log;
use crate::util::json::Json;
use crate::util::ws::{FrameAction, accept_key, serve_frames, write_text_frame};

/// Poll interval for RTA WebSocket event checks.
pub const POLL: Duration = Duration::from_millis(50);

const MSG_SUBSCRIBE: u64 = 1;
const MSG_UNSUBSCRIBE: u64 = 2;
const MSG_EVENT: u64 = 3;
const MSG_RESYNC: u64 = 4;
const ERR_OK: u64 = 0;
const ERR_INVALID_RESOURCE: u64 = 3;

fn resync_message() -> String {
    Json::Arr(vec![Json::u64(MSG_RESYNC)]).to_string()
}

const SUBPROTOCOL: &str = "rta.xboxlive.com.V2";
const MPSD_CONNECTIONS_URI: &str = "https://sessiondirectory.xboxlive.com/connections";

/// Maximum WebSocket message size accepted on an RTA socket.
const MESSAGE_MAX: usize = 1 << 20;
/// Maximum queued outbound RTA messages per socket before marking for resync.
const OUT_QUEUE_CAP: usize = 128;

pub(crate) enum Out {
    Text(String),
}

struct SubEntry {
    conn: u64,
    sub_id: u64,
    connection_id: Option<String>,
    tx: SyncSender<Out>,
    needs_resync: bool,
}

/// Per-instance RTA WebSocket subscription registry.
pub(crate) struct RtaState {
    next_conn: AtomicU64,
    next_sub: AtomicU64,
    subs: Mutex<HashMap<u64, SubEntry>>,
}

/// Maximum active RTA subscriptions tracked simultaneously.
const MAX_RTA_SUBS: usize = 256;

impl RtaState {
    pub(crate) fn new() -> Self {
        Self {
            next_conn: AtomicU64::new(1),
            next_sub: AtomicU64::new(1),
            subs: Mutex::new("xboxlive.rta.subs", HashMap::new()),
        }
    }

    pub(crate) fn next_conn(&self) -> u64 {
        self.next_conn.fetch_add(1, Ordering::Relaxed)
    }

    pub(crate) fn subscribe(&self, conn: u64, resource: &str, tx: &SyncSender<Out>) -> (u64, Json) {
        let sub_id = self.next_sub.fetch_add(1, Ordering::Relaxed);
        let (connection_id, initial) = if resource
            .trim()
            .trim_end_matches('/')
            .eq_ignore_ascii_case(MPSD_CONNECTIONS_URI)
        {
            let cid = crate::util::encoding::uuid();
            let data = Json::obj(vec![("ConnectionId", Json::str(cid.clone()))]);
            (Some(cid), data)
        } else {
            (None, Json::obj(vec![]))
        };
        let mut subs = super::lock_sdk(&self.subs, "xboxlive.rta.subs");
        if subs.len() >= MAX_RTA_SUBS
            && let Some(&oldest) = subs.keys().min()
        {
            subs.remove(&oldest);
        }
        subs.insert(
            sub_id,
            SubEntry {
                conn,
                sub_id,
                connection_id,
                tx: tx.clone(),
                needs_resync: false,
            },
        );
        log!("xboxlive rta: sub {sub_id} on conn {conn} for {resource}");
        (sub_id, initial)
    }

    pub(crate) fn unsubscribe(&self, conn: u64, sub_id: u64) {
        let mut subs = super::lock_sdk(&self.subs, "xboxlive.rta.subs");
        if subs.get(&sub_id).is_some_and(|e| e.conn == conn) {
            subs.remove(&sub_id);
        }
    }

    pub(crate) fn disconnect(&self, conn: u64) {
        let mut subs = super::lock_sdk(&self.subs, "xboxlive.rta.subs");
        subs.retain(|_, e| e.conn != conn);
    }

    /// Clears and returns whether any subscription on `conn` dropped an outbound event
    /// while the queue was full and needs a `[4]` Resync frame.
    pub(crate) fn take_resync(&self, conn: u64) -> bool {
        let mut subs = super::lock_sdk(&self.subs, "xboxlive.rta.subs");
        let mut needed = false;
        for entry in subs.values_mut() {
            if entry.conn == conn && entry.needs_resync {
                entry.needs_resync = false;
                needed = true;
            }
        }
        needed
    }

    /// Pushes an MPSD shoulder tap to every active `sessiondirectory/connections` subscriber.
    pub(crate) fn push_shoulder_tap(
        &self,
        scid: &str,
        template: &str,
        name: &str,
        branch: &str,
        change_number: u64,
    ) {
        let resource = format!("{scid}~{template}~{name}");
        let tap = Json::obj(vec![(
            "shoulderTaps",
            Json::Arr(vec![Json::obj(vec![
                ("resource", Json::str(resource.clone())),
                ("branch", Json::str(branch)),
                ("changeNumber", Json::u64(change_number)),
            ])]),
        )]);
        let mut subs = super::lock_sdk(&self.subs, "xboxlive.rta.subs");
        let mut sent = 0usize;
        let mut dropped = 0usize;
        for entry in subs.values_mut() {
            if entry.connection_id.is_some() {
                let msg = Json::Arr(vec![
                    Json::u64(MSG_EVENT),
                    Json::u64(entry.sub_id),
                    tap.clone(),
                ])
                .to_string();
                match entry.tx.try_send(Out::Text(msg)) {
                    Ok(()) => sent += 1,
                    Err(mpsc::TrySendError::Full(_)) => {
                        entry.needs_resync = true;
                        dropped += 1;
                    }
                    Err(mpsc::TrySendError::Disconnected(_)) => {}
                }
            }
        }
        if dropped > 0 {
            crate::log::throttled_key(("xboxlive rta full", &resource), 5, |n| {
                log!(
                    "xboxlive rta: outbound queue full for {resource} #{change_number}; dropped {dropped} tap(s), marked for resync n={n}"
                );
            });
        }
        if sent > 0 {
            crate::log::throttled_key(("xboxlive rta tap", &resource), 5, |n| {
                log!(
                    "xboxlive rta: shoulderTap {resource} #{change_number} -> {sent} sub(s) n={n}"
                );
            });
        }
    }
}

/// Pushes an MPSD shoulder tap on the process-global RTA state.
pub(crate) fn push_shoulder_tap(
    scid: &str,
    template: &str,
    name: &str,
    branch: &str,
    change_number: u64,
) {
    super::state()
        .rta
        .push_shoulder_tap(scid, template, name, branch, change_number);
}

fn negotiate_subprotocol(req: &Request) -> Option<String> {
    let raw = req.header("Sec-WebSocket-Protocol")?;
    let mut first = None;
    for tok in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if tok.eq_ignore_ascii_case(SUBPROTOCOL) {
            return Some(SUBPROTOCOL.to_string());
        }
        if first.is_none() {
            first = Some(tok.to_string());
        }
    }
    first
}

pub(crate) fn handle_message(
    rta: &RtaState,
    text: &str,
    conn: u64,
    tx: &SyncSender<Out>,
) -> Option<String> {
    let msg = Json::parse(text)?;
    let arr = msg.as_arr();
    let kind = arr.first()?.as_u64()?;
    let seq = arr.get(1).and_then(Json::as_u64).unwrap_or(0);
    match kind {
        MSG_SUBSCRIBE => {
            let Some(resource) = arr.get(2).and_then(Json::as_str).filter(|s| !s.is_empty()) else {
                return Some(
                    Json::Arr(vec![
                        Json::u64(MSG_SUBSCRIBE),
                        Json::u64(seq),
                        Json::u64(ERR_INVALID_RESOURCE),
                        Json::str("missing resource uri"),
                    ])
                    .to_string(),
                );
            };
            let (sub_id, initial) = rta.subscribe(conn, resource, tx);
            Some(
                Json::Arr(vec![
                    Json::u64(MSG_SUBSCRIBE),
                    Json::u64(seq),
                    Json::u64(ERR_OK),
                    Json::u64(sub_id),
                    initial,
                ])
                .to_string(),
            )
        }
        MSG_UNSUBSCRIBE => {
            let sub_id = arr.get(2).and_then(Json::as_u64).unwrap_or(0);
            rta.unsubscribe(conn, sub_id);
            Some(
                Json::Arr(vec![
                    Json::u64(MSG_UNSUBSCRIBE),
                    Json::u64(seq),
                    Json::u64(ERR_OK),
                ])
                .to_string(),
            )
        }
        _ => None,
    }
}

/// Runs one RTA WebSocket on an upgraded HTTPS connection until it closes.
pub fn serve<S: Read + Write>(mut tls: S, req: &Request, pending: Vec<u8>) {
    let Some(key) = req.header("Sec-WebSocket-Key").map(str::to_string) else {
        let _ = tls.write_all(
            b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
        let _ = tls.flush();
        return;
    };
    super::start_pump();
    let proto_hdr = negotiate_subprotocol(req)
        .map(|p| format!("Sec-WebSocket-Protocol: {p}\r\n"))
        .unwrap_or_default();
    let head = format!(
        "HTTP/1.1 101 Switching Protocols\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Accept: {}\r\n\
         {proto_hdr}\r\n",
        accept_key(&key)
    );
    if tls.write_all(head.as_bytes()).is_err() || tls.flush().is_err() {
        return;
    }
    let rta = &super::state().rta;
    let conn = rta.next_conn();
    log!("xboxlive rta: socket {conn} open");
    let (tx, rx): (SyncSender<Out>, Receiver<Out>) = mpsc::sync_channel(OUT_QUEUE_CAP);
    serve_frames(
        &mut tls,
        pending,
        &rx,
        MESSAGE_MAX,
        |s, Out::Text(t)| {
            if !write_text_frame(s, &t) {
                return false;
            }
            if rta.take_resync(conn) {
                return write_text_frame(s, &resync_message());
            }
            true
        },
        |s, _op, payload| {
            let text = String::from_utf8_lossy(payload);
            if let Some(reply) = handle_message(rta, &text, conn, &tx)
                && !write_text_frame(s, &reply)
            {
                return FrameAction::Stop;
            }
            FrameAction::Continue
        },
    );
    rta.disconnect(conn);
    log!("xboxlive rta: socket {conn} closed");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subscribe_mpsd_returns_connection_id_and_receives_shoulder_taps() {
        let rta = RtaState::new();
        let (tx, rx) = mpsc::sync_channel(OUT_QUEUE_CAP);

        let reply = handle_message(
            &rta,
            r#"[1, 42, "https://sessiondirectory.xboxlive.com/connections/"]"#,
            1,
            &tx,
        )
        .unwrap();
        let j = Json::parse(&reply).unwrap();
        let arr = j.as_arr();
        assert_eq!(arr.len(), 5);
        assert_eq!(arr[0].as_u64(), Some(MSG_SUBSCRIBE));
        assert_eq!(arr[1].as_u64(), Some(42));
        assert_eq!(arr[2].as_u64(), Some(ERR_OK));
        let sub_id = arr[3].as_u64().unwrap();
        assert!(!arr[4].get("ConnectionId").as_str().unwrap().is_empty());

        rta.push_shoulder_tap("scid-1", "LobbyTemplate", "sess-1", "branch-1", 7);
        let Out::Text(ev) = rx.try_recv().unwrap();
        let ev = Json::parse(&ev).unwrap();
        let ev_arr = ev.as_arr();
        assert_eq!(ev_arr[0].as_u64(), Some(MSG_EVENT));
        assert_eq!(ev_arr[1].as_u64(), Some(sub_id));
        let taps = ev_arr[2].get("shoulderTaps").as_arr();
        assert_eq!(taps.len(), 1);
        assert_eq!(
            taps[0].get("resource").as_str(),
            Some("scid-1~LobbyTemplate~sess-1")
        );
        assert_eq!(taps[0].get("branch").as_str(), Some("branch-1"));
        assert_eq!(taps[0].get("changeNumber").as_u64(), Some(7));

        let unsub = handle_message(&rta, &format!("[2, 43, {sub_id}]"), 1, &tx).unwrap();
        let uj = Json::parse(&unsub).unwrap();
        assert_eq!(uj.as_arr()[0].as_u64(), Some(MSG_UNSUBSCRIBE));
        assert_eq!(uj.as_arr()[1].as_u64(), Some(43));
        assert_eq!(uj.as_arr()[2].as_u64(), Some(ERR_OK));

        rta.push_shoulder_tap("scid-1", "LobbyTemplate", "sess-1", "branch-1", 8);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn non_mpsd_subscriptions_succeed_without_receiving_shoulder_taps() {
        let rta = RtaState::new();
        let (tx, rx) = mpsc::sync_channel(OUT_QUEUE_CAP);
        let reply = handle_message(
            &rta,
            r#"[1, 1, "https://userpresence.xboxlive.com/users/xuid(123)/devices"]"#,
            5,
            &tx,
        )
        .unwrap();
        let arr = Json::parse(&reply).unwrap();
        assert_eq!(arr.as_arr()[2].as_u64(), Some(ERR_OK));
        rta.push_shoulder_tap("s", "t", "n", "b", 1);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn subprotocol_negotiates_rta_v2() {
        let req = Request {
            method: "GET".into(),
            path: "/connect".into(),
            headers: vec![(
                "Sec-WebSocket-Protocol".into(),
                "other, rta.xboxlive.com.v2".into(),
            )],
            body: Vec::new(),
        };
        assert_eq!(
            negotiate_subprotocol(&req).as_deref(),
            Some("rta.xboxlive.com.V2")
        );
    }

    use crate::util::ws::DuplexMock;

    #[test]
    fn serve_rejects_orphan_continuation_with_1002() {
        let req = Request {
            method: "GET".into(),
            path: "/connect".into(),
            headers: vec![(
                "Sec-WebSocket-Key".into(),
                "dGhlIHNhbXBsZSBub25jZQ==".into(),
            )],
            body: Vec::new(),
        };
        let mut sock = DuplexMock {
            read_buf: std::io::Cursor::new(Vec::new()),
            written: Vec::new(),
        };
        let orphan = crate::util::ws::frame(0, b"stray");
        serve(&mut sock, &req, orphan);
        let head_end = crate::util::http::find(&sock.written, b"\r\n\r\n").expect("http head") + 4;
        let (fin, op, payload, _) =
            crate::util::ws::parse_frame(&sock.written[head_end..]).expect("close");
        assert!(fin);
        assert_eq!(op, crate::util::ws::OP_CLOSE);
        assert_eq!(payload, 1002u16.to_be_bytes());
    }

    #[test]
    fn serve_reassembles_fragmented_unsubscribe() {
        let req = Request {
            method: "GET".into(),
            path: "/connect".into(),
            headers: vec![(
                "Sec-WebSocket-Key".into(),
                "dGhlIHNhbXBsZSBub25jZQ==".into(),
            )],
            body: Vec::new(),
        };
        let mut pending = vec![0x01, 4]; // FIN=0, OP_TEXT
        pending.extend_from_slice(b"[2, ");
        pending.extend_from_slice(&[0x80, 5]); // FIN=1, OP_CONT
        pending.extend_from_slice(b"7, 1]");
        let mut sock = DuplexMock {
            read_buf: std::io::Cursor::new(Vec::new()),
            written: Vec::new(),
        };
        serve(&mut sock, &req, pending);
        let head_end = crate::util::http::find(&sock.written, b"\r\n\r\n").expect("http head") + 4;
        let (fin, op, payload, _) =
            crate::util::ws::parse_frame(&sock.written[head_end..]).expect("unsub reply");
        assert!(fin);
        assert_eq!(op, crate::util::ws::OP_TEXT);
        let j = Json::parse(std::str::from_utf8(&payload).unwrap()).unwrap();
        assert_eq!(j.as_arr()[0].as_u64(), Some(MSG_UNSUBSCRIBE));
        assert_eq!(j.as_arr()[1].as_u64(), Some(7));
        assert_eq!(j.as_arr()[2].as_u64(), Some(ERR_OK));
    }

    #[test]
    fn full_outbound_queue_marks_conn_for_resync_and_clears_once() {
        let rta = RtaState::new();
        let (tx, _rx) = mpsc::sync_channel(1);
        let conn = 77;
        let _ = rta.subscribe(
            conn,
            "https://sessiondirectory.xboxlive.com/connections/",
            &tx,
        );
        // First tap fills the 1-slot queue without needing a resync.
        rta.push_shoulder_tap("scid", "tpl", "sess", "branch", 1);
        assert!(!rta.take_resync(conn));
        // Second tap hits TrySendError::Full and marks the connection for resync.
        rta.push_shoulder_tap("scid", "tpl", "sess", "branch", 2);
        assert!(rta.take_resync(conn));
        // Subsequent call sees the flag already cleared.
        assert!(!rta.take_resync(conn));
        assert_eq!(resync_message(), "[4]");
    }
}
