//! Quazal / Storm session store and PeerParty LAN lobby bridging.

use std::collections::{HashMap, VecDeque};
use std::net::Ipv4Addr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use peerparty_core::sync::traced::Mutex;
use peerparty_core::{Attr, Lan, Lobby, Member, PeerId, Permission, Query, Value};

use super::super::NS;

static NEXT_SESSION_ID: AtomicU32 = AtomicU32::new(1000);

/// Derives a stable Quazal PID from a PeerParty `PeerId`. It is 24 bits long: some games' menus
/// pass a friend's through a float, which rounds any more, and an invite then names nobody.
pub fn pid_from_peer(peer: PeerId) -> u32 {
    let raw = u32::from_le_bytes([peer.0[0], peer.0[1], peer.0[2], peer.0[3]]);
    (raw & 0x00FF_FFFF).max(1000)
}

/// Returns the local player's stable Quazal PID.
pub fn local_pid() -> u32 {
    crate::net::lan_if_started()
        .map(|lan| pid_from_peer(lan.me()))
        .unwrap_or(1001)
}

const MAX_PEERS: usize = 256;
const MAX_SESSIONS: usize = 128;
const LAN_SEARCH_THROTTLE: Duration = Duration::from_millis(500);

/// A Quazal / Storm multiplayer session tracked locally and mirrored to PeerParty LAN.
#[derive(Clone, Debug)]
pub struct SessionRecord {
    /// Numeric session identifier.
    pub session_id: u32,
    /// Optional Storm/Quazal UUID identifier.
    pub session_uuid: Option<String>,
    /// Game-defined session type identifier.
    pub type_id: u32,
    /// Quazal PID of the session host.
    pub host_pid: u32,
    /// Advertised host connection URL.
    pub host_url: String,
    /// Human-readable session name.
    pub name: String,
    /// Maximum number of participants allowed.
    pub max_players: u32,
    /// Currently joined participant PIDs.
    pub participants: Vec<u32>,
    /// Associated PeerParty LAN lobby ID, if published.
    pub lobby_id: Option<String>,
    /// Arbitrary session key/value attributes.
    pub attrs: HashMap<String, String>,
}

pub(super) struct SessionStore {
    pub(super) sessions: HashMap<u32, SessionRecord>,
    uuid_index: HashMap<String, u32>,
    order: VecDeque<u32>,
    pub(super) registered_urls: HashMap<u32, String>,
    url_order: VecDeque<u32>,
    pub(super) session_keys: HashMap<u32, [u8; 16]>,
    key_order: VecDeque<u32>,
    pub(super) search_results: HashMap<u64, (Instant, Vec<Lobby>)>,
    next_search_expire: Option<Instant>,
    last_lan_search: Option<Instant>,
    pub(super) cached_lan_lobbies: Vec<Lobby>,
    pub(super) local_presence: String,
}

impl SessionStore {
    fn new() -> Self {
        Self {
            sessions: HashMap::new(),
            uuid_index: HashMap::new(),
            order: VecDeque::new(),
            registered_urls: HashMap::new(),
            url_order: VecDeque::new(),
            session_keys: HashMap::new(),
            key_order: VecDeque::new(),
            search_results: HashMap::new(),
            next_search_expire: None,
            last_lan_search: None,
            cached_lan_lobbies: Vec::new(),
            local_presence: "Online".to_string(),
        }
    }

    pub(super) fn note_search_expire(&mut self, deadline: Instant) {
        self.next_search_expire = Some(
            self.next_search_expire
                .map_or(deadline, |existing| existing.min(deadline)),
        );
    }

    pub(super) fn prune_search_results(&mut self, now: Instant, max_age: Duration) {
        if self.next_search_expire.is_none_or(|t| now < t) {
            return;
        }
        let mut next: Option<Instant> = None;
        self.search_results.retain(|_, (ts, _)| {
            let keep = now.saturating_duration_since(*ts) < max_age;
            if keep {
                let expire_at = *ts + max_age;
                next = Some(next.map_or(expire_at, |existing| existing.min(expire_at)));
            }
            keep
        });
        self.next_search_expire = next;
    }

