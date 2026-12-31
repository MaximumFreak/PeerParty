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

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{LazyLock, OnceLock};

use peerparty_core::sync::traced::Mutex;

use crate::log;
use crate::util::json::Json;

const MAX_CONFIG_BYTES: usize = 64 * 1024;
const MAX_HOSTS: usize = 64;
const MAX_PENDING_PROBES: usize = 64;
const MAX_REJECTED_PROBES: usize = 512;
const MAX_SCAN_FILES: usize = 200;
const MAX_SCAN_FILE_BYTES: u64 = 256 * 1024;

static HAS_LEARNED: AtomicBool = AtomicBool::new(false);
static HAS_PENDING_PROBES: AtomicBool = AtomicBool::new(false);
static HAS_REJECTED_PROBES: AtomicBool = AtomicBool::new(false);
static GENERATION: AtomicU64 = AtomicU64::new(0);
static CONFIG_SCANNED: OnceLock<()> = OnceLock::new();

#[path = "learn_hooks.rs"]
mod learn_hooks;
#[path = "learn_match.rs"]
mod learn_match;
#[path = "learn_scan.rs"]
mod learn_scan;

pub(super) type HandleHosts = (HashMap<usize, String>, VecDeque<usize>);

pub use crate::util::baas::normalize_host;
pub use learn_hooks::{attach_winhttp, attach_wininet};
pub use learn_match::{match_signature, sanitize_learned_host, split_http_url};
#[cfg(test)]
use learn_scan::extract_hosts_from_config_text;
pub use learn_scan::scan_game_dir_configs;

struct LearnState {
    /// Service name -> learned exact hostnames (lowercase, no port).
    learned: LazyLock<Mutex<HashMap<&'static str, Vec<String>>>>,
    /// `(service, host)` pairs already processed (learned, skipped, or persisted).
    seen: LazyLock<Mutex<HashSet<(&'static str, String)>>>,
    /// Serializes read-modify-write updates to `config.json` in this process.
    persist: LazyLock<Mutex<()>>,
    /// WinHTTP connection handle -> hostname.
    winhttp_hosts: LazyLock<Mutex<HandleHosts>>,
    /// WinINet connection handle -> hostname.
    wininet_hosts: LazyLock<Mutex<HandleHosts>>,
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
            winhttp_hosts: LazyLock::new(|| {
                Mutex::new("https.learn.winhttp", (HashMap::new(), VecDeque::new()))
            }),
            wininet_hosts: LazyLock::new(|| {
                Mutex::new("https.learn.wininet", (HashMap::new(), VecDeque::new()))
            }),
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

    fn spec(self) -> Option<&'static BaasLearnSpec> {
        let name = self.name();
        BAAS_HOOKS.get()?.specs.iter().find(|s| s.name == name)
    }

    fn enabled(self) -> bool {
        let name = self.name();
        let Some(hooks) = BAAS_HOOKS.get() else {
            return false;
        };
        if !crate::net::enabled() || crate::net::skip(name) || (hooks.official)(name) {
            return false;
        }
        hooks
            .specs
            .iter()
            .find(|s| s.name == name)
            .is_some_and(|s| (s.enabled)())
    }

    fn is_known_host(self, host: &str) -> bool {
        self.spec().is_some_and(|s| (s.is_known_host)(host))
    }

    fn config_path(self) -> Option<PathBuf> {
        (self.spec()?.config_path)()
    }
}

/// Data-driven per-SDK descriptor for self-hosted BaaS auto-discovery.
pub(crate) struct BaasLearnSpec {
    pub name: &'static str,
    pub enabled: fn() -> bool,
    pub is_known_host: fn(&str) -> bool,
    pub config_path: fn() -> Option<PathBuf>,
    pub on_offline_probe: Option<fn(Ipv4Addr)>,
}

pub(crate) struct BaasLearnHooks {
    pub official: fn(&'static str) -> bool,
    pub is_service_host: fn(&str) -> bool,
    pub specs: &'static [BaasLearnSpec],
}

static BAAS_HOOKS: OnceLock<BaasLearnHooks> = OnceLock::new();

pub(crate) fn register_baas_hooks(hooks: BaasLearnHooks) {
    if BAAS_HOOKS.set(hooks).is_err() {
        crate::log!(
            "warning: https::learn::register_baas_hooks called more than once; ignoring duplicate"
        );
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
    let mut hosts = crate::util::local_store::read_to_string_bounded(path, MAX_CONFIG_BYTES as u64)
        .map(|t| parse_existing_hosts(&t))
        .unwrap_or_default();
    if hosts.iter().any(|h| h == host) || hosts.len() >= MAX_HOSTS {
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
    crate::util::local_store::write_atomic(path, json.as_bytes())?;
    Ok(true)
}

fn record_learned(svc: Service, host: &str) -> bool {
    let name = svc.name();
    let mut map = crate::sys::lock(&STATE.learned);
    let list = map.entry(name).or_default();
    if list.iter().any(|h| h == host) || list.len() >= MAX_HOSTS {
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
    if !target.starts_with('/') {
        return None;
    }
    let svc = match_signature(target, |s| s.enabled())?;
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
    let hooks = BAAS_HOOKS.get()?;
    let host = sanitize_learned_host(raw_host)?;
    if (hooks.is_service_host)(&host) {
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
    for spec in hooks.specs {
        if !(hooks.official)(spec.name)
            && !crate::net::skip(spec.name)
            && (spec.enabled)()
            && let Some(on_probe) = spec.on_offline_probe
        {
            on_probe(ip);
        }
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

#[cfg(test)]
#[path = "learn_tests.rs"]
mod tests;
