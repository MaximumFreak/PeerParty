//! Wire (wss://wire.unity3d.com/v2/ws): the channel Unity's Lobby SDK subscribes to for
//! lobby events. Unity's Multiplayer Sessions always subscribe (their LobbyHandler is
//! built with polling off), and a failed subscription fails the session, so this is
//! needed, not optional.
//!
//! Wire is Centrifuge's JSON client protocol (github.com/centrifugal/protocol, MIT)
//! over a WebSocket (RFC 6455), as the SDK's Unity.Services.Wire.Internal speaks it:
//! commands `{"id":n,"connect":{token,subs}}`, `subscribe {channel,token}`,
//! `unsubscribe`, `ping`, several per frame separated by newlines; replies carry the
//! command's id; pushes have none: `{"push":{"channel":c,"pub":{"data":{"payload":
//! "<LobbyPatches JSON>","version":"1"},"offset":n}}}` for an event, `{"push":{"channel":
//! c,"unsubscribe":{...}}}` for a kick. The connect reply says `ping: 0`, so the client
//! expects no server pings. Channels are the `uri` Lobby's tokens call hands out
//! (lobby.rs `channel`). The socket rides the same HTTPS server as the REST calls
//! (https/server.rs hands an Upgrade request here).

use peerparty_core::sync::traced::Mutex;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{Read, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::time::Duration;

use crate::https::server::Request;
use crate::log;
use crate::util::json::Json;
use crate::util::ws::{FrameAction, OP_TEXT, frame, handshake_response, serve_frames};

/// Socket read poll interval so outbound Wire push frames are flushed promptly.
pub const POLL: Duration = Duration::from_millis(50);

/// Upper bound on stored per-channel publication offsets so long sessions cannot leak
/// entries for channels that were never explicitly cleared.
const MAX_OFFSETS: usize = 1024;
/// Upper bound on distinct subscribed channels in `WireState::subs`.
const MAX_CHANNELS: usize = 1024;
/// Upper bound on channel name length in bytes.
const MAX_CHANNEL_LEN: usize = 256;

pub(crate) enum Out {
    Text(String),
}

type Subscriber = (u64, SyncSender<Out>, Arc<AtomicBool>);
type ChannelSubs = HashMap<String, Vec<Subscriber>>;

#[derive(Default)]
struct OffsetTable {
    map: HashMap<String, u64>,
    order: VecDeque<String>,
}

impl OffsetTable {
    fn len(&self) -> usize {
        self.map.len()
    }

    fn contains(&self, channel: &str) -> bool {
        self.map.contains_key(channel)
    }

    fn get(&self, channel: &str) -> u64 {
        self.map.get(channel).copied().unwrap_or(0)
    }

    fn remove(&mut self, channel: &str) {
        if self.map.remove(channel).is_some() {
            self.order.retain(|c| c != channel);
        }
    }

    fn evict_one(&mut self, active: &HashSet<String>) {
        let pos = self
            .order
            .iter()
            .position(|c| !active.contains(c))
            .unwrap_or(0);
        if let Some(evicted) = self.order.remove(pos) {
            self.map.remove(&evicted);
        }
    }

    fn next_offset(&mut self, channel: &str) -> u64 {
        if let Some(entry) = self.map.get_mut(channel) {
            *entry += 1;
            return *entry;
        }
        self.order.push_back(channel.to_string());
        self.map.insert(channel.to_string(), 1);
        1
    }
}

pub(crate) struct WireState {
    /// Who listens on each channel: (connection id, its outbox).
    subs: Mutex<ChannelSubs>,
    /// Each channel's publication offset with bounded oldest/inactive eviction.
    offsets: Mutex<OffsetTable>,
    next_conn: AtomicU64,
}

impl WireState {
    pub(crate) fn new() -> Self {
        Self {
            subs: Mutex::new("ugs.wire.subs", Default::default()),
            offsets: Mutex::new("ugs.wire.offsets", OffsetTable::default()),
            next_conn: AtomicU64::new(1),
        }
    }

    pub(crate) fn next_conn(&self) -> u64 {
        self.next_conn.fetch_add(1, Ordering::Relaxed)
    }

    pub(crate) fn publish(&self, channel: &str, payload: &str) {
        // Snapshot active channels before acquiring `offsets` to avoid nested locks
        // (matching `kick`'s lock ordering: `subs` then `offsets`, never nested).
        let active: Option<HashSet<String>> = {
            let o = super::lock_sdk(&self.offsets, "ugs.wire.offsets");
            if !o.contains(channel) && o.len() >= MAX_OFFSETS {
                drop(o);
                let subs = super::lock_sdk(&self.subs, "ugs.wire.subs");
                Some(subs.keys().cloned().collect())
            } else {
                None
            }
        };
        let offset = {
            let mut o = super::lock_sdk(&self.offsets, "ugs.wire.offsets");
            if !o.contains(channel) && o.len() >= MAX_OFFSETS {
                let empty = HashSet::new();
                o.evict_one(active.as_ref().unwrap_or(&empty));
            }
            o.next_offset(channel)
        };
        let mut subs = super::lock_sdk(&self.subs, "ugs.wire.subs");
        let n = subs.get(channel).map_or(0, Vec::len);
        let mut full_conns = Vec::new();
        if let Some(list) = subs.get_mut(channel) {
            if !list.is_empty() {
                let msg = Json::obj(vec![(
                    "push",
                    Json::obj(vec![
                        ("channel", Json::str(channel)),
                        (
                            "pub",
                            Json::obj(vec![
                                (
                                    "data",
                                    Json::obj(vec![
                                        ("payload", Json::str(payload)),
                                        ("version", Json::str("1")),
                                    ]),
                                ),
                                ("offset", Json::Num(offset as f64)),
                            ]),
                        ),
                    ]),
                )])
                .to_string();
                list.retain(|(conn, tx, closed)| match tx.try_send(Out::Text(msg.clone())) {
                    Ok(()) => true,
                    Err(TrySendError::Disconnected(_)) => false,
                    Err(TrySendError::Full(_)) => {
                        closed.store(true, Ordering::Release);
                        full_conns.push(*conn);
                        crate::log::throttled_key(("ugs wire full", &channel), 5, |c| {
                            log!(
                                "ugs wire: subscriber {conn} on {channel} outbox full, closing for reconnect n={c}"
                            );
                        });
                        false
                    }
                });
            }
            if list.is_empty() {
                subs.remove(channel);
            }
        }
        if !full_conns.is_empty() {
            for list in subs.values_mut() {
                list.retain(|(c, _, _)| !full_conns.contains(c));
            }
            subs.retain(|_, l| !l.is_empty());
        }
        drop(subs);
        crate::log::throttled_key(("ugs wire", &channel), 5, |c| {
            log!("ugs wire: lobby event on {channel} to {n} subscriber(s) n={c}");
        });
    }

    pub(crate) fn kick(&self, channel: &str) {
        let mut subs_map = super::lock_sdk(&self.subs, "ugs.wire.subs");
        let mut full_conns = Vec::new();
        if let Some(subs) = subs_map.remove(channel)
            && !subs.is_empty()
        {
            let msg = Json::obj(vec![(
                "push",
                Json::obj(vec![
                    ("channel", Json::str(channel)),
                    (
                        "unsubscribe",
                        Json::obj(vec![
                            ("code", Json::Num(2000.0)),
                            ("reason", Json::str("removed from the lobby")),
                        ]),
                    ),
                ]),
            )])
            .to_string();
            for (conn, tx, closed) in subs {
                match tx.try_send(Out::Text(msg.clone())) {
                    Ok(()) | Err(TrySendError::Disconnected(_)) => {}
                    Err(TrySendError::Full(_)) => {
                        closed.store(true, Ordering::Release);
                        full_conns.push(conn);
                        crate::log::throttled_key(("ugs wire full", &channel), 5, |c| {
                            log!(
                                "ugs wire: subscriber {conn} on {channel} outbox full during kick, closing for reconnect n={c}"
                            );
                        });
                    }
                }
            }
        }
        if !full_conns.is_empty() {
            for list in subs_map.values_mut() {
                list.retain(|(c, _, _)| !full_conns.contains(c));
            }
            subs_map.retain(|_, l| !l.is_empty());
        }
        drop(subs_map);
        super::lock_sdk(&self.offsets, "ugs.wire.offsets").remove(channel);
    }

    pub(crate) fn forget(&self, channel: &str) {
        super::lock_sdk(&self.offsets, "ugs.wire.offsets").remove(channel);
    }

    pub(crate) fn subscribe(
        &self,
        channel: &str,
        conn: u64,
        tx: &SyncSender<Out>,
        closed: &Arc<AtomicBool>,
    ) -> bool {
        if closed.load(Ordering::Acquire) {
            return false;
        }
        if channel.len() > MAX_CHANNEL_LEN {
            log!(
                "ugs wire: rejecting overlong channel name ({} bytes)",
                channel.len()
            );
            return false;
        }
        let mut s = super::lock_sdk(&self.subs, "ugs.wire.subs");
        if let Some(list) = s.get_mut(channel) {
            if !list.iter().any(|(c, _, _)| *c == conn) {
                list.push((conn, tx.clone(), Arc::clone(closed)));
            }
        } else {
            if s.len() >= MAX_CHANNELS {
                log!("ugs wire: channel cap ({MAX_CHANNELS}) reached, rejecting subscribe");
                return false;
            }
            s.insert(
                channel.to_string(),
                vec![(conn, tx.clone(), Arc::clone(closed))],
            );
        }
        log!("ugs wire: subscribed to {channel}");
        true
    }

    pub(crate) fn unsubscribe(&self, channel: Option<&str>, conn: u64) {
        let mut s = super::lock_sdk(&self.subs, "ugs.wire.subs");
        for (ch, list) in s.iter_mut() {
            if channel.is_none_or(|c| c == ch) {
                list.retain(|(c, _, _)| *c != conn);
            }
        }
        s.retain(|_, l| !l.is_empty());
    }

    pub(crate) fn offset_of(&self, channel: &str) -> u64 {
        super::lock_sdk(&self.offsets, "ugs.wire.offsets").get(channel)
    }
}

/// Sends a lobby event (a LobbyPatches JSON text) to the channel's subscribers.
pub fn publish(channel: &str, payload: &str) {
    super::state().wire.publish(channel, payload);
}

/// Tells the channel's subscribers they were removed (the SDK's KickedFromLobby).
pub fn kick(channel: &str) {
    super::state().wire.kick(channel);
}

/// Drops stored publication offset state for a channel whose lobby has ended.
pub fn forget(channel: &str) {
    super::state().wire.forget(channel);
}

fn subscribe(channel: &str, conn: u64, tx: &SyncSender<Out>, closed: &Arc<AtomicBool>) -> bool {
    super::state().wire.subscribe(channel, conn, tx, closed)
}

fn unsubscribe(channel: Option<&str>, conn: u64) {
    super::state().wire.unsubscribe(channel, conn);
}

fn offset_of(channel: &str) -> u64 {
    super::state().wire.offset_of(channel)
}

// ---- Centrifuge ----

fn subscribe_result(channel: &str) -> Json {
    Json::obj(vec![
        ("expires", Json::Bool(false)),
        ("ttl", Json::Num(0.0)),
        ("recoverable", Json::Bool(false)),
        ("epoch", Json::str("peerparty")),
        ("recovered", Json::Bool(false)),
        ("offset", Json::Num(offset_of(channel) as f64)),
        ("positioned", Json::Bool(false)),
    ])
}

/// Answers one frame's commands; returns the replies to send. Subscriptions are
/// registered with `conn` / `tx`.
fn commands(text: &str, conn: u64, tx: &SyncSender<Out>, closed: &Arc<AtomicBool>) -> Vec<String> {
    let mut replies = Vec::new();
    for line in text.split('\n').map(str::trim).filter(|l| !l.is_empty()) {
        let Some(cmd) = Json::parse(line) else {
            log!("ugs wire: unreadable command {line}");
            continue;
        };
        if cmd.get("id").as_f64().unwrap_or(0.0) == 0.0 {
            continue; // `{}`: the client's pong.
        }
        // Echoed as it came (an integer stays exact).
        let id = cmd.get("id").clone();
        let reply = if !cmd.get("connect").is_null() {
            let mut subs = Vec::new();
            if let Json::Obj(requested) = cmd.get("connect").get("subs") {
                for (ch, _) in requested.iter().take(MAX_CHANNELS) {
                    if subscribe(ch, conn, tx, closed) {
                        subs.push((ch.clone(), subscribe_result(ch)));
                    }
                }
            }
            Json::obj(vec![
                ("id", id),
                (
                    "connect",
                    Json::obj(vec![
                        ("client", Json::str(crate::util::encoding::uuid())),
                        ("version", Json::str("peerparty")),
                        ("expires", Json::Bool(false)),
                        ("ttl", Json::Num(0.0)),
                        ("ping", Json::Num(0.0)),
                        ("pong", Json::Bool(false)),
                        ("subs", Json::Obj(subs)),
                    ]),
                ),
            ])
        } else if !cmd.get("subscribe").is_null() {
            let ch = cmd
                .get("subscribe")
                .get("channel")
                .as_str()
                .unwrap_or_default();
            if subscribe(ch, conn, tx, closed) {
                Json::obj(vec![("id", id), ("subscribe", subscribe_result(ch))])
            } else {
                Json::obj(vec![
                    ("id", id),
                    (
                        "error",
                        Json::obj(vec![
                            ("code", Json::Num(102.0)),
                            ("message", Json::str("subscription limit reached")),
                        ]),
                    ),
                ])
            }
        } else if !cmd.get("unsubscribe").is_null() {
            let ch = cmd
                .get("unsubscribe")
                .get("channel")
                .as_str()
                .unwrap_or_default();
            unsubscribe(Some(ch), conn);
            Json::obj(vec![("id", id), ("unsubscribe", Json::obj(vec![]))])
        } else if !cmd.get("ping").is_null() {
            Json::obj(vec![("id", id), ("ping", Json::obj(vec![]))])
        } else {
            Json::obj(vec![
                ("id", id),
                (
                    "error",
                    Json::obj(vec![
                        ("code", Json::Num(102.0)),
                        ("message", Json::str("unknown command")),
                    ]),
                ),
            ])
        };
        replies.push(reply.to_string());
    }
    replies
}

/// The longest message (all its frames together) a socket takes. Wire's commands are a
/// few hundred bytes; anything near this is not a game talking to Wire, and the socket
/// is closed (1009, message too big) rather than buffered without end.
const MESSAGE_MAX: usize = 1 << 20;

struct CloseChecked<S> {
    inner: S,
    closed: Arc<AtomicBool>,
}

impl<S: Read> Read for CloseChecked<S> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.closed.load(Ordering::Acquire) {
            return Ok(0);
        }
        self.inner.read(buf)
    }
}

