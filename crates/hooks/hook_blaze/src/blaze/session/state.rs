//! Shared Blaze session constants, state hub, and LAN identity helpers.
//!
//! Extracted to a leaf module so `session`, `session::builders`, `session::components`,
//! and `session::game_manager` form an acyclic dependency graph.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::net::{IpAddr, Ipv4Addr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use peerparty_core::sync::Condvar;
use peerparty_core::sync::traced::Mutex;
use peerparty_core::{JoinResult, Lan, Lobby, PeerId};

use super::super::frame::FireFrame;

// ---- Blaze Component IDs ----
pub const COMP_AUTH: u16 = 0x0001;
pub const COMP_GAMEMANAGER: u16 = 0x0004;
pub const COMP_REDIRECTOR: u16 = 0x0005;
pub const COMP_UTIL: u16 = 0x0009;
pub const COMP_MESSAGING: u16 = 0x000F;
pub const COMP_ASSOCIATION: u16 = 0x0019;
pub const COMP_USERSESSIONS: u16 = 0x7802;

// ---- Redirector (0x0005) ----
pub(super) const CMD_REDIR_GET_SERVER_INSTANCE: u16 = 0x0001;

// ---- Util (0x0009) ----
pub(super) const CMD_UTIL_FETCH_CLIENT_CONFIG: u16 = 0x0001;
pub(super) const CMD_UTIL_PING: u16 = 0x0002;
pub(super) const CMD_UTIL_LOCALIZE_STRINGS: u16 = 0x0004;
pub(super) const CMD_UTIL_GET_TELEMETRY_SERVER: u16 = 0x0005;
pub(super) const CMD_UTIL_GET_TICKER_SERVER: u16 = 0x0006;
pub(super) const CMD_UTIL_PRE_AUTH: u16 = 0x0007;
pub(super) const CMD_UTIL_POST_AUTH: u16 = 0x0008;
pub(super) const CMD_UTIL_USER_SETTINGS_LOAD: u16 = 0x000A;
pub(super) const CMD_UTIL_USER_SETTINGS_SAVE: u16 = 0x000B;
pub(super) const CMD_UTIL_USER_SETTINGS_LOAD_ALL: u16 = 0x000C;
pub(super) const CMD_UTIL_SET_CLIENT_DATA: u16 = 0x0003;
pub(super) const CMD_UTIL_SET_CLIENT_METRICS: u16 = 0x0016;
pub(super) const CMD_UTIL_SET_CONNECTION_STATE: u16 = 0x0017;

// ---- Authentication (0x0001) ----
pub(super) const CMD_AUTH_LIST_USER_ENTITLEMENTS2: u16 = 0x001D;
pub(super) const CMD_AUTH_GET_AUTH_TOKEN: u16 = 0x0024;
pub(super) const CMD_AUTH_LOGIN: u16 = 0x0028;
pub(super) const CMD_AUTH_SILENT_LOGIN: u16 = 0x002A;
pub(super) const CMD_AUTH_EXPRESS_LOGIN: u16 = 0x003C;
pub(super) const CMD_AUTH_LOGOUT: u16 = 0x0046;
pub(super) const CMD_AUTH_LIST_PERSONAS: u16 = 0x0064;
pub(super) const CMD_AUTH_LOGIN_PERSONA: u16 = 0x006E;
pub(super) const CMD_AUTH_ORIGIN_LOGIN: u16 = 0x0098;

// ---- UserSessions (0x7802) ----
pub(super) const CMD_US_FETCH_EXTENDED_DATA: u16 = 0x0003;
pub(super) const CMD_US_UPDATE_EXTENDED_DATA_ATTR: u16 = 0x0005;
pub(super) const CMD_US_UPDATE_HARDWARE_FLAGS: u16 = 0x0008;
pub(super) const CMD_US_LOOKUP_USER: u16 = 0x000C;
pub(super) const CMD_US_LOOKUP_USERS: u16 = 0x000D;
pub(super) const CMD_US_LOOKUP_USERS_BY_PREFIX: u16 = 0x000E;
pub(super) const CMD_US_LOOKUP_USERS_IDENT: u16 = 0x000F;
pub(super) const CMD_US_UPDATE_NETWORK_INFO: u16 = 0x0014;
pub(super) const CMD_US_LOOKUP_GEOIP: u16 = 0x0017;
pub(super) const CMD_US_UPDATE_CLIENT_DATA: u16 = 0x0019;
pub(super) const CMD_US_SET_USER_INFO_ATTR: u16 = 0x001A;
pub(super) const CMD_US_RESUME_SESSION: u16 = 0x0023;

pub(super) const NOTIFY_US_EXTENDED_DATA_UPDATE: u16 = 0x0001;
pub(super) const NOTIFY_US_USER_ADDED: u16 = 0x0002;
pub(super) const NOTIFY_US_USER_REMOVED: u16 = 0x0003;
pub(super) const NOTIFY_US_USER_SESSION_LOGIN: u16 = 0x0008;

