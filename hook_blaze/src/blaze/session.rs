//! EA Blaze Fire2 RPC connection handler and PeerParty LAN bridge.
//!
//! Handles both the Redirector (`0x0005`) and Main Blaze server components
//! (`0x0009` Util, `0x0001` Authentication, `0x7802` UserSessions, `0x0004`
//! GameManager, `0x000F` Messaging, `0x0019` Association) over TLS or cleartext
//! TCP, bridged onto PeerParty's LAN engine (`NS = "blaze.game"`, `MSG_SOCK = "blaze:msg"`).

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, TcpStream};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use peerparty_core::sync::traced::Mutex;
use peerparty_core::{
    Attr, Event, JoinResult, Lan, Lobby, Member, MemberStatus, PeerId, Permission, Query, Value,
};

use crate::net::Front;

use super::frame::{FireFrame, MsgType};
use super::tdf::{
    TdfObjectId, TdfObjectType, TdfTag, TdfType, TdfValue, TdfWriter, decode_fields, find_field,
};
use super::{MSG_SOCK, NS, qos};

// ---- Blaze Component IDs ----
pub const COMP_AUTH: u16 = 0x0001;
pub const COMP_GAMEMANAGER: u16 = 0x0004;
pub const COMP_REDIRECTOR: u16 = 0x0005;
pub const COMP_UTIL: u16 = 0x0009;
pub const COMP_MESSAGING: u16 = 0x000F;
pub const COMP_ASSOCIATION: u16 = 0x0019;
pub const COMP_USERSESSIONS: u16 = 0x7802;

// ---- Redirector (0x0005) ----
const CMD_REDIR_GET_SERVER_INSTANCE: u16 = 0x0001;

// ---- Util (0x0009) ----
const CMD_UTIL_FETCH_CLIENT_CONFIG: u16 = 0x0001;
const CMD_UTIL_PING: u16 = 0x0002;
const CMD_UTIL_SET_CLIENT_DATA: u16 = 0x0003;
const CMD_UTIL_LOCALIZE_STRINGS: u16 = 0x0004;
const CMD_UTIL_GET_TELEMETRY_SERVER: u16 = 0x0005;
const CMD_UTIL_GET_TICKER_SERVER: u16 = 0x0006;
const CMD_UTIL_PRE_AUTH: u16 = 0x0007;
const CMD_UTIL_POST_AUTH: u16 = 0x0008;
const CMD_UTIL_USER_SETTINGS_LOAD: u16 = 0x000A;
const CMD_UTIL_USER_SETTINGS_SAVE: u16 = 0x000B;
const CMD_UTIL_USER_SETTINGS_LOAD_ALL: u16 = 0x000C;
const CMD_UTIL_SET_CLIENT_METRICS: u16 = 0x0016;
const CMD_UTIL_SET_CONNECTION_STATE: u16 = 0x0017;

// ---- Authentication (0x0001) ----
const CMD_AUTH_LIST_USER_ENTITLEMENTS2: u16 = 0x001D;
const CMD_AUTH_GET_AUTH_TOKEN: u16 = 0x0024;
const CMD_AUTH_LOGIN: u16 = 0x0028;
const CMD_AUTH_SILENT_LOGIN: u16 = 0x002A;
const CMD_AUTH_EXPRESS_LOGIN: u16 = 0x003C;
const CMD_AUTH_LOGOUT: u16 = 0x0046;
const CMD_AUTH_LIST_PERSONAS: u16 = 0x0064;
const CMD_AUTH_LOGIN_PERSONA: u16 = 0x006E;
const CMD_AUTH_ORIGIN_LOGIN: u16 = 0x0098;

// ---- UserSessions (0x7802) ----
const CMD_US_FETCH_EXTENDED_DATA: u16 = 0x0003;
const CMD_US_UPDATE_EXTENDED_DATA_ATTR: u16 = 0x0005;
const CMD_US_UPDATE_HARDWARE_FLAGS: u16 = 0x0008;
const CMD_US_LOOKUP_USER: u16 = 0x000C;
const CMD_US_LOOKUP_USERS: u16 = 0x000D;
const CMD_US_LOOKUP_USERS_BY_PREFIX: u16 = 0x000E;
const CMD_US_LOOKUP_USERS_IDENT: u16 = 0x000F;
const CMD_US_UPDATE_NETWORK_INFO: u16 = 0x0014;
const CMD_US_LOOKUP_GEOIP: u16 = 0x0017;
const CMD_US_UPDATE_CLIENT_DATA: u16 = 0x0019;
const CMD_US_SET_USER_INFO_ATTR: u16 = 0x001A;
const CMD_US_RESUME_SESSION: u16 = 0x0023;

const NOTIFY_US_EXTENDED_DATA_UPDATE: u16 = 0x0001;
const NOTIFY_US_USER_ADDED: u16 = 0x0002;
const NOTIFY_US_USER_REMOVED: u16 = 0x0003;
const NOTIFY_US_USER_SESSION_LOGIN: u16 = 0x0008;

// ---- GameManager (0x0004) ----
const CMD_GM_CREATE_GAME: u16 = 0x0001;
const CMD_GM_DESTROY_GAME: u16 = 0x0002;
const CMD_GM_ADVANCE_GAME_STATE: u16 = 0x0003;
const CMD_GM_SET_GAME_SETTINGS: u16 = 0x0004;
const CMD_GM_SET_PLAYER_CAPACITY: u16 = 0x0005;
const CMD_GM_SET_GAME_ATTRIBUTES: u16 = 0x0007;
const CMD_GM_SET_PLAYER_ATTRIBUTES: u16 = 0x0008;
const CMD_GM_JOIN_GAME: u16 = 0x0009;
const CMD_GM_REMOVE_PLAYER: u16 = 0x000B;
const CMD_GM_START_MATCHMAKING: u16 = 0x000D;
const CMD_GM_CANCEL_MATCHMAKING: u16 = 0x000E;
const CMD_GM_FINALIZE_GAME_CREATION: u16 = 0x000F;
const CMD_GM_LEAVE_GAME_BY_GROUP: u16 = 0x0016;
const CMD_GM_UPDATE_HOST_MIGRATION: u16 = 0x0018;
const CMD_GM_RESET_DEDICATED_SERVER: u16 = 0x0019;
const CMD_GM_UPDATE_MESH_CONNECTION: u16 = 0x001D;
const CMD_GM_GET_GAME_LIST_SNAPSHOT: u16 = 0x0064;
const CMD_GM_GET_GAME_DATA_FROM_ID: u16 = 0x0065;
const CMD_GM_CREATE_OR_JOIN_GAME: u16 = 0x006A;

const NOTIFY_GM_MATCHMAKING_FINISHED: u16 = 0x000A;
const NOTIFY_GM_GAME_REMOVED: u16 = 0x0010;
const NOTIFY_GM_GAME_SETUP: u16 = 0x0014;
const NOTIFY_GM_PLAYER_JOINING: u16 = 0x0015;
const NOTIFY_GM_PLAYER_JOIN_COMPLETED: u16 = 0x001E;
const NOTIFY_GM_PLAYER_REMOVED: u16 = 0x0028;
const NOTIFY_GM_PLATFORM_HOST_INITIALIZED: u16 = 0x0047;
const NOTIFY_GM_GAME_STATE_CHANGE: u16 = 0x0064;
const NOTIFY_GM_GAME_SETTINGS_CHANGE: u16 = 0x006E;
const NOTIFY_GM_PLAYER_STATE_CHANGE: u16 = 0x0074;

// ---- Messaging (0x000F) ----
const CMD_MSG_SEND_MESSAGE: u16 = 0x0001;
const CMD_MSG_FETCH_MESSAGES: u16 = 0x0002;
const CMD_MSG_PURGE_MESSAGES: u16 = 0x0003;
const CMD_MSG_TOUCH_MESSAGES: u16 = 0x0004;
const CMD_MSG_GET_MESSAGES: u16 = 0x0005;
const NOTIFY_MSG_MESSAGE: u16 = 0x0001;

// ---- Association (0x0019) ----
const CMD_ASSOC_ADD_USERS: u16 = 0x0001;
const CMD_ASSOC_REMOVE_USERS: u16 = 0x0002;
const CMD_ASSOC_GET_LIST_FOR_USER: u16 = 0x0004;
const CMD_ASSOC_GET_LISTS: u16 = 0x0006;

