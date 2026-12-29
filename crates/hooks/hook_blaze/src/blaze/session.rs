//! EA Blaze Fire2 RPC connection handler and PeerParty LAN bridge.
//!
//! Handles both the Redirector (`0x0005`) and Main Blaze server components
//! (`0x0009` Util, `0x0001` Authentication, `0x7802` UserSessions, `0x0004`
//! GameManager, `0x000F` Messaging, `0x0019` Association) over TLS or cleartext
//! TCP, bridged onto PeerParty's LAN engine (`NS = "blaze.game"`, `MSG_SOCK = "blaze:msg"`).

use std::io::{self, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use peerparty_core::{Event, Lan, MemberStatus, PeerId};

use crate::net::Front;

use super::MSG_SOCK;
use super::frame::{FireFrame, MsgType};
use super::tdf::{TdfTag, TdfValue, TdfWriter, decode_fields};

mod builders;
mod components;
mod game_manager;
mod state;

#[cfg(test)]
use super::NS;
#[cfg(test)]
use peerparty_core::{JoinResult, Lobby};
#[cfg(test)]
pub(super) use state::BlazeHub;
#[cfg(test)]
use state::{BoundedResults, CMD_UTIL_PING, MAX_PENDING_RESULTS, STALE_RESULT_AGE};
pub use state::{
    COMP_ASSOCIATION, COMP_AUTH, COMP_GAMEMANAGER, COMP_MESSAGING, COMP_REDIRECTOR,
    COMP_USERSESSIONS, COMP_UTIL, blaze_id, game_id_from_lobby,
};
use state::{
    NEXT_MSG_ID, NOTIFY_GM_GAME_REMOVED, NOTIFY_GM_PLAYER_JOIN_COMPLETED, NOTIFY_GM_PLAYER_JOINING,
    NOTIFY_GM_PLAYER_REMOVED, NOTIFY_GM_PLAYER_STATE_CHANGE, NOTIFY_MSG_MESSAGE,
    NOTIFY_US_USER_ADDED, NOTIFY_US_USER_REMOVED, PLAYER_STATE_ACTIVE_CONNECTED, hub,
    peer_net_info,
};
#[cfg(test)]
use std::time::Instant;

use builders::{
    build_notify_message, build_notify_player_join_completed, build_notify_player_joining,
    build_notify_player_state_change, build_user_added,
};

use components::{
    handle_association, handle_auth, handle_messaging, handle_redirector, handle_user_sessions,
    handle_util,
};
use game_manager::handle_game_manager;

const POLL_TIMEOUT: Duration = Duration::from_millis(25);
const PUMP_POLL: Duration = Duration::from_millis(25);
const MAX_CACHED_MESSAGES: usize = 256;
const CLIENT_QUEUE_CAP: usize = 128;

static NEXT_CONN_ID: AtomicU64 = AtomicU64::new(1);

/// Ensures the background LAN event & P2P messaging pump is running once.
pub fn ensure_pump() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        let builder = std::thread::Builder::new().name("peerparty-blaze-pump".into());
        if let Err(e) = builder.spawn(pump_loop) {
            crate::log!("blaze pump thread spawn failed: {e}");
        }
    });
}

fn pump_loop() {
    crate::net::subscribe(Front::Blaze);
    loop {
        let mut had_work = false;
        if let Some(lan) = crate::net::lan_if_started() {
            for ev in crate::net::take(Front::Blaze) {
                had_work = true;
                handle_lan_event(lan, ev);
            }
            while let Some(pkt) = lan.receive_where(None, |s| s == MSG_SOCK) {
                const MAX_MSG_BYTES: usize = 64 * 1024;
                had_work = true;
                if pkt.data.len() > MAX_MSG_BYTES
                    || !lan.peers().iter().any(|(p, _)| *p == pkt.peer)
                {
                    continue;
                }
                let text = String::from_utf8_lossy(&pkt.data).into_owned();
                let from_uid = blaze_id(pkt.peer);
                let msg_id = NEXT_MSG_ID.fetch_add(1, Ordering::Relaxed) as i64;
                {
                    let mut q = hub().messages.lock();
                    if q.len() >= MAX_CACHED_MESSAGES {
                        q.pop_front();
                    }
                    q.push_back((msg_id, from_uid, text.clone()));
                }
                let payload = build_notify_message(msg_id, from_uid, blaze_id(lan.me()), &text);
                hub().broadcast(FireFrame::notify(
                    COMP_MESSAGING,
                    NOTIFY_MSG_MESSAGE,
                    payload,
                ));
            }
        }
        if !had_work {
            crate::net::wait_events(Front::Blaze, PUMP_POLL);
        }
    }
}

