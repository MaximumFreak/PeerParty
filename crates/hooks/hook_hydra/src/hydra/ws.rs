//! WB Games Hydra Realtime WebSocket gateway and background `Front::Hydra` LAN pump.
//!
//! Wire handshake:
//! 1. Client connects via WebSocket and sends a binary handshake frame carrying its
//!    UTF-8 session token (`u16 BE` length at offset `0x13..0x15`, bytes at `0x15..`).
//! 2. Server replies immediately with the fixed server ID frame
//!    `[0x09, 0x01, 0x00, 0x24, ..b"954e7760-539b-436c-a57d-b5623f67a74d"]`
//!    followed by an initial keepalive ping `[0x0C]`.
//! 3. Server sends `[0x0C]` every 20 seconds (client responds `[0x0A]`; client disconnects
//!    if silent for 64 seconds).
//! 4. Server push notifications are binary frames encoded via `codec::encode_ws_push`
//!    (`0x06` + `u16 BE len` + Hydra binary map).

use std::cell::Cell;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::time::Duration;

use peerparty_core::{Event, Lan, Lobby};

use crate::https::Request;
use crate::net::Front;
use crate::util::baas::SearchHub;
use crate::util::ws::{
    FrameAction, KeepaliveConfig, OP_BINARY, frame, handshake_response, serve_frames_with_keepalive,
};

use super::codec;
use super::ws_hub;
pub use super::ws_hub::push_notification;

const POLL: Duration = Duration::from_millis(25);
const PUMP_POLL: Duration = Duration::from_millis(25);
/// Maximum packets drained per `receive_batch_where_channel` call.
const PACKET_BATCH_LIMIT: usize = 256;
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(20);
const MAX_SILENCE: Duration = Duration::from_secs(64);
const OUT_QUEUE_CAP: usize = 256;
const MAX_FRAME_BYTES: usize = 1 << 20;

/// Fixed Hydra Realtime server identification frame sent upon handshake.
const SERVER_ID_FRAME: &[u8] = b"\x09\x01\x00\x24954e7760-539b-436c-a57d-b5623f67a74d";
/// Hydra Realtime application-level keepalive ping (`0x0C`).
const KEEPALIVE_PING: &[u8] = &[0x0C];

fn searches() -> &'static SearchHub {
    static HUB: OnceLock<SearchHub> = OnceLock::new();
    HUB.get_or_init(|| SearchHub::new("hydra.ws.search"))
}

fn next_conn_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Runs a bounded LAN lobby search on `Front::Hydra` and waits up to `timeout` for results.
pub fn search_lobbies(lan: &Lan, query: peerparty_core::Query, timeout: Duration) -> Vec<Lobby> {
    ensure_pump_started();
    let ticket = lan.search(query);
    let waiter = searches().register(ticket);
    waiter.recv_timeout(timeout).unwrap_or_default()
}

/// Starts the background `Front::Hydra` LAN event pump once.
pub fn ensure_pump_started() {
    static PUMP: OnceLock<()> = OnceLock::new();
    PUMP.get_or_init(|| {
        if let Err(err) = std::thread::Builder::new()
            .name("hydra-lan-pump".into())
            .spawn(pump_loop)
        {
            crate::log!("hydra: failed to spawn hydra-lan-pump thread: {err}");
        }
    });
}

fn is_invite_socket(socket: &str) -> bool {
    socket == super::INVITE_SOCK
}

fn drain_batches<T>(
    batch: &mut Vec<T>,
    mut recv: impl FnMut(&mut Vec<T>) -> usize,
    mut on_item: impl FnMut(T),
) -> bool {
    let mut had_work = false;
    loop {
        batch.clear();
        if recv(batch) == 0 {
            break;
        }
        had_work = true;
        for item in batch.drain(..) {
            on_item(item);
        }
    }
    had_work
}

fn pump_loop() {
    crate::net::subscribe(Front::Hydra);
    let mut batch = Vec::new();
    loop {
        let mut had_work = false;
        if let Some(lan) = crate::net::lan_if_started() {
            for ev in crate::net::take(Front::Hydra) {
                had_work = true;
                handle_lan_event(lan, ev);
            }
            if drain_batches(
                &mut batch,
                |out| {
                    lan.receive_batch_where_channel(
                        PACKET_BATCH_LIMIT,
                        |_, s| is_invite_socket(s),
                        out,
                    )
                },
                |pkt| ws_hub::dispatch_invite_packet(pkt.peer, &pkt.data),
            ) {
                had_work = true;
            }
        }
        if !had_work {
            crate::net::wait_events(Front::Hydra, PUMP_POLL);
        }
    }
}

