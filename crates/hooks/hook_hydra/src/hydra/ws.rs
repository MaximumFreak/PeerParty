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

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

use peerparty_core::sync::traced::Mutex;
use peerparty_core::{Event, Lan, Lobby};

use crate::https::Request;
use crate::net::Front;
use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::json::Json;
use crate::util::ws::{
    OP_BINARY, OP_CLOSE, OP_PING, OP_PONG, OP_TEXT, frame, handshake_response, parse_frame,
};

use super::codec;
use super::lobby;

const POLL: Duration = Duration::from_millis(25);
const PUMP_POLL: Duration = Duration::from_millis(25);
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(20);
const MAX_SOCKETS: usize = 32;
const MAX_PENDING_SEARCHES: usize = 64;
const MAX_FRAME_BYTES: usize = 1 << 20;

/// Fixed Hydra Realtime server identification frame sent upon handshake.
const SERVER_ID_FRAME: &[u8] = b"\x09\x01\x00\x24954e7760-539b-436c-a57d-b5623f67a74d";
/// Hydra Realtime application-level keepalive ping (`0x0C`).
const KEEPALIVE_PING: &[u8] = &[0x0C];

#[derive(Default)]
struct WsState {
    sockets: HashMap<u64, Sender<Vec<u8>>>,
    search_waiters: HashMap<u64, Sender<Vec<Lobby>>>,
}

fn state() -> &'static Mutex<WsState> {
    static STATE: OnceLock<Mutex<WsState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("hydra.ws", WsState::default()))
}

fn next_conn_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Broadcasts a Hydra JSON notification (encoded as `0x06`-framed Hydra binary) to all
/// connected local Realtime WebSocket clients.
pub fn push_notification(val: &Json) {
    let Some(bytes) = codec::encode_ws_push(val) else {
        return;
    };
    let mut dead = Vec::new();
    {
        let st = lock_ordered(state(), LockLevel::SdkState, "hydra.ws");
        for (&id, tx) in &st.sockets {
            if tx.send(bytes.clone()).is_err() {
                dead.push(id);
            }
        }
    }
    if !dead.is_empty() {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "hydra.ws");
        for id in dead {
            st.sockets.remove(&id);
        }
    }
}

/// Runs a bounded LAN lobby search on `Front::Hydra` and waits up to `timeout` for results.
pub fn search_lobbies(lan: &Lan, query: peerparty_core::Query, timeout: Duration) -> Vec<Lobby> {
    ensure_pump_started();
    {
        let st = lock_ordered(state(), LockLevel::SdkState, "hydra.ws");
        if st.search_waiters.len() >= MAX_PENDING_SEARCHES {
            return Vec::new();
        }
    }
    let (tx, rx) = mpsc::channel();
    let ticket = lan.search(query);
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "hydra.ws");
        if st.search_waiters.len() >= MAX_PENDING_SEARCHES {
            return Vec::new();
        }
        st.search_waiters.insert(ticket, tx);
    }
    let found = rx.recv_timeout(timeout).unwrap_or_default();
    lock_ordered(state(), LockLevel::SdkState, "hydra.ws")
        .search_waiters
        .remove(&ticket);
    found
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