fn handle_lan_event(lan: &Lan, ev: Event) {
    match ev {
        Event::PeerJoined(peer) => {
            let name = lan.peer_name(peer).unwrap_or_else(|| "Player".into());
            let payload = build_user_added(peer, &name, peer_net_info(lan, peer));
            hub().broadcast(FireFrame::notify(
                COMP_USERSESSIONS,
                NOTIFY_US_USER_ADDED,
                payload,
            ));
        }
        Event::PeerLeft(peer) => {
            let mut w = TdfWriter::new();
            w.int("BUID", blaze_id(peer));
            hub().broadcast(FireFrame::notify(
                COMP_USERSESSIONS,
                NOTIFY_US_USER_REMOVED,
                w.into_bytes(),
            ));
        }
        Event::SearchDone { search, results } => {
            hub().searches.complete(search, results);
        }
        Event::JoinDone { lobby, result } => {
            if !lobby.starts_with("blaze-") {
                return;
            }
            hub().complete_join(lobby, result);
        }
        Event::MemberStatus {
            lobby,
            member,
            status,
        } => {
            if lobby.starts_with("blaze-") && matches!(status, MemberStatus::Joined) {
                hub().notify_join_waiters();
            }
            let gid = game_id_from_lobby(&lobby);
            if !hub().games.lock().contains_key(&gid) {
                return;
            }
            let uid = blaze_id(member);
            match status {
                MemberStatus::Joined => {
                    if member == lan.me() {
                        return;
                    }
                    let name = lan.peer_name(member).unwrap_or_else(|| "Player".into());
                    let net = peer_net_info(lan, member);
                    let slot = lan
                        .lobby(&lobby)
                        .and_then(|l| {
                            let host_uid = hub().games.lock().get(&gid).map(|g| g.host_uid);
                            let mut ids: Vec<PeerId> = l.members.iter().map(|m| m.id).collect();
                            if !ids.contains(&member) {
                                ids.push(member);
                            }
                            if let Some(huid) = host_uid
                                && let Some(pos) = ids.iter().position(|&id| blaze_id(id) == huid)
                                && pos != 0
                            {
                                ids.swap(0, pos);
                            }
                            ids.iter().position(|&id| id == member).map(|i| i as i64)
                        })
                        .unwrap_or(1);
                    let joining = build_notify_player_joining(gid, uid, &name, slot, &net);
                    hub().broadcast(FireFrame::notify(
                        COMP_GAMEMANAGER,
                        NOTIFY_GM_PLAYER_JOINING,
                        joining,
                    ));
                    // Blaze requires NotifyGamePlayerStateChange (0x0074) BEFORE NotifyPlayerJoinCompleted (0x001E).
                    let state_change =
                        build_notify_player_state_change(gid, uid, PLAYER_STATE_ACTIVE_CONNECTED);
                    hub().broadcast(FireFrame::notify(
                        COMP_GAMEMANAGER,
                        NOTIFY_GM_PLAYER_STATE_CHANGE,
                        state_change,
                    ));
                    let completed = build_notify_player_join_completed(gid, uid);
                    hub().broadcast(FireFrame::notify(
                        COMP_GAMEMANAGER,
                        NOTIFY_GM_PLAYER_JOIN_COMPLETED,
                        completed,
                    ));
                }
                MemberStatus::Left | MemberStatus::Disconnected | MemberStatus::Kicked => {
                    let mut w = TdfWriter::new();
                    w.int("GID", gid);
                    w.int("PID", uid);
                    w.int("REAS", 6); // PLAYER_LEFT
                    hub().broadcast(FireFrame::notify(
                        COMP_GAMEMANAGER,
                        NOTIFY_GM_PLAYER_REMOVED,
                        w.into_bytes(),
                    ));
                }
                MemberStatus::Closed => {
                    hub().games.lock().remove(&gid);
                    let mut w = TdfWriter::new();
                    w.int("GID", gid);
                    w.int("REAS", 0);
                    hub().broadcast(FireFrame::notify(
                        COMP_GAMEMANAGER,
                        NOTIFY_GM_GAME_REMOVED,
                        w.into_bytes(),
                    ));
                }
                MemberStatus::Promoted => {
                    let net = peer_net_info(lan, member);
                    apply_host_promotion(gid, uid, net);
                }
            }
        }
        Event::ChanRequest { peer, socket } if socket == MSG_SOCK => {
            lan.accept(peer, MSG_SOCK);
        }
        _ => {}
    }
}

