//! Shared host-pattern matching, bounded `config.json` loading, and SDK directory
//! marker detection used by BaaS stand-ins.

use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::path::Path;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use peerparty_core::sync::{Condvar, traced::Mutex};
use peerparty_core::{Attr, JoinResult, Lobby, Value};
use peerparty_protocol::detect::{DetectedSdk, classify_sdk_filename};

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::json::Json;

/// Maximum size of `config.json` read from disk.
pub const MAX_CONFIG_BYTES: usize = 64 * 1024;
/// Maximum number of custom host patterns accepted from config + env.
pub const MAX_HOSTS: usize = 64;
/// Maximum length of a single host pattern (RFC 1035 hostname cap + wildcard prefix).
pub const MAX_HOST_LEN: usize = 255;

/// Normalizes a Host header or hostname: trims whitespace, strips `:port`, strips
/// trailing dots, and lowercases ASCII.
pub fn normalize_host(raw: &str) -> String {
    let trimmed = raw.trim();
    let without_port = if let Some(rest) = trimmed.strip_prefix('[') {
        rest.split(']').next().unwrap_or(trimmed)
    } else {
        trimmed.split(':').next().unwrap_or(trimmed)
    };
    without_port.trim_end_matches('.').to_ascii_lowercase()
}

/// Validates and normalizes a configured host pattern (exact hostname or `*.suffix`).
pub fn sanitize_pattern(raw: &str) -> Option<String> {
    let s = normalize_host(raw);
    if s.is_empty() || s.len() > MAX_HOST_LEN {
        return None;
    }
    if let Some(rest) = s.strip_prefix("*.") {
        if rest.is_empty() || rest.contains('*') || !rest.contains('.') {
            return None;
        }
        if !rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
        {
            return None;
        }
    } else {
        if s.contains('*') {
            return None;
        }
        if !s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
        {
            return None;
        }
    }
    Some(s)
}

/// Whether `host` matches a sanitized pattern (exact or `*.suffix`).
pub fn matches_pattern(host: &str, pattern: &str) -> bool {
    if let Some(suffix) = pattern.strip_prefix("*.") {
        host.strip_suffix(suffix)
            .is_some_and(|prefix| prefix.ends_with('.'))
    } else {
        host == pattern
    }
}

/// Parses bounded custom host patterns from a `config.json` text (`{"hosts":[...]}`).
pub fn parse_config_hosts(text: &str) -> Vec<String> {
    if text.len() > MAX_CONFIG_BYTES {
        return Vec::new();
    }
    let Some(root) = Json::parse(text) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in root.get("hosts").as_arr() {
        if out.len() >= MAX_HOSTS {
            break;
        }
        if let Some(raw) = item.as_str()
            && let Some(pat) = sanitize_pattern(raw)
            && !out.contains(&pat)
        {
            out.push(pat);
        }
    }
    out
}

/// Merges custom host patterns from environment variables and `<store_dir>/config.json`.
pub fn load_custom_hosts(env_hosts: &[String], store_dir: Option<&Path>) -> Vec<String> {
    let mut hosts = Vec::new();
    for raw in env_hosts {
        if hosts.len() >= MAX_HOSTS {
            break;
        }
        if let Some(pat) = sanitize_pattern(raw)
            && !hosts.contains(&pat)
        {
            hosts.push(pat);
        }
    }
    if let Some(dir) = store_dir {
        let path = dir.join("config.json");
        if let Ok(text) =
            crate::util::local_store::read_to_string_bounded(&path, MAX_CONFIG_BYTES as u64)
        {
            for pat in parse_config_hosts(&text) {
                if hosts.len() >= MAX_HOSTS {
                    break;
                }
                if !hosts.contains(&pat) {
                    hosts.push(pat);
                }
            }
        }
    }
    hosts
}

/// Built-in apex, subdomain suffix, and exclusion rules for a BaaS service.
#[derive(Clone, Copy, Debug)]
pub struct HostRules<'a> {
    /// Exact hostnames matched by default.
    pub apexes: &'a [&'a str],
    /// Subdomain suffixes (including the leading dot) matched by default.
    pub suffixes: &'a [&'a str],
    /// Exact or wildcard patterns excluded from the built-in match unless overridden.
    pub excluded: &'a [&'a str],
}