// ---- GameManager (0x0004) ----
pub(super) const CMD_GM_CREATE_GAME: u16 = 0x0001;
pub(super) const CMD_GM_DESTROY_GAME: u16 = 0x0002;
pub(super) const CMD_GM_ADVANCE_GAME_STATE: u16 = 0x0003;
pub(super) const CMD_GM_SET_GAME_SETTINGS: u16 = 0x0004;
pub(super) const CMD_GM_SET_PLAYER_CAPACITY: u16 = 0x0005;
pub(super) const CMD_GM_SET_GAME_ATTRIBUTES: u16 = 0x0007;
pub(super) const CMD_GM_SET_PLAYER_ATTRIBUTES: u16 = 0x0008;
pub(super) const CMD_GM_JOIN_GAME: u16 = 0x0009;
pub(super) const CMD_GM_REMOVE_PLAYER: u16 = 0x000B;
pub(super) const CMD_GM_START_MATCHMAKING: u16 = 0x000D;
pub(super) const CMD_GM_CANCEL_MATCHMAKING: u16 = 0x000E;
pub(super) const CMD_GM_FINALIZE_GAME_CREATION: u16 = 0x000F;
pub(super) const CMD_GM_LEAVE_GAME_BY_GROUP: u16 = 0x0016;
pub(super) const CMD_GM_UPDATE_HOST_MIGRATION: u16 = 0x0018;
pub(super) const CMD_GM_RESET_DEDICATED_SERVER: u16 = 0x0019;
pub(super) const CMD_GM_UPDATE_MESH_CONNECTION: u16 = 0x001D;
pub(super) const CMD_GM_GET_GAME_LIST_SNAPSHOT: u16 = 0x0064;
pub(super) const CMD_GM_GET_GAME_DATA_FROM_ID: u16 = 0x0065;
pub(super) const CMD_GM_CREATE_OR_JOIN_GAME: u16 = 0x006A;

pub(super) const NOTIFY_GM_MATCHMAKING_FINISHED: u16 = 0x000A;
pub(super) const NOTIFY_GM_GAME_REMOVED: u16 = 0x0010;
pub(super) const NOTIFY_GM_GAME_SETUP: u16 = 0x0014;
pub(super) const NOTIFY_GM_PLAYER_JOINING: u16 = 0x0015;
pub(super) const NOTIFY_GM_PLAYER_JOIN_COMPLETED: u16 = 0x001E;
pub(super) const NOTIFY_GM_PLAYER_REMOVED: u16 = 0x0028;
pub(super) const NOTIFY_GM_PLATFORM_HOST_INITIALIZED: u16 = 0x0047;
pub(super) const NOTIFY_GM_GAME_STATE_CHANGE: u16 = 0x0064;
pub(super) const NOTIFY_GM_GAME_SETTINGS_CHANGE: u16 = 0x006E;
pub(super) const NOTIFY_GM_PLAYER_STATE_CHANGE: u16 = 0x0074;

// ---- Messaging (0x000F) ----
pub(super) const CMD_MSG_SEND_MESSAGE: u16 = 0x0001;
pub(super) const CMD_MSG_FETCH_MESSAGES: u16 = 0x0002;
pub(super) const CMD_MSG_PURGE_MESSAGES: u16 = 0x0003;
pub(super) const CMD_MSG_TOUCH_MESSAGES: u16 = 0x0004;
pub(super) const CMD_MSG_GET_MESSAGES: u16 = 0x0005;
pub(super) const NOTIFY_MSG_MESSAGE: u16 = 0x0001;

// ---- Association (0x0019) ----
pub(super) const CMD_ASSOC_ADD_USERS: u16 = 0x0001;
pub(super) const CMD_ASSOC_REMOVE_USERS: u16 = 0x0002;
pub(super) const CMD_ASSOC_GET_LIST_FOR_USER: u16 = 0x0004;
pub(super) const CMD_ASSOC_GET_LISTS: u16 = 0x0006;

/// Blaze PlayerState::ACTIVE_CONNECTED.
pub(super) const PLAYER_STATE_ACTIVE_CONNECTED: i64 = 4;
/// Blaze GameState::PRE_GAME.
pub(super) const GAME_STATE_PRE_GAME: i64 = 1;
/// Blaze MatchmakingResult::SUCCESS_CREATED_GAME.
pub(super) const MM_SUCCESS_CREATED: i64 = 0;
/// Blaze MatchmakingResult::SUCCESS_JOINED_EXISTING_GAME.
pub(super) const MM_SUCCESS_JOINED: i64 = 1;