fn pump_loop() {
    crate::net::subscribe(Front::Hydra);
    loop {
        let mut had_work = false;
        if let Some(lan) = crate::net::lan_if_started() {
            for ev in crate::net::take(Front::Hydra) {
                had_work = true;
                handle_lan_event(lan, ev);
            }
            while let Some(pkt) = lan.receive_where(None, |s| s == super::INVITE_SOCK) {
                had_work = true;
                lobby::on_invite_packet(pkt.peer, &pkt.data);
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
            let waiter = lock_ordered(state(), LockLevel::SdkState, "hydra.ws")
                .search_waiters
                .remove(&search);
            if let Some(tx) = waiter {
                let _ = tx.send(results);
            }
        }
        Event::LobbyUpdated { lobby: lobby_id } => {
            if let Some(l) = lan.lobby(&lobby_id) {
                lobby::on_lan_lobby_updated(&l);
            }
        }
        Event::PeerJoined(_) | Event::PeerLeft(_) => {}
        _ => {}
    }
}

fn send_close<S: Write>(stream: &mut S, code: Option<u16>) {
    let payload = code.map(u16::to_be_bytes);
    let bytes: &[u8] = payload.as_ref().map_or(&[], <[u8; 2]>::as_slice);
    let _ = stream.write_all(&frame(OP_CLOSE, bytes));
    let _ = stream.flush();
}

fn run_ws_loop<S: Read + Write>(
    mut stream: S,
    req: &Request,
    mut buf: Vec<u8>,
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

    let (tx, rx): (Sender<Vec<u8>>, Receiver<Vec<u8>>) = mpsc::channel();
    let conn_id = next_conn_id();
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "hydra.ws");
        if st.sockets.len() >= MAX_SOCKETS
            && let Some(oldest) = st.sockets.keys().copied().min()
        {
            st.sockets.remove(&oldest);
        }
        st.sockets.insert(conn_id, tx);
    }

    let mut id_sent = false;
    let mut last_ping = Instant::now();
    let mut frag_op: u8 = 0;
    let mut frag_buf: Vec<u8> = Vec::new();
    let mut tmp = [0u8; 4096];

    loop {
        // Drain queued server push notifications.
        let mut wrote = false;
        loop {
            match rx.try_recv() {
                Ok(payload) => {
                    if stream.write_all(&frame(OP_BINARY, &payload)).is_err() {
                        cleanup_socket(conn_id);
                        return;
                    }
                    wrote = true;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    cleanup_socket(conn_id);
                    return;
                }
            }
        }
        if wrote && stream.flush().is_err() {
            cleanup_socket(conn_id);
            return;
        }

        // Periodic Hydra keepalive ping every 20 seconds.
        if id_sent && last_ping.elapsed() >= KEEPALIVE_INTERVAL {
            if stream.write_all(&frame(OP_BINARY, KEEPALIVE_PING)).is_err()
                || stream.flush().is_err()
            {
                cleanup_socket(conn_id);
                return;
            }
            last_ping = Instant::now();
        }

        while let Some((fin, op, payload, consumed)) = parse_frame(&buf) {
            buf.drain(..consumed);
            match op {
                OP_CLOSE => {
                    send_close(&mut stream, None);
                    cleanup_socket(conn_id);
                    return;
                }
                OP_PING => {
                    if stream.write_all(&frame(OP_PONG, &payload)).is_err()
                        || stream.flush().is_err()
                    {
                        cleanup_socket(conn_id);
                        return;
                    }
                }
                OP_PONG => {}
                0 | OP_TEXT | OP_BINARY => {
                    if (op == 0 && frag_op == 0) || (op != 0 && frag_op != 0) {
                        send_close(&mut stream, Some(1002));
                        cleanup_socket(conn_id);
                        return;
                    }
                    let effective_op = if op == 0 { frag_op } else { op };
                    if op != 0 {
                        frag_op = op;
                        frag_buf.clear();
                    }
                    if frag_buf.len().saturating_add(payload.len()) > MAX_FRAME_BYTES {
                        send_close(&mut stream, Some(1009));
                        cleanup_socket(conn_id);
                        return;
                    }
                    frag_buf.extend_from_slice(&payload);
                    if fin {
                        if effective_op == OP_BINARY {
                            if !id_sent {
                                let _tok = codec::decode_ws_handshake_token(&frag_buf);
                                crate::log!("hydra ws: handshake frame ({}B)", frag_buf.len());
                                if stream
                                    .write_all(&frame(OP_BINARY, SERVER_ID_FRAME))
                                    .is_err()
                                    || stream.write_all(&frame(OP_BINARY, KEEPALIVE_PING)).is_err()
                                    || stream.flush().is_err()
                                {
                                    cleanup_socket(conn_id);
                                    return;
                                }
                                id_sent = true;
                                last_ping = Instant::now();
                            } else {
                                let tag = frag_buf.first().copied().unwrap_or(0);
                                if tag != 0x0A {
                                    crate::log!(
                                        "hydra ws: post-handshake binary frame tag=0x{tag:02x} ({}B)",
                                        frag_buf.len()
                                    );
                                }
                            }
                        }
                        frag_buf.clear();
                        frag_op = 0;
                    }
                }
                _ => {}
            }
        }

        match stream.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => {
                if buf.len().saturating_add(n) > MAX_FRAME_BYTES {
                    send_close(&mut stream, Some(1009));
                    cleanup_socket(conn_id);
                    return;
                }
                buf.extend_from_slice(&tmp[..n]);
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) => {}
            Err(_) => break,
        }
    }

    cleanup_socket(conn_id);
}

fn cleanup_socket(conn_id: u64) {
    lock_ordered(state(), LockLevel::SdkState, "hydra.ws")
        .sockets
        .remove(&conn_id);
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
    use super::*;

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
}