impl HostRules<'_> {
    /// Whether `host` matches a built-in rule (unless excluded) or any custom host pattern.
    /// Explicit custom entries override `excluded`.
    pub fn matches(&self, host: &str, custom: &[String]) -> bool {
        let h = normalize_host(host);
        if h.is_empty() {
            return false;
        }
        let builtin = self.apexes.contains(&h.as_str())
            || self
                .suffixes
                .iter()
                .any(|suf| h.len() > suf.len() && h.ends_with(suf));
        if builtin && !self.excluded.iter().any(|pat| matches_pattern(&h, pat)) {
            return true;
        }
        custom.iter().any(|p| matches_pattern(&h, p))
    }
}

fn dir_has_sdk(dir: &Path, sdk: DetectedSdk) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if classify_sdk_filename(&name.to_string_lossy()) == Some(sdk) {
            return true;
        }
    }
    false
}

/// Returns whether `haystack` contains `needle` using ASCII case-insensitive matching
/// without allocating.
pub fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() {
        return true;
    }
    h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

const MAX_SDK_SUBDIRS: usize = 64;

/// Scans `root`, Unity `*_Data/{Managed,Plugins}`, and Godot `data_*` subfolders
/// for modules matching `sdk`.
///
/// Only matching candidate subdirectories count toward the subdir scan cap so large
/// flat directories with many sibling files cannot hide the SDK folder.
pub fn dir_tree_has_sdk(root: &Path, sdk: DetectedSdk) -> bool {
    if dir_has_sdk(root, sdk) {
        return true;
    }
    let Ok(entries) = std::fs::read_dir(root) else {
        return false;
    };
    let mut subdirs_checked = 0usize;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        let is_unity = name.ends_with("_data");
        let is_godot = name.starts_with("data_");
        if !is_unity && !is_godot {
            continue;
        }
        if !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let path = entry.path();
        if (is_unity
            && (dir_has_sdk(&path.join("Managed"), sdk) || dir_has_sdk(&path.join("Plugins"), sdk)))
            || (is_godot && dir_has_sdk(&path, sdk))
        {
            return true;
        }
        subdirs_checked += 1;
        if subdirs_checked >= MAX_SDK_SUBDIRS {
            break;
        }
    }
    false
}

/// Truncates `s` to at most `max_bytes` UTF-8 bytes on a valid char boundary.
pub fn clamp_str(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let end = s.floor_char_boundary(max_bytes);
    s.get(..end).unwrap_or("").to_string()
}

/// Trims leading/trailing whitespace and keeps at most `max_chars` Unicode scalar values.
pub fn clamp_trimmed_chars(raw: &str, max_chars: usize) -> String {
    raw.trim().chars().take(max_chars).collect()
}

/// Builds a public string lobby attribute.
pub fn pub_attr(key: &str, value: &str) -> Attr {
    Attr {
        key: key.to_string(),
        value: Value::Str(value.to_string()),
        public: true,
    }
}

/// Returns the string representation of a lobby attribute regardless of scalar variant.
pub fn attr_string(lobby: &Lobby, key: &str) -> Option<String> {
    lobby
        .attrs
        .iter()
        .find(|a| a.key == key)
        .map(|a| match &a.value {
            Value::Str(s) => s.clone(),
            Value::Int(n) => n.to_string(),
            Value::Double(d) => d.to_string(),
            Value::Bool(b) => b.to_string(),
        })
}

/// Returns the borrowed string value of a lobby attribute if it is `Value::Str`.
pub fn attr_str<'a>(lobby: &'a Lobby, key: &str) -> Option<&'a str> {
    lobby.attrs.iter().find_map(|a| {
        if a.key == key
            && let Value::Str(ref s) = a.value
        {
            Some(s.as_str())
        } else {
            None
        }
    })
}

