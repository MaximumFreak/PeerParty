//! Normcore Matcher WebSocket gateway (`wss://<host>/...`) and background
//! `Front::Normcore` LAN event/packet pump.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

use peerparty_core::sync::traced::Mutex;
use peerparty_core::{Event, Lan, Lobby};

use crate::https::Request;
use crate::https::tls::TlsStream;
use crate::net::Front;
use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::ws::{
    OP_BINARY, OP_CLOSE, OP_PING, OP_PONG, OP_TEXT, accept_key, frame, parse_frame,
};

use super::matcher::handle_matcher_message;
use super::{AUDIO_SOCK, DATA_SOCK, SIG_SOCK};

const POLL: Duration = Duration::from_millis(25);
const PUMP_POLL: Duration = Duration::from_millis(20);
const MESSAGE_MAX: usize = 1 << 20;
const MAX_SOCKETS: usize = 32;
const MAX_PENDING_SEARCHES: usize = 128;
const MAX_EARLY_SEARCHES: usize = 32;
const EARLY_SEARCH_TTL: Duration = Duration::from_secs(5);

#[derive(Default)]
struct WsState {
    sockets: HashMap<u64, Sender<String>>,
    search_waiters: HashMap<u64, Sender<Vec<Lobby>>>,
    early_searches: HashMap<u64, (Instant, Vec<Lobby>)>,
}

fn state() -> &'static Mutex<WsState> {
    static STATE: OnceLock<Mutex<WsState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("normcore.ws", WsState::default()))
}

fn next_conn_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Broadcasts a text frame to all active Normcore Matcher WebSocket connections.
pub fn broadcast(text: &str) {
    let senders: Vec<Sender<String>> = {
        let st = lock_ordered(state(), LockLevel::SdkState, "normcore.ws");
        st.sockets.values().cloned().collect()
    };
    for tx in senders {
        let _ = tx.send(text.to_string());
    }
}

/// RAII guard for a pending `Event::SearchDone` waiter; removes the waiter on drop.
pub struct SearchWaiter {
    search_id: u64,
    rx: Receiver<Vec<Lobby>>,
}

impl SearchWaiter {
    pub fn recv_timeout(&self, timeout: Duration) -> Result<Vec<Lobby>, mpsc::RecvTimeoutError> {
        self.rx.recv_timeout(timeout)
    }
}

impl Drop for SearchWaiter {
    fn drop(&mut self) {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "normcore.ws");
        st.search_waiters.remove(&self.search_id);
    }
}

/// Registers a bounded one-shot waiter for `Event::SearchDone` on `search_id`.
pub fn register_search_waiter(search_id: u64) -> SearchWaiter {
    let (tx, rx) = mpsc::channel();
    let early = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "normcore.ws");
        if let Some((_, found)) = st.early_searches.remove(&search_id) {
            Some(found)
        } else {
            if st.search_waiters.len() >= MAX_PENDING_SEARCHES
                && let Some(first) = st.search_waiters.keys().next().copied()
            {
                st.search_waiters.remove(&first);
            }
            st.search_waiters.insert(search_id, tx);
            None
        }
    };
    if let Some(found) = early {
        let _ = {
            let st = lock_ordered(state(), LockLevel::SdkState, "normcore.ws");
            st.search_waiters.get(&search_id).cloned()
        };
        let (done_tx, done_rx) = mpsc::channel();
        let _ = done_tx.send(found);
        return SearchWaiter {
            search_id,
            rx: done_rx,
        };
    }
    SearchWaiter { search_id, rx }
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
        if let Some(lan) = crate::net::lan_if_started() {
            for ev in crate::net::take(Front::Normcore) {
                had_work = true;
                handle_lan_event(lan, ev);
            }
            while let Some(pkt) =
                lan.receive_where(None, |s| s == SIG_SOCK || s == DATA_SOCK || s == AUDIO_SOCK)
            {
                had_work = true;
                handle_lan_packet(&pkt.socket, &pkt.data);
            }
        }
        if !had_work {
            std::thread::sleep(PUMP_POLL);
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
            let waiter = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "normcore.ws");
                if let Some(tx) = st.search_waiters.remove(&search) {
                    Some(tx)
                } else {
                    let now = Instant::now();
                    st.early_searches
                        .retain(|_, (ts, _)| now.duration_since(*ts) < EARLY_SEARCH_TTL);
                    if st.early_searches.len() < MAX_EARLY_SEARCHES {
                        st.early_searches.insert(search, (now, results.clone()));
                    }
                    None
                }
            };
            if let Some(tx) = waiter {
                let _ = tx.send(results);
            }
        }
        Event::LobbyUpdated { lobby: lobby_id } => {
            if let Some(lobby) = lan.lobby(&lobby_id)
                && lobby.namespace == super::ROOM_NS
            {
                let msg = format!(
                    r#"{{"event":"RoomUpdated","lanId":"{}"}}"#,
                    lobby.id.replace('"', "")
                );
                broadcast(&msg);
            }
        }
        _ => {}
    }
}