/// Blaze PlayerState::ACTIVE_CONNECTED.
const PLAYER_STATE_ACTIVE_CONNECTED: i64 = 4;
/// Blaze GameState::PRE_GAME.
const GAME_STATE_PRE_GAME: i64 = 1;
/// Blaze MatchmakingResult::SUCCESS_CREATED_GAME.
const MM_SUCCESS_CREATED: i64 = 0;
/// Blaze MatchmakingResult::SUCCESS_JOINED_EXISTING_GAME.
const MM_SUCCESS_JOINED: i64 = 1;

const POLL_TIMEOUT: Duration = Duration::from_millis(25);
const PUMP_POLL: Duration = Duration::from_millis(25);
const SEARCH_WAIT: Duration = Duration::from_millis(400);
const JOIN_WAIT: Duration = Duration::from_secs(2);
const STALE_RESULT_AGE: Duration = Duration::from_secs(10);
const MAX_PENDING_RESULTS: usize = 64;
const MAX_CACHED_MESSAGES: usize = 256;

static NEXT_CONN_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_GAME_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_MSG_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_MM_ID: AtomicU64 = AtomicU64::new(1);

/// Deterministic positive 53-bit Blaze user / persona ID derived from a PeerParty `PeerId`.
pub fn blaze_id(peer: PeerId) -> i64 {
    let raw = u64::from_be_bytes([
        peer.0[0], peer.0[1], peer.0[2], peer.0[3], peer.0[4], peer.0[5], peer.0[6], peer.0[7],
    ]);
    let masked = raw & 0x001F_FFFF_FFFF_FFFF;
    if masked == 0 { 1 } else { masked as i64 }
}

/// Deterministic positive 31-bit Blaze game ID derived from a PeerParty lobby ID string.
pub fn game_id_from_lobby(lobby_id: &str) -> i64 {
    if let Some(rest) = lobby_id.strip_prefix("blaze-")
        && let Ok(n) = rest.parse::<i64>()
        && n > 0
    {
        return n;
    }
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in lobby_id.as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    let id = (h & 0x7FFF_FFFF) as i64;
    if id == 0 { 1 } else { id }
}

fn lobby_id_from_game_id(gid: i64) -> String {
    format!("blaze-{gid}")
}

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

#[derive(Clone, Debug)]
struct NetInfo {
    ext_ip: u32,
    ext_port: u16,
    int_ip: u32,
    int_port: u16,
}

impl Default for NetInfo {
    fn default() -> Self {
        let ip = u32::from(Ipv4Addr::LOCALHOST);
        Self {
            ext_ip: ip,
            ext_port: 3659,
            int_ip: ip,
            int_port: 3659,
        }
    }
}

#[derive(Clone, Debug)]
struct LocalGame {
    gid: i64,
    lobby_id: String,
    name: String,
    state: i64,
    settings: i64,
    max_players: u32,
    attrs: BTreeMap<String, String>,
    host_uid: i64,
    host_net: NetInfo,
}

struct BlazeHub {
    clients: Mutex<HashMap<u64, Sender<FireFrame>>>,
    games: Mutex<HashMap<i64, LocalGame>>,
    user_settings: Mutex<BTreeMap<String, String>>,
    net_info: Mutex<NetInfo>,
    search_results: Mutex<HashMap<u64, (Instant, Vec<Lobby>)>>,
    join_results: Mutex<HashMap<String, (Instant, JoinResult)>>,
    messages: Mutex<VecDeque<(i64, i64, String)>>,
}

impl BlazeHub {
    fn new() -> Self {
        Self {
            clients: Mutex::new("blaze.clients", HashMap::new()),
            games: Mutex::new("blaze.games", HashMap::new()),
            user_settings: Mutex::new("blaze.user_settings", BTreeMap::new()),
            net_info: Mutex::new("blaze.net_info", NetInfo::default()),
            search_results: Mutex::new("blaze.search_results", HashMap::new()),
            join_results: Mutex::new("blaze.join_results", HashMap::new()),
            messages: Mutex::new("blaze.messages", VecDeque::new()),
        }
    }

    fn broadcast(&self, frame: FireFrame) {
        let senders: Vec<Sender<FireFrame>> = {
            let clients = self.clients.lock();
            clients.values().cloned().collect()
        };
        for tx in senders {
            let _ = tx.send(frame.clone());
        }
    }
}

static HUB: OnceLock<BlazeHub> = OnceLock::new();

fn hub() -> &'static BlazeHub {
    HUB.get_or_init(BlazeHub::new)
}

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
        std::thread::sleep(PUMP_POLL);
        let Some(lan) = crate::net::lan_if_started() else {
            continue;
        };
        for ev in crate::net::take(Front::Blaze) {
            handle_lan_event(lan, ev);
        }
        while let Some(pkt) = lan.receive_where(None, |s| s == MSG_SOCK) {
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
            let now = Instant::now();
            let mut map = hub().search_results.lock();
            map.retain(|_, (ts, _)| now.saturating_duration_since(*ts) < STALE_RESULT_AGE);
            if map.len() >= MAX_PENDING_RESULTS {
                map.clear();
            }
            map.insert(search, (now, results));
        }
        Event::JoinDone { lobby, result } => {
            if !lobby.starts_with("blaze-") {
                return;
            }
            let now = Instant::now();
            let mut map = hub().join_results.lock();
            map.retain(|_, (ts, _)| now.saturating_duration_since(*ts) < STALE_RESULT_AGE);
            if map.len() >= MAX_PENDING_RESULTS {
                map.clear();
            }
            map.insert(lobby, (now, result));
        }
        Event::MemberStatus {
            lobby,
            member,
            status,
        } => {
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
                    let joining = build_notify_player_joining(gid, uid, &name, &net);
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
                MemberStatus::Promoted => {}
            }
        }
        Event::ChanRequest { peer, socket } if socket == MSG_SOCK => {
            lan.accept(peer, MSG_SOCK);
        }
        _ => {}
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

/// Serves a single Blaze Fire2 connection (redirector or main server) over any `Read + Write` stream.
pub fn serve_stream<S: Read + Write + SetReadTimeout>(
    mut stream: S,
    is_redirector: bool,
    server_ip: Ipv4Addr,
    main_port: u16,
) {
    let conn_id = NEXT_CONN_ID.fetch_add(1, Ordering::Relaxed);
    let (tx, rx): (Sender<FireFrame>, Receiver<FireFrame>) = mpsc::channel();
    if !is_redirector {
        hub().clients.lock().insert(conn_id, tx.clone());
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

fn local_identity() -> (PeerId, i64, String) {
    if let Some(lan) = crate::net::lan() {
        let me = lan.me();
        return (me, blaze_id(me), lan.name().to_string());
    }
    let fallback = PeerId([0x42; 16]);
    let name = std::env::var(peerparty_protocol::env::NAME)
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "Player".into());
    (fallback, blaze_id(fallback), name)
}

fn peer_net_info(lan: &Lan, peer: PeerId) -> NetInfo {
    if peer == lan.me() {
        return hub().net_info.lock().clone();
    }
    let ip = match lan.game_address(peer).or_else(|| lan.peer_ip(peer)) {
        Some(IpAddr::V4(v4)) => u32::from(v4),
        _ => u32::from(Ipv4Addr::LOCALHOST),
    };
    let mut port = 3659u16;
    for (k, v) in lan.presence(peer) {
        if k == "blaze:port"
            && let Ok(p) = v.parse::<u16>()
        {
            port = p;
        }
    }
    NetInfo {
        ext_ip: ip,
        ext_port: port,
        int_ip: ip,
        int_port: port,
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
                )
            });
            (FireFrame::response(req, Vec::new()), Vec::new())
        }
    }
}

// ---- Component 0x0005: Redirector ----

fn handle_redirector(
    req: &FireFrame,
    server_ip: Ipv4Addr,
    main_port: u16,
) -> (FireFrame, Vec<FireFrame>) {
    if req.command == CMD_REDIR_GET_SERVER_INSTANCE {
        let ip_str = server_ip.to_string();
        let ip_u32 = i64::from(u32::from(server_ip));
        let addr_group = TdfValue::Group(vec![
            (TdfTag::from_str_lossy("HOST"), TdfValue::String(ip_str)),
            (TdfTag::from_str_lossy("IP"), TdfValue::VarInt(ip_u32)),
            (
                TdfTag::from_str_lossy("PORT"),
                TdfValue::VarInt(i64::from(main_port)),
            ),
        ]);
        let mut w = TdfWriter::new();
        w.field("ADDR", &TdfValue::union_valu(0, addr_group));
        w.int("SECU", 0);
        w.string("TSVN", "");
        w.int("XDNS", 0);
        return (FireFrame::response(req, w.into_bytes()), Vec::new());
    }
    (FireFrame::response(req, Vec::new()), Vec::new())
}