/// Leaves each backing LAN lobby ID if the LAN engine is currently started.
pub fn leave_lan_lobbies(ids: Vec<String>) {
    if ids.is_empty() {
        return;
    }
    if let Some(lan) = crate::host::net::lan_if_started() {
        for id in ids {
            let _ = lan.leave(&id);
        }
    }
}

/// Inserts `(key, value)` into `map` while tracking key order in `order` and evicting
/// oldest entries once `map.len() >= max`.
///
/// When `refresh_on_update` is `true`, updating an existing key moves it to the back of
/// `order` (LRU/MRU order); when `false`, its existing queue position is preserved (FIFO).
pub fn bounded_fifo_insert<K: Eq + Hash + Clone, V>(
    map: &mut HashMap<K, V>,
    order: &mut VecDeque<K>,
    key: K,
    value: V,
    max: usize,
    refresh_on_update: bool,
) {
    if max == 0 {
        return;
    }
    if let Some(slot) = map.get_mut(&key) {
        *slot = value;
        if refresh_on_update {
            order.retain(|k| k != &key);
            order.push_back(key);
        }
        return;
    }
    while map.len() >= max {
        if let Some(old) = order.pop_front() {
            map.remove(&old);
        } else {
            break;
        }
    }
    order.push_back(key.clone());
    map.insert(key, value);
}

/// Checks whether the current executable's folder tree contains modules for `sdk`.
pub fn exe_dir_has_sdk(sdk: DetectedSdk) -> bool {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| dir_tree_has_sdk(d, sdk)))
        .unwrap_or(false)
}

/// Binds a TCP listener on `<ip>:<port>`, auto-detects TLS vs plain HTTP/WS, and
/// registers the port with `peerparty_core::own::tcp`.
pub fn bind_auto_listener(
    ip: std::net::Ipv4Addr,
    port: u16,
    label: &str,
    accept_name: &'static str,
    conn_name: &'static str,
) {
    match std::net::TcpListener::bind(std::net::SocketAddrV4::new(ip, port)) {
        Ok(listener) => {
            if crate::host::https::spawn_auto_listener(listener, accept_name, conn_name) {
                peerparty_core::own::tcp(port).forever();
                crate::log!("{label} service on {ip}:{port} (HTTP/HTTPS + WS/WSS)");
            }
        }
        Err(e) => {
            crate::log!("{label} service could not listen on {ip}:{port}: {e}");
        }
    }
}

/// Default maximum number of pending `Event::SearchDone` waiters per [`SearchHub`].
pub const DEFAULT_MAX_PENDING_SEARCHES: usize = 128;
/// Default maximum number of buffered early `Event::SearchDone` results per [`SearchHub`].
pub const DEFAULT_MAX_EARLY_SEARCHES: usize = 32;
/// Default lifetime of buffered early `Event::SearchDone` results.
pub const DEFAULT_EARLY_SEARCH_TTL: Duration = Duration::from_secs(5);

/// RAII guard for a pending `Event::SearchDone` waiter; removes the waiter on drop.
pub struct SearchWaiter {
    hub: &'static SearchHub,
    search_id: u64,
    waiter_gen: Option<u64>,
    rx: Receiver<Vec<Lobby>>,
}

impl SearchWaiter {
    /// Waits up to `timeout` for the matching `Event::SearchDone` lobby list.
    pub fn recv_timeout(&self, timeout: Duration) -> Result<Vec<Lobby>, RecvTimeoutError> {
        self.rx.recv_timeout(timeout)
    }
}

impl Drop for SearchWaiter {
    fn drop(&mut self) {
        if let Some(tok) = self.waiter_gen {
            self.hub.remove_waiter_if_gen(self.search_id, tok);
        }
    }
}

struct SearchHubInner {
    waiters: HashMap<u64, (u64, Sender<Vec<Lobby>>)>,
    waiter_order: VecDeque<(u64, u64)>,
    early: HashMap<u64, (Instant, Vec<Lobby>)>,
    next_early_expire: Option<Instant>,
    next_gen: u64,
}

impl SearchHubInner {
    fn note_early_expire(&mut self, at: Instant) {
        self.next_early_expire = Some(match self.next_early_expire {
            Some(cur) => cur.min(at),
            None => at,
        });
    }

