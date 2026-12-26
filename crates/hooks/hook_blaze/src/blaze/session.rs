//! EA Blaze Fire2 RPC connection handler and PeerParty LAN bridge.
//!
//! Handles both the Redirector (`0x0005`) and Main Blaze server components
//! (`0x0009` Util, `0x0001` Authentication, `0x7802` UserSessions, `0x0004`
//! GameManager, `0x000F` Messaging, `0x0019` Association) over TLS or cleartext
//! TCP, bridged onto PeerParty's LAN engine (`NS = "blaze.game"`, `MSG_SOCK = "blaze:msg"`).

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::{self, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use peerparty_core::sync::Condvar;
use peerparty_core::sync::traced::Mutex;
use peerparty_core::{Event, JoinResult, Lan, Lobby, Member, MemberStatus, PeerId};

use crate::net::Front;

use super::frame::{FireFrame, MsgType};
use super::tdf::{TdfTag, TdfValue, TdfWriter, decode_fields};
use super::{MSG_SOCK, NS, qos};

mod builders;
mod components;
mod game_manager;

use builders::{
    build_notify_message, build_notify_player_join_completed, build_notify_player_joining,
    build_notify_player_state_change, build_user_added,
};

use components::{
    handle_association, handle_auth, handle_messaging, handle_redirector, handle_user_sessions,
    handle_util,
};
use game_manager::handle_game_manager;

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
pub(super) static NEXT_GAME_ID: AtomicU64 = AtomicU64::new(1);
pub(super) static NEXT_MSG_ID: AtomicU64 = AtomicU64::new(1);
pub(super) static NEXT_MM_ID: AtomicU64 = AtomicU64::new(1);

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
    let h = peerparty_core::hash::fnv1a64(lobby_id.as_bytes());
    let id = (h & 0x7FFF_FFFF) as i64;
    if id == 0 { 1 } else { id }
}

pub(super) fn lobby_id_from_game_id(gid: i64) -> String {
    format!("blaze-{gid}")
}

pub(super) fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

#[derive(Clone, Debug)]
pub(super) struct NetInfo {
    pub(super) ext_ip: u32,
    pub(super) ext_port: u16,
    pub(super) int_ip: u32,
    pub(super) int_port: u16,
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
pub(super) struct LocalGame {
    pub(super) gid: i64,
    pub(super) lobby_id: String,
    pub(super) name: String,
    pub(super) state: i64,
    pub(super) settings: i64,
    pub(super) max_players: u32,
    pub(super) attrs: BTreeMap<String, String>,
    pub(super) host_uid: i64,
    pub(super) host_net: NetInfo,
}

pub(super) struct BlazeHub {
    pub(super) clients: Mutex<HashMap<u64, Sender<Arc<FireFrame>>>>,
    pub(super) games: Mutex<HashMap<i64, LocalGame>>,
    pub(super) user_settings: Mutex<BTreeMap<String, String>>,
    pub(super) net_info: Mutex<NetInfo>,
    pub(super) searches: peerparty_hook_rt::util::baas::SearchHub,
    pub(super) join_results: Mutex<HashMap<String, (Instant, JoinResult)>>,
    join_cv: Condvar,
    join_epoch: AtomicU64,
    pub(super) messages: Mutex<VecDeque<(i64, i64, String)>>,
}

fn insert_bounded<K: Eq + std::hash::Hash + Clone, V>(
    map: &mut HashMap<K, (Instant, V)>,
    key: K,
    val: V,
    now: Instant,
) {
    map.retain(|_, (ts, _)| now.saturating_duration_since(*ts) < STALE_RESULT_AGE);
    if map.len() >= MAX_PENDING_RESULTS
        && !map.contains_key(&key)
        && let Some(oldest) = map
            .iter()
            .min_by_key(|(_, (ts, _))| *ts)
            .map(|(k, _)| k.clone())
    {
        map.remove(&oldest);
    }
    map.insert(key, (now, val));
}

impl BlazeHub {
    pub(super) fn new() -> Self {
        Self {
            clients: Mutex::new("blaze.clients", HashMap::new()),
            games: Mutex::new("blaze.games", HashMap::new()),
            user_settings: Mutex::new("blaze.user_settings", BTreeMap::new()),
            net_info: Mutex::new("blaze.net_info", NetInfo::default()),
            searches: peerparty_hook_rt::util::baas::SearchHub::with_limits(
                "blaze.search_results",
                MAX_PENDING_RESULTS,
                MAX_PENDING_RESULTS,
                STALE_RESULT_AGE,
            ),
            join_results: Mutex::new("blaze.join_results", HashMap::new()),
            join_cv: Condvar::new(),
            join_epoch: AtomicU64::new(0),
            messages: Mutex::new("blaze.messages", VecDeque::new()),
        }
    }