// ---- Component 0x0009: Util ----

fn default_util_conf() -> BTreeMap<String, String> {
    let mut conf = BTreeMap::new();
    // Blaze clients require sorted CONF keys and explicit time units (e.g. "15s").
    conf.insert("connIdleTimeout".into(), "60s".into());
    conf.insert("defaultRequestTimeout".into(), "30s".into());
    conf.insert("pingPeriod".into(), "15s".into());
    conf.insert("voipHeadsetUpdateRate".into(), "1000".into());
    conf
}

fn handle_util(
    req: &FireFrame,
    fields: &[(TdfTag, TdfValue)],
    server_ip: Ipv4Addr,
) -> (FireFrame, Vec<FireFrame>) {
    let (_, uid, _) = local_identity();
    let ip_str = server_ip.to_string();
    let qos_port = i64::from(qos::udp_port_or_default());
    let mut w = TdfWriter::new();

    match req.command {
        CMD_UTIL_FETCH_CLIENT_CONFIG => {
            w.field("CONF", &TdfValue::string_map(&default_util_conf()));
        }
        CMD_UTIL_PING => {
            w.int("STIM", now_unix_secs());
        }
        CMD_UTIL_LOCALIZE_STRINGS => {
            w.field("SMAP", &TdfValue::string_map(&BTreeMap::new()));
        }
        CMD_UTIL_GET_TELEMETRY_SERVER => {
            write_telemetry_fields(&mut w, &ip_str);
        }
        CMD_UTIL_GET_TICKER_SERVER => {
            write_ticker_fields(&mut w, &ip_str);
        }
        CMD_UTIL_PRE_AUTH => {
            w.string("ASRC", "300294");
            w.field(
                "CIDS",
                &TdfValue::List {
                    elem_type: TdfType::VarInt,
                    items: vec![
                        TdfValue::VarInt(i64::from(COMP_AUTH)),
                        TdfValue::VarInt(i64::from(COMP_GAMEMANAGER)),
                        TdfValue::VarInt(i64::from(COMP_REDIRECTOR)),
                        TdfValue::VarInt(i64::from(COMP_UTIL)),
                        TdfValue::VarInt(i64::from(COMP_MESSAGING)),
                        TdfValue::VarInt(i64::from(COMP_ASSOCIATION)),
                        TdfValue::VarInt(i64::from(COMP_USERSESSIONS)),
                    ],
                },
            );
            w.field(
                "CONF",
                &TdfValue::Group(vec![(
                    TdfTag::from_str_lossy("CONF"),
                    TdfValue::string_map(&default_util_conf()),
                )]),
            );
            w.string("INST", "peerparty-blaze");
            w.string("NASP", "cem_ea_id");
            w.string("PILD", "");
            w.string("PLAT", "pc");
            let qos_server = TdfValue::Group(vec![
                (
                    TdfTag::from_str_lossy("PSA"),
                    TdfValue::String(ip_str.clone()),
                ),
                (TdfTag::from_str_lossy("PSP"), TdfValue::VarInt(qos_port)),
                (
                    TdfTag::from_str_lossy("SNA"),
                    TdfValue::String("peerparty".into()),
                ),
            ]);
            let ltps = TdfValue::Map {
                key_type: TdfType::String,
                val_type: TdfType::Group,
                entries: vec![(TdfValue::String("lan".into()), qos_server.clone())],
            };
            w.field(
                "QOSS",
                &TdfValue::Group(vec![
                    (TdfTag::from_str_lossy("BWPS"), qos_server),
                    (TdfTag::from_str_lossy("LNP"), TdfValue::VarInt(10)),
                    (TdfTag::from_str_lossy("LTPS"), ltps),
                    (TdfTag::from_str_lossy("SVID"), TdfValue::VarInt(1161889797)),
                ]),
            );
            w.string("RSRC", "300294");
            w.string("SVER", "Blaze 15.1.1.1.0 (PeerParty)");
        }
        CMD_UTIL_POST_AUTH => {
            let tele = vec![
                (
                    TdfTag::from_str_lossy("ADRS"),
                    TdfValue::String(ip_str.clone()),
                ),
                (TdfTag::from_str_lossy("PORT"), TdfValue::VarInt(9988)),
                (
                    TdfTag::from_str_lossy("SESS"),
                    TdfValue::String("peerparty-tel".into()),
                ),
            ];
            let tick = vec![
                (TdfTag::from_str_lossy("ADRS"), TdfValue::String(ip_str)),
                (TdfTag::from_str_lossy("PORT"), TdfValue::VarInt(8999)),
                (
                    TdfTag::from_str_lossy("SKEY"),
                    TdfValue::String("peerparty-ticker".into()),
                ),
            ];
            w.field("PSS", &TdfValue::Group(Vec::new()));
            w.field("TELE", &TdfValue::Group(tele));
            w.field("TICK", &TdfValue::Group(tick));
            w.field(
                "UROP",
                &TdfValue::Group(vec![
                    (TdfTag::from_str_lossy("TMOP"), TdfValue::VarInt(1)),
                    (TdfTag::from_str_lossy("UID"), TdfValue::VarInt(uid)),
                ]),
            );
        }
        CMD_UTIL_USER_SETTINGS_LOAD => {
            let key = find_field(fields, "KEY")
                .and_then(TdfValue::as_str)
                .unwrap_or("");
            let val = hub()
                .user_settings
                .lock()
                .get(key)
                .cloned()
                .unwrap_or_default();
            w.string("DATA", &val);
            w.string("KEY", key);
        }
        CMD_UTIL_USER_SETTINGS_SAVE => {
            if let Some(key) = find_field(fields, "KEY").and_then(TdfValue::as_str) {
                let data = find_field(fields, "DATA")
                    .and_then(TdfValue::as_str)
                    .unwrap_or("");
                hub()
                    .user_settings
                    .lock()
                    .insert(key.to_string(), data.to_string());
            }
        }
        CMD_UTIL_USER_SETTINGS_LOAD_ALL => {
            let snapshot = hub().user_settings.lock().clone();
            w.field("SMAP", &TdfValue::string_map(&snapshot));
        }
        CMD_UTIL_SET_CLIENT_DATA | CMD_UTIL_SET_CLIENT_METRICS | CMD_UTIL_SET_CONNECTION_STATE => {}
        _ => {}
    }

    (FireFrame::response(req, w.into_bytes()), Vec::new())
}

fn write_telemetry_fields(w: &mut TdfWriter, ip_str: &str) {
    w.string("ADRS", ip_str);
    w.int("ANON", 0);
    w.string("DISA", "AD,AF,AG");
    w.string("FILT", "");
    w.int("LOC", 0);
    w.string("NOOK", "");
    w.int("PORT", 9988);
    w.int("SDLY", 15000);
    w.string("SESS", "peerparty-tel");
    w.string("SKEY", "peerparty-key");
    w.int("SPCT", 75);
    w.string("STIM", "15s");
    w.string("SVCN", "peerparty");
}

fn write_ticker_fields(w: &mut TdfWriter, ip_str: &str) {
    w.string("ADRS", ip_str);
    w.int("PORT", 8999);
    w.string("SKEY", "peerparty-ticker");
}

// ---- Component 0x0001: Authentication ----