    fn prune_early(&mut self, now: Instant, ttl: Duration) {
        if self.next_early_expire.is_none_or(|t| now < t) {
            return;
        }
        let mut next: Option<Instant> = None;
        self.early.retain(|_, (ts, _)| {
            let keep = now.saturating_duration_since(*ts) < ttl;
            if keep && let Some(exp) = ts.checked_add(ttl) {
                next = Some(match next {
                    Some(cur) => cur.min(exp),
                    None => exp,
                });
            }
            keep
        });
        self.next_early_expire = next;
    }
}

/// Bounded registry of one-shot `Event::SearchDone` waiters and TTL-pruned early results.
pub struct SearchHub {
    name: &'static str,
    max_pending: usize,
    max_early: usize,
    early_ttl: Duration,
    inner: Mutex<SearchHubInner>,
}

impl SearchHub {
    /// Creates a new [`SearchHub`] using the default bounds and TTL.
    pub fn new(name: &'static str) -> Self {
        Self::with_limits(
            name,
            DEFAULT_MAX_PENDING_SEARCHES,
            DEFAULT_MAX_EARLY_SEARCHES,
            DEFAULT_EARLY_SEARCH_TTL,
        )
    }

    /// Creates a new [`SearchHub`] with explicit capacity limits and early-result TTL.
    pub fn with_limits(
        name: &'static str,
        max_pending: usize,
        max_early: usize,
        early_ttl: Duration,
    ) -> Self {
        Self {
            name,
            max_pending,
            max_early,
            early_ttl,
            inner: Mutex::new(
                name,
                SearchHubInner {
                    waiters: HashMap::new(),
                    waiter_order: VecDeque::new(),
                    early: HashMap::new(),
                    next_early_expire: None,
                    next_gen: 1,
                },
            ),
        }
    }

    fn take_early_or_register(
        &self,
        search_id: u64,
        tx: mpsc::Sender<Vec<Lobby>>,
    ) -> Result<Vec<Lobby>, u64> {
        let mut st = lock_ordered(&self.inner, LockLevel::SdkState, self.name);
        let now = Instant::now();
        st.prune_early(now, self.early_ttl);
        if let Some((_, results)) = st.early.remove(&search_id) {
            return Ok(results);
        }
        if !st.waiters.contains_key(&search_id) {
            while st.waiters.len() >= self.max_pending {
                let Some((old_id, old_gen)) = st.waiter_order.pop_front() else {
                    break;
                };
                if st.waiters.get(&old_id).is_some_and(|(g, _)| *g == old_gen) {
                    st.waiters.remove(&old_id);
                }
            }
        }
        let tok = st.next_gen;
        st.next_gen = st.next_gen.wrapping_add(1);
        st.waiters.insert(search_id, (tok, tx));
        st.waiter_order.push_back((search_id, tok));
        if st.waiter_order.len() > self.max_pending.saturating_mul(2) {
            let SearchHubInner {
                waiters,
                waiter_order,
                ..
            } = &mut *st;
            waiter_order.retain(|(id, g)| waiters.get(id).is_some_and(|(wg, _)| wg == g));
        }
        Err(tok)
    }

    /// Registers a bounded one-shot waiter for `Event::SearchDone` on `search_id`.
    ///
    /// If a matching non-expired early result is already buffered, it is delivered
    /// immediately; expired entries are checked on lookup with `saturating_duration_since`
    /// and lazily pruned once the early cache reaches capacity.
    pub fn register(&'static self, search_id: u64) -> SearchWaiter {
        let (tx, rx) = mpsc::channel();
        let waiter_gen = match self.take_early_or_register(search_id, tx.clone()) {
            Ok(results) => {
                let _ = tx.send(results);
                None
            }
            Err(tok) => Some(tok),
        };
        SearchWaiter {
            hub: self,
            search_id,
            waiter_gen,
            rx,
        }
    }