fn handle_lan_event(lan: &Lan, ev: Event) {
    match ev {
        Event::ChanRequest { peer, socket } => {
            if socket == super::INVITE_SOCK {
                lan.accept(peer, &socket);
            }
        }
        Event::SearchDone { search, results } => {
            searches().complete(search, results);
        }
        Event::LobbyUpdated { lobby: lobby_id } => {
            if let Some(l) = lan.lobby(&lobby_id) {
                ws_hub::dispatch_lobby_updated(&l);
            }
        }
        Event::PeerJoined(_) | Event::PeerLeft(_) => {}
        _ => {}
    }
}

fn run_ws_loop<S: Read + Write>(
    mut stream: S,
    req: &Request,
    buf: Vec<u8>,
    set_timeout: impl Fn(&S, Option<Duration>),
) {
    ensure_pump_started();
    let Some(resp) = handshake_response(req, true) else {
        return;
    };
    if stream.write_all(resp.as_bytes()).is_err() || stream.flush().is_err() {
        return;
    }
    set_timeout(&stream, Some(POLL));

    let (tx, rx): (SyncSender<Vec<u8>>, Receiver<Vec<u8>>) = mpsc::sync_channel(OUT_QUEUE_CAP);
    let conn_id = next_conn_id();
    ws_hub::register_socket(conn_id, tx);

    let id_sent = Cell::new(false);
    let keepalive = KeepaliveConfig {
        interval: KEEPALIVE_INTERVAL,
        max_silence: Some(MAX_SILENCE),
    };
    serve_frames_with_keepalive(
        &mut stream,
        buf,
        &rx,
        MAX_FRAME_BYTES,
        Some(keepalive),
        |s, payload| s.write_all(&frame(OP_BINARY, &payload)).is_ok() && s.flush().is_ok(),
        |s, op, data| {
            if op == OP_BINARY {
                if !id_sent.get() {
                    let _tok = codec::decode_ws_handshake_token(data);
                    crate::log!("hydra ws: handshake frame ({}B)", data.len());
                    if s.write_all(&frame(OP_BINARY, SERVER_ID_FRAME)).is_err()
                        || s.write_all(&frame(OP_BINARY, KEEPALIVE_PING)).is_err()
                        || s.flush().is_err()
                    {
                        return FrameAction::Stop;
                    }
                    id_sent.set(true);
                } else {
                    let tag = data.first().copied().unwrap_or(0);
                    if tag != 0x0A {
                        crate::log!(
                            "hydra ws: post-handshake binary frame tag=0x{tag:02x} ({}B)",
                            data.len()
                        );
                    }
                }
            }
            FrameAction::Continue
        },
        |s| {
            if !id_sent.get() {
                return FrameAction::Continue;
            }
            if s.write_all(&frame(OP_BINARY, KEEPALIVE_PING)).is_err() || s.flush().is_err() {
                FrameAction::Stop
            } else {
                FrameAction::Continue
            }
        },
    );

    ws_hub::remove_socket(conn_id);
}

/// Upgrades a stream to a Hydra Realtime WebSocket connection.
pub fn serve_stream<S: Read + Write>(
    stream: S,
    req: &Request,
    pending: Vec<u8>,
    set_timeout: impl Fn(&S, Option<Duration>),
) {
    run_ws_loop(stream, req, pending, set_timeout);
}

/// Upgrades a cleartext HTTP request to a Hydra Realtime WebSocket connection.
pub fn serve_plain(conn: TcpStream, req: &Request, pending: Vec<u8>) {
    run_ws_loop(conn, req, pending, |s, d| {
        let _ = s.set_read_timeout(d);
    });
}

#[cfg(test)]
mod tests {
    use std::io;

    use super::*;
    use crate::util::ws::{OP_CLOSE, OP_TEXT, parse_frame};

    struct Duplex {
        rx: io::Cursor<Vec<u8>>,
        tx: Vec<u8>,
        flushes: usize,
    }