fn handle_auth(req: &FireFrame) -> (FireFrame, Vec<FireFrame>) {
    let (me, uid, name) = local_identity();
    let mut w = TdfWriter::new();
    let mut notifs = Vec::new();

    match req.command {
        // Strictly empty entitlement list — never unlock paid store or DLC content (LEGAL.md).
        CMD_AUTH_LIST_USER_ENTITLEMENTS2 => {
            w.field(
                "NLST",
                &TdfValue::List {
                    elem_type: TdfType::Group,
                    items: Vec::new(),
                },
            );
        }
        CMD_AUTH_GET_AUTH_TOKEN => {
            w.string("AUTH", &format!("peerparty-auth-{uid:x}"));
        }
        CMD_AUTH_LOGIN
        | CMD_AUTH_SILENT_LOGIN
        | CMD_AUTH_EXPRESS_LOGIN
        | CMD_AUTH_LOGIN_PERSONA
        | CMD_AUTH_ORIGIN_LOGIN => {
            let sess_key = format!("peerparty-sess-{uid:x}");
            let mail = format!("{name}@lan.local");
            let now = now_unix_secs();
            let sess_group = TdfValue::Group(vec![
                (TdfTag::from_str_lossy("BUID"), TdfValue::VarInt(uid)),
                (TdfTag::from_str_lossy("FRST"), TdfValue::VarInt(0)),
                (
                    TdfTag::from_str_lossy("KEY"),
                    TdfValue::String(sess_key.clone()),
                ),
                (TdfTag::from_str_lossy("LLOG"), TdfValue::VarInt(now)),
                (
                    TdfTag::from_str_lossy("MAIL"),
                    TdfValue::String(mail.clone()),
                ),
                (
                    TdfTag::from_str_lossy("PDTL"),
                    TdfValue::Group(vec![
                        (
                            TdfTag::from_str_lossy("DSNM"),
                            TdfValue::String(name.clone()),
                        ),
                        (TdfTag::from_str_lossy("LAST"), TdfValue::VarInt(now)),
                        (TdfTag::from_str_lossy("PID"), TdfValue::VarInt(uid)),
                        (TdfTag::from_str_lossy("STAS"), TdfValue::VarInt(2)),
                        (TdfTag::from_str_lossy("XREF"), TdfValue::VarInt(0)),
                    ]),
                ),
                (TdfTag::from_str_lossy("UID"), TdfValue::VarInt(uid)),
            ]);
            w.string("DSNM", &name);
            w.string("MAIL", &mail);
            w.int("PID", uid);
            w.field("SESS", &sess_group);
            w.string("SKEY", &sess_key);
            w.int("UID", uid);

            // Push UserAdded + UserSessionExtendedDataUpdate + UserSessionLogin notifications.
            let net = hub().net_info.lock().clone();
            notifs.push(FireFrame::notify(
                COMP_USERSESSIONS,
                NOTIFY_US_USER_ADDED,
                build_user_added(me, &name, net.clone()),
            ));
            notifs.push(FireFrame::notify(
                COMP_USERSESSIONS,
                NOTIFY_US_EXTENDED_DATA_UPDATE,
                build_extended_data_update(uid, &net),
            ));
            notifs.push(FireFrame::notify(
                COMP_USERSESSIONS,
                NOTIFY_US_USER_SESSION_LOGIN,
                build_user_added(me, &name, net),
            ));
        }
        CMD_AUTH_LIST_PERSONAS => {
            let persona = TdfValue::Group(vec![
                (TdfTag::from_str_lossy("DSNM"), TdfValue::String(name)),
                (
                    TdfTag::from_str_lossy("LAST"),
                    TdfValue::VarInt(now_unix_secs()),
                ),
                (TdfTag::from_str_lossy("PID"), TdfValue::VarInt(uid)),
                (TdfTag::from_str_lossy("STAS"), TdfValue::VarInt(2)),
                (TdfTag::from_str_lossy("XREF"), TdfValue::VarInt(0)),
            ]);
            w.field(
                "PINL",
                &TdfValue::List {
                    elem_type: TdfType::Group,
                    items: vec![persona],
                },
            );
        }
        CMD_AUTH_LOGOUT => {}
        _ => {}
    }

    (FireFrame::response(req, w.into_bytes()), notifs)
}

// ---- Component 0x7802: UserSessions ----

fn handle_user_sessions(
    req: &FireFrame,
    fields: &[(TdfTag, TdfValue)],
) -> (FireFrame, Vec<FireFrame>) {
    let (me, local_uid, local_name) = local_identity();
    let mut w = TdfWriter::new();
    let mut notifs = Vec::new();

    match req.command {
        CMD_US_UPDATE_NETWORK_INFO => {
            let mut info = hub().net_info.lock().clone();
            if let Some(addr_val) = find_field(fields, "ADDR") {
                extract_net_info(addr_val, &mut info);
            }
            *hub().net_info.lock() = info.clone();
            if crate::net::lan_if_started().is_some() {
                crate::net::set_presence(
                    "blaze",
                    vec![("blaze:port".into(), info.ext_port.to_string())],
                );
            }
            notifs.push(FireFrame::notify(
                COMP_USERSESSIONS,
                NOTIFY_US_EXTENDED_DATA_UPDATE,
                build_extended_data_update(local_uid, &info),
            ));
        }
        CMD_US_FETCH_EXTENDED_DATA => {
            let target_uid = find_field(fields, "BUID")
                .or_else(|| find_field(fields, "UID"))
                .and_then(TdfValue::as_i64)
                .unwrap_or(local_uid);
            let net = resolve_net_info_by_uid(target_uid);
            w.field("DATA", &build_extended_data_group(&net));
        }
        CMD_US_LOOKUP_USER => {
            let target_uid = find_field(fields, "ID")
                .or_else(|| find_field(fields, "UID"))
                .and_then(TdfValue::as_i64);
            let target_name = find_field(fields, "NAME").and_then(TdfValue::as_str);
            let (peer, name, net) = resolve_user(me, &local_name, target_uid, target_name);
            w.field("EDAT", &build_extended_data_group(&net));
            w.int("FLGS", 3);
            w.field("USER", &build_user_identification(blaze_id(peer), &name));
        }
        CMD_US_LOOKUP_USERS | CMD_US_LOOKUP_USERS_BY_PREFIX | CMD_US_LOOKUP_USERS_IDENT => {
            let prefix = find_field(fields, "PREF")
                .and_then(TdfValue::as_str)
                .map(str::to_ascii_lowercase);
            let mut items = Vec::new();
            let mut all_users = vec![(me, local_name.clone(), hub().net_info.lock().clone())];
            if let Some(lan) = crate::net::lan_if_started() {
                for (peer, name) in lan.peers() {
                    if peer != me {
                        all_users.push((peer, name, peer_net_info(lan, peer)));
                    }
                }
            }
            for (peer, name, net) in all_users {
                if let Some(ref p) = prefix
                    && !name.to_ascii_lowercase().starts_with(p)
                {
                    continue;
                }
                items.push(TdfValue::Group(vec![
                    (
                        TdfTag::from_str_lossy("EDAT"),
                        build_extended_data_group(&net),
                    ),
                    (TdfTag::from_str_lossy("FLGS"), TdfValue::VarInt(3)),
                    (
                        TdfTag::from_str_lossy("USER"),
                        build_user_identification(blaze_id(peer), &name),
                    ),
                ]));
            }
            w.field(
                "ULST",
                &TdfValue::List {
                    elem_type: TdfType::Group,
                    items,
                },
            );
        }
        CMD_US_LOOKUP_GEOIP => {
            w.string("CITY", "LAN");
            w.string("CO", "US");
            w.field("LAT", &TdfValue::Float(0.0));
            w.field("LON", &TdfValue::Float(0.0));
            w.string("ST", "");
            w.string("TZ", "UTC");
            w.int("UID", local_uid);
        }
        CMD_US_UPDATE_EXTENDED_DATA_ATTR
        | CMD_US_UPDATE_HARDWARE_FLAGS
        | CMD_US_UPDATE_CLIENT_DATA
        | CMD_US_SET_USER_INFO_ATTR
        | CMD_US_RESUME_SESSION => {}
        _ => {}
    }

    (FireFrame::response(req, w.into_bytes()), notifs)
}

fn extract_net_info(val: &TdfValue, out: &mut NetInfo) {
    let group = match val {
        TdfValue::Group(g) => Some(g.as_slice()),
        TdfValue::Union(u) => u.value.as_ref().and_then(|(_, v)| v.as_group()),
        _ => None,
    };
    let Some(fields) = group else {
        return;
    };
    if let Some(exip) = find_field(fields, "EXIP").and_then(TdfValue::as_group) {
        if let Some(ip) = find_field(exip, "IP").and_then(TdfValue::as_u64) {
            out.ext_ip = ip as u32;
        }
        if let Some(port) = find_field(exip, "PORT").and_then(TdfValue::as_u64) {
            out.ext_port = port as u16;
        }
    }
    if let Some(inip) = find_field(fields, "INIP").and_then(TdfValue::as_group) {
        if let Some(ip) = find_field(inip, "IP").and_then(TdfValue::as_u64) {
            out.int_ip = ip as u32;
        }
        if let Some(port) = find_field(inip, "PORT").and_then(TdfValue::as_u64) {
            out.int_port = port as u16;
        }
    }
}

fn resolve_net_info_by_uid(uid: i64) -> NetInfo {
    if let Some(lan) = crate::net::lan_if_started() {
        for (peer, _) in lan.peers() {
            if blaze_id(peer) == uid {
                return peer_net_info(lan, peer);
            }
        }
    }
    hub().net_info.lock().clone()
}