    /// Completes `search_id` by waking its waiter, or buffering it in the TTL-pruned early cache.
    ///
    /// Expired entries are pruned lazily once the early cache reaches capacity; if it is
    /// still at capacity after pruning, the oldest entry by timestamp is evicted.
    pub fn complete(&self, search_id: u64, results: Vec<Lobby>) {
        let waiter = {
            let mut st = lock_ordered(&self.inner, LockLevel::SdkState, self.name);
            if let Some((_, tx)) = st.waiters.remove(&search_id) {
                tx
            } else {
                let now = Instant::now();
                if st.early.len() >= self.max_early {
                    st.prune_early(now, self.early_ttl);
                    if st.early.len() >= self.max_early
                        && let Some(oldest) = st
                            .early
                            .iter()
                            .min_by_key(|(_, (ts, _))| *ts)
                            .map(|(k, _)| *k)
                    {
                        st.early.remove(&oldest);
                        st.next_early_expire = st
                            .early
                            .values()
                            .filter_map(|(ts, _)| ts.checked_add(self.early_ttl))
                            .min();
                    }
                }
                st.early.insert(search_id, (now, results));
                if let Some(exp) = now.checked_add(self.early_ttl) {
                    st.note_early_expire(exp);
                }
                return;
            }
        };
        let _ = waiter.send(results);
    }

    /// Registers a bounded one-shot waiter, waits up to `timeout` for `Event::SearchDone`,
    /// and cleans up the waiter on return (works on non-`'static` hubs).
    pub fn wait_timeout(&self, search_id: u64, timeout: Duration) -> Option<Vec<Lobby>> {
        let (tx, rx) = mpsc::channel();
        let tok = match self.take_early_or_register(search_id, tx) {
            Ok(results) => return Some(results),
            Err(tok) => tok,
        };
        let res = rx.recv_timeout(timeout).ok();
        if res.is_none() {
            self.remove_waiter_if_gen(search_id, tok);
        }
        res
    }

    fn remove_waiter_if_gen(&self, search_id: u64, tok: u64) -> bool {
        let mut st = lock_ordered(&self.inner, LockLevel::SdkState, self.name);
        if st.waiters.get(&search_id).is_some_and(|(g, _)| *g == tok) {
            st.waiters.remove(&search_id).is_some()
        } else {
            false
        }
    }

    /// Removes any pending waiter for `search_id` and returns whether one was present.
    pub fn remove_waiter(&self, search_id: u64) -> bool {
        lock_ordered(&self.inner, LockLevel::SdkState, self.name)
            .waiters
            .remove(&search_id)
            .is_some()
    }

    /// Whether a pending waiter is currently registered for `search_id`.
    pub fn has_waiter(&self, search_id: u64) -> bool {
        lock_ordered(&self.inner, LockLevel::SdkState, self.name)
            .waiters
            .contains_key(&search_id)
    }
}

/// Default maximum number of pending lobby keys per [`JoinHub`].
pub const DEFAULT_MAX_PENDING_JOINS: usize = 64;
/// Default maximum number of concurrent waiters per lobby key in a [`JoinHub`].
pub const DEFAULT_MAX_WAITERS_PER_LOBBY: usize = 16;

/// RAII guard for a pending `Event::JoinDone` waiter; removes the waiter on drop so
/// timeouts or join errors never leak entries.
pub struct JoinWaiter {
    hub: &'static JoinHub,
    lobby_id: String,
    token: u64,
    rx: Receiver<JoinResult>,
}

impl JoinWaiter {
    /// Waits up to `timeout` for the matching `Event::JoinDone` result.
    pub fn recv_timeout(&self, timeout: Duration) -> Result<JoinResult, RecvTimeoutError> {
        self.rx.recv_timeout(timeout)
    }

    /// Unique registration token for this waiter within its [`JoinHub`].
    pub fn token(&self) -> u64 {
        self.token
    }
}

impl Drop for JoinWaiter {
    fn drop(&mut self) {
        self.hub.remove_waiter(&self.lobby_id, self.token);
    }
}

struct JoinHubInner {
    waiters: HashMap<String, VecDeque<(u64, Sender<JoinResult>)>>,
    order: VecDeque<String>,
    next_token: u64,
}

