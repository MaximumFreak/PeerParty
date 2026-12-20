//! Offline-first, zero-config self-hosted host auto-discovery for self-hostable BaaS services.
//!
//! Only activates when at least one supported BaaS SDK is detected in the game folder
//! (`sdk_detected()`) and that service's layer is enabled. Discovers self-hosted hosts
//! through three complementary layers that all work 100% offline:
//!
//! 1. **Pre-DNS HTTP API hooks** (`libcurl` `CURLOPT_URL`, `WinHTTP` `WinHttpConnect` +
//!    `WinHttpOpenRequest`, and `WinINet` `InternetConnect*` + `HttpOpenRequest*`): both
//!    hostname and request path are inspected *before* DNS or TCP connect, so request #1
//!    redirects to PeerParty immediately with zero traffic leaking to external servers.
//! 2. **Bounded startup config scan**: one-shot scan of small text config files (`.json`,
//!    `.ini`, `.cfg`, `.xml`, `.yaml`, `.toml`, `.env`, `.properties`, `.txt`) in the game
//!    folder, `Config/`, and `*_Data/StreamingAssets/` for service-specific URL/host keys.
//! 3. **Offline DNS-failure speculative probe**: when a real DNS lookup fails (offline or
//!    dead/EOL backend) for an unknown external hostname, `dns.rs` returns PeerParty's
//!    local loopback server as a one-shot probe; `tls.rs` signs a per-SNI leaf cert from
//!    PeerParty's session Root CA, and `server.rs` inspects the plaintext HTTP request
//!    path—learning and immediately answering matches, or negative-caching non-matches.

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{LazyLock, OnceLock};

use peerparty_core::sync::traced::Mutex;

use crate::config::HookConfig;
use crate::log;
use crate::sys::detour::DetourSlot;
use crate::sys::pe::Export;
use crate::sys::read;
use crate::sys::win::LastErrorGuard;
use crate::util::json::Json;

const MAX_CONFIG_BYTES: usize = 64 * 1024;
const MAX_HOSTS: usize = 64;
const MAX_HOST_LEN: usize = 255;
const MAX_HANDLES: usize = 4096;
const MAX_PENDING_PROBES: usize = 64;
const MAX_REJECTED_PROBES: usize = 512;
const MAX_SCAN_FILES: usize = 200;
const MAX_SCAN_FILE_BYTES: u64 = 256 * 1024;

type WinHttpConnectFn = unsafe extern "system" fn(usize, *const u16, u16, u32) -> usize;
type WinHttpOpenRequestFn = unsafe extern "system" fn(
    usize,
    *const u16,
    *const u16,
    *const u16,
    *const u16,
    usize,
    u32,
) -> usize;

type InternetConnectAFn = unsafe extern "system" fn(
    usize,
    *const i8,
    u16,
    *const i8,
    *const i8,
    u32,
    u32,
    usize,
) -> usize;
type InternetConnectWFn = unsafe extern "system" fn(
    usize,
    *const u16,
    u16,
    *const u16,
    *const u16,
    u32,
    u32,
    usize,
) -> usize;
type HttpOpenRequestAFn = unsafe extern "system" fn(
    usize,
    *const i8,
    *const i8,
    *const i8,
    *const i8,
    *const *const i8,
    u32,
    usize,
) -> usize;
type HttpOpenRequestWFn = unsafe extern "system" fn(
    usize,
    *const u16,
    *const u16,
    *const u16,
    *const u16,
    *const *const u16,
    u32,
    usize,
) -> usize;

static WINHTTP_CONNECT: DetourSlot<WinHttpConnectFn> = DetourSlot::new();
static WINHTTP_OPEN: DetourSlot<WinHttpOpenRequestFn> = DetourSlot::new();
static WININET_CONNECT_A: DetourSlot<InternetConnectAFn> = DetourSlot::new();
static WININET_CONNECT_W: DetourSlot<InternetConnectWFn> = DetourSlot::new();
static WININET_OPEN_A: DetourSlot<HttpOpenRequestAFn> = DetourSlot::new();
static WININET_OPEN_W: DetourSlot<HttpOpenRequestWFn> = DetourSlot::new();

static HAS_LEARNED: AtomicBool = AtomicBool::new(false);
static HAS_PENDING_PROBES: AtomicBool = AtomicBool::new(false);
static HAS_REJECTED_PROBES: AtomicBool = AtomicBool::new(false);
static GENERATION: AtomicU64 = AtomicU64::new(0);
static PERSIST_SEQ: AtomicU64 = AtomicU64::new(0);
static CONFIG_SCANNED: OnceLock<()> = OnceLock::new();