    pub(super) fn complete_search(&self, search_id: u64, results: Vec<Lobby>) {
        self.searches.complete(search_id, results);
    }

    pub(super) fn wait_search_result(
        &self,
        search_id: u64,
        timeout: Duration,
    ) -> Option<Vec<Lobby>> {
        self.searches.wait_timeout(search_id, timeout)
    }

    pub(super) fn complete_join(&self, lobby: String, result: JoinResult) {
        let now = Instant::now();
        let mut map = self.join_results.lock();
        insert_bounded(&mut map, lobby, result, now);
        self.join_cv.notify_all();
    }

    pub(super) fn notify_join_waiters(&self) {
        self.join_epoch.fetch_add(1, Ordering::Release);
        let _guard = self.join_results.lock();
        self.join_cv.notify_all();
    }

    pub(super) fn wait_join_result(
        &self,
        lobby_id: &str,
        timeout: Duration,
        mut already_joined: impl FnMut() -> bool,
    ) -> Option<JoinResult> {
        let deadline = Instant::now() + timeout;
        loop {
            let seen = self.join_epoch.load(Ordering::Acquire);
            if already_joined() {
                return Some(JoinResult::Ok);
            }
            let remaining = deadline.checked_duration_since(Instant::now())?;
            if remaining.is_zero() {
                return None;
            }
            let mut map = self.join_results.lock();
            if let Some((_, res)) = map.remove(lobby_id) {
                return Some(res);
            }
            if self.join_epoch.load(Ordering::Acquire) != seen {
                continue;
            }
            map = map.wait_timeout(&self.join_cv, remaining);
            if let Some((_, res)) = map.remove(lobby_id) {
                return Some(res);
            }
        }
    }