fn apply_host_promotion(gid: i64, new_host_uid: i64, new_host_net: state::NetInfo) -> bool {
    let mut games = hub().games.lock();
    if let Some(game) = games.get_mut(&gid) {
        game.host_uid = new_host_uid;
        game.host_net = new_host_net;
        true
    } else {
        false
    }
}

/// Auto-detects TLS (`0x16` ClientHello) vs cleartext TCP for a Blaze connection.
pub fn serve_auto(conn: TcpStream, is_redirector: bool, server_ip: Ipv4Addr, main_port: u16) {
    let _ = conn.set_nodelay(true);
    let _ = conn.set_read_timeout(Some(Duration::from_secs(30)));
    let mut first = [0u8; 1];
    loop {
        match conn.peek(&mut first) {
            Ok(1) if first[0] == 0x16 => {
                match crate::https::tls::accept(conn) {
                    Ok(tls) => {
                        serve_stream(tls, is_redirector, server_ip, main_port);
                    }
                    Err(e) => {
                        crate::log!("blaze tls handshake failed: {e}");
                    }
                }
                return;
            }
            Ok(1) => {
                serve_stream(conn, is_redirector, server_ip, main_port);
                return;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            _ => return,
        }
    }
}

struct BufReadWrite<S>(BufReader<S>);

impl<S: Read> BufReadWrite<S> {
    fn new(inner: S) -> Self {
        Self(BufReader::new(inner))
    }
}

impl<S: Read> Read for BufReadWrite<S> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}

impl<S: Write> Write for BufReadWrite<S> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.get_mut().write(buf)
    }

    fn write_vectored(&mut self, bufs: &[io::IoSlice<'_>]) -> io::Result<usize> {
        self.0.get_mut().write_vectored(bufs)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.get_mut().flush()
    }
}

impl<S: SetReadTimeout> SetReadTimeout for BufReadWrite<S> {
    fn set_read_timeout_opt(&self, dur: Option<Duration>) -> io::Result<()> {
        self.0.get_ref().set_read_timeout_opt(dur)
    }
}