/// Bounded registry of one-shot `Event::JoinDone` waiters keyed by lobby ID.
pub struct JoinHub {
    name: &'static str,
    max_pending_joins: usize,
    max_waiters_per_lobby: usize,
    inner: Mutex<JoinHubInner>,
}

impl JoinHub {
    /// Creates a new [`JoinHub`] using the default bounds.
    pub fn new(name: &'static str) -> Self {
        Self::with_limits(
            name,
            DEFAULT_MAX_PENDING_JOINS,
            DEFAULT_MAX_WAITERS_PER_LOBBY,
        )
    }

    /// Creates a new [`JoinHub`] with explicit lobby-key and per-lobby waiter limits.
    pub fn with_limits(
        name: &'static str,
        max_pending_joins: usize,
        max_waiters_per_lobby: usize,
    ) -> Self {
        Self {
            name,
            max_pending_joins,
            max_waiters_per_lobby,
            inner: Mutex::new(
                name,
                JoinHubInner {
                    waiters: HashMap::new(),
                    order: VecDeque::new(),
                    next_token: 1,
                },
            ),
        }
    }

    /// Registers a bounded one-shot waiter for `Event::JoinDone` on `lobby_id`.
    pub fn register(&'static self, lobby_id: &str) -> JoinWaiter {
        let (tx, rx) = mpsc::channel();
        let token = {
            let mut st = lock_ordered(&self.inner, LockLevel::SdkState, self.name);
            let token = st.next_token;
            st.next_token = st.next_token.wrapping_add(1);
            let list = if let Some(list) = st.waiters.get_mut(lobby_id) {
                list
            } else {
                while st.waiters.len() >= self.max_pending_joins {
                    let Some(oldest) = st.order.pop_front() else {
                        break;
                    };
                    st.waiters.remove(&oldest);
                }
                let key = lobby_id.to_string();
                st.order.push_back(key.clone());
                st.waiters.entry(key).or_default()
            };
            if list.len() >= self.max_waiters_per_lobby {
                list.pop_front();
            }
            list.push_back((token, tx));
            token
        };
        JoinWaiter {
            hub: self,
            lobby_id: lobby_id.to_string(),
            token,
            rx,
        }
    }

    /// Completes `lobby_id` by waking all queued waiters for that lobby.
    pub fn complete(&self, lobby_id: &str, result: JoinResult) {
        let waiters = {
            let mut st = lock_ordered(&self.inner, LockLevel::SdkState, self.name);
            st.order.retain(|k| k != lobby_id);
            st.waiters.remove(lobby_id)
        };
        if let Some(list) = waiters {
            for (_, tx) in list {
                let _ = tx.send(result);
            }
        }
    }

    fn remove_waiter(&self, lobby_id: &str, token: u64) {
        let mut st = lock_ordered(&self.inner, LockLevel::SdkState, self.name);
        if let Some(list) = st.waiters.get_mut(lobby_id) {
            list.retain(|(tok, _)| *tok != token);
            if list.is_empty() {
                st.waiters.remove(lobby_id);
                st.order.retain(|k| k != lobby_id);
            }
        }
    }

    /// Whether any pending waiter is currently registered for `lobby_id`.
    pub fn has_waiter(&self, lobby_id: &str) -> bool {
        lock_ordered(&self.inner, LockLevel::SdkState, self.name)
            .waiters
            .contains_key(lobby_id)
    }

    /// Number of lobby keys currently tracked.
    pub fn len(&self) -> usize {
        lock_ordered(&self.inner, LockLevel::SdkState, self.name)
            .waiters
            .len()
    }

    /// Whether no lobby keys are currently tracked.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Number of queued waiters for `lobby_id`.
    pub fn waiter_count(&self, lobby_id: &str) -> usize {
        lock_ordered(&self.inner, LockLevel::SdkState, self.name)
            .waiters
            .get(lobby_id)
            .map_or(0, VecDeque::len)
    }