struct LearnState {
    /// Service name -> learned exact hostnames (lowercase, no port).
    learned: LazyLock<Mutex<HashMap<&'static str, Vec<String>>>>,
    /// `(service, host)` pairs already processed (learned, skipped, or persisted).
    seen: LazyLock<Mutex<HashSet<(&'static str, String)>>>,
    /// Serializes read-modify-write updates to `config.json` in this process.
    persist: LazyLock<Mutex<()>>,
    /// WinHTTP connection handle -> hostname.
    winhttp_hosts: LazyLock<Mutex<HashMap<usize, String>>>,
    /// WinINet connection handle -> hostname.
    wininet_hosts: LazyLock<Mutex<HashMap<usize, String>>>,
    /// Unknown external hosts currently redirected locally for offline probing.
    pending_probes: LazyLock<Mutex<HashSet<String>>>,
    /// Probed hosts whose first request did not match any active BaaS SDK (negative cache).
    rejected_probes: LazyLock<Mutex<HashSet<String>>>,
}

impl LearnState {
    const fn new() -> Self {
        Self {
            learned: LazyLock::new(|| Mutex::new("https.learn.hosts", HashMap::new())),
            seen: LazyLock::new(|| Mutex::new("https.learn.seen", HashSet::new())),
            persist: LazyLock::new(|| Mutex::new("https.learn.persist", ())),
            winhttp_hosts: LazyLock::new(|| Mutex::new("https.learn.winhttp", HashMap::new())),
            wininet_hosts: LazyLock::new(|| Mutex::new("https.learn.wininet", HashMap::new())),
            pending_probes: LazyLock::new(|| Mutex::new("https.learn.probes", HashSet::new())),
            rejected_probes: LazyLock::new(|| Mutex::new("https.learn.rejected", HashSet::new())),
        }
    }
}

static STATE: LearnState = LearnState::new();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Service {
    Nakama,
    BrainCloud,
    Colyseus,
    AccelByte,
    LootLocker,
    Beamable,
    Pragma,
}

impl Service {
    pub const ALL: &[Service] = &[
        Service::Nakama,
        Service::BrainCloud,
        Service::Colyseus,
        Service::AccelByte,
        Service::LootLocker,
        Service::Beamable,
        Service::Pragma,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Service::Nakama => "nakama",
            Service::BrainCloud => "braincloud",
            Service::Colyseus => "colyseus",
            Service::AccelByte => "accelbyte",
            Service::LootLocker => "lootlocker",
            Service::Beamable => "beamable",
            Service::Pragma => "pragma",
        }
    }

    fn enabled(self) -> bool {
        let name = self.name();
        if !crate::net::enabled() || crate::net::skip(name) || crate::config::modes::official(name)
        {
            return false;
        }
        let sdk = &HookConfig::global().sdk;
        match self {
            Service::Nakama => sdk.nakama != Some(false) && crate::nakama::config::sdk_detected(),
            Service::BrainCloud => {
                sdk.braincloud != Some(false) && crate::braincloud::config::sdk_detected()
            }
            Service::Colyseus => {
                sdk.colyseus != Some(false) && crate::colyseus::config::sdk_detected()
            }
            Service::AccelByte => {
                sdk.accelbyte != Some(false) && crate::accelbyte::config::sdk_detected()
            }
            Service::LootLocker => {
                sdk.lootlocker != Some(false) && crate::lootlocker::config::sdk_detected()
            }
            Service::Beamable => {
                sdk.beamable != Some(false) && crate::beamable::config::sdk_detected()
            }
            Service::Pragma => sdk.pragma != Some(false) && crate::pragma::config::sdk_detected(),
        }
    }

    fn is_known_host(self, host: &str) -> bool {
        match self {
            Service::Nakama => crate::nakama::config::is_host(host),
            Service::BrainCloud => crate::braincloud::config::is_host(host),
            Service::Colyseus => crate::colyseus::config::is_host(host),
            Service::AccelByte => crate::accelbyte::config::is_host(host),
            Service::LootLocker => crate::lootlocker::config::is_host(host),
            Service::Beamable => crate::beamable::config::is_host(host),
            Service::Pragma => crate::pragma::config::is_host(host),
        }
    }

    fn config_path(self) -> Option<PathBuf> {
        let dir = match self {
            Service::Nakama => crate::nakama::config::store_dir()?,
            Service::BrainCloud => crate::braincloud::config::storage_dir(),
            Service::Colyseus => crate::colyseus::config::store_dir()?,
            Service::AccelByte => crate::accelbyte::config::store_dir()?,
            Service::LootLocker => crate::lootlocker::config::store_dir()?,
            Service::Beamable => crate::beamable::config::storage_dir(),
            Service::Pragma => crate::pragma::config::storage_dir(),
        };
        Some(dir.join("config.json"))
    }
}

/// Whether at least one self-hostable BaaS SDK is detected and active for auto-discovery.
pub fn wanted() -> bool {
    let active = Service::ALL.iter().any(|s| s.enabled());
    if active {
        ensure_config_scanned();
    }
    active
}

/// Monotonically increases each time a new self-hosted BaaS host is learned.
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}

/// Whether `host` (already normalized or raw) was learned at runtime for `service`.
pub fn is_learned(service: &str, host: &str) -> bool {
    if !HAS_LEARNED.load(Ordering::Relaxed) {
        return false;
    }
    let norm = normalize_host(host);
    if norm.is_empty() {
        return false;
    }
    let map = crate::sys::lock(&STATE.learned);
    map.get(service).is_some_and(|v| v.contains(&norm))
}

/// Whether `host` was learned for any service at runtime.
pub fn is_any_learned(host: &str) -> bool {
    if !HAS_LEARNED.load(Ordering::Relaxed) {
        return false;
    }
    let norm = normalize_host(host);
    if norm.is_empty() {
        return false;
    }
    let map = crate::sys::lock(&STATE.learned);
    map.values().any(|v| v.contains(&norm))
}

/// Returns all hosts learned at runtime across all services (for TLS cert SANs).
pub fn all_learned_hosts() -> Vec<String> {
    if !HAS_LEARNED.load(Ordering::Relaxed) {
        return Vec::new();
    }
    let map = crate::sys::lock(&STATE.learned);
    let mut out = Vec::new();
    for list in map.values() {
        for h in list {
            if !out.contains(h) {
                out.push(h.clone());
            }
        }
    }
    out
}

/// Whether `host` is currently redirected for an offline speculative probe.
pub fn is_pending_probe(host: &str) -> bool {
    if !HAS_PENDING_PROBES.load(Ordering::Relaxed) {
        return false;
    }
    let norm = normalize_host(host);
    if norm.is_empty() {
        return false;
    }
    crate::sys::lock(&STATE.pending_probes).contains(&norm)
}