pub(super) const SEARCH_WAIT: Duration = Duration::from_millis(400);
pub(super) const JOIN_WAIT: Duration = Duration::from_secs(2);
pub(super) const STALE_RESULT_AGE: Duration = Duration::from_secs(10);
pub(super) const MAX_PENDING_RESULTS: usize = 64;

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
    peerparty_hook_rt::util::time::unix_u64() as i64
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

pub(in crate::blaze) struct BlazeHub {
    pub(in crate::blaze) clients: Mutex<HashMap<u64, std::sync::mpsc::SyncSender<Arc<FireFrame>>>>,
    pub(super) games: Mutex<HashMap<i64, LocalGame>>,
    pub(super) user_settings: Mutex<BTreeMap<String, String>>,
    pub(super) net_info: Mutex<NetInfo>,
    pub(super) searches: peerparty_hook_rt::util::baas::SearchHub,
    pub(super) join_results: Mutex<BoundedResults<String, JoinResult>>,
    join_cv: Condvar,
    join_epoch: AtomicU64,
    pub(super) messages: Mutex<VecDeque<(i64, i64, String)>>,
}

pub(super) struct BoundedResults<K, V> {
    map: HashMap<K, (Instant, V)>,
    pub(super) next_expire: Option<Instant>,
}

impl<K: Eq + std::hash::Hash + Clone, V> BoundedResults<K, V> {
    pub(super) fn new() -> Self {
        Self {
            map: HashMap::new(),
            next_expire: None,
        }
    }

    pub(super) fn insert(&mut self, key: K, val: V, now: Instant) {
        let should_sweep = match self.next_expire {
            None => false,
            Some(t) => now >= t,
        };
        if should_sweep {
            let mut min_ts: Option<Instant> = None;
            self.map.retain(|_, (ts, _)| {
                let keep = now.saturating_duration_since(*ts) < STALE_RESULT_AGE;
                if keep {
                    min_ts = Some(match min_ts {
                        None => *ts,
                        Some(m) => m.min(*ts),
                    });
                }
                keep
            });
            self.next_expire = min_ts.map(|ts| ts.checked_add(STALE_RESULT_AGE).unwrap_or(now));
        }
        if self.map.len() >= MAX_PENDING_RESULTS
            && !self.map.contains_key(&key)
            && let Some(oldest) = self
                .map
                .iter()
                .min_by_key(|(_, (ts, _))| *ts)
                .map(|(k, _)| k.clone())
        {
            self.map.remove(&oldest);
        }
        self.map.insert(key, (now, val));
        let exp = now.checked_add(STALE_RESULT_AGE).unwrap_or(now);
        self.next_expire = Some(match self.next_expire {
            None => exp,
            Some(cur) => cur.min(exp),
        });
    }

    pub(super) fn remove<Q>(&mut self, key: &Q) -> Option<V>
    where
        K: std::borrow::Borrow<Q>,
        Q: Eq + std::hash::Hash + ?Sized,
    {
        let (_, val) = self.map.remove(key)?;
        if self.map.is_empty() {
            self.next_expire = None;
        }
        Some(val)
    }

    #[cfg(test)]
    pub(super) fn clear(&mut self) {
        self.map.clear();
        self.next_expire = None;
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.map.len()
    }

    #[cfg(test)]
    pub(super) fn contains_key(&self, key: &K) -> bool {
        self.map.contains_key(key)
    }
}

impl BlazeHub {
    pub(in crate::blaze) fn new() -> Self {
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
            join_results: Mutex::new("blaze.join_results", BoundedResults::new()),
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
        map.insert(lobby, result, now);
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
            if let Some(res) = map.remove(lobby_id) {
                return Some(res);
            }
            if self.join_epoch.load(Ordering::Acquire) != seen {
                continue;
            }
            map = map.wait_timeout(&self.join_cv, remaining);
            if let Some(res) = map.remove(lobby_id) {
                return Some(res);
            }
        }
    }

    pub(in crate::blaze) fn broadcast(&self, frame: FireFrame) {
        let senders: Vec<(u64, std::sync::mpsc::SyncSender<Arc<FireFrame>>)> = {
            let clients = self.clients.lock();
            clients.iter().map(|(&id, tx)| (id, tx.clone())).collect()
        };
        let shared = Arc::new(frame);
        let mut dead = Vec::new();
        for (id, tx) in senders {
            match tx.try_send(Arc::clone(&shared)) {
                Ok(()) | Err(std::sync::mpsc::TrySendError::Full(_)) => {}
                Err(std::sync::mpsc::TrySendError::Disconnected(_)) => dead.push(id),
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
    let port = lan
        .presence_value(peer, "blaze:port")
        .and_then(|v| v.parse::<u16>().ok())
        .unwrap_or(3659);
    NetInfo {
        ext_ip: ip,
        ext_port: port,
        int_ip: ip,
        int_port: port,
    }
}
