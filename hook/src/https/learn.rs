//! Zero-config self-hosted host auto-discovery for self-hostable BaaS services.
//!
//! Only activates when at least one supported BaaS SDK is detected in the game folder
//! (`sdk_detected()`) and that service's layer is enabled. Peeks read-only at outbound
//! plaintext HTTP request buffers in `EncryptMessage` (`sspicli.dll` / `secur32.dll`)
//! with a fast 4-byte HTTP method prefix check, matches unambiguous SDK path signatures,
//! validates unknown non-localhost/non-IP `Host` headers, stores them in memory for
//! `is_host()` / TLS SANs, and persists them atomically to
//! `%LOCALAPPDATA%\peerparty\<service>\<game>\config.json` (`{"hosts":[...]}`).

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use peerparty_core::sync::traced::Mutex;
use windows_sys::Win32::Security::Authentication::Identity::SecBufferDesc;
use windows_sys::Win32::Security::Credentials::SecHandle;

use crate::config::HookConfig;
use crate::log;
use crate::sys::detour::DetourSlot;
use crate::sys::pe::Export;
use crate::sys::read;
use crate::sys::win::LastErrorGuard;
use crate::util::json::Json;

const SECBUFFER_DATA: u32 = 1;
const SECBUFFER_TYPE_MASK: u32 = 0x0FFF_FFFF;
const MAX_BUFFERS: u32 = 16;
const MAX_PEEK_BYTES: usize = 8192;
const MAX_HEADER_LINES: usize = 64;
const MAX_CONFIG_BYTES: usize = 64 * 1024;
const MAX_HOSTS: usize = 64;
const MAX_HOST_LEN: usize = 255;

type EncryptMessageFn =
    unsafe extern "system" fn(*const SecHandle, u32, *const SecBufferDesc, u32) -> i32;

static ENCRYPT_SSPICLI: DetourSlot<EncryptMessageFn> = DetourSlot::new();
static ENCRYPT_SECUR32: DetourSlot<EncryptMessageFn> = DetourSlot::new();
static HAS_LEARNED: AtomicBool = AtomicBool::new(false);
static GENERATION: AtomicU64 = AtomicU64::new(0);
static PERSIST_SEQ: AtomicU64 = AtomicU64::new(0);