/// Whether `host` was previously probed offline and rejected (negative cache).
pub fn is_rejected_probe(host: &str) -> bool {
    if !HAS_REJECTED_PROBES.load(Ordering::Relaxed) {
        return false;
    }
    let norm = normalize_host(host);
    if norm.is_empty() {
        return false;
    }
    crate::sys::lock(&STATE.rejected_probes).contains(&norm)
}

/// Whether `sni` needs a per-host leaf certificate signed by PeerParty's session Root CA
/// (either a pending offline probe or a dynamically learned host).
pub fn needs_dynamic_cert(sni: &str) -> bool {
    is_pending_probe(sni) || is_any_learned(sni)
}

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

/// Validates and normalizes an exact hostname eligible for auto-learning.
/// Rejects empty strings, wildcards, invalid DNS characters, localhost, IP literals,
/// and single-label hostnames.
pub fn sanitize_learned_host(raw: &str) -> Option<String> {
    let h = normalize_host(raw);
    if h.is_empty() || h.len() > MAX_HOST_LEN || !h.contains('.') {
        return None;
    }
    if h.contains('*')
        || !h
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
    {
        return None;
    }
    if h == "localhost" || h.ends_with(".localhost") {
        return None;
    }
    if h.parse::<IpAddr>().is_ok() {
        return None;
    }
    if h.starts_with('.') || h.contains("..") {
        return None;
    }
    Some(h)
}

/// Splits an `http://`, `https://`, `ws://`, or `wss://` URL into `(authority_host, target)`.
pub fn split_http_url(url: &str) -> Option<(&str, &str)> {
    let trimmed = url.trim();
    let rest = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .or_else(|| trimmed.strip_prefix("wss://"))
        .or_else(|| trimmed.strip_prefix("ws://"))
        .or_else(|| {
            // Case-insensitive scheme check for mixed-case URLs.
            let (scheme, after) = trimmed.split_once("://")?;
            if scheme.eq_ignore_ascii_case("https")
                || scheme.eq_ignore_ascii_case("http")
                || scheme.eq_ignore_ascii_case("wss")
                || scheme.eq_ignore_ascii_case("ws")
            {
                Some(after)
            } else {
                None
            }
        })?;
    let (authority, target) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    // Strip optional userinfo (`user:pass@host`).
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    if host_port.is_empty() {
        return None;
    }
    Some((host_port, target))
}

fn segment_match(path: &str, prefix: &str) -> bool {
    if let Some(rest) = path.strip_prefix(prefix) {
        rest.is_empty() || rest.starts_with('/')
    } else {
        false
    }
}

/// Matches a request target (path + optional `?query`) against unambiguous SDK signatures.
pub fn match_signature(target: &str, is_active: impl Fn(Service) -> bool) -> Option<Service> {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));

    if is_active(Service::Nakama) {
        let nakama_hit = path.starts_with("/v2/account/authenticate/")
            || segment_match(path, "/v2/account")
            || path.starts_with("/v2/rpc/")
            || segment_match(path, "/v2/match")
            || segment_match(path, "/v2/storage")
            || segment_match(path, "/v2/leaderboard")
            || segment_match(path, "/v2/channel")
            || segment_match(path, "/v2/friend")
            || segment_match(path, "/v2/group")
            || segment_match(path, "/v2/party")
            || (path == "/ws" && query.split('&').any(|kv| kv.starts_with("token=")));
        if nakama_hit {
            return Some(Service::Nakama);
        }
    }

    if is_active(Service::BrainCloud) && segment_match(path, "/dispatcherv2") {
        return Some(Service::BrainCloud);
    }

    if is_active(Service::Colyseus)
        && (path.starts_with("/matchmake/joinOrCreate/")
            || path.starts_with("/matchmake/create/")
            || path.starts_with("/matchmake/join/")
            || path.starts_with("/matchmake/joinById/")
            || path.starts_with("/matchmake/reconnect/"))
    {
        return Some(Service::Colyseus);
    }

    if is_active(Service::AccelByte)
        && (path.starts_with("/iam/v3/oauth/") || path.starts_with("/session/v1/public/"))
    {
        return Some(Service::AccelByte);
    }

    if is_active(Service::LootLocker)
        && (path.starts_with("/game/v2/session/") || path.starts_with("/game/v1/player/"))
    {
        return Some(Service::LootLocker);
    }

    if is_active(Service::Beamable)
        && (path.starts_with("/basic/accounts/") || path.starts_with("/object/accounts/"))
    {
        return Some(Service::Beamable);
    }

    if is_active(Service::Pragma)
        && (path.starts_with("/v1/account/") || path.starts_with("/v1/game/"))
    {
        return Some(Service::Pragma);
    }

    None
}

fn parse_existing_hosts(text: &str) -> Vec<String> {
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
        if let Some(raw) = item.as_str() {
            let norm = normalize_host(raw);
            if !norm.is_empty() && !out.contains(&norm) {
                out.push(norm);
            }
        }
    }
    out
}

/// Atomically merges `host` into `config.json` (`{"hosts":[...]}`), enforcing
/// `MAX_HOSTS` and `MAX_CONFIG_BYTES`. Returns `Ok(true)` if the file was updated.
pub fn persist_host(path: &Path, host: &str) -> std::io::Result<bool> {
    let _guard = crate::sys::lock(&STATE.persist);
    let mut hosts = match std::fs::metadata(path) {
        Ok(meta) if meta.len() <= MAX_CONFIG_BYTES as u64 => std::fs::read_to_string(path)
            .map(|t| parse_existing_hosts(&t))
            .unwrap_or_default(),
        _ => Vec::new(),
    };
    if hosts.contains(&host.to_string()) || hosts.len() >= MAX_HOSTS {
        return Ok(false);
    }
    hosts.push(host.to_string());
    let json = Json::obj(vec![(
        "hosts",
        Json::Arr(hosts.into_iter().map(Json::Str).collect()),
    )])
    .to_string();
    if json.len() > MAX_CONFIG_BYTES {
        return Ok(false);
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let seq = PERSIST_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("json.{}.{seq}.tmp", std::process::id()));
    if let Err(e) = std::fs::write(&tmp, json.as_bytes()) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(true)
}