/// Serves a single Blaze Fire2 connection (redirector or main server) over any `Read + Write` stream.
pub fn serve_stream<S: Read + Write + SetReadTimeout>(
    stream: S,
    is_redirector: bool,
    server_ip: Ipv4Addr,
    main_port: u16,
) {
    const MAX_BLAZE_CLIENTS: usize = 64;
    let mut stream = BufReadWrite::new(stream);
    let conn_id = NEXT_CONN_ID.fetch_add(1, Ordering::Relaxed);
    let (tx, rx): (SyncSender<Arc<FireFrame>>, Receiver<Arc<FireFrame>>) =
        mpsc::sync_channel(CLIENT_QUEUE_CAP);
    if !is_redirector {
        let mut clients = hub().clients.lock();
        if clients.len() >= MAX_BLAZE_CLIENTS {
            crate::log!("blaze: client limit reached ({MAX_BLAZE_CLIENTS}); dropping connection");
            return;
        }
        clients.insert(conn_id, tx);
    }
    let _ = stream.set_read_timeout_opt(Some(POLL_TIMEOUT));
    let trace = crate::config::HookConfig::global().log.blaze_trace;

    loop {
        // Flush any queued server-to-client notifications first.
        loop {
            match rx.try_recv() {
                Ok(notif) => {
                    if trace {
                        crate::log!(
                            "blaze -> notify comp=0x{:04x} cmd=0x{:04x} len={}",
                            notif.component,
                            notif.command,
                            notif.payload.len()
                        );
                    }
                    if notif.write_to(&mut stream).is_err() {
                        cleanup_client(conn_id, is_redirector);
                        return;
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    cleanup_client(conn_id, is_redirector);
                    return;
                }
            }
        }

        let frame = match FireFrame::read_from(&mut stream) {
            Ok(Some(f)) => f,
            Ok(None) => break,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                continue;
            }
            Err(e) => {
                if !matches!(
                    e.kind(),
                    io::ErrorKind::UnexpectedEof | io::ErrorKind::ConnectionReset
                ) {
                    crate::log!("blaze read error: {e}");
                }
                break;
            }
        };

        if trace {
            crate::log!(
                "blaze <- req comp=0x{:04x} cmd=0x{:04x} seq={} len={}",
                frame.component,
                frame.command,
                frame.seq,
                frame.payload.len()
            );
        }

        if frame.msg_type == MsgType::Ping {
            let reply = FireFrame::ping_reply(&frame);
            if reply.write_to(&mut stream).is_err() {
                break;
            }
            continue;
        }

        let fields = decode_fields(&frame.payload).unwrap_or_default();
        let (reply, notifications) =
            dispatch_rpc(&frame, &fields, is_redirector, server_ip, main_port);

        if reply.write_to(&mut stream).is_err() {
            break;
        }
        for notif in notifications {
            if notif.write_to(&mut stream).is_err() {
                cleanup_client(conn_id, is_redirector);
                return;
            }
        }
    }

    cleanup_client(conn_id, is_redirector);
}

fn cleanup_client(conn_id: u64, is_redirector: bool) {
    if !is_redirector {
        hub().clients.lock().remove(&conn_id);
    }
}

/// Abstraction so both `TcpStream` and `TlsStream` can configure read timeouts cleanly.
pub trait SetReadTimeout {
    fn set_read_timeout_opt(&self, dur: Option<Duration>) -> io::Result<()>;
}

impl SetReadTimeout for TcpStream {
    fn set_read_timeout_opt(&self, dur: Option<Duration>) -> io::Result<()> {
        self.set_read_timeout(dur)
    }
}

impl SetReadTimeout for Box<dyn crate::https::tls::TlsConn> {
    fn set_read_timeout_opt(&self, dur: Option<Duration>) -> io::Result<()> {
        (**self).set_read_timeout(dur)
    }
}

/// Dispatches a decoded Blaze Fire2 RPC request and returns `(response_frame, follow_up_notifications)`.
pub fn dispatch_rpc(
    req: &FireFrame,
    fields: &[(TdfTag, TdfValue)],
    _is_redirector: bool,
    server_ip: Ipv4Addr,
    main_port: u16,
) -> (FireFrame, Vec<FireFrame>) {
    match req.component {
        COMP_REDIRECTOR => handle_redirector(req, server_ip, main_port),
        COMP_UTIL => handle_util(req, fields, server_ip),
        COMP_AUTH => handle_auth(req),
        COMP_USERSESSIONS => handle_user_sessions(req, fields),
        COMP_GAMEMANAGER => handle_game_manager(req, fields),
        COMP_MESSAGING => handle_messaging(req, fields),
        COMP_ASSOCIATION => handle_association(req),
        other => {
            crate::log_throttled!(5, |n| {
                crate::log!(
                    "blaze unhandled component 0x{other:04x} cmd 0x{:04x} (n={n}); replying empty OK",
                    req.command
                );
            });
            (FireFrame::response(req, Vec::new()), Vec::new())
        }
    }
}

#[cfg(test)]
mod tests;