    /// Snapshot of queued waiter tokens for `lobby_id` in FIFO order.
    pub fn waiter_tokens(&self, lobby_id: &str) -> Vec<u64> {
        lock_ordered(&self.inner, LockLevel::SdkState, self.name)
            .waiters
            .get(lobby_id)
            .map_or_else(Vec::new, |q| q.iter().map(|(tok, _)| *tok).collect())
    }
}

/// Waits on `(mutex, cv)` until `take` returns `Some(T)` or `deadline` passes.
pub fn wait_until<S, T>(
    waits: &(Mutex<S>, Condvar),
    deadline: Instant,
    mut take: impl FnMut(&mut S) -> Option<T>,
) -> Option<T> {
    let (m, cv) = waits;
    let mut w = m.lock();
    loop {
        if let Some(r) = take(&mut w) {
            return Some(r);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return None;
        }
        w = w.wait_timeout(cv, left);
    }
}

/// Default maximum number of completed searches or joins retained in [`LanWaits`].
pub const DEFAULT_MAX_LAN_WAITS: usize = 64;

/// Results of LAN searches and joins handed from a pump thread to waiting requests.
#[derive(Default)]
pub struct LanWaits {
    /// Completed LAN search results keyed by search id.
    pub searches: HashMap<u64, Vec<Lobby>>,
    search_order: VecDeque<u64>,
    /// Completed LAN join results keyed by lobby id.
    pub joins: HashMap<String, JoinResult>,
    join_order: VecDeque<String>,
}

impl LanWaits {
    /// Records a completed LAN search result under the default FIFO bound.
    pub fn record_search(&mut self, search: u64, results: Vec<Lobby>) {
        bounded_fifo_insert(
            &mut self.searches,
            &mut self.search_order,
            search,
            results,
            DEFAULT_MAX_LAN_WAITS,
            true,
        );
    }

    /// Takes a completed LAN search result if present.
    pub fn take_search(&mut self, search: u64) -> Option<Vec<Lobby>> {
        let val = self.searches.remove(&search)?;
        self.search_order.retain(|k| *k != search);
        Some(val)
    }

    /// Records a completed LAN join result under the default FIFO bound.
    pub fn record_join(&mut self, lobby: String, result: JoinResult) {
        bounded_fifo_insert(
            &mut self.joins,
            &mut self.join_order,
            lobby,
            result,
            DEFAULT_MAX_LAN_WAITS,
            true,
        );
    }

    /// Takes a completed LAN join result if present.
    pub fn take_join(&mut self, lobby: &str) -> Option<JoinResult> {
        let val = self.joins.remove(lobby)?;
        self.join_order.retain(|k| k != lobby);
        Some(val)
    }

    /// Waits on `(mutex, cv)` until search `search_id` completes or `wait` elapses.
    pub fn wait_search(
        waits: &(Mutex<Self>, Condvar),
        search_id: u64,
        wait: Duration,
    ) -> Option<Vec<Lobby>> {
        wait_until(waits, Instant::now() + wait, |w| w.take_search(search_id))
    }

    /// Waits on `(mutex, cv)` until join for `lobby` completes or `wait` elapses.
    pub fn wait_join(waits: &(Mutex<Self>, Condvar), lobby: &str, wait: Duration) -> JoinResult {
        wait_until(waits, Instant::now() + wait, |w| w.take_join(lobby))
            .unwrap_or(JoinResult::TimedOut)
    }
}

/// Merges static certificate SANs with deduplicated custom host patterns.
pub fn cert_names_with_custom(
    base: &[&'static str],
    custom: &'static [String],
) -> Vec<&'static str> {
    let mut names = base.to_vec();
    for host in custom.iter().map(String::as_str) {
        if !names.contains(&host) {
            names.push(host);
        }
    }
    names
}

/// Returns whether a BaaS SDK stand-in should activate early for this game.
pub fn sdk_wanted(name: &'static str, flag: Option<bool>, detect: impl FnOnce() -> bool) -> bool {
    use crate::host::{modes, net};
    net::enabled() && !net::skip(name) && !modes::official(name) && flag.unwrap_or_else(detect)
}

#[cfg(test)]
#[path = "baas_tests.rs"]
mod tests;