fn record_learned(svc: Service, host: &str) -> bool {
    let name = svc.name();
    let mut map = crate::sys::lock(&STATE.learned);
    let list = map.entry(name).or_default();
    if list.contains(&host.to_string()) || list.len() >= MAX_HOSTS {
        return false;
    }
    list.push(host.to_string());
    HAS_LEARNED.store(true, Ordering::Release);
    GENERATION.fetch_add(1, Ordering::Release);
    true
}

fn learn_host(svc: Service, host: &str, source: &str) -> bool {
    let svc_name = svc.name();
    {
        let mut seen = crate::sys::lock(&STATE.seen);
        if !seen.insert((svc_name, host.to_string())) {
            return false;
        }
    }
    if svc.is_known_host(host) {
        return false;
    }
    if !record_learned(svc, host) {
        return false;
    }
    match svc.config_path() {
        Some(path) => match persist_host(&path, host) {
            Ok(_) => {
                log!(
                    "{svc_name}: learned self-hosted host {host} via {source} (saved to config.json)"
                );
            }
            Err(e) => {
                log!(
                    "{svc_name}: learned self-hosted host {host} via {source} (failed to save config.json: {e})"
                );
            }
        },
        None => {
            log!(
                "{svc_name}: learned self-hosted host {host} via {source} (in-memory only; no config dir)"
            );
        }
    }
    true
}

/// Inspects a `(raw_host, target)` pair before DNS/connect (Layer 1: libcurl / WinHTTP / WinINet).
/// Returns the matched service if `raw_host` was matched (whether newly learned or already known).
pub fn inspect_host_and_target(raw_host: &str, target: &str, source: &str) -> Option<Service> {
    let target_norm = if target.starts_with('/') {
        target
    } else {
        return None;
    };
    let svc = match_signature(target_norm, |s| s.enabled())?;
    let host = sanitize_learned_host(raw_host)?;
    learn_host(svc, &host, source);
    Some(svc)
}

/// Inspects a full `http(s)://` or `ws(s)://` URL before DNS/connect (e.g. `curl_easy_setopt` `OPT_URL`).
pub fn inspect_url(url: &str) -> Option<Service> {
    if !wanted() {
        return None;
    }
    let (raw_host, target) = split_http_url(url)?;
    inspect_host_and_target(raw_host, target, "curl")
}

// ---- Layer 3: Offline DNS-failure speculative probe ----

/// Called from `dns.rs` when a real DNS lookup fails (offline / dead backend).
/// If at least one self-hostable BaaS SDK is active and `raw_host` is a valid external
/// hostname not in the negative cache, returns PeerParty's local loopback IP for a
/// one-shot speculative probe.
pub fn try_offline_probe(raw_host: &str) -> Option<String> {
    if !wanted() {
        return None;
    }
    let host = sanitize_learned_host(raw_host)?;
    if crate::net::dns::is_service_host(&host) {
        return None;
    }
    if crate::sys::lock(&STATE.rejected_probes).contains(&host) {
        return None;
    }
    {
        let mut pending = crate::sys::lock(&STATE.pending_probes);
        if !pending.contains(&host) {
            if pending.len() >= MAX_PENDING_PROBES {
                return None;
            }
            pending.insert(host.clone());
            HAS_PENDING_PROBES.store(true, Ordering::Release);
        }
    }
    let ip = crate::https::server()?;
    if Service::Nakama.enabled() {
        crate::nakama::ensure_port_7350(ip);
    }
    crate::log::throttled_key(("https-learn-probe", &host), 1, |_| {
        log!("https-learn: offline DNS failed for {host}; probing locally on {ip}");
    });
    Some(ip.to_string())
}

/// Resolves a pending offline probe on its first HTTP request in `server.rs`.
/// Returns `Some(service_name)` if the request matched an active BaaS SDK (learning &
/// persisting the host immediately so the request is answered on attempt #1), or `None`
/// if it did not match (negative-caching the host so future DNS lookups fail fast).
pub fn resolve_probe(raw_host: &str, target: &str) -> Option<&'static str> {
    let host = normalize_host(raw_host);
    if host.is_empty() {
        return None;
    }
    {
        let mut pending = crate::sys::lock(&STATE.pending_probes);
        pending.remove(&host);
        if pending.is_empty() {
            HAS_PENDING_PROBES.store(false, Ordering::Release);
        }
    }
    if let Some(svc) = match_signature(target, |s| s.enabled()) {
        if let Some(clean) = sanitize_learned_host(&host) {
            learn_host(svc, &clean, "offline-probe");
        }
        return Some(svc.name());
    }
    {
        let mut rejected = crate::sys::lock(&STATE.rejected_probes);
        if rejected.len() < MAX_REJECTED_PROBES {
            rejected.insert(host.clone());
            HAS_REJECTED_PROBES.store(true, Ordering::Release);
        }
    }
    let path_only = target.split('?').next().unwrap_or(target);
    log!(
        "https-learn: offline probe for {host} ({path_only}) did not match any active BaaS SDK; negative-caching"
    );
    None
}

// ---- Layer 2: Bounded static game-config scan at startup ----