struct LearnState {
    /// Service name -> learned exact hostnames (lowercase, no port).
    learned: LazyLock<Mutex<HashMap<&'static str, Vec<String>>>>,
    /// `(service, host)` pairs already processed (learned, skipped, or persisted).
    seen: LazyLock<Mutex<HashSet<(&'static str, String)>>>,
    /// Serializes read-modify-write updates to `config.json` in this process.
    persist: LazyLock<Mutex<()>>,
}

impl LearnState {
    const fn new() -> Self {
        Self {
            learned: LazyLock::new(|| Mutex::new("https.learn.hosts", HashMap::new())),
            seen: LazyLock::new(|| Mutex::new("https.learn.seen", HashSet::new())),
            persist: LazyLock::new(|| Mutex::new("https.learn.persist", ())),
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
    Service::ALL.iter().any(|s| s.enabled())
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

/// Fast 4-byte check to reject non-HTTP buffers with near-zero overhead.
#[inline]
pub fn looks_like_http_request(bytes: &[u8]) -> bool {
    if bytes.len() < 16 {
        return false;
    }
    matches!(
        &bytes[..4],
        b"GET " | b"POST" | b"PUT " | b"DELE" | b"PATC" | b"HEAD"
    )
}

/// Parses `(target, host)` from a plaintext HTTP/1.x request buffer without allocating.
pub fn parse_http_target_and_host(bytes: &[u8]) -> Option<(&str, &str)> {
    if !looks_like_http_request(bytes) {
        return None;
    }
    let slice = &bytes[..bytes.len().min(MAX_PEEK_BYTES)];
    let header_slice = slice
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map_or(slice, |end| &slice[..end]);
    let text = std::str::from_utf8(header_slice).ok()?;
    let mut lines = text.split("\r\n");
    let req_line = lines.next()?;
    let mut parts = req_line.split(' ');
    let method = parts.next()?;
    if !matches!(method, "GET" | "POST" | "PUT" | "DELETE" | "PATCH" | "HEAD") {
        return None;
    }
    let target = parts.next()?;
    let version = parts.next()?;
    if !target.starts_with('/') || !version.starts_with("HTTP/1.") {
        return None;
    }
    let mut host = None;
    for line in lines.take(MAX_HEADER_LINES) {
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case("host")
        {
            host = Some(v.trim());
            break;
        }
    }
    Some((target, host?))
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

/// Inspects an outbound plaintext HTTP buffer and learns the host if it matches
/// an active BaaS SDK signature.
pub fn inspect_http_buffer(bytes: &[u8]) {
    let Some((target, raw_host)) = parse_http_target_and_host(bytes) else {
        return;
    };
    let Some(svc) = match_signature(target, |s| s.enabled()) else {
        return;
    };
    let Some(host) = sanitize_learned_host(raw_host) else {
        return;
    };
    let svc_name = svc.name();
    {
        let mut seen = crate::sys::lock(&STATE.seen);
        if !seen.insert((svc_name, host.clone())) {
            return;
        }
    }
    if svc.is_known_host(&host) {
        return;
    }
    if !record_learned(svc, &host) {
        return;
    }
    match svc.config_path() {
        Some(path) => match persist_host(&path, &host) {
            Ok(_) => {
                log!("{svc_name}: learned self-hosted host {host} (saved to config.json)");
            }
            Err(e) => {
                log!(
                    "{svc_name}: learned self-hosted host {host} (failed to save config.json: {e})"
                );
            }
        },
        None => {
            log!("{svc_name}: learned self-hosted host {host} (in-memory only; no config dir)");
        }
    }
}

fn peek_encrypt_buffers(message: *const SecBufferDesc) {
    if message.is_null() || !read::readable(message as usize, std::mem::size_of::<SecBufferDesc>())
    {
        return;
    }
    let desc = unsafe { message.read_unaligned() };
    if desc.cBuffers == 0 || desc.cBuffers > MAX_BUFFERS || desc.pBuffers.is_null() {
        return;
    }
    let buf_size =
        std::mem::size_of::<windows_sys::Win32::Security::Authentication::Identity::SecBuffer>();
    let total_size = buf_size.saturating_mul(desc.cBuffers as usize);
    if !read::readable(desc.pBuffers as usize, total_size) {
        return;
    }
    for i in 0..(desc.cBuffers as usize) {
        let buf = unsafe { desc.pBuffers.add(i).read_unaligned() };
        if (buf.BufferType & SECBUFFER_TYPE_MASK) != SECBUFFER_DATA {
            continue;
        }
        let len = (buf.cbBuffer as usize).min(MAX_PEEK_BYTES);
        if len < 16 || buf.pvBuffer.is_null() || !read::readable(buf.pvBuffer as usize, len) {
            continue;
        }
        let slice = unsafe { std::slice::from_raw_parts(buf.pvBuffer as *const u8, len) };
        if !looks_like_http_request(slice) {
            continue;
        }
        let _err = LastErrorGuard::new();
        inspect_http_buffer(slice);
        break;
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_encrypt_sspicli(
        ctx: *const SecHandle,
        qop: u32,
        message: *const SecBufferDesc,
        seq: u32,
    ) -> i32 {
        peek_encrypt_buffers(message);
        ENCRYPT_SSPICLI.call_or(-1, |orig| unsafe { orig.call(ctx, qop, message, seq) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_encrypt_secur32(
        ctx: *const SecHandle,
        qop: u32,
        message: *const SecBufferDesc,
        seq: u32,
    ) -> i32 {
        peek_encrypt_buffers(message);
        ENCRYPT_SECUR32.call_or(-1, |orig| unsafe { orig.call(ctx, qop, message, seq) })
    }
}

fn attach_slot(
    slot: &DetourSlot<EncryptMessageFn>,
    detour: EncryptMessageFn,
    exports: &[Export],
) -> usize {
    if slot.is_armed() {
        return 0;
    }
    let Some(e) = exports.iter().find(|e| e.name == "EncryptMessage") else {
        return 0;
    };
    usize::from(slot.arm_at(e.addr as usize, detour, "https-learn", "EncryptMessage"))
}

/// Hooks `EncryptMessage` in `sspicli.dll` when at least one self-hostable BaaS SDK
/// is detected. Returns the number of hooks installed.
pub fn attach_sspicli(exports: &[Export]) -> usize {
    attach_slot(&ENCRYPT_SSPICLI, detour_encrypt_sspicli, exports)
}

/// Hooks `EncryptMessage` in `secur32.dll` (when not forwarded to `sspicli.dll`).
pub fn attach_secur32(exports: &[Export]) -> usize {
    attach_slot(&ENCRYPT_SECUR32, detour_encrypt_secur32, exports)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_prefix_rejects_non_http_buffers() {
        assert!(!looks_like_http_request(b""));
        assert!(!looks_like_http_request(b"GET /a"));
        assert!(!looks_like_http_request(
            b"\x16\x03\x01\x02\x00\x01\x00\x01\x03\x03abcdef"
        ));
        assert!(!looks_like_http_request(
            b"OPTIONS /v2/account HTTP/1.1\r\n"
        ));
        assert!(looks_like_http_request(b"GET /v2/account HTTP/1.1\r\n"));
        assert!(looks_like_http_request(b"POST /v2/rpc/fn HTTP/1.1\r\n"));
        assert!(looks_like_http_request(b"PUT /v2/storage HTTP/1.1\r\n"));
        assert!(looks_like_http_request(b"DELETE /v2/account HTTP/1.1\r\n"));
        assert!(looks_like_http_request(b"PATCH /v1/game/a HTTP/1.1\r\n"));
        assert!(looks_like_http_request(b"HEAD /v2/match HTTP/1.1\r\n"));
    }

    #[test]
    fn parses_http_target_and_host_safely() {
        let req = b"POST /v2/account/authenticate/device?create=true HTTP/1.1\r\n\
                    User-Agent: TestClient\r\n\
                    host: NK.Example.Test:7350\r\n\
                    Content-Length: 2\r\n\r\n{}";
        assert_eq!(
            parse_http_target_and_host(req),
            Some((
                "/v2/account/authenticate/device?create=true",
                "NK.Example.Test:7350"
            ))
        );
        // Missing Host header.
        assert_eq!(
            parse_http_target_and_host(b"GET /v2/account HTTP/1.1\r\nAccept: */*\r\n\r\n"),
            None
        );
        // Non-HTTP/1.x or invalid target.
        assert_eq!(
            parse_http_target_and_host(b"GET http://a HTTP/2.0\r\nHost: nk.example.test\r\n\r\n"),
            None
        );
        // Invalid UTF-8 bytes in request line don't panic.
        assert_eq!(
            parse_http_target_and_host(
                b"GET /v2/account \xff\xfe HTTP/1.1\r\nHost: a.test\r\n\r\n"
            ),
            None
        );
        // Binary body after header terminator does not prevent parsing headers.
        assert_eq!(
            parse_http_target_and_host(
                b"POST /v2/rpc/bin HTTP/1.1\r\nHost: nk.example.test\r\n\r\n\xff\xfe\x80"
            ),
            Some(("/v2/rpc/bin", "nk.example.test"))
        );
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
            match_signature("/v2/account?a=1", all_on),
            Some(Service::Nakama)
        );
        assert_eq!(
            match_signature("/v2/rpc/my_rpc", all_on),
            Some(Service::Nakama)
        );
        assert_eq!(match_signature("/v2/match", all_on), Some(Service::Nakama));
        assert_eq!(
            match_signature("/v2/storage/col", all_on),
            Some(Service::Nakama)
        );
        assert_eq!(
            match_signature("/v2/leaderboard/top", all_on),
            Some(Service::Nakama)
        );
        assert_eq!(
            match_signature("/v2/channel/room", all_on),
            Some(Service::Nakama)
        );
        assert_eq!(match_signature("/v2/friend", all_on), Some(Service::Nakama));
        assert_eq!(match_signature("/v2/group", all_on), Some(Service::Nakama));
        assert_eq!(match_signature("/v2/party", all_on), Some(Service::Nakama));
        assert_eq!(
            match_signature("/ws?lang=en&status=true&token=abc", all_on),
            Some(Service::Nakama)
        );
        // `/ws` without token= should NOT match Nakama.
        assert_eq!(match_signature("/ws?lang=en", all_on), None);
        // `/v2/accounts` should NOT match `/v2/account`.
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
            match_signature("/matchmake/create/lobby", all_on),
            Some(Service::Colyseus)
        );
        assert_eq!(
            match_signature("/matchmake/joinById/abc", all_on),
            Some(Service::Colyseus)
        );
        assert_eq!(
            match_signature("/matchmake/reconnect/tok", all_on),
            Some(Service::Colyseus)
        );
        assert_eq!(
            match_signature("/iam/v3/oauth/token", all_on),
            Some(Service::AccelByte)
        );
        assert_eq!(
            match_signature("/session/v1/public/namespaces/ns", all_on),
            Some(Service::AccelByte)
        );
        assert_eq!(
            match_signature("/game/v2/session/guest", all_on),
            Some(Service::LootLocker)
        );
        assert_eq!(
            match_signature("/game/v1/player/info", all_on),
            Some(Service::LootLocker)
        );
        assert_eq!(
            match_signature("/basic/accounts/me", all_on),
            Some(Service::Beamable)
        );
        assert_eq!(
            match_signature("/object/accounts/1/stats", all_on),
            Some(Service::Beamable)
        );
        assert_eq!(
            match_signature("/v1/account/auth", all_on),
            Some(Service::Pragma)
        );
        assert_eq!(
            match_signature("/v1/game/session", all_on),
            Some(Service::Pragma)
        );

        // SDK gating: Nakama signature ignored when Nakama SDK is not detected.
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
        assert!(!record_learned(Service::Nakama, &host));
        assert_eq!(generation(), after_first);
    }
}