    impl Read for Duplex {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.rx.read(buf)
        }
    }

    impl Write for Duplex {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.tx.extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            self.flushes += 1;
            Ok(())
        }
    }

    fn ws_req() -> Request {
        Request {
            method: "GET".into(),
            path: "/realtime".into(),
            headers: vec![(
                "Sec-WebSocket-Key".into(),
                "dGhlIHNhbXBsZSBub25jZQ==".into(),
            )],
            body: Vec::new(),
        }
    }

    #[test]
    fn orphan_continuation_closes_with_1002_and_flushes() {
        let mut sock = Duplex {
            rx: io::Cursor::new(Vec::new()),
            tx: Vec::new(),
            flushes: 0,
        };
        let orphan = frame(0, b"stray");
        run_ws_loop(&mut sock, &ws_req(), orphan, |_, _| {});
        assert!(sock.flushes >= 2);
        let head_end = crate::util::http::find(&sock.tx, b"\r\n\r\n").expect("http head") + 4;
        let (fin, op, payload, _) = parse_frame(&sock.tx[head_end..]).expect("close");
        assert!(fin);
        assert_eq!(op, OP_CLOSE);
        assert_eq!(payload, 1002u16.to_be_bytes());
    }

    #[test]
    fn fragmented_handshake_binary_frame_sends_server_id_and_ping() {
        let mut pending = vec![0x02, 2, 0x01, 0x02]; // FIN=0, OP_BINARY
        pending.extend_from_slice(&[0x80, 2, 0x03, 0x04]); // FIN=1, OP_CONT
        let mut sock = Duplex {
            rx: io::Cursor::new(Vec::new()),
            tx: Vec::new(),
            flushes: 0,
        };
        run_ws_loop(&mut sock, &ws_req(), pending, |_, _| {});
        assert!(sock.flushes >= 2);
        let head_end = crate::util::http::find(&sock.tx, b"\r\n\r\n").expect("http head") + 4;
        let (fin1, op1, p1, n1) = parse_frame(&sock.tx[head_end..]).expect("server id");
        assert!(fin1);
        assert_eq!(op1, OP_BINARY);
        assert_eq!(p1, SERVER_ID_FRAME);
        let (fin2, op2, p2, _) = parse_frame(&sock.tx[head_end + n1..]).expect("keepalive");
        assert!(fin2);
        assert_eq!(op2, OP_BINARY);
        assert_eq!(p2, KEEPALIVE_PING);
    }

    #[test]
    fn interleaved_data_frame_closes_with_1002_and_flushes() {
        let mut pending = vec![0x02, 2, 0x01, 0x02]; // FIN=0, OP_BINARY
        pending.extend_from_slice(&frame(OP_TEXT, b"interleaved"));
        let mut sock = Duplex {
            rx: io::Cursor::new(Vec::new()),
            tx: Vec::new(),
            flushes: 0,
        };
        run_ws_loop(&mut sock, &ws_req(), pending, |_, _| {});
        assert!(sock.flushes >= 2);
        let head_end = crate::util::http::find(&sock.tx, b"\r\n\r\n").expect("http head") + 4;
        let (fin, op, payload, _) = parse_frame(&sock.tx[head_end..]).expect("close");
        assert!(fin);
        assert_eq!(op, OP_CLOSE);
        assert_eq!(payload, 1002u16.to_be_bytes());
    }

    #[test]
    fn drain_batches_clears_and_drains_multiple_batches() {
        let mut pending = vec![10u8, 20, 30];
        let mut batch = Vec::new();
        let mut seen = Vec::new();
        let had_work = drain_batches(
            &mut batch,
            |out| {
                if let Some(first) = pending.first().copied() {
                    out.push(first);
                    pending.remove(0);
                    1
                } else {
                    0
                }
            },
            |item| seen.push(item),
        );
        assert!(had_work);
        assert_eq!(seen, vec![10, 20, 30]);
        assert!(batch.is_empty());

        let had_more = drain_batches(&mut batch, |_| 0, |item| seen.push(item));
        assert!(!had_more);
        assert!(is_invite_socket(super::super::INVITE_SOCK));
        assert!(!is_invite_socket("hydra:other"));
    }
}