fn ensure_config_scanned() {
    CONFIG_SCANNED.get_or_init(|| {
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        let Some(dir) = exe.parent() else {
            return;
        };
        let active: Vec<Service> = Service::ALL
            .iter()
            .copied()
            .filter(|s| s.enabled())
            .collect();
        if active.is_empty() {
            return;
        }
        let discovered = scan_game_dir_configs(dir, &active);
        for (svc, host) in discovered {
            learn_host(svc, &host, "config-scan");
        }
    });
}

fn is_text_config_ext(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "json" | "ini" | "cfg" | "xml" | "yaml" | "yml" | "toml" | "env" | "properties" | "txt"
    )
}

fn collect_config_files(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if out.len() >= MAX_SCAN_FILES {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= MAX_SCAN_FILES {
            break;
        }
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_file() {
            if is_text_config_ext(&path)
                && entry
                    .metadata()
                    .is_ok_and(|m| m.len() > 0 && m.len() <= MAX_SCAN_FILE_BYTES)
            {
                out.push(path);
            }
        } else if ft.is_dir() && depth > 0 {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            // Only descend into standard config/asset folders (skip huge runtime/save/cache trees).
            if name == "config"
                || name == "streamingassets"
                || name.ends_with("_data")
                || name.starts_with("data_")
            {
                collect_config_files(&path, depth - 1, out);
            } else if depth >= 2 {
                // Unreal games often keep `<GameName>/Config/*.ini` one level below the root.
                let nested_config = path.join("Config");
                if nested_config.is_dir() {
                    collect_config_files(&nested_config, 1, out);
                }
            }
        }
    }
}

/// Extracts candidate self-hosted BaaS `(Service, host)` pairs from a single text config file.
pub fn extract_hosts_from_config_text(
    file_name_lower: &str,
    text: &str,
    active: &[Service],
) -> Vec<(Service, String)> {
    let mut out = Vec::new();
    let mut section_service: Option<Service> = None;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty()
            || line.starts_with('#')
            || line.starts_with(';')
            || line.starts_with("//")
        {
            continue;
        }
        // Track INI section headers like `[/Script/AccelByteUe4Sdk.AccelByteSettings]` or `[Nakama]`.
        if line.starts_with('[') && line.ends_with(']') {
            let sec = line.to_ascii_lowercase();
            section_service = active.iter().copied().find(|s| sec.contains(s.name()));
            continue;
        }

        let mut consider = |raw_key: &str, raw_val: &str| {
            let key = raw_key
                .trim()
                .trim_matches(|c| c == '"' || c == '\'')
                .to_ascii_lowercase();
            if key.is_empty() || key.len() > 64 {
                return;
            }
            let val = raw_val
                .trim()
                .trim_end_matches(',')
                .trim()
                .trim_matches(|c| c == '"' || c == '\'');
            if val.is_empty() || val.len() > 512 {
                return;
            }
            let Some(svc) = match_config_key(file_name_lower, section_service, &key, active) else {
                return;
            };
            let candidate = if let Some((h, _)) = split_http_url(val) {
                h
            } else {
                val
            };
            if let Some(clean) = sanitize_learned_host(candidate)
                && !out.iter().any(|(s, h)| *s == svc && h == &clean)
            {
                out.push((svc, clean));
            }
        };

        // Handle JSON lines (including single-line/minified and nested JSON objects) first.
        let mut matched_json = false;
        if line.contains('"') && line.contains(':') {
            for (k, v) in extract_json_string_pairs(line) {
                matched_json = true;
                consider(k, v);
            }
        }
        if !matched_json && let Some((raw_key, raw_val)) = split_kv(line) {
            consider(raw_key, raw_val);
        }
    }
    out
}

/// Extracts `"key": "value"` string pairs from a JSON line (including minified or nested objects).
fn extract_json_string_pairs(line: &str) -> Vec<(&str, &str)> {
    let mut pairs = Vec::new();
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let Some(k_open) = bytes[i..].iter().position(|&b| b == b'"') else {
            break;
        };
        let k_start = i + k_open + 1;
        let Some(k_end) = find_json_string_end(bytes, k_start) else {
            break;
        };
        let key = &line[k_start..k_end];
        let mut j = k_end + 1;
        while j < bytes.len() && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        if j < bytes.len() && bytes[j] == b':' {
            j += 1;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'"' {
                let v_start = j + 1;
                if let Some(v_end) = find_json_string_end(bytes, v_start) {
                    pairs.push((key, &line[v_start..v_end]));
                    i = v_end + 1;
                    continue;
                }
                break;
            }
        }
        i = j;
    }
    pairs
}