fn handle_lan_packet(socket: &str, data: &[u8]) {
    if socket == SIG_SOCK
        && let Ok(text) = std::str::from_utf8(data)
    {
        broadcast(text);
    }
}

/// Upgrades a TLS connection on PeerParty's local HTTPS server into a Normcore Matcher WebSocket.
pub fn serve_tls(mut tls: TlsStream, req: &Request, initial: Vec<u8>) {
    ensure_pump();

    let Some(key) = req.header("sec-websocket-key") else {
        return;
    };
    let host = req
        .header("host")
        .unwrap_or("normcore-matcher.normcore.io")
        .to_string();
    let accept = accept_key(key);
    let handshake = format!(
        "HTTP/1.1 101 Switching Protocols\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Accept: {accept}\r\n\r\n"
    );
    if tls.write_all(handshake.as_bytes()).is_err() || tls.flush().is_err() {
        return;
    }

    let conn_id = next_conn_id();
    let (tx, rx) = mpsc::channel::<String>();
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "normcore.ws");
        if st.sockets.len() >= MAX_SOCKETS
            && let Some(oldest) = st.sockets.keys().next().copied()
        {
            st.sockets.remove(&oldest);
        }
        st.sockets.insert(conn_id, tx);
    }

    let mut buf = initial;
    let mut chunk = [0u8; 4096];

    loop {
        while let Ok(msg) = rx.try_recv() {
            let out = frame(OP_TEXT, msg.as_bytes());
            if tls.write_all(&out).is_err() || tls.flush().is_err() {
                break;
            }
        }
        if let Err(TryRecvError::Disconnected) = rx.try_recv() {
            break;
        }

        if buf.len() > MESSAGE_MAX {
            break;
        }

        match tls.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e)
                if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::TimedOut =>
            {
                std::thread::sleep(POLL);
                continue;
            }
            Err(_) => break,
        }

        while let Some((_fin, opcode, payload, consumed)) = parse_frame(&buf) {
            buf.drain(..consumed);
            match opcode {
                OP_CLOSE => {
                    let close_frame = frame(OP_CLOSE, &[]);
                    let _ = tls.write_all(&close_frame);
                    let _ = tls.flush();
                    let mut st = lock_ordered(state(), LockLevel::SdkState, "normcore.ws");
                    st.sockets.remove(&conn_id);
                    return;
                }
                OP_PING => {
                    let pong = frame(OP_PONG, &payload);
                    if tls.write_all(&pong).is_err() || tls.flush().is_err() {
                        let mut st = lock_ordered(state(), LockLevel::SdkState, "normcore.ws");
                        st.sockets.remove(&conn_id);
                        return;
                    }
                }
                OP_TEXT | OP_BINARY => {
                    if let Ok(text) = std::str::from_utf8(&payload)
                        && let Some(reply) = handle_matcher_message(text, &host)
                    {
                        let out = frame(OP_TEXT, reply.as_bytes());
                        if tls.write_all(&out).is_err() || tls.flush().is_err() {
                            let mut st = lock_ordered(state(), LockLevel::SdkState, "normcore.ws");
                            st.sockets.remove(&conn_id);
                            return;
                        }
                    }
                }
                _ => {}
            }
        }
    }

    let mut st = lock_ordered(state(), LockLevel::SdkState, "normcore.ws");
    st.sockets.remove(&conn_id);
}
