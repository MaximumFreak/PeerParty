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
use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::Duration;

use crate::https::server::Request;
use crate::log;
use crate::util::json::Json;

/// Socket read poll interval so outbound Wire push frames are flushed promptly.
pub const POLL: Duration = Duration::from_millis(50);
use crate::util::ws::{
    OP_BINARY, OP_CLOSE, OP_PING, OP_PONG, OP_TEXT, accept_key, frame, parse_frame,
};

/// Upper bound on stored per-channel publication offsets so long sessions cannot leak
/// entries for channels that were never explicitly cleared.
const MAX_OFFSETS: usize = 1024;

pub(crate) enum Out {
    Text(String),
}

type ChannelSubs = HashMap<String, Vec<(u64, Sender<Out>)>>;

pub(crate) struct WireState {
    /// Who listens on each channel: (connection id, its outbox).
    subs: Mutex<ChannelSubs>,
    /// Each channel's publication offset.
    offsets: Mutex<HashMap<String, u64>>,
    next_conn: AtomicU64,
}

impl WireState {
    pub(crate) fn new() -> Self {
        Self {
            subs: Mutex::new("ugs.wire.subs", Default::default()),
            offsets: Mutex::new("ugs.wire.offsets", Default::default()),
            next_conn: AtomicU64::new(1),
        }
    }

    pub(crate) fn next_conn(&self) -> u64 {
        self.next_conn.fetch_add(1, Ordering::Relaxed)
    }

    pub(crate) fn publish(&self, channel: &str, payload: &str) {
        let offset = {
            let mut o = super::lock_sdk(&self.offsets, "ugs.wire.offsets");
            if !o.contains_key(channel) && o.len() >= MAX_OFFSETS {
                o.clear();
            }
            let n = o.entry(channel.to_string()).or_insert(0);
            *n += 1;
            *n
        };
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
        let subs = super::lock_sdk(&self.subs, "ugs.wire.subs");
        let n = subs.get(channel).map(|v| v.len()).unwrap_or(0);
        for (_, tx) in subs.get(channel).into_iter().flatten() {
            let _ = tx.send(Out::Text(msg.clone()));
        }
        crate::log::throttled_key(("ugs wire", &channel), 5, |c| {
            log!("ugs wire: lobby event on {channel} to {n} subscriber(s) n={c}")
        });
    }

    pub(crate) fn kick(&self, channel: &str) {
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
        if let Some(subs) = super::lock_sdk(&self.subs, "ugs.wire.subs").remove(channel) {
            for (_, tx) in subs {
                let _ = tx.send(Out::Text(msg.clone()));
            }
        }
        super::lock_sdk(&self.offsets, "ugs.wire.offsets").remove(channel);
    }

    pub(crate) fn forget(&self, channel: &str) {
        super::lock_sdk(&self.offsets, "ugs.wire.offsets").remove(channel);
    }

    pub(crate) fn subscribe(&self, channel: &str, conn: u64, tx: &Sender<Out>) {
        let mut s = super::lock_sdk(&self.subs, "ugs.wire.subs");
        let list = s.entry(channel.to_string()).or_default();
        if !list.iter().any(|(c, _)| *c == conn) {
            list.push((conn, tx.clone()));
        }
        log!("ugs wire: subscribed to {channel}");
    }

    pub(crate) fn unsubscribe(&self, channel: Option<&str>, conn: u64) {
        let mut s = super::lock_sdk(&self.subs, "ugs.wire.subs");
        for (ch, list) in s.iter_mut() {
            if channel.is_none_or(|c| c == ch) {
                list.retain(|(c, _)| *c != conn);
            }
        }
        s.retain(|_, l| !l.is_empty());
    }