    pub(super) fn record_search_result(
        &mut self,
        search: u64,
        now: Instant,
        results: Vec<Lobby>,
        max_age: Duration,
        max_pending: usize,
    ) {
        self.prune_search_results(now, max_age);
        if self.search_results.len() < max_pending {
            self.search_results.insert(search, (now, results.clone()));
            self.note_search_expire(now + max_age);
        }
        self.cached_lan_lobbies = results;
    }

    pub(super) fn upsert_session(&mut self, rec: SessionRecord) {
        let id = rec.session_id;
        if let Some(slot) = self.sessions.get_mut(&id) {
            let uuid_unchanged = match (slot.session_uuid.as_deref(), rec.session_uuid.as_deref()) {
                (Some(prev), Some(next)) => prev.eq_ignore_ascii_case(next),
                (None, None) => true,
                _ => false,
            };
            if !uuid_unchanged {
                if let Some(prev_uuid) = slot.session_uuid.as_deref() {
                    self.uuid_index.remove(&prev_uuid.to_ascii_lowercase());
                }
                if let Some(ref next_uuid) = rec.session_uuid {
                    self.uuid_index.insert(next_uuid.to_ascii_lowercase(), id);
                }
            }
            *slot = rec;
            return;
        }
        while self.sessions.len() >= MAX_SESSIONS {
            if let Some(old) = self.order.pop_front() {
                if let Some(old_rec) = self.sessions.remove(&old)
                    && let Some(u) = old_rec.session_uuid
                {
                    self.uuid_index.remove(&u.to_ascii_lowercase());
                }
            } else {
                break;
            }
        }
        self.order.push_back(id);
        if let Some(ref u) = rec.session_uuid {
            self.uuid_index.insert(u.to_ascii_lowercase(), id);
        }
        self.sessions.insert(id, rec);
    }

    pub(super) fn remove_session(&mut self, id: u32) -> Option<SessionRecord> {
        let removed = self.sessions.remove(&id)?;
        self.order.retain(|&x| x != id);
        if let Some(ref u) = removed.session_uuid {
            self.uuid_index.remove(&u.to_ascii_lowercase());
        }
        Some(removed)
    }

    pub(super) fn register_url(&mut self, pid: u32, url: String) {
        crate::util::baas::bounded_fifo_insert(
            &mut self.registered_urls,
            &mut self.url_order,
            pid,
            url,
            MAX_PEERS,
            false,
        );
    }

    pub(super) fn store_session_key(&mut self, pid: u32, key: [u8; 16]) {
        crate::util::baas::bounded_fifo_insert(
            &mut self.session_keys,
            &mut self.key_order,
            pid,
            key,
            MAX_PEERS,
            false,
        );
    }
}

pub(super) fn store() -> &'static Mutex<SessionStore> {
    static STORE: OnceLock<Mutex<SessionStore>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new("ubisoft.sessions", SessionStore::new()))
}

fn lobby_id_from_session(session_id: u32) -> String {
    format!("ubi-{session_id}")
}