impl<S: Write> Write for CloseChecked<S> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.inner.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// Runs one WebSocket on an upgraded HTTPS connection until it closes.
pub fn serve<S: Read + Write>(mut tls: S, req: &Request, pending: Vec<u8>) {
    let Some(resp) = handshake_response(req, false) else {
        let _ = tls.write_all(
            b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
        return;
    };
    if tls.write_all(resp.as_bytes()).is_err() {
        return;
    }
    let conn = super::state().wire.next_conn();
    log!("ugs wire: socket {conn} open");
    let (tx, rx): (SyncSender<Out>, Receiver<Out>) = mpsc::sync_channel(256);
    let closed = Arc::new(AtomicBool::new(false));
    let mut stream = CloseChecked {
        inner: tls,
        closed: Arc::clone(&closed),
    };
    serve_frames(
        &mut stream,
        pending,
        &rx,
        MESSAGE_MAX,
        |s, Out::Text(t)| {
            if closed.load(Ordering::Acquire) {
                return false;
            }
            s.write_all(&frame(OP_TEXT, t.as_bytes())).is_ok()
        },
        |s, _op, payload| {
            if closed.load(Ordering::Acquire) {
                return FrameAction::Stop;
            }
            let text = String::from_utf8_lossy(payload);
            for r in commands(&text, conn, &tx, &closed) {
                if s.write_all(&frame(OP_TEXT, r.as_bytes())).is_err() {
                    return FrameAction::Stop;
                }
            }
            FrameAction::Continue
        },
    );
    unsubscribe(None, conn);
    log!("ugs wire: socket {conn} closed");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::ws::{OP_PING, OP_PONG, parse_frame};
    use std::io;

    #[test]
    fn centrifuge_commands_get_replies_and_subscriptions() {
        let (tx, rx) = mpsc::sync_channel(256);
        let closed = Arc::new(AtomicBool::new(false));
        let batch = concat!(
            r#"{"id":1,"connect":{"token":"t","subs":{"lobby:pre":{"channel":"lobby:pre"}}},"subscribe":null,"unsubscribe":null,"ping":null}"#,
            "\n",
            r#"{"id":2,"connect":null,"subscribe":{"channel":"lobby:L","token":"peerparty","recover":false,"offset":0,"epoch":null},"unsubscribe":null,"ping":null}"#,
            "\n{}\n",
            r#"{"id":3,"ping":{}}"#
        );
        let replies: Vec<Json> = commands(batch, 77, &tx, &closed)
            .iter()
            .map(|r| Json::parse(r).unwrap())
            .collect();
        assert_eq!(replies.len(), 3);
        assert_eq!(replies[0].get("id").as_f64(), Some(1.0));
        assert_eq!(replies[0].get("connect").get("ping").as_f64(), Some(0.0));
        assert!(
            !replies[0]
                .get("connect")
                .get("subs")
                .get("lobby:pre")
                .is_null()
        );
        assert_eq!(
            replies[1].get("subscribe").get("epoch").as_str(),
            Some("peerparty")
        );
        assert!(!replies[2].get("ping").is_null());
        publish("lobby:L", r#"{"version":2,"patches":[]}"#);
        let Out::Text(push) = rx.try_recv().unwrap();
        let push = Json::parse(&push).unwrap();
        assert!(push.get("id").is_null(), "pushes carry no id");
        let p = push.get("push");
        assert_eq!(p.get("channel").as_str(), Some("lobby:L"));
        assert_eq!(
            p.get("pub").get("data").get("payload").as_str(),
            Some(r#"{"version":2,"patches":[]}"#)
        );
        kick("lobby:L");
        let Out::Text(k) = rx.try_recv().unwrap();
        assert!(
            !Json::parse(&k)
                .unwrap()
                .get("push")
                .get("unsubscribe")
                .is_null()
        );
        unsubscribe(None, 77);
        publish("lobby:pre", "{}");
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn kick_and_forget_clear_channel_offsets_and_eviction_preserves_active_offsets() {
        let ws = WireState::new();
        ws.publish("lobby:a", "{}");
        ws.publish("lobby:a", "{}");
        assert_eq!(ws.offset_of("lobby:a"), 2);
        ws.kick("lobby:a");
        assert_eq!(ws.offset_of("lobby:a"), 0);

        ws.publish("lobby:b", "{}");
        assert_eq!(ws.offset_of("lobby:b"), 1);
        ws.forget("lobby:b");
        assert_eq!(ws.offset_of("lobby:b"), 0);

        // Subscribe to the oldest channel so it is active when MAX_OFFSETS overflows.
        let (tx, _rx) = mpsc::sync_channel(256);
        let closed = Arc::new(AtomicBool::new(false));
        ws.subscribe("lobby:cap-0", 1, &tx, &closed);
        for i in 0..MAX_OFFSETS {
            ws.publish(&format!("lobby:cap-{i}"), "{}");
        }
        assert_eq!(ws.offset_of("lobby:cap-0"), 1);
        // Overflow should evict oldest *inactive* channels (cap-1..=cap-5), keeping cap-0 monotonic.
        for i in MAX_OFFSETS..MAX_OFFSETS + 5 {
            ws.publish(&format!("lobby:cap-{i}"), "{}");
        }
        let len = super::super::lock_sdk(&ws.offsets, "ugs.wire.offsets").len();
        assert_eq!(len, MAX_OFFSETS, "offsets len {len} should stay capped");
        assert_eq!(ws.offset_of("lobby:cap-0"), 1);
        ws.publish("lobby:cap-0", "{}");
        assert_eq!(ws.offset_of("lobby:cap-0"), 2);
        assert_eq!(ws.offset_of("lobby:cap-1"), 0);
        assert_eq!(ws.offset_of("lobby:cap-5"), 0);
        assert_eq!(ws.offset_of("lobby:cap-6"), 1);
    }

    #[test]
    fn serve_retries_on_interrupted_read() {
        struct InterruptThenPing {
            step: usize,
            written: Vec<u8>,
        }
        impl Read for InterruptThenPing {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.step += 1;
                match self.step {
                    1 => Err(io::Error::from(io::ErrorKind::Interrupted)),
                    2 => {
                        // Masked client PING frame with 2-byte payload "hi".
                        let mask = [0x11u8, 0x22, 0x33, 0x44];
                        let ping = [
                            0x80 | OP_PING,
                            0x80 | 2,
                            mask[0],
                            mask[1],
                            mask[2],
                            mask[3],
                            b'h' ^ mask[0],
                            b'i' ^ mask[1],
                        ];
                        buf[..ping.len()].copy_from_slice(&ping);
                        Ok(ping.len())
                    }
                    _ => Ok(0),
                }
            }
        }
        impl Write for InterruptThenPing {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.written.extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let req = Request {
            method: "GET".into(),
            path: "/v2/ws".into(),
            headers: vec![(
                "Sec-WebSocket-Key".into(),
                "dGhlIHNhbXBsZSBub25jZQ==".into(),
            )],
            body: Vec::new(),
        };
        let mut stream = InterruptThenPing {
            step: 0,
            written: Vec::new(),
        };
        serve(&mut stream, &req, Vec::new());

        let header_end = stream
            .written
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .expect("HTTP 101 handshake");
        let head = std::str::from_utf8(&stream.written[..header_end]).unwrap();
        assert!(head.starts_with("HTTP/1.1 101 Switching Protocols"));
        let rest = &stream.written[header_end + 4..];
        let (fin, op, payload, _) = parse_frame(rest).expect("PONG frame after EINTR");
        assert!(fin && op == OP_PONG && payload == b"hi");
    }

    #[test]
    fn subscribe_reuses_existing_channel_and_enforces_cap() {
        let ws = WireState::new();
        let (tx1, _rx1) = mpsc::sync_channel(4);
        let (tx2, _rx2) = mpsc::sync_channel(4);
        let closed = Arc::new(AtomicBool::new(false));
        for i in 0..MAX_CHANNELS {
            ws.subscribe(&format!("ch:{i}"), 1, &tx1, &closed);
        }
        // Existing channel still accepts a new connection at cap, and deduplicates repeat conn.
        ws.subscribe("ch:0", 1, &tx1, &closed);
        ws.subscribe("ch:0", 2, &tx2, &closed);
        // New channel beyond cap is rejected.
        ws.subscribe("ch:overflow", 3, &tx1, &closed);
        let s = super::super::lock_sdk(&ws.subs, "ugs.wire.subs");
        assert_eq!(s.len(), MAX_CHANNELS);
        assert!(!s.contains_key("ch:overflow"));
        assert_eq!(s.get("ch:0").map(Vec::len), Some(2));
    }

    #[test]
    fn publish_and_kick_mark_slow_subscriber_closed_and_prune_disconnected() {
        let ws = WireState::new();
        let (slow_tx, _slow_rx) = mpsc::sync_channel(1);
        let slow_closed = Arc::new(AtomicBool::new(false));
        let (dead_tx, dead_rx) = mpsc::sync_channel(1);
        let dead_closed = Arc::new(AtomicBool::new(false));
        drop(dead_rx);

        ws.subscribe("lobby:a", 1, &slow_tx, &slow_closed);
        ws.subscribe("lobby:b", 1, &slow_tx, &slow_closed);
        ws.subscribe("lobby:a", 2, &dead_tx, &dead_closed);

        // Fill conn 1's outbox with the first publish; conn 2 (disconnected) is pruned.
        ws.publish("lobby:a", r#"{"n":1}"#);
        assert!(!slow_closed.load(Ordering::Acquire));
        assert!(!dead_closed.load(Ordering::Acquire));
        assert_eq!(
            super::super::lock_sdk(&ws.subs, "ugs.wire.subs")
                .get("lobby:a")
                .map(Vec::len),
            Some(1)
        );

        // Second publish hits Full on conn 1, marks it closed, and removes it from all channels.
        ws.publish("lobby:a", r#"{"n":2}"#);
        assert!(slow_closed.load(Ordering::Acquire));
        assert!(super::super::lock_sdk(&ws.subs, "ugs.wire.subs").is_empty());

        // Kick also marks a full subscriber closed and removes it from other channels.
        let (kick_tx, _kick_rx) = mpsc::sync_channel(1);
        let kick_closed = Arc::new(AtomicBool::new(false));
        kick_tx.try_send(Out::Text("fill".into())).unwrap();
        ws.subscribe("lobby:k", 3, &kick_tx, &kick_closed);
        ws.subscribe("lobby:other", 3, &kick_tx, &kick_closed);
        ws.kick("lobby:k");
        assert!(kick_closed.load(Ordering::Acquire));
        assert!(super::super::lock_sdk(&ws.subs, "ugs.wire.subs").is_empty());

        // A closed subscriber cannot re-subscribe to new channels.
        assert!(!ws.subscribe("lobby:after", 3, &kick_tx, &kick_closed));
        assert!(super::super::lock_sdk(&ws.subs, "ugs.wire.subs").is_empty());
    }

    #[test]
    fn close_checked_stream_returns_eof_when_closed() {
        let closed = Arc::new(AtomicBool::new(false));
        let mut stream = CloseChecked {
            inner: io::Cursor::new(b"hello".to_vec()),
            closed: Arc::clone(&closed),
        };
        let mut buf = [0u8; 8];
        assert_eq!(stream.read(&mut buf).unwrap(), 5);
        closed.store(true, Ordering::Release);
        assert_eq!(stream.read(&mut buf).unwrap(), 0);
    }
}