    pub(crate) fn offset_of(&self, channel: &str) -> u64 {
        super::lock_sdk(&self.offsets, "ugs.wire.offsets")
            .get(channel)
            .copied()
            .unwrap_or(0)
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

fn subscribe(channel: &str, conn: u64, tx: &Sender<Out>) {
    super::state().wire.subscribe(channel, conn, tx);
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
fn commands(text: &str, conn: u64, tx: &Sender<Out>) -> Vec<String> {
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
                for (ch, _) in requested {
                    subscribe(ch, conn, tx);
                    subs.push((ch.clone(), subscribe_result(ch)));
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
                .unwrap_or_default()
                .to_string();
            subscribe(&ch, conn, tx);
            Json::obj(vec![("id", id), ("subscribe", subscribe_result(&ch))])
        } else if !cmd.get("unsubscribe").is_null() {
            let ch = cmd
                .get("unsubscribe")
                .get("channel")
                .as_str()
                .unwrap_or_default()
                .to_string();
            unsubscribe(Some(&ch), conn);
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

/// Whether what a socket holds has outgrown any message it may send: the frames of the
/// message so far plus what is waiting to be read as a frame (a header is at most 14).
fn too_big(message: usize, pending: usize) -> bool {
    message > MESSAGE_MAX || pending > MESSAGE_MAX + 14
}

/// Adds a frame's payload to the message it continues, unless that takes the message
/// past MESSAGE_MAX.
fn append_frame(message: &mut Vec<u8>, payload: &[u8]) -> bool {
    if message.len().saturating_add(payload.len()) > MESSAGE_MAX {
        return false;
    }
    message.extend_from_slice(payload);
    true
}

/// Runs one WebSocket on an upgraded HTTPS connection until it closes.
pub fn serve<S: Read + Write>(mut tls: S, req: &Request, mut pending: Vec<u8>) {
    let Some(key) = req.header("Sec-WebSocket-Key").map(str::to_string) else {
        let _ = tls.write_all(
            b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
        return;
    };
    let head = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
        accept_key(&key)
    );
    if tls.write_all(head.as_bytes()).is_err() {
        return;
    }
    let conn = super::state().wire.next_conn();
    log!("ugs wire: socket {conn} open");
    let (tx, rx): (Sender<Out>, Receiver<Out>) = mpsc::channel();
    let mut message: Vec<u8> = Vec::new();
    let mut in_frag = false;
    let mut chunk = [0u8; 16384];
    let result: io::Result<()> = (|| loop {
        loop {
            match rx.try_recv() {
                Ok(Out::Text(t)) => tls.write_all(&frame(OP_TEXT, t.as_bytes()))?,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Ok(()),
            }
        }
        while let Some((fin, opcode, payload, used)) = parse_frame(&pending) {
            pending.drain(..used);
            match opcode {
                // A continuation (0), text or binary frame.
                0 | OP_TEXT | OP_BINARY => {
                    if opcode == 0 && !in_frag {
                        let _ = tls.write_all(&frame(OP_CLOSE, &1002u16.to_be_bytes()));
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "orphan continuation frame",
                        ));
                    }
                    if !append_frame(&mut message, &payload) {
                        let _ = tls.write_all(&frame(OP_CLOSE, &1009u16.to_be_bytes()));
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!("a message over {MESSAGE_MAX} bytes"),
                        ));
                    }
                    if fin {
                        in_frag = false;
                        let text = String::from_utf8_lossy(&message).to_string();
                        message.clear();
                        for r in commands(&text, conn, &tx) {
                            tls.write_all(&frame(OP_TEXT, r.as_bytes()))?;
                        }
                    } else {
                        in_frag = true;
                    }
                }
                OP_CLOSE => {
                    let _ = tls.write_all(&frame(OP_CLOSE, &payload[..payload.len().min(2)]));
                    return Ok(());
                }
                OP_PING => tls.write_all(&frame(OP_PONG, &payload))?,
                _ => {}
            }
        }
        if too_big(message.len(), pending.len()) {
            let _ = tls.write_all(&frame(OP_CLOSE, &1009u16.to_be_bytes()));
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("a message over {MESSAGE_MAX} bytes"),
            ));
        }
        match tls.read(&mut chunk) {
            Ok(0) => return Ok(()),
            Ok(n) => pending.extend_from_slice(&chunk[..n]),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) => {}
            Err(e) => return Err(e),
        }
    })();
    unsubscribe(None, conn);
    match result {
        Ok(()) => log!("ugs wire: socket {conn} closed"),
        Err(e) => log!("ugs wire: socket {conn} ended: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_socket_takes_no_message_past_the_limit() {
        assert!(!too_big(MESSAGE_MAX, MESSAGE_MAX + 14));
        assert!(
            too_big(MESSAGE_MAX + 1, 0),
            "frames of one message together"
        );
        assert!(too_big(0, MESSAGE_MAX + 15), "one frame still arriving");
    }

    #[test]
    fn centrifuge_commands_get_replies_and_subscriptions() {
        let (tx, rx) = mpsc::channel();
        let batch = concat!(
            r#"{"id":1,"connect":{"token":"t","subs":{"lobby:pre":{"channel":"lobby:pre"}}},"subscribe":null,"unsubscribe":null,"ping":null}"#,
            "\n",
            r#"{"id":2,"connect":null,"subscribe":{"channel":"lobby:L","token":"peerparty","recover":false,"offset":0,"epoch":null},"unsubscribe":null,"ping":null}"#,
            "\n{}\n",
            r#"{"id":3,"ping":{}}"#
        );
        let replies: Vec<Json> = commands(batch, 77, &tx)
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
    fn kick_and_forget_clear_channel_offsets_and_publish_caps_map() {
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

        for i in 0..=MAX_OFFSETS + 4 {
            ws.publish(&format!("lobby:cap-{i}"), "{}");
        }
        let len = super::super::lock_sdk(&ws.offsets, "ugs.wire.offsets").len();
        assert!(len <= MAX_OFFSETS, "offsets len {len} exceeded cap");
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
}