fn resolve_user(
    me: PeerId,
    local_name: &str,
    target_uid: Option<i64>,
    target_name: Option<&str>,
) -> (PeerId, String, NetInfo) {
    if let Some(lan) = crate::net::lan_if_started() {
        for (peer, name) in lan.peers() {
            let uid_match = target_uid.is_some_and(|u| blaze_id(peer) == u);
            let name_match = target_name.is_some_and(|n| name.eq_ignore_ascii_case(n));
            if uid_match || name_match {
                return (peer, name, peer_net_info(lan, peer));
            }
        }
    }
    (me, local_name.to_string(), hub().net_info.lock().clone())
}

// ---- Component 0x0004: GameManager ----

fn handle_game_manager(
    req: &FireFrame,
    fields: &[(TdfTag, TdfValue)],
) -> (FireFrame, Vec<FireFrame>) {
    let (me, local_uid, local_name) = local_identity();
    let mut w = TdfWriter::new();
    let mut notifs = Vec::new();

    match req.command {
        CMD_GM_CREATE_GAME => {
            let game = create_local_game(me, local_uid, fields);
            let gid = game.gid;
            w.int("GID", gid);
            notifs.push(FireFrame::notify(
                COMP_GAMEMANAGER,
                NOTIFY_GM_GAME_SETUP,
                build_notify_game_setup(&game, local_uid, &local_name),
            ));
            notifs.push(FireFrame::notify(
                COMP_GAMEMANAGER,
                NOTIFY_GM_PLATFORM_HOST_INITIALIZED,
                build_gid_payload(gid),
            ));
        }
        CMD_GM_DESTROY_GAME => {
            let gid = find_field(fields, "GID")
                .and_then(TdfValue::as_i64)
                .unwrap_or(0);
            if let Some(game) = hub().games.lock().remove(&gid)
                && let Some(lan) = crate::net::lan_if_started()
            {
                let _ = lan.destroy(&game.lobby_id);
            }
            w.int("GID", gid);
            let mut nw = TdfWriter::new();
            nw.int("GID", gid);
            nw.int("REAS", 0);
            notifs.push(FireFrame::notify(
                COMP_GAMEMANAGER,
                NOTIFY_GM_GAME_REMOVED,
                nw.into_bytes(),
            ));
        }
        CMD_GM_ADVANCE_GAME_STATE => {
            let gid = find_field(fields, "GID")
                .and_then(TdfValue::as_i64)
                .unwrap_or(0);
            let state = find_field(fields, "GSTA")
                .and_then(TdfValue::as_i64)
                .unwrap_or(GAME_STATE_PRE_GAME);
            let updated = {
                let mut games = hub().games.lock();
                games.get_mut(&gid).map(|game| {
                    game.state = state;
                    game.clone()
                })
            };
            if let Some(game) = updated {
                sync_game_to_lan(&game);
            }
            let mut nw = TdfWriter::new();
            nw.int("GID", gid);
            nw.int("GSTA", state);
            notifs.push(FireFrame::notify(
                COMP_GAMEMANAGER,
                NOTIFY_GM_GAME_STATE_CHANGE,
                nw.into_bytes(),
            ));
        }
        CMD_GM_SET_GAME_SETTINGS => {
            let gid = find_field(fields, "GID")
                .and_then(TdfValue::as_i64)
                .unwrap_or(0);
            let settings = find_field(fields, "GSET")
                .and_then(TdfValue::as_i64)
                .unwrap_or(0);
            let updated = {
                let mut games = hub().games.lock();
                games.get_mut(&gid).map(|game| {
                    game.settings = settings;
                    game.clone()
                })
            };
            if let Some(game) = updated {
                sync_game_to_lan(&game);
            }
            let mut nw = TdfWriter::new();
            nw.int("ATTR", settings);
            nw.int("GID", gid);
            notifs.push(FireFrame::notify(
                COMP_GAMEMANAGER,
                NOTIFY_GM_GAME_SETTINGS_CHANGE,
                nw.into_bytes(),
            ));
        }
        CMD_GM_SET_PLAYER_CAPACITY => {
            let gid = find_field(fields, "GID")
                .and_then(TdfValue::as_i64)
                .unwrap_or(0);
            let cap = find_field(fields, "PCAP")
                .and_then(|v| match v {
                    TdfValue::List { items, .. } => {
                        items.first().and_then(TdfValue::as_u64).map(|n| n as u32)
                    }
                    TdfValue::VarIntList(items) => items.first().map(|&n| n.max(1) as u32),
                    _ => None,
                })
                .unwrap_or(8);
            let updated = {
                let mut games = hub().games.lock();
                games.get_mut(&gid).map(|game| {
                    game.max_players = cap.clamp(1, 64);
                    game.clone()
                })
            };
            if let Some(game) = updated {
                sync_game_to_lan(&game);
            }
        }
        CMD_GM_SET_GAME_ATTRIBUTES => {
            let gid = find_field(fields, "GID")
                .and_then(TdfValue::as_i64)
                .unwrap_or(0);
            if let Some(attrs) = find_field(fields, "ATTR").map(TdfValue::as_string_map) {
                let updated = {
                    let mut games = hub().games.lock();
                    games.get_mut(&gid).map(|game| {
                        for (k, v) in attrs {
                            game.attrs.insert(k, v);
                        }
                        game.clone()
                    })
                };
                if let Some(game) = updated {
                    sync_game_to_lan(&game);
                }
            }
        }
        CMD_GM_SET_PLAYER_ATTRIBUTES => {
            let gid = find_field(fields, "GID")
                .and_then(TdfValue::as_i64)
                .unwrap_or(0);
            if let Some(attrs) = find_field(fields, "ATTR").map(TdfValue::as_string_map)
                && let Some(lan) = crate::net::lan_if_started()
            {
                let lobby_id = lobby_id_from_game_id(gid);
                let member_attrs: Vec<Attr> = attrs
                    .into_iter()
                    .map(|(k, v)| Attr {
                        key: k,
                        value: Value::Str(v),
                        public: true,
                    })
                    .collect();
                let _ = lan.update(&lobby_id, None, &member_attrs, &[]);
            }
        }
        CMD_GM_JOIN_GAME | CMD_GM_CREATE_OR_JOIN_GAME => {
            let req_gid = find_field(fields, "GID").and_then(TdfValue::as_i64);
            let joined = join_existing_lan_game(req_gid);
            let game = match joined {
                Some(g) => g,
                None if req.command == CMD_GM_CREATE_OR_JOIN_GAME => {
                    create_local_game(me, local_uid, fields)
                }
                None => {
                    return (FireFrame::error_reply(req, 0x0002, Vec::new()), Vec::new());
                }
            };
            let gid = game.gid;
            w.int("GID", gid);
            w.int("JGS", 0);
            notifs.push(FireFrame::notify(
                COMP_GAMEMANAGER,
                NOTIFY_GM_GAME_SETUP,
                build_notify_game_setup(&game, local_uid, &local_name),
            ));
            notifs.push(FireFrame::notify(
                COMP_GAMEMANAGER,
                NOTIFY_GM_PLAYER_STATE_CHANGE,
                build_notify_player_state_change(gid, local_uid, PLAYER_STATE_ACTIVE_CONNECTED),
            ));
            notifs.push(FireFrame::notify(
                COMP_GAMEMANAGER,
                NOTIFY_GM_PLAYER_JOIN_COMPLETED,
                build_notify_player_join_completed(gid, local_uid),
            ));
        }
        CMD_GM_REMOVE_PLAYER | CMD_GM_LEAVE_GAME_BY_GROUP => {
            let gid = find_field(fields, "GID")
                .and_then(TdfValue::as_i64)
                .unwrap_or(0);
            let pid = find_field(fields, "PID")
                .and_then(TdfValue::as_i64)
                .unwrap_or(local_uid);
            let removing_self = req.command == CMD_GM_LEAVE_GAME_BY_GROUP || pid == local_uid;
            if removing_self {
                if let Some(lan) = crate::net::lan_if_started() {
                    let _ = lan.leave(&lobby_id_from_game_id(gid));
                }
                hub().games.lock().remove(&gid);
            }
            let mut nw = TdfWriter::new();
            nw.int("GID", gid);
            nw.int("PID", pid);
            nw.int("REAS", 6);
            notifs.push(FireFrame::notify(
                COMP_GAMEMANAGER,
                NOTIFY_GM_PLAYER_REMOVED,
                nw.into_bytes(),
            ));
        }
        CMD_GM_START_MATCHMAKING => {
            let msid = NEXT_MM_ID.fetch_add(1, Ordering::Relaxed) as i64;
            w.int("MSID", msid);
            let (game, mm_result) = match join_existing_lan_game(None) {
                Some(g) => (g, MM_SUCCESS_JOINED),
                None => (create_local_game(me, local_uid, fields), MM_SUCCESS_CREATED),
            };
            let gid = game.gid;
            let mut mm = TdfWriter::new();
            mm.int("FIT", 100);
            mm.int("GID", gid);
            mm.int("MAXF", 100);
            mm.int("MSID", msid);
            mm.int("RSLT", mm_result);
            mm.int("USID", local_uid);
            notifs.push(FireFrame::notify(
                COMP_GAMEMANAGER,
                NOTIFY_GM_MATCHMAKING_FINISHED,
                mm.into_bytes(),
            ));
            notifs.push(FireFrame::notify(
                COMP_GAMEMANAGER,
                NOTIFY_GM_GAME_SETUP,
                build_notify_game_setup(&game, local_uid, &local_name),
            ));
            notifs.push(FireFrame::notify(
                COMP_GAMEMANAGER,
                NOTIFY_GM_PLAYER_STATE_CHANGE,
                build_notify_player_state_change(gid, local_uid, PLAYER_STATE_ACTIVE_CONNECTED),
            ));
            notifs.push(FireFrame::notify(
                COMP_GAMEMANAGER,
                NOTIFY_GM_PLAYER_JOIN_COMPLETED,
                build_notify_player_join_completed(gid, local_uid),
            ));
        }
        CMD_GM_UPDATE_MESH_CONNECTION => {
            let gid = find_field(fields, "GID")
                .and_then(TdfValue::as_i64)
                .unwrap_or(0);
            notifs.push(FireFrame::notify(
                COMP_GAMEMANAGER,
                NOTIFY_GM_PLAYER_STATE_CHANGE,
                build_notify_player_state_change(gid, local_uid, PLAYER_STATE_ACTIVE_CONNECTED),
            ));
            notifs.push(FireFrame::notify(
                COMP_GAMEMANAGER,
                NOTIFY_GM_PLAYER_JOIN_COMPLETED,
                build_notify_player_join_completed(gid, local_uid),
            ));
        }
        CMD_GM_GET_GAME_LIST_SNAPSHOT | CMD_GM_GET_GAME_DATA_FROM_ID => {
            let games = collect_visible_games();
            let items: Vec<TdfValue> = games.iter().map(build_game_data_group).collect();
            w.field(
                "GDAT",
                &TdfValue::List {
                    elem_type: TdfType::Group,
                    items,
                },
            );
        }
        CMD_GM_CANCEL_MATCHMAKING
        | CMD_GM_FINALIZE_GAME_CREATION
        | CMD_GM_UPDATE_HOST_MIGRATION
        | CMD_GM_RESET_DEDICATED_SERVER => {}
        _ => {}
    }

    (FireFrame::response(req, w.into_bytes()), notifs)
}