fn lobby_from_session(rec: &SessionRecord, owner: PeerId) -> Lobby {
    let mut attrs = vec![
        Attr {
            key: "session_id".into(),
            value: Value::Int(i64::from(rec.session_id)),
            public: true,
        },
        Attr {
            key: "type_id".into(),
            value: Value::Int(i64::from(rec.type_id)),
            public: true,
        },
        Attr {
            key: "host_pid".into(),
            value: Value::Int(i64::from(rec.host_pid)),
            public: true,
        },
        Attr {
            key: "host_url".into(),
            value: Value::Str(rec.host_url.clone()),
            public: true,
        },
        Attr {
            key: "name".into(),
            value: Value::Str(rec.name.clone()),
            public: true,
        },
    ];
    if let Some(ref u) = rec.session_uuid {
        attrs.push(Attr {
            key: "session_uuid".into(),
            value: Value::Str(u.clone()),
            public: true,
        });
    }
    for (k, v) in rec.attrs.iter().take(16) {
        attrs.push(Attr {
            key: format!("a_{k}"),
            value: Value::Str(v.clone()),
            public: true,
        });
    }
    Lobby {
        id: rec
            .lobby_id
            .clone()
            .unwrap_or_else(|| lobby_id_from_session(rec.session_id)),
        namespace: NS.into(),
        owner,
        bucket: String::new(),
        max_members: rec.max_players.clamp(1, 64),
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

/// Non-blocking LAN lobby search suitable for the single-threaded Quazal UDP recv loop.
/// Never sleeps: triggers a throttled async `lan.search` and immediately returns any
/// completed cached results merged with `lan.my_lobbies(NS)`.
fn search_lan_lobbies_nonblocking(lan: &Lan) -> Vec<Lobby> {
    let now = Instant::now();
    let (should_kick, cached) = {
        let mut s = store().lock();
        // Harvest any completed search results without waiting.
        let latest = s.search_results.drain().max_by_key(|(_, (ts, _))| *ts);
        s.next_search_expire = None;
        if let Some((_, latest)) = latest {
            s.cached_lan_lobbies = latest.1;
        }
        let due = s
            .last_lan_search
            .is_none_or(|ts| now.saturating_duration_since(ts) >= LAN_SEARCH_THROTTLE);
        if due {
            s.last_lan_search = Some(now);
            (true, Vec::new())
        } else {
            (false, s.cached_lan_lobbies.clone())
        }
    };
    let mut out = if should_kick {
        let _ = lan.search(Query::new(NS));
        store().lock().cached_lan_lobbies.clone()
    } else {
        cached
    };
    for mine in lan.my_lobbies(NS) {
        if !out.iter().any(|l| l.id == mine.id) {
            out.push(mine);
        }
    }
    out
}

/// Creates a session with explicit host PID and optional UUID identifier.
pub fn create_session_with_host(
    type_id: u32,
    name: String,
    max_players: u32,
    host_pid: u32,
    host_url: String,
    attrs: HashMap<String, String>,
    session_uuid: Option<String>,
) -> SessionRecord {
    let session_id = NEXT_SESSION_ID.fetch_add(1, Ordering::Relaxed);
    let capped_max = max_players.clamp(1, 64);
    let lobby_id = lobby_id_from_session(session_id);
    let lan_ip = super::super::reachable_lan_ip(Ipv4Addr::LOCALHOST);
    let sanitized_url = super::super::sanitize_host_url(&host_url, lan_ip);

    let mut rec = SessionRecord {
        session_id,
        session_uuid,
        type_id,
        host_pid,
        host_url: sanitized_url,
        name,
        max_players: capped_max,
        participants: vec![host_pid],
        lobby_id: Some(lobby_id),
        attrs,
    };

    if let Some(lan) = crate::net::lan_if_started() {
        let lobby = lobby_from_session(&rec, lan.me());
        match lan.create_lobby(lobby) {
            Ok(created) => {
                rec.lobby_id = Some(created.id);
            }
            Err(e) => {
                crate::log!(
                    "ubisoft quazal: create_session lan.create_lobby failed for {session_id}: {e:?}"
                );
                rec.lobby_id = None;
            }
        }
    }

    store().lock().upsert_session(rec.clone());
    rec
}

/// Resolves a Storm/Quazal UUID session ID string to its numeric `session_id`.
pub fn resolve_session_uuid(uuid: &str) -> Option<u32> {
    if uuid.len() <= 64 && uuid.is_ascii() {
        let mut buf = [0u8; 64];
        for (dst, &src) in buf.iter_mut().zip(uuid.as_bytes()) {
            *dst = src.to_ascii_lowercase();
        }
        let key = buf
            .get(..uuid.len())
            .and_then(|s| std::str::from_utf8(s).ok())?;
        return store().lock().uuid_index.get(key).copied();
    }
    let key = uuid.to_ascii_lowercase();
    store().lock().uuid_index.get(&key).copied()
}

/// Updates an existing session's name/attributes when called by its host.
pub fn update_session(
    session_id: u32,
    pid: u32,
    name: Option<String>,
    attrs: HashMap<String, String>,
) -> Option<SessionRecord> {
    let mut s = store().lock();
    let rec = s.sessions.get_mut(&session_id)?;
    if rec.host_pid != pid {
        return None;
    }
    let prev_name = rec.name.clone();
    let prev_attrs = rec.attrs.clone();
    if let Some(n) = name
        && !n.is_empty()
    {
        rec.name = n;
    }
    for (k, v) in attrs.into_iter().take(16) {
        if rec.attrs.len() < 32 || rec.attrs.contains_key(&k) {
            rec.attrs.insert(k, v);
        }
    }
    let updated = rec.clone();
    drop(s);

    if let (Some(lan), Some(lid)) = (crate::net::lan_if_started(), updated.lobby_id.as_deref()) {
        let edited = lobby_from_session(&updated, lan.me());
        if let Err(e) = lan.update(lid, Some(&edited), &[], &[]) {
            crate::log!("ubisoft quazal: update_session lan.update failed for {lid}: {e:?}");
            let mut s = store().lock();
            if let Some(rec) = s.sessions.get_mut(&session_id) {
                rec.name = prev_name;
                rec.attrs = prev_attrs;
            }
            return None;
        }
    }
    Some(updated)
}

/// Joins an existing session by ID.
pub fn join_session(session_id: u32, pid: u32) -> Option<SessionRecord> {
    let mut s = store().lock();
    if let Some(rec) = s.sessions.get_mut(&session_id) {
        if !rec.participants.contains(&pid) && (rec.participants.len() as u32) < rec.max_players {
            rec.participants.push(pid);
        }
        return Some(rec.clone());
    }
    drop(s);

    let lan = crate::net::lan_if_started()?;
    let target = search_lan_lobbies_nonblocking(lan).into_iter().find(|l| {
        attr_i64(&l.attrs, "session_id")
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or_else(|| pid_from_peer(l.owner))
            == session_id
    })?;
    if target.owner != lan.me()
        && let Err(e) = lan.join(&target)
    {
        crate::log!(
            "ubisoft quazal: join_session lan.join failed for {} (session {session_id}): {e:?}",
            target.id
        );
        return None;
    }
    let mut rec = session_from_lobby(&target);
    if !rec.participants.contains(&pid) && (rec.participants.len() as u32) < rec.max_players {
        rec.participants.push(pid);
    }
    store().lock().upsert_session(rec.clone());
    Some(rec)
}

/// Leaves or deletes a session by ID; deletion requires the host PID.
pub fn leave_session(session_id: u32, pid: u32, delete: bool) -> bool {
    let mut s = store().lock();
    let Some(rec) = s.sessions.get_mut(&session_id) else {
        return false;
    };
    if delete && rec.host_pid != pid {
        return false;
    }
    rec.participants.retain(|&p| p != pid);
    let is_local = pid == local_pid();
    let remove = delete || is_local || rec.participants.is_empty() || rec.host_pid == pid;
    let lobby_id = rec.lobby_id.clone();
    if remove {
        let _ = s.remove_session(session_id);
    }
    drop(s);
    if (remove || is_local)
        && let (Some(lan), Some(lid)) = (crate::net::lan_if_started(), lobby_id.as_deref())
    {
        let _ = lan.leave(lid);
    }
    true
}

/// Removes only `target_pid` from a session (for `DELETE /sessions/<id>/players/<pid>`).
/// Leaves the session alive if other players remain. Returns `Err(_)` unless `caller_pid`
/// is the session host or `target_pid`.
pub fn remove_player_from_session(
    session_id: u32,
    caller_pid: u32,
    target_pid: u32,
) -> Result<bool, &'static str> {
    let mut s = store().lock();
    let Some(rec) = s.sessions.get_mut(&session_id) else {
        return Ok(false);
    };
    if caller_pid != rec.host_pid && caller_pid != target_pid {
        return Err("forbidden");
    }
    let before = rec.participants.len();
    rec.participants.retain(|&p| p != target_pid);
    let removed_any = rec.participants.len() != before;
    let empty = rec.participants.is_empty();
    let lobby_id = rec.lobby_id.clone();
    if empty {
        let _ = s.remove_session(session_id);
    }
    drop(s);
    if empty && let (Some(lan), Some(lid)) = (crate::net::lan_if_started(), lobby_id.as_deref()) {
        let _ = lan.leave(lid);
    }
    Ok(removed_any || empty)
}

fn session_from_lobby(lobby: &Lobby) -> SessionRecord {
    let sid = attr_i64(&lobby.attrs, "session_id")
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or_else(|| pid_from_peer(lobby.owner));
    let session_uuid = attr_str(&lobby.attrs, "session_uuid");
    let tid = attr_i64(&lobby.attrs, "type_id")
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(1);
    let host_pid = attr_i64(&lobby.attrs, "host_pid")
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or_else(|| pid_from_peer(lobby.owner));
    let host_url = attr_str(&lobby.attrs, "host_url").unwrap_or_default();
    let name = attr_str(&lobby.attrs, "name").unwrap_or_else(|| "LAN Session".to_string());
    let participants: Vec<u32> = lobby.members.iter().map(|m| pid_from_peer(m.id)).collect();
    let mut attrs = HashMap::new();
    for a in &lobby.attrs {
        if let Some(k) = a.key.strip_prefix("a_")
            && let Value::Str(ref v) = a.value
        {
            attrs.insert(k.to_string(), v.clone());
        }
    }
    SessionRecord {
        session_id: sid,
        session_uuid,
        type_id: tid,
        host_pid,
        host_url,
        name,
        max_players: lobby.max_members.clamp(1, 64),
        participants,
        lobby_id: Some(lobby.id.clone()),
        attrs,
    }
}

/// Lists sessions matching an optional `type_id`, merging local sessions and LAN lobbies.
pub fn search_sessions(type_id: Option<u32>) -> Vec<SessionRecord> {
    let mut found: HashMap<u32, SessionRecord> = HashMap::new();
    {
        let s = store().lock();
        for rec in s.sessions.values() {
            if type_id.is_none_or(|t| t == 0 || rec.type_id == t) {
                found.insert(rec.session_id, rec.clone());
            }
        }
    }

    if let Some(lan) = crate::net::lan_if_started() {
        for lobby in search_lan_lobbies_nonblocking(lan) {
            let rec = session_from_lobby(&lobby);
            if let Some(want) = type_id
                && want != 0
                && rec.type_id != want
            {
                continue;
            }
            found.entry(rec.session_id).or_insert(rec);
        }
    }

    let mut list: Vec<SessionRecord> = found.into_values().collect();
    list.sort_by_key(|r| r.session_id);
    list
}

/// Finds a single session by `session_id`.
pub fn find_session(session_id: u32) -> Option<SessionRecord> {
    if let Some(rec) = store().lock().sessions.get(&session_id).cloned() {
        return Some(rec);
    }
    let lan = crate::net::lan_if_started()?;
    for lobby in search_lan_lobbies_nonblocking(lan) {
        let rec_id = attr_i64(&lobby.attrs, "session_id")
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or_else(|| pid_from_peer(lobby.owner));
        if rec_id == session_id {
            return Some(session_from_lobby(&lobby));
        }
    }
    None
}

fn attr_i64(attrs: &[Attr], key: &str) -> Option<i64> {
    attrs.iter().find_map(|a| {
        if a.key == key
            && let Value::Int(v) = a.value
        {
            return Some(v);
        }
        None
    })
}

fn attr_str(attrs: &[Attr], key: &str) -> Option<String> {
    attrs.iter().find_map(|a| {
        if a.key == key
            && let Value::Str(ref s) = a.value
        {
            return Some(s.clone());
        }
        None
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_TTL: Duration = Duration::from_secs(30);
    const TEST_CAP: usize = 32;

    #[test]
    fn search_results_empty_fast_path_skips_sweep() {
        let mut s = SessionStore::new();
        let base = Instant::now();
        assert_eq!(s.next_search_expire, None);
        s.prune_search_results(base, TEST_TTL);
        assert_eq!(s.next_search_expire, None);
        assert!(s.search_results.is_empty());
    }

    #[test]
    fn search_results_unexpired_fast_path_and_exact_boundary() {
        let mut s = SessionStore::new();
        let base = Instant::now();
        s.record_search_result(1, base, Vec::new(), TEST_TTL, TEST_CAP);
        assert_eq!(s.next_search_expire, Some(base + TEST_TTL));

        // 1 ns before expiry: fast path keeps entry and cached deadline.
        s.prune_search_results(base + TEST_TTL - Duration::from_nanos(1), TEST_TTL);
        assert!(s.search_results.contains_key(&1));
        assert_eq!(s.next_search_expire, Some(base + TEST_TTL));

        // Exact boundary (now == ts + max_age): must sweep and evict.
        s.prune_search_results(base + TEST_TTL, TEST_TTL);
        assert!(!s.search_results.contains_key(&1));
        assert_eq!(s.next_search_expire, None);
    }

    #[test]
    fn search_results_partial_expiry_advances_next_expire() {
        let mut s = SessionStore::new();
        let base = Instant::now();
        let t2 = base + Duration::from_secs(10);
        s.record_search_result(1, base, Vec::new(), TEST_TTL, TEST_CAP);
        s.record_search_result(2, t2, Vec::new(), TEST_TTL, TEST_CAP);
        assert_eq!(s.next_search_expire, Some(base + TEST_TTL));

        // Sweep at entry 1's expiry evicts entry 1 and advances next_search_expire to entry 2.
        s.prune_search_results(base + TEST_TTL, TEST_TTL);
        assert!(!s.search_results.contains_key(&1));
        assert!(s.search_results.contains_key(&2));
        assert_eq!(s.next_search_expire, Some(t2 + TEST_TTL));

        // Before entry 2's expiry: entry 2 stays.
        s.prune_search_results(t2 + TEST_TTL - Duration::from_nanos(1), TEST_TTL);
        assert!(s.search_results.contains_key(&2));
        assert_eq!(s.next_search_expire, Some(t2 + TEST_TTL));

        // At entry 2's exact expiry: map empties and next_search_expire resets to None.
        s.prune_search_results(t2 + TEST_TTL, TEST_TTL);
        assert!(s.search_results.is_empty());
        assert_eq!(s.next_search_expire, None);
    }

    #[test]
    fn search_results_refresh_before_expiry_survives_and_advances() {
        let mut s = SessionStore::new();
        let base = Instant::now();
        let refresh = base + Duration::from_secs(10);
        s.record_search_result(1, base, Vec::new(), TEST_TTL, TEST_CAP);
        assert_eq!(s.next_search_expire, Some(base + TEST_TTL));

        // Refreshing search 1 keeps next_search_expire as conservative lower bound.
        s.record_search_result(1, refresh, Vec::new(), TEST_TTL, TEST_CAP);
        assert_eq!(s.next_search_expire, Some(base + TEST_TTL));

        // At original expiry, sweep sees refreshed timestamp, keeps entry 1, and advances deadline.
        s.prune_search_results(base + TEST_TTL, TEST_TTL);
        assert!(s.search_results.contains_key(&1));
        assert_eq!(s.next_search_expire, Some(refresh + TEST_TTL));

        // At refreshed expiry, entry 1 is evicted and deadline clears.
        s.prune_search_results(refresh + TEST_TTL, TEST_TTL);
        assert!(!s.search_results.contains_key(&1));
        assert_eq!(s.next_search_expire, None);
    }

    fn test_session(id: u32, name: &str) -> SessionRecord {
        SessionRecord {
            session_id: id,
            session_uuid: None,
            type_id: 1,
            host_pid: 42,
            host_url: format!("127.0.0.1:{}", 30000 + (id % 1000)),
            name: name.to_string(),
            max_players: 4,
            participants: vec![42],
            lobby_id: None,
            attrs: HashMap::new(),
        }
    }

    #[test]
    fn find_session_matches_search_sessions_for_local_and_missing() {
        let ids = [900_001u32, 900_002, 900_003];
        let missing = 900_999u32;
        {
            let mut s = store().lock();
            for &id in &ids {
                s.upsert_session(test_session(id, &format!("s-{id}")));
            }
        }
        let all = search_sessions(None);
        for &id in &ids {
            let got = find_session(id);
            let want = all.iter().find(|r| r.session_id == id).cloned();
            assert_eq!(got.as_ref().map(|r| r.session_id), Some(id));
            assert_eq!(
                got.as_ref().map(|r| (
                    r.session_id,
                    r.type_id,
                    r.host_pid,
                    r.host_url.as_str(),
                    r.name.as_str(),
                    r.max_players,
                )),
                want.as_ref().map(|r| (
                    r.session_id,
                    r.type_id,
                    r.host_pid,
                    r.host_url.as_str(),
                    r.name.as_str(),
                    r.max_players,
                )),
            );
        }
        assert!(find_session(missing).is_none());
        assert!(!all.iter().any(|r| r.session_id == missing));
        let mut s = store().lock();
        for &id in &ids {
            let _ = s.remove_session(id);
        }
    }

    #[test]
    fn upsert_session_preserves_uuid_index_on_case_change_rename_and_clear() {
        let mut s = SessionStore::new();

        // Insert with mixed-case UUID.
        let mut r1 = test_session(1, "alpha");
        r1.session_uuid = Some("AbC-123".to_string());
        s.upsert_session(r1);
        assert_eq!(s.uuid_index.get("abc-123"), Some(&1));

        // Update with same UUID in different case keeps index entry and updates record.
        let mut r1_case = test_session(1, "alpha-case");
        r1_case.session_uuid = Some("abc-123".to_string());
        s.upsert_session(r1_case);
        assert_eq!(s.uuid_index.get("abc-123"), Some(&1));
        assert_eq!(
            s.sessions.get(&1).map(|r| r.name.as_str()),
            Some("alpha-case")
        );

        // Update with a new UUID replaces the index entry.
        let mut r1_rename = test_session(1, "alpha-rename");
        r1_rename.session_uuid = Some("DeF-456".to_string());
        s.upsert_session(r1_rename);
        assert!(!s.uuid_index.contains_key("abc-123"));
        assert_eq!(s.uuid_index.get("def-456"), Some(&1));

        // Clearing UUID removes the index entry.
        s.upsert_session(test_session(1, "alpha-clear"));
        assert!(!s.uuid_index.contains_key("def-456"));
        assert!(s.uuid_index.is_empty());

        // Reaching MAX_SESSIONS evicts oldest session and removes its UUID from uuid_index.
        let mut first = test_session(100, "evict-me");
        first.session_uuid = Some("EvIcT-000".to_string());
        s.upsert_session(first);
        for id in 101..(100 + MAX_SESSIONS as u32) {
            s.upsert_session(test_session(id, "fill"));
        }
        assert_eq!(s.sessions.len(), MAX_SESSIONS);
        assert!(!s.sessions.contains_key(&1));
        assert!(s.sessions.contains_key(&100));
        s.upsert_session(test_session(100 + MAX_SESSIONS as u32, "overflow"));
        assert_eq!(s.sessions.len(), MAX_SESSIONS);
        assert!(!s.sessions.contains_key(&100));
        assert!(!s.uuid_index.contains_key("evict-000"));
    }
}