    pub(super) fn broadcast(&self, frame: FireFrame) {
        let senders: Vec<(u64, Sender<Arc<FireFrame>>)> = {
            let clients = self.clients.lock();
            clients.iter().map(|(&id, tx)| (id, tx.clone())).collect()
        };
        let shared = Arc::new(frame);
        let mut dead = Vec::new();
        for (id, tx) in senders {
            if tx.send(Arc::clone(&shared)).is_err() {
                dead.push(id);
            }
        }
        if !dead.is_empty() {
            let mut clients = self.clients.lock();
            for id in dead {
                clients.remove(&id);
            }
        }
    }
}

static HUB: OnceLock<BlazeHub> = OnceLock::new();

pub(super) fn hub() -> &'static BlazeHub {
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
        let mut had_work = false;
        if let Some(lan) = crate::net::lan_if_started() {
            for ev in crate::net::take(Front::Blaze) {
                had_work = true;
                handle_lan_event(lan, ev);
            }
            while let Some(pkt) = lan.receive_where(None, |s| s == MSG_SOCK) {
                had_work = true;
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
            hub().complete_search(search, results);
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
    let mut stream = BufReadWrite::new(stream);
    let conn_id = NEXT_CONN_ID.fetch_add(1, Ordering::Relaxed);
    let (tx, rx): (Sender<Arc<FireFrame>>, Receiver<Arc<FireFrame>>) = mpsc::channel();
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

pub(super) fn local_identity() -> (PeerId, i64, String) {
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

pub(super) fn peer_net_info(lan: &Lan, peer: PeerId) -> NetInfo {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wait_search_result_wakes_immediately_on_completion() {
        let test_hub = Arc::new(BlazeHub::new());
        let h = Arc::clone(&test_hub);
        let producer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(5));
            h.complete_search(77, vec![Lobby::new(NS)]);
        });
        let start = Instant::now();
        let got = test_hub.wait_search_result(77, Duration::from_millis(400));
        let elapsed = start.elapsed();
        let _ = producer.join();

        assert_eq!(got.map(|v| v.len()), Some(1));
        assert!(
            elapsed < Duration::from_millis(100),
            "expected immediate search wakeup, took {elapsed:?}"
        );
    }

    #[test]
    fn wait_search_result_handles_precompleted_without_lost_wakeup() {
        let test_hub = BlazeHub::new();
        test_hub.complete_search(88, vec![Lobby::new(NS)]);
        let start = Instant::now();
        let got = test_hub.wait_search_result(88, Duration::from_millis(400));
        let elapsed = start.elapsed();

        assert_eq!(got.map(|v| v.len()), Some(1));
        assert!(
            elapsed < Duration::from_millis(50),
            "expected instant return for precompleted search, took {elapsed:?}"
        );
    }

    #[test]
    fn wait_search_result_times_out_when_no_completion() {
        let test_hub = BlazeHub::new();
        let start = Instant::now();
        let got = test_hub.wait_search_result(99, Duration::from_millis(30));
        let elapsed = start.elapsed();

        assert!(got.is_none());
        assert!(
            elapsed >= Duration::from_millis(20),
            "expected timeout wait, returned early in {elapsed:?}"
        );
    }

    #[test]
    fn wait_join_result_wakes_immediately_and_avoids_lost_wakeup() {
        let test_hub = Arc::new(BlazeHub::new());
        let h = Arc::clone(&test_hub);
        let producer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(5));
            h.complete_join("blaze-42".to_string(), JoinResult::Ok);
        });
        let start = Instant::now();
        let got = test_hub.wait_join_result("blaze-42", Duration::from_millis(500), || false);
        let elapsed = start.elapsed();
        let _ = producer.join();

        assert_eq!(got, Some(JoinResult::Ok));
        assert!(
            elapsed < Duration::from_millis(100),
            "expected immediate join wakeup, took {elapsed:?}"
        );

        // Pre-completed result returns immediately without waiting.
        test_hub.complete_join("blaze-43".to_string(), JoinResult::Full);
        let start = Instant::now();
        let pre = test_hub.wait_join_result("blaze-43", Duration::from_millis(500), || false);
        let pre_elapsed = start.elapsed();
        assert_eq!(pre, Some(JoinResult::Full));
        assert!(
            pre_elapsed < Duration::from_millis(50),
            "expected instant return for precompleted join, took {pre_elapsed:?}"
        );
    }

    #[test]
    fn wait_join_result_wakes_promptly_when_already_joined_after_notify() {
        let test_hub = Arc::new(BlazeHub::new());
        let joined = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let h = Arc::clone(&test_hub);
        let j = Arc::clone(&joined);
        let producer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(5));
            j.store(true, Ordering::Release);
            h.notify_join_waiters();
        });
        let start = Instant::now();
        let got = test_hub.wait_join_result("blaze-99", Duration::from_millis(500), || {
            joined.load(Ordering::Acquire)
        });
        let elapsed = start.elapsed();
        let _ = producer.join();

        assert_eq!(got, Some(JoinResult::Ok));
        assert!(
            elapsed < Duration::from_millis(100),
            "expected immediate early-exit wakeup, took {elapsed:?}"
        );
    }

    #[test]
    fn insert_bounded_evicts_single_oldest_entry_preserving_newer_entries() {
        let mut map: HashMap<u64, (Instant, u64)> = HashMap::new();
        let base = Instant::now();
        for i in 0..MAX_PENDING_RESULTS as u64 {
            let ts = base + Duration::from_millis(i);
            insert_bounded(&mut map, i, i, ts);
        }
        assert_eq!(map.len(), MAX_PENDING_RESULTS);

        // Inserting one more must evict only key 0 (oldest) and keep keys 1..MAX_PENDING_RESULTS.
        let newest_key = MAX_PENDING_RESULTS as u64;
        let newest_ts = base + Duration::from_millis(newest_key);
        insert_bounded(&mut map, newest_key, newest_key, newest_ts);

        assert_eq!(map.len(), MAX_PENDING_RESULTS);
        assert!(!map.contains_key(&0), "oldest entry should be evicted");
        assert!(map.contains_key(&1), "second-oldest entry must remain");
        assert!(
            map.contains_key(&newest_key),
            "newest entry must be inserted"
        );
    }

    enum ReadStep {
        Data(VecDeque<u8>),
        WouldBlock,
    }

    struct ScriptedReader {
        steps: VecDeque<ReadStep>,
        max_chunk: usize,
    }

    impl Read for ScriptedReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let Some(front) = self.steps.front_mut() else {
                return Ok(0);
            };
            match front {
                ReadStep::WouldBlock => {
                    self.steps.pop_front();
                    Err(io::Error::from(io::ErrorKind::WouldBlock))
                }
                ReadStep::Data(bytes) => {
                    let take = buf.len().min(self.max_chunk).min(bytes.len());
                    for slot in buf.iter_mut().take(take) {
                        if let Some(b) = bytes.pop_front() {
                            *slot = b;
                        }
                    }
                    if bytes.is_empty() {
                        self.steps.pop_front();
                    }
                    Ok(take)
                }
            }
        }
    }

    fn test_frame(seq: u16, payload: Vec<u8>) -> FireFrame {
        FireFrame {
            component: COMP_UTIL,
            command: CMD_UTIL_PING,
            error: 0,
            msg_type: MsgType::Request,
            seq,
            payload,
        }
    }

    #[test]
    fn buf_read_write_handles_back_to_back_and_jumbo_frames_to_eof() {
        let f1 = test_frame(1, b"hello".to_vec());
        let f2 = test_frame(2, vec![0xAB; u16::MAX as usize + 17]);
        let mut wire = f1.encode();
        wire.extend_from_slice(&f2.encode());
        let mut reader = BufReadWrite::new(ScriptedReader {
            steps: VecDeque::from([ReadStep::Data(wire.into())]),
            max_chunk: usize::MAX,
        });

        let got1 = FireFrame::read_from(&mut reader);
        let got2 = FireFrame::read_from(&mut reader);
        let eof = FireFrame::read_from(&mut reader);

        assert!(matches!(got1, Ok(Some(ref f)) if f == &f1));
        assert!(matches!(got2, Ok(Some(ref f)) if f == &f2));
        assert!(matches!(eof, Ok(None)));
    }

    #[test]
    fn buf_read_write_handles_one_byte_chunks_and_would_block_between_frames() {
        let f1 = test_frame(10, b"first".to_vec());
        let f2 = test_frame(11, b"second".to_vec());
        let mut reader = BufReadWrite::new(ScriptedReader {
            steps: VecDeque::from([
                ReadStep::Data(f1.encode().into()),
                ReadStep::WouldBlock,
                ReadStep::Data(f2.encode().into()),
            ]),
            max_chunk: 1,
        });

        let got1 = FireFrame::read_from(&mut reader);
        let blocked = FireFrame::read_from(&mut reader);
        let got2 = FireFrame::read_from(&mut reader);
        let eof = FireFrame::read_from(&mut reader);

        assert!(matches!(got1, Ok(Some(ref f)) if f == &f1));
        assert!(matches!(
            blocked,
            Err(ref e) if e.kind() == io::ErrorKind::WouldBlock
        ));
        assert!(matches!(got2, Ok(Some(ref f)) if f == &f2));
        assert!(matches!(eof, Ok(None)));
    }
}