fn create_local_game(me: PeerId, local_uid: i64, fields: &[(TdfTag, TdfValue)]) -> LocalGame {
    let name = find_field(fields, "GNAM")
        .and_then(TdfValue::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("PeerParty LAN")
        .to_string();
    let settings = find_field(fields, "GSET")
        .and_then(TdfValue::as_i64)
        .unwrap_or(0x0107);
    let max_players = find_field(fields, "PCAP")
        .and_then(|v| match v {
            TdfValue::List { items, .. } => {
                items.first().and_then(TdfValue::as_u64).map(|n| n as u32)
            }
            TdfValue::VarIntList(items) => items.first().map(|&n| n.max(1) as u32),
            _ => None,
        })
        .unwrap_or(8)
        .clamp(1, 64);
    let attrs = find_field(fields, "ATTR")
        .map(TdfValue::as_string_map)
        .unwrap_or_default();
    let host_net = hub().net_info.lock().clone();

    let seq = NEXT_GAME_ID.fetch_add(1, Ordering::Relaxed);
    let peer_mix = (local_uid as u64).wrapping_mul(0x9E37_79B9) & 0x7FFF_0000;
    let raw_gid = (peer_mix ^ ((now_unix_secs() as u64 & 0xFFFF) << 8) ^ seq) & 0x7FFF_FFFF;
    let gid = if raw_gid == 0 { 1 } else { raw_gid as i64 };
    let lobby_id = lobby_id_from_game_id(gid);

    let game = LocalGame {
        gid,
        lobby_id: lobby_id.clone(),
        name,
        state: GAME_STATE_PRE_GAME,
        settings,
        max_players,
        attrs,
        host_uid: local_uid,
        host_net,
    };

    if let Some(lan) = crate::net::lan() {
        let lobby = lobby_from_game(&game, me);
        let _ = lan.create_lobby(lobby);
    }

    hub().games.lock().insert(gid, game.clone());
    game
}

fn lobby_from_game(game: &LocalGame, owner: PeerId) -> Lobby {
    let mut attrs = vec![
        Attr {
            key: "_name".into(),
            value: Value::Str(game.name.clone()),
            public: true,
        },
        Attr {
            key: "_state".into(),
            value: Value::Int(game.state),
            public: true,
        },
        Attr {
            key: "_settings".into(),
            value: Value::Int(game.settings),
            public: true,
        },
        Attr {
            key: "_port".into(),
            value: Value::Int(i64::from(game.host_net.ext_port)),
            public: true,
        },
    ];
    for (k, v) in &game.attrs {
        attrs.push(Attr {
            key: format!("a:{k}"),
            value: Value::Str(v.clone()),
            public: true,
        });
    }
    Lobby {
        id: game.lobby_id.clone(),
        namespace: NS.into(),
        owner,
        bucket: String::new(),
        max_members: game.max_players,
        permission: Permission::Public,
        allow_invites: true,
        host_migration: true,
        join_by_id: true,
        attrs,
        members: vec![Member {
            id: owner,
            attrs: Vec::new(),
        }],
        claim: Default::default(),
    }
}

fn game_from_lobby(lan: &Lan, lobby: &Lobby) -> LocalGame {
    let gid = game_id_from_lobby(&lobby.id);
    let mut name = "PeerParty LAN".to_string();
    let mut state = GAME_STATE_PRE_GAME;
    let mut settings = 0x0107i64;
    let mut attr_port: Option<u16> = None;
    let mut attrs = BTreeMap::new();
    for attr in &lobby.attrs {
        match (attr.key.as_str(), &attr.value) {
            ("_name", Value::Str(s)) => name = s.clone(),
            ("_state", Value::Int(v)) => state = *v,
            ("_settings", Value::Int(v)) => settings = *v,
            ("_port", Value::Int(v)) => {
                if let Ok(p) = u16::try_from(*v)
                    && p > 0
                {
                    attr_port = Some(p);
                }
            }
            (k, Value::Str(v)) if k.starts_with("a:") => {
                attrs.insert(k[2..].to_string(), v.clone());
            }
            _ => {}
        }
    }
    let mut host_net = peer_net_info(lan, lobby.owner);
    if let Some(p) = attr_port
        && host_net.ext_port == 3659
    {
        host_net.ext_port = p;
        host_net.int_port = p;
    }
    LocalGame {
        gid,
        lobby_id: lobby.id.clone(),
        name,
        state,
        settings,
        max_players: lobby.max_members.max(1),
        attrs,
        host_uid: blaze_id(lobby.owner),
        host_net,
    }
}

fn sync_game_to_lan(game: &LocalGame) {
    if let Some(lan) = crate::net::lan_if_started() {
        let edited = lobby_from_game(game, lan.me());
        let _ = lan.update(&game.lobby_id, Some(&edited), &[], &[]);
    }
}

fn search_lan_lobbies(lan: &Lan) -> Vec<Lobby> {
    let search_id = lan.search(Query::new(NS));
    let deadline = Instant::now() + SEARCH_WAIT;
    while Instant::now() < deadline {
        if let Some((_, found)) = hub().search_results.lock().remove(&search_id) {
            return found;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    lan.my_lobbies(NS)
}

fn join_existing_lan_game(want_gid: Option<i64>) -> Option<LocalGame> {
    if let Some(gid) = want_gid
        && let Some(local) = hub().games.lock().get(&gid).cloned()
    {
        return Some(local);
    }
    let lan = crate::net::lan()?;
    let lobbies = search_lan_lobbies(lan);
    let target = lobbies.into_iter().find(|l| {
        if let Some(gid) = want_gid {
            game_id_from_lobby(&l.id) == gid
        } else {
            l.owner != lan.me()
        }
    })?;

    if target.owner != lan.me() {
        hub().join_results.lock().remove(&target.id);
        let _ = lan.join(&target);
        let deadline = Instant::now() + JOIN_WAIT;
        let mut joined = false;
        while Instant::now() < deadline {
            if let Some((_, res)) = hub().join_results.lock().remove(&target.id) {
                if !matches!(res, JoinResult::Ok) {
                    return None;
                }
                joined = true;
                break;
            }
            if lan.lobby(&target.id).is_some() {
                joined = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        if !joined {
            return None;
        }
    }
    let game = game_from_lobby(lan, &target);
    hub().games.lock().insert(game.gid, game.clone());
    Some(game)
}

fn collect_visible_games() -> Vec<LocalGame> {
    let mut by_id: BTreeMap<i64, LocalGame> = hub()
        .games
        .lock()
        .iter()
        .map(|(&gid, g)| (gid, g.clone()))
        .collect();
    if let Some(lan) = crate::net::lan_if_started() {
        for lobby in search_lan_lobbies(lan) {
            let g = game_from_lobby(lan, &lobby);
            by_id.entry(g.gid).or_insert(g);
        }
    }
    by_id.into_values().collect()
}

// ---- Component 0x000F: Messaging ----

fn handle_messaging(req: &FireFrame, fields: &[(TdfTag, TdfValue)]) -> (FireFrame, Vec<FireFrame>) {
    let (me, local_uid, _) = local_identity();
    let mut w = TdfWriter::new();
    let mut notifs = Vec::new();

    match req.command {
        CMD_MSG_SEND_MESSAGE => {
            let msg_id = NEXT_MSG_ID.fetch_add(1, Ordering::Relaxed) as i64;
            w.int("MGID", msg_id);
            let body = find_field(fields, "ATTR")
                .map(TdfValue::as_string_map)
                .and_then(|m| m.values().next().cloned())
                .unwrap_or_default();
            let target_uid = find_field(fields, "TARG")
                .and_then(|v| match v {
                    TdfValue::ObjectId(oid) => Some(oid.entity_id),
                    TdfValue::VarInt(n) => Some(*n),
                    _ => None,
                })
                .unwrap_or(local_uid);

            let mut delivered_remote = false;
            if let Some(lan) = crate::net::lan_if_started() {
                for (peer, _) in lan.peers() {
                    if peer != me && blaze_id(peer) == target_uid {
                        let _ = lan.send(peer, MSG_SOCK, 0, body.as_bytes(), true, true, true);
                        delivered_remote = true;
                        break;
                    }
                }
            }
            if !delivered_remote && target_uid == local_uid {
                notifs.push(FireFrame::notify(
                    COMP_MESSAGING,
                    NOTIFY_MSG_MESSAGE,
                    build_notify_message(msg_id, local_uid, target_uid, &body),
                ));
            }
        }
        CMD_MSG_FETCH_MESSAGES | CMD_MSG_GET_MESSAGES => {
            let drained: VecDeque<(i64, i64, String)> = {
                let mut q = hub().messages.lock();
                std::mem::take(&mut *q)
            };
            w.int("CONT", drained.len() as i64);
            for (msg_id, from_uid, text) in drained {
                notifs.push(FireFrame::notify(
                    COMP_MESSAGING,
                    NOTIFY_MSG_MESSAGE,
                    build_notify_message(msg_id, from_uid, local_uid, &text),
                ));
            }
        }
        CMD_MSG_PURGE_MESSAGES | CMD_MSG_TOUCH_MESSAGES => {}
        _ => {}
    }

    (FireFrame::response(req, w.into_bytes()), notifs)
}

// ---- Component 0x0019: Association (Friends List) ----

fn handle_association(req: &FireFrame) -> (FireFrame, Vec<FireFrame>) {
    let (me, _, _) = local_identity();
    let mut w = TdfWriter::new();

    match req.command {
        CMD_ASSOC_ADD_USERS
        | CMD_ASSOC_REMOVE_USERS
        | CMD_ASSOC_GET_LIST_FOR_USER
        | CMD_ASSOC_GET_LISTS => {
            let mut members = Vec::new();
            if let Some(lan) = crate::net::lan_if_started() {
                for (peer, name) in lan.peers() {
                    if peer == me {
                        continue;
                    }
                    let uid = blaze_id(peer);
                    members.push(TdfValue::Group(vec![
                        (
                            TdfTag::from_str_lossy("LMID"),
                            TdfValue::Group(vec![
                                (TdfTag::from_str_lossy("ID"), TdfValue::VarInt(uid)),
                                (TdfTag::from_str_lossy("NAME"), TdfValue::String(name)),
                            ]),
                        ),
                        (
                            TdfTag::from_str_lossy("MATS"),
                            TdfValue::VarInt(now_unix_secs()),
                        ),
                    ]));
                }
            }
            let friend_list = TdfValue::Group(vec![
                (
                    TdfTag::from_str_lossy("INFO"),
                    TdfValue::Group(vec![
                        (
                            TdfTag::from_str_lossy("BOID"),
                            TdfValue::ObjectId(TdfObjectId {
                                component: COMP_ASSOCIATION,
                                entity_type: 1,
                                entity_id: 1,
                            }),
                        ),
                        (TdfTag::from_str_lossy("FLGS"), TdfValue::VarInt(0)),
                        (
                            TdfTag::from_str_lossy("LID"),
                            TdfValue::Group(vec![
                                (
                                    TdfTag::from_str_lossy("LNM"),
                                    TdfValue::String("friendList".into()),
                                ),
                                (TdfTag::from_str_lossy("TYPE"), TdfValue::VarInt(1)),
                            ]),
                        ),
                        (TdfTag::from_str_lossy("LMS"), TdfValue::VarInt(100)),
                    ]),
                ),
                (
                    TdfTag::from_str_lossy("LMEM"),
                    TdfValue::List {
                        elem_type: TdfType::Group,
                        items: members,
                    },
                ),
            ]);
            if req.command == CMD_ASSOC_GET_LISTS {
                w.field(
                    "LMAP",
                    &TdfValue::List {
                        elem_type: TdfType::Group,
                        items: vec![friend_list],
                    },
                );
            } else {
                w.field("LIST", &friend_list);
            }
        }
        _ => {}
    }

    (FireFrame::response(req, w.into_bytes()), Vec::new())
}

// ---- TDF Notification & Struct Builders ----

fn build_network_address(net: &NetInfo) -> TdfValue {
    let pair = TdfValue::Group(vec![
        (
            TdfTag::from_str_lossy("EXIP"),
            TdfValue::Group(vec![
                (
                    TdfTag::from_str_lossy("IP"),
                    TdfValue::VarInt(i64::from(net.ext_ip)),
                ),
                (
                    TdfTag::from_str_lossy("PORT"),
                    TdfValue::VarInt(i64::from(net.ext_port)),
                ),
            ]),
        ),
        (
            TdfTag::from_str_lossy("INIP"),
            TdfValue::Group(vec![
                (
                    TdfTag::from_str_lossy("IP"),
                    TdfValue::VarInt(i64::from(net.int_ip)),
                ),
                (
                    TdfTag::from_str_lossy("PORT"),
                    TdfValue::VarInt(i64::from(net.int_port)),
                ),
            ]),
        ),
    ]);
    TdfValue::union_valu(2, pair)
}

fn build_extended_data_group(net: &NetInfo) -> TdfValue {
    TdfValue::Group(vec![
        (TdfTag::from_str_lossy("ADDR"), build_network_address(net)),
        (
            TdfTag::from_str_lossy("BPS"),
            TdfValue::String("lan".into()),
        ),
        (TdfTag::from_str_lossy("CTY"), TdfValue::String("US".into())),
        (TdfTag::from_str_lossy("HWFG"), TdfValue::VarInt(0)),
        (
            TdfTag::from_str_lossy("QDAT"),
            TdfValue::Group(vec![
                (TdfTag::from_str_lossy("DBPS"), TdfValue::VarInt(1_000_000)),
                (TdfTag::from_str_lossy("NATT"), TdfValue::VarInt(1)), // Open NAT
                (TdfTag::from_str_lossy("UBPS"), TdfValue::VarInt(1_000_000)),
            ]),
        ),
        (TdfTag::from_str_lossy("UATT"), TdfValue::VarInt(0)),
    ])
}

fn build_user_identification(uid: i64, name: &str) -> TdfValue {
    TdfValue::Group(vec![
        (TdfTag::from_str_lossy("AID"), TdfValue::VarInt(uid)),
        (TdfTag::from_str_lossy("ALOC"), TdfValue::VarInt(1701729619)), // enUS
        (TdfTag::from_str_lossy("EXBB"), TdfValue::Blob(Vec::new())),
        (TdfTag::from_str_lossy("EXID"), TdfValue::VarInt(uid)),
        (TdfTag::from_str_lossy("ID"), TdfValue::VarInt(uid)),
        (
            TdfTag::from_str_lossy("NAME"),
            TdfValue::String(name.to_string()),
        ),
    ])
}

fn build_user_added(peer: PeerId, name: &str, net: NetInfo) -> Vec<u8> {
    let mut w = TdfWriter::new();
    w.field("DATA", &build_extended_data_group(&net));
    w.field("USER", &build_user_identification(blaze_id(peer), name));
    w.into_bytes()
}

fn build_extended_data_update(uid: i64, net: &NetInfo) -> Vec<u8> {
    let mut w = TdfWriter::new();
    w.field("DATA", &build_extended_data_group(net));
    w.int("USID", uid);
    w.into_bytes()
}

fn build_game_data_group(game: &LocalGame) -> TdfValue {
    TdfValue::Group(vec![
        (
            TdfTag::from_str_lossy("ADMN"),
            TdfValue::VarIntList(vec![game.host_uid]),
        ),
        (
            TdfTag::from_str_lossy("ATTR"),
            TdfValue::string_map(&game.attrs),
        ),
        (
            TdfTag::from_str_lossy("CAP"),
            TdfValue::VarIntList(vec![i64::from(game.max_players), 0]),
        ),
        (TdfTag::from_str_lossy("GID"), TdfValue::VarInt(game.gid)),
        (
            TdfTag::from_str_lossy("GNAM"),
            TdfValue::String(game.name.clone()),
        ),
        (
            TdfTag::from_str_lossy("GSET"),
            TdfValue::VarInt(game.settings),
        ),
        (TdfTag::from_str_lossy("GSTA"), TdfValue::VarInt(game.state)),
        (
            TdfTag::from_str_lossy("HNET"),
            TdfValue::List {
                elem_type: TdfType::Union,
                items: vec![build_network_address(&game.host_net)],
            },
        ),
        (
            TdfTag::from_str_lossy("HSES"),
            TdfValue::VarInt(game.host_uid),
        ),
        (
            TdfTag::from_str_lossy("MCAP"),
            TdfValue::VarInt(i64::from(game.max_players)),
        ),
        (TdfTag::from_str_lossy("NTOP"), TdfValue::VarInt(1)), // Peer-to-peer full mesh
        (
            TdfTag::from_str_lossy("PHST"),
            TdfValue::Group(vec![
                (
                    TdfTag::from_str_lossy("HPID"),
                    TdfValue::VarInt(game.host_uid),
                ),
                (TdfTag::from_str_lossy("HSLT"), TdfValue::VarInt(0)),
            ]),
        ),
        (
            TdfTag::from_str_lossy("THST"),
            TdfValue::Group(vec![
                (
                    TdfTag::from_str_lossy("HPID"),
                    TdfValue::VarInt(game.host_uid),
                ),
                (TdfTag::from_str_lossy("HSLT"), TdfValue::VarInt(0)),
            ]),
        ),
    ])
}

fn build_player_data_group(gid: i64, uid: i64, name: &str, slot: i64, net: &NetInfo) -> TdfValue {
    TdfValue::Group(vec![
        (TdfTag::from_str_lossy("EXID"), TdfValue::VarInt(uid)),
        (TdfTag::from_str_lossy("GID"), TdfValue::VarInt(gid)),
        (TdfTag::from_str_lossy("LOC"), TdfValue::VarInt(1701729619)),
        (
            TdfTag::from_str_lossy("NAME"),
            TdfValue::String(name.to_string()),
        ),
        (TdfTag::from_str_lossy("PID"), TdfValue::VarInt(uid)),
        (TdfTag::from_str_lossy("PNET"), build_network_address(net)),
        (TdfTag::from_str_lossy("SID"), TdfValue::VarInt(slot)),
        (
            TdfTag::from_str_lossy("STAT"),
            TdfValue::VarInt(PLAYER_STATE_ACTIVE_CONNECTED),
        ),
        (TdfTag::from_str_lossy("UID"), TdfValue::VarInt(uid)),
    ])
}

fn build_notify_game_setup(game: &LocalGame, local_uid: i64, local_name: &str) -> Vec<u8> {
    let mut roster: Vec<(i64, String, NetInfo)> = Vec::new();
    let local_net = hub().net_info.lock().clone();
    if let Some(lan) = crate::net::lan_if_started()
        && let Some(lobby) = lan.lobby(&game.lobby_id)
    {
        for m in &lobby.members {
            let uid = blaze_id(m.id);
            let pname = if uid == local_uid {
                local_name.to_string()
            } else {
                lan.peer_name(m.id).unwrap_or_else(|| "Player".into())
            };
            let pnet = if uid == local_uid {
                local_net.clone()
            } else {
                peer_net_info(lan, m.id)
            };
            roster.push((uid, pname, pnet));
        }
    }
    if !roster.iter().any(|(uid, _, _)| *uid == local_uid) {
        roster.push((local_uid, local_name.to_string(), local_net));
    }
    // Keep the host in slot 0 so PHST/THST HSLT=0 matches PROS.
    if let Some(pos) = roster.iter().position(|(uid, _, _)| *uid == game.host_uid)
        && pos != 0
    {
        roster.swap(0, pos);
    }
    let players: Vec<TdfValue> = roster
        .iter()
        .enumerate()
        .map(|(slot, (uid, pname, pnet))| {
            build_player_data_group(game.gid, *uid, pname, slot as i64, pnet)
        })
        .collect();
    let mut w = TdfWriter::new();
    w.field("GAME", &build_game_data_group(game));
    w.field(
        "PROS",
        &TdfValue::List {
            elem_type: TdfType::Group,
            items: players,
        },
    );
    w.field("REAS", &TdfValue::unset_union());
    w.into_bytes()
}

fn build_notify_player_joining(gid: i64, uid: i64, name: &str, net: &NetInfo) -> Vec<u8> {
    let mut w = TdfWriter::new();
    w.int("GID", gid);
    w.field("PDAT", &build_player_data_group(gid, uid, name, 1, net));
    w.into_bytes()
}

fn build_notify_player_state_change(gid: i64, uid: i64, state: i64) -> Vec<u8> {
    let mut w = TdfWriter::new();
    w.int("GID", gid);
    w.int("PID", uid);
    w.int("STAT", state);
    w.into_bytes()
}

fn build_notify_player_join_completed(gid: i64, uid: i64) -> Vec<u8> {
    let mut w = TdfWriter::new();
    w.int("GID", gid);
    w.int("PID", uid);
    w.into_bytes()
}

fn build_gid_payload(gid: i64) -> Vec<u8> {
    let mut w = TdfWriter::new();
    w.int("GID", gid);
    w.into_bytes()
}

fn build_notify_message(msg_id: i64, from_uid: i64, to_uid: i64, text: &str) -> Vec<u8> {
    let mut attrs = BTreeMap::new();
    attrs.insert("body".into(), text.to_string());
    let mut w = TdfWriter::new();
    w.int("FLAG", 0);
    w.int("MGID", msg_id);
    w.field(
        "PYLD",
        &TdfValue::Group(vec![
            (TdfTag::from_str_lossy("ATTR"), TdfValue::string_map(&attrs)),
            (TdfTag::from_str_lossy("FLAG"), TdfValue::VarInt(0)),
            (TdfTag::from_str_lossy("STAT"), TdfValue::VarInt(0)),
            (TdfTag::from_str_lossy("TAG"), TdfValue::VarInt(0)),
            (
                TdfTag::from_str_lossy("TARG"),
                TdfValue::ObjectId(TdfObjectId {
                    component: COMP_USERSESSIONS,
                    entity_type: 1,
                    entity_id: to_uid,
                }),
            ),
            (
                TdfTag::from_str_lossy("TYPE"),
                TdfValue::ObjectType(TdfObjectType {
                    component: COMP_MESSAGING,
                    entity_type: 1,
                }),
            ),
        ]),
    );
    w.field(
        "SRCE",
        &TdfValue::ObjectId(TdfObjectId {
            component: COMP_USERSESSIONS,
            entity_type: 1,
            entity_id: from_uid,
        }),
    );
    w.int("TIME", now_unix_secs());
    w.into_bytes()
}