fn find_json_string_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == b'"' {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn split_kv(line: &str) -> Option<(&str, &str)> {
    // Prefer `=` for INI/env/properties unless a JSON `"key": "value"` comes first.
    let eq = line.find('=');
    let colon = line.find(':');
    match (eq, colon) {
        (Some(e), Some(c)) => {
            if c < e && line[..c].contains('"') {
                Some((&line[..c], &line[c + 1..]))
            } else {
                Some((&line[..e], &line[e + 1..]))
            }
        }
        (Some(e), None) => Some((&line[..e], &line[e + 1..])),
        (None, Some(c)) => Some((&line[..c], &line[c + 1..])),
        (None, None) => None,
    }
}

fn is_generic_host_key(key: &str) -> bool {
    matches!(
        key,
        "host"
            | "hostname"
            | "serverhost"
            | "server_host"
            | "serverurl"
            | "server_url"
            | "baseurl"
            | "base_url"
            | "apiurl"
            | "api_url"
            | "endpoint"
            | "url"
            | "routingurl"
            | "backendaddress"
            | "backend_address"
            | "socialbackend"
            | "gamebackend"
    )
}

fn match_config_key(
    file_name_lower: &str,
    section_service: Option<Service>,
    key: &str,
    active: &[Service],
) -> Option<Service> {
    // 1. Explicit service-specific key names (work in any config file).
    for &svc in active {
        let hit = match svc {
            Service::Nakama => {
                matches!(
                    key,
                    "nakamahost"
                        | "nakama_host"
                        | "nakamaurl"
                        | "nakama_url"
                        | "nakamaserver"
                        | "nakama_server"
                        | "nakamaendpoint"
                )
            }
            Service::AccelByte => {
                matches!(
                    key,
                    "iamserverurl"
                        | "lobbyserverurl"
                        | "sessionserverurl"
                        | "matchmakingserverurl"
                        | "accelbyteurl"
                        | "accelbyte_url"
                        | "accelbytebaseurl"
                )
            }
            Service::Colyseus => {
                matches!(
                    key,
                    "colyseusurl"
                        | "colyseus_url"
                        | "colyseushost"
                        | "colyseus_host"
                        | "colyseusendpoint"
                        | "colyseus_endpoint"
                        | "colyseusserver"
                )
            }
            Service::BrainCloud => {
                matches!(key, "braincloudurl" | "braincloud_url" | "braincloudhost")
            }
            Service::Beamable => {
                matches!(
                    key,
                    "beamableurl" | "beamable_url" | "beamablehost" | "beamable_host"
                )
            }
            Service::LootLocker => {
                matches!(
                    key,
                    "lootlockerurl" | "lootlocker_url" | "lootlockerhost" | "lootlocker_host"
                )
            }
            Service::Pragma => {
                matches!(
                    key,
                    "pragmaurl"
                        | "pragma_url"
                        | "pragmahost"
                        | "socialbackend"
                        | "gamebackend"
                        | "backendaddress"
                )
            }
        };
        if hit {
            return Some(svc);
        }
    }

    // 2. Generic host/URL key inside a service-named INI section or service-named config file.
    if is_generic_host_key(key) {
        if let Some(svc) = section_service {
            return Some(svc);
        }
        if let Some(svc) = active
            .iter()
            .copied()
            .find(|s| file_name_lower.contains(s.name()))
        {
            return Some(svc);
        }
    }

    None
}

/// Scans bounded text config files in `game_dir` for self-hosted BaaS hostnames.
pub fn scan_game_dir_configs(game_dir: &Path, active: &[Service]) -> Vec<(Service, String)> {
    let mut files = Vec::new();
    collect_config_files(game_dir, 2, &mut files);
    let mut out = Vec::new();
    for path in files {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let fname = path
            .file_name()
            .map(|n| n.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        for (svc, host) in extract_hosts_from_config_text(&fname, &text, active) {
            if !out.iter().any(|(s, h)| *s == svc && h == &host) {
                out.push((svc, host));
            }
        }
    }
    out
}

// ---- Layer 1: WinHTTP & WinINet pre-DNS detours ----

fn record_handle_host(map: &LazyLock<Mutex<HashMap<usize, String>>>, handle: usize, host: String) {
    if handle == 0 || host.is_empty() {
        return;
    }
    let mut m = crate::sys::lock(map);
    if m.len() >= MAX_HANDLES && !m.contains_key(&handle) {
        m.clear();
    }
    m.insert(handle, host);
}

fn lookup_handle_host(
    map: &LazyLock<Mutex<HashMap<usize, String>>>,
    handle: usize,
) -> Option<String> {
    if handle == 0 {
        return None;
    }
    crate::sys::lock(map).get(&handle).cloned()
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_winhttp_connect(
        session: usize,
        server: *const u16,
        port: u16,
        reserved: u32,
    ) -> usize {
        let h = WINHTTP_CONNECT.call_or(0, |orig| unsafe {
            orig.call(session, server, port, reserved)
        });
        if h != 0 && !server.is_null() {
            let _err = LastErrorGuard::new();
            if let Some(host) = read::wstr(server as usize) {
                record_handle_host(&STATE.winhttp_hosts, h, host);
            }
        }
        h
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_winhttp_open(
        connection: usize,
        verb: *const u16,
        object: *const u16,
        version: *const u16,
        referrer: *const u16,
        accept: usize,
        flags: u32,
    ) -> usize {
        if connection != 0 && !object.is_null() {
            let _err = LastErrorGuard::new();
            if let Some(host) = lookup_handle_host(&STATE.winhttp_hosts, connection)
                && let Some(path) = read::wstr(object as usize)
            {
                inspect_host_and_target(&host, &path, "winhttp");
            }
        }
        WINHTTP_OPEN.call_or(0, |orig| unsafe {
            orig.call(connection, verb, object, version, referrer, accept, flags)
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_wininet_connect_a(
        internet: usize,
        server: *const i8,
        port: u16,
        user: *const i8,
        pass: *const i8,
        service: u32,
        flags: u32,
        context: usize,
    ) -> usize {
        let h = WININET_CONNECT_A.call_or(0, |orig| unsafe {
            orig.call(internet, server, port, user, pass, service, flags, context)
        });
        if h != 0 && !server.is_null() {
            let _err = LastErrorGuard::new();
            if let Some(host) = read::cstr(server as usize) {
                record_handle_host(&STATE.wininet_hosts, h, host);
            }
        }
        h
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_wininet_connect_w(
        internet: usize,
        server: *const u16,
        port: u16,
        user: *const u16,
        pass: *const u16,
        service: u32,
        flags: u32,
        context: usize,
    ) -> usize {
        let h = WININET_CONNECT_W.call_or(0, |orig| unsafe {
            orig.call(internet, server, port, user, pass, service, flags, context)
        });
        if h != 0 && !server.is_null() {
            let _err = LastErrorGuard::new();
            if let Some(host) = read::wstr(server as usize) {
                record_handle_host(&STATE.wininet_hosts, h, host);
            }
        }
        h
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_wininet_open_a(
        connect: usize,
        verb: *const i8,
        object: *const i8,
        version: *const i8,
        referrer: *const i8,
        accept: *const *const i8,
        flags: u32,
        context: usize,
    ) -> usize {
        if connect != 0 && !object.is_null() {
            let _err = LastErrorGuard::new();
            if let Some(host) = lookup_handle_host(&STATE.wininet_hosts, connect)
                && let Some(path) = read::cstr(object as usize)
            {
                inspect_host_and_target(&host, &path, "wininet");
            }
        }
        WININET_OPEN_A.call_or(0, |orig| unsafe {
            orig.call(connect, verb, object, version, referrer, accept, flags, context)
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_wininet_open_w(
        connect: usize,
        verb: *const u16,
        object: *const u16,
        version: *const u16,
        referrer: *const u16,
        accept: *const *const u16,
        flags: u32,
        context: usize,
    ) -> usize {
        if connect != 0 && !object.is_null() {
            let _err = LastErrorGuard::new();
            if let Some(host) = lookup_handle_host(&STATE.wininet_hosts, connect)
                && let Some(path) = read::wstr(object as usize)
            {
                inspect_host_and_target(&host, &path, "wininet");
            }
        }
        WININET_OPEN_W.call_or(0, |orig| unsafe {
            orig.call(connect, verb, object, version, referrer, accept, flags, context)
        })
    }
}

fn attach_export<T>(
    slot: &DetourSlot<T>,
    detour: T,
    exports: &[Export],
    name: &'static str,
) -> usize
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    if slot.is_armed() {
        return 0;
    }
    let Some(e) = exports.iter().find(|e| e.name == name) else {
        return 0;
    };
    usize::from(slot.arm_at(e.addr as usize, detour, "https-learn", name))
}

/// Hooks `WinHttpConnect` + `WinHttpOpenRequest` in `winhttp.dll` for pre-DNS host learning.
pub fn attach_winhttp(exports: &[Export]) -> usize {
    let mut n = 0;
    n += attach_export(
        &WINHTTP_CONNECT,
        detour_winhttp_connect,
        exports,
        "WinHttpConnect",
    );
    n += attach_export(
        &WINHTTP_OPEN,
        detour_winhttp_open,
        exports,
        "WinHttpOpenRequest",
    );
    n
}

/// Hooks `InternetConnectA/W` + `HttpOpenRequestA/W` in `wininet.dll` for pre-DNS host learning.
pub fn attach_wininet(exports: &[Export]) -> usize {
    let mut n = 0;
    n += attach_export(
        &WININET_CONNECT_A,
        detour_wininet_connect_a,
        exports,
        "InternetConnectA",
    );
    n += attach_export(
        &WININET_CONNECT_W,
        detour_wininet_connect_w,
        exports,
        "InternetConnectW",
    );
    n += attach_export(
        &WININET_OPEN_A,
        detour_wininet_open_a,
        exports,
        "HttpOpenRequestA",
    );
    n += attach_export(
        &WININET_OPEN_W,
        detour_wininet_open_w,
        exports,
        "HttpOpenRequestW",
    );
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_http_and_ws_urls_safely() {
        assert_eq!(
            split_http_url("https://nk.example.test:7350/v2/account/authenticate/device?create=1"),
            Some((
                "nk.example.test:7350",
                "/v2/account/authenticate/device?create=1"
            ))
        );
        assert_eq!(
            split_http_url("http://nk.example.test:7350/v2/account"),
            Some(("nk.example.test:7350", "/v2/account"))
        );
        assert_eq!(
            split_http_url("wss://user:pass@nk.example.test/ws?token=abc"),
            Some(("nk.example.test", "/ws?token=abc"))
        );
        assert_eq!(
            split_http_url("HTTPS://API.EXAMPLE.TEST/iam/v3/oauth/token"),
            Some(("API.EXAMPLE.TEST", "/iam/v3/oauth/token"))
        );
        assert_eq!(split_http_url("ftp://files.example.test/a"), None);
        assert_eq!(split_http_url("https:///no-host"), None);
    }

    #[test]
    fn matches_all_baas_signatures_with_sdk_gating() {
        let all_on = |_| true;
        assert_eq!(
            match_signature("/v2/account/authenticate/steam?create=true", all_on),
            Some(Service::Nakama)
        );
        assert_eq!(
            match_signature("/v2/account", all_on),
            Some(Service::Nakama)
        );
        assert_eq!(
            match_signature("/v2/rpc/my_rpc", all_on),
            Some(Service::Nakama)
        );
        assert_eq!(
            match_signature("/ws?lang=en&status=true&token=abc", all_on),
            Some(Service::Nakama)
        );
        assert_eq!(match_signature("/ws?lang=en", all_on), None);
        assert_eq!(match_signature("/v2/accounts", all_on), None);

        assert_eq!(
            match_signature("/dispatcherv2", all_on),
            Some(Service::BrainCloud)
        );
        assert_eq!(
            match_signature("/matchmake/joinOrCreate/room", all_on),
            Some(Service::Colyseus)
        );
        assert_eq!(
            match_signature("/matchmake/join/room", all_on),
            Some(Service::Colyseus)
        );
        assert_eq!(
            match_signature("/iam/v3/oauth/token", all_on),
            Some(Service::AccelByte)
        );
        assert_eq!(
            match_signature("/game/v2/session/guest", all_on),
            Some(Service::LootLocker)
        );
        assert_eq!(
            match_signature("/basic/accounts/me", all_on),
            Some(Service::Beamable)
        );
        assert_eq!(
            match_signature("/v1/account/auth", all_on),
            Some(Service::Pragma)
        );

        let only_colyseus = |s| s == Service::Colyseus;
        assert_eq!(match_signature("/v2/account", only_colyseus), None);
        assert_eq!(
            match_signature("/matchmake/joinOrCreate/r", only_colyseus),
            Some(Service::Colyseus)
        );
    }

    #[test]
    fn sanitizes_rejects_localhost_ips_wildcards_and_single_labels() {
        assert_eq!(
            sanitize_learned_host("NK.Example.Test:7350."),
            Some("nk.example.test".to_string())
        );
        assert_eq!(sanitize_learned_host("localhost"), None);
        assert_eq!(sanitize_learned_host("api.localhost"), None);
        assert_eq!(sanitize_learned_host("127.0.0.1:443"), None);
        assert_eq!(sanitize_learned_host("192.168.1.10"), None);
        assert_eq!(sanitize_learned_host("[::1]:7350"), None);
        assert_eq!(sanitize_learned_host("*.example.test"), None);
        assert_eq!(sanitize_learned_host("intranet"), None);
        assert_eq!(sanitize_learned_host("bad..host.test"), None);
        assert_eq!(sanitize_learned_host("bad/host.test"), None);
    }

    #[test]
    fn extracts_hosts_from_unreal_ini_and_unity_json_configs() {
        let ini = "\
[/Script/AccelByteUe4Sdk.AccelByteSettings]
BaseUrl=https://studio.selfhosted.test/
IamServerUrl=https://iam.selfhosted.test/iam
[OtherSection]
BaseUrl=https://unrelated.example.test/
";
        let found = extract_hosts_from_config_text("defaultengine.ini", ini, &[Service::AccelByte]);
        assert_eq!(
            found,
            vec![
                (Service::AccelByte, "studio.selfhosted.test".to_string()),
                (Service::AccelByte, "iam.selfhosted.test".to_string()),
            ]
        );

        let json = r#"{
            "host": "nk.my-studio.test:7350",
            "unrelated": "https://cdn.example.test"
        }"#;
        let found_nk =
            extract_hosts_from_config_text("nakama_config.json", json, &[Service::Nakama]);
        assert_eq!(
            found_nk,
            vec![(Service::Nakama, "nk.my-studio.test".to_string())]
        );

        // Generic file name ignores generic `host` key, only matches explicit keys.
        let found_generic =
            extract_hosts_from_config_text("settings.json", json, &[Service::Nakama]);
        assert!(found_generic.is_empty());
    }

    #[test]
    fn scans_game_dir_configs_including_unreal_and_unity_subdirs() {
        let dir = std::env::temp_dir().join(format!("peerparty-cfgscan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let unreal_cfg = dir.join("MyGame").join("Config");
        let unity_sa = dir.join("MyGame_Data").join("StreamingAssets");
        std::fs::create_dir_all(&unreal_cfg).unwrap();
        std::fs::create_dir_all(&unity_sa).unwrap();
        std::fs::write(
            unreal_cfg.join("DefaultEngine.ini"),
            "[/Script/AccelByteUe4Sdk.AccelByteSettings]\nBaseUrl=https://ags.custom.test\n",
        )
        .unwrap();
        std::fs::write(
            unity_sa.join("nakama.json"),
            r#"{"serverHost":"nk.custom.test:7350"}"#,
        )
        .unwrap();
        // Binary file with .pak extension must be ignored.
        std::fs::write(dir.join("game.pak"), b"nakamaHost=bad.ignored.test").unwrap();

        let found = scan_game_dir_configs(&dir, &[Service::AccelByte, Service::Nakama]);
        assert!(found.contains(&(Service::AccelByte, "ags.custom.test".to_string())));
        assert!(found.contains(&(Service::Nakama, "nk.custom.test".to_string())));
        assert!(!found.iter().any(|(_, h)| h == "bad.ignored.test"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn persists_deduplicates_and_bounds_config_json() {
        let dir = std::env::temp_dir().join(format!("peerparty-learn-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("config.json");

        assert!(persist_host(&path, "nk1.example.test").unwrap());
        assert!(!persist_host(&path, "nk1.example.test").unwrap());
        assert!(persist_host(&path, "nk2.example.test").unwrap());

        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            parse_existing_hosts(&text),
            vec!["nk1.example.test", "nk2.example.test"]
        );

        for i in 0..MAX_HOSTS + 5 {
            let _ = persist_host(&path, &format!("h{i}.example.test"));
        }
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(parse_existing_hosts(&text).len(), MAX_HOSTS);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn generation_bumps_only_when_new_host_is_recorded() {
        let host = format!("gen-test-{}.example.test", std::process::id());
        let before = generation();
        assert!(record_learned(Service::Nakama, &host));
        let after_first = generation();
        assert!(after_first > before);
        assert!(is_learned("nakama", &host));
        assert!(is_any_learned(&host));
        assert!(needs_dynamic_cert(&host));
        assert!(!record_learned(Service::Nakama, &host));
        assert_eq!(generation(), after_first);
    }

    #[test]
    fn pending_probe_negative_caches_non_matching_requests() {
        let host = format!("telemetry-probe-{}.example.test", std::process::id());
        {
            let mut pending = crate::sys::lock(&STATE.pending_probes);
            pending.insert(host.clone());
            HAS_PENDING_PROBES.store(true, Ordering::Release);
        }
        assert!(is_pending_probe(&host));
        assert!(needs_dynamic_cert(&host));
        // Non-matching path removes from pending and negative-caches it.
        assert_eq!(resolve_probe(&host, "/v1/telemetry/ping"), None);
        assert!(!is_pending_probe(&host));
        assert!(is_rejected_probe(&host));
        assert!(crate::sys::lock(&STATE.rejected_probes).contains(&host));
    }
}
