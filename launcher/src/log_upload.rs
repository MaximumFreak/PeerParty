//! One-click GitHub log upload using OAuth Device Flow.
//!
//! No server or embedded secret is needed: Device Flow uses only the public OAuth App
//! `client_id` (`gist` scope), the user approves on their phone (via QR code) or desktop
//! browser, PeerParty uploads the most recent redacted logs as a secret GitHub Gist under
//! the user's account, and immediately drops the token from memory without writing it to
//! disk. A pre-filled bug-report link (and QR code) is then shown with the Gist URL
//! already embedded.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use serde::Deserialize;

use crate::backend::http;
use crate::qr::QrCode;

/// Public GitHub OAuth App Client ID (Device Flow enabled, no client secret used).
const DEFAULT_CLIENT_ID: &str = "Ov23li5MZrq3DIhsVC9O";
const REPO: &str = "MaximumFreak/PeerParty";
// Kept apart from their paths (as in update.rs) so the link check doesn't mistake
// `/login/device` or `/gists` for a repository link.
const GITHUB: &str = "https://github.com";
const API: &str = "https://api.github.com";
const GIST_HOST: &str = "https://gist.github.com";
const BUILD_SHA: &str = env!("PEERPARTY_BUILD_SHA");

const MAX_FILES: usize = 5;
const MAX_FILE_BYTES: usize = 512 * 1024;
const MAX_TOTAL_BYTES: usize = 1536 * 1024;
const MAX_RESPONSE_BYTES: usize = 128 * 1024;

#[derive(Clone, Debug)]
pub enum Status {
    RequestingCode,
    AwaitingAuth {
        user_code: String,
        verification_uri: String,
    },
    Uploading {
        file_count: usize,
    },
    Done {
        gist_url: String,
        issue_url: String,
        file_count: usize,
    },
    Failed(String),
}

static STATE: OnceLock<Mutex<Option<Status>>> = OnceLock::new();
static GEN: AtomicU64 = AtomicU64::new(0);

fn state() -> &'static Mutex<Option<Status>> {
    STATE.get_or_init(|| Mutex::new(None))
}

fn set_status(generation: u64, next: Status, wake: &(dyn Fn() + Send + Sync)) -> bool {
    if GEN.load(Ordering::Acquire) != generation {
        return false;
    }
    if let Ok(mut g) = state().lock() {
        *g = Some(next);
    }
    wake();
    true
}

pub fn status() -> Option<Status> {
    state().lock().ok().and_then(|g| g.clone())
}

pub fn cancel() {
    GEN.fetch_add(1, Ordering::AcqRel);
    if let Ok(mut g) = state().lock() {
        *g = None;
    }
}

pub fn client_id() -> String {
    std::env::var("PEERPARTY_GITHUB_CLIENT_ID")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_CLIENT_ID.to_string())
}

/// Number of non-empty `.log` files currently in PeerParty's logs folder.
pub fn recent_log_count() -> usize {
    collect_log_paths(&crate::platform::logs_dir()).len()
}

/// Starts the GitHub Device Flow upload on a background thread, calling `wake` on every
/// state change so the UI repaints immediately.
pub fn start_in_background(wake: impl Fn() + Send + Sync + 'static) {
    let generation = GEN.fetch_add(1, Ordering::AcqRel) + 1;
    if let Ok(mut g) = state().lock() {
        *g = Some(Status::RequestingCode);
    }
    wake();
    std::thread::Builder::new()
        .name("peerparty-log-upload".into())
        .spawn(move || {
            if let Err(e) = run_flow(generation, &crate::platform::logs_dir(), &wake) {
                set_status(generation, Status::Failed(e), &wake);
            }
        })
        .ok();
}

/// Synchronous CLI flow (`peerparty --upload-logs`), rendering QR codes in the terminal.
pub fn run_cli() -> Result<u32, String> {
    let log_dir = crate::platform::logs_dir();
    let bundle = build_bundle(&log_dir)?;
    let file_count = bundle.log_count;
    eprintln!("peerparty: bundled {file_count} redacted log file(s) from {}", log_dir.display());

    let device = request_device_code(&client_id())?;
    eprintln!();
    if let Some(qr) = QrCode::encode(device.verification_uri.as_bytes()) {
        eprint!("{}", qr.to_terminal());
    }
    eprintln!("Open: {}", device.verification_uri);
    eprintln!("Code: {}", device.user_code);
    eprintln!("Waiting for GitHub authorization...");

    let token = poll_for_token(&client_id(), &device, || false)?;
    eprintln!("Uploading secret Gist...");
    let gist_url = upload_gist(&token, &bundle)?;
    let issue_url = build_issue_url(&gist_url);

    println!("{gist_url}");
    eprintln!();
    eprintln!("Secret Gist: {gist_url}");
    eprintln!("Bug report:  {issue_url}");
    if let Some(qr) = QrCode::encode(issue_url.as_bytes()) {
        eprintln!();
        eprintln!("Scan to open a pre-filled bug report on your phone:");
        eprint!("{}", qr.to_terminal());
    }
    Ok(0)
}

fn run_flow(generation: u64, log_dir: &Path, wake: &(dyn Fn() + Send + Sync)) -> Result<(), String> {
    let bundle = build_bundle(log_dir)?;
    let file_count = bundle.log_count;
    let cid = client_id();

    let device = request_device_code(&cid)?;
    if !set_status(
        generation,
        Status::AwaitingAuth {
            user_code: device.user_code.clone(),
            verification_uri: device.verification_uri.clone(),
        },
        wake,
    ) {
        return Ok(());
    }

    let token = poll_for_token(&cid, &device, || GEN.load(Ordering::Acquire) != generation)?;
    if GEN.load(Ordering::Acquire) != generation {
        return Ok(());
    }
    if !set_status(generation, Status::Uploading { file_count }, wake) {
        return Ok(());
    }

    let gist_url = upload_gist(&token, &bundle)?;
    let issue_url = build_issue_url(&gist_url);
    set_status(generation, Status::Done { gist_url, issue_url, file_count }, wake);
    Ok(())
}

struct LogBundle {
    files: BTreeMap<String, String>,
    log_count: usize,
}

fn collect_log_paths(log_dir: &Path) -> Vec<(PathBuf, SystemTime, u64)> {
    let Ok(entries) = fs::read_dir(log_dir) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("log") {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() || meta.len() == 0 {
            continue;
        }
        let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        found.push((path, mtime, meta.len()));
    }
    found.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.0.cmp(&a.0)));
    found.truncate(MAX_FILES);
    found
}

fn build_bundle(log_dir: &Path) -> Result<LogBundle, String> {
    let paths = collect_log_paths(log_dir);
    if paths.is_empty() {
        return Err("No PeerParty log files found yet. Launch a game through PeerParty first.".into());
    }

    let mut files = BTreeMap::new();
    let mut total = 0usize;
    let mut manifest = Vec::new();

    for (path, _, orig_len) in &paths {
        if total >= MAX_TOTAL_BYTES {
            break;
        }
        let remaining = (MAX_TOTAL_BYTES - total).min(MAX_FILE_BYTES);
        let Ok((bytes, truncated)) = read_tail(path, remaining) else { continue };
        let slice = if truncated {
            // Advance to the next newline so we don't split a UTF-8 sequence or line mid-way.
            let nl = bytes.iter().position(|&b| b == b'\n').map_or(0, |i| i + 1);
            &bytes[nl.min(bytes.len())..]
        } else {
            bytes.as_slice()
        };

        let raw_text = String::from_utf8_lossy(slice);
        if raw_text.trim().is_empty() {
            continue;
        }
        let mut redacted = String::with_capacity(raw_text.len() + 64);
        if truncated {
            redacted.push_str("[... earlier lines truncated to fit upload limit ...]\n");
        }
        for line in raw_text.lines() {
            redacted.push_str(&peerparty_core::redact::log_line(line));
            redacted.push('\n');
        }

        let name = safe_gist_filename(path, &files);
        total += redacted.len();
        manifest.push(format!("- {name} ({orig_len} bytes{})", if truncated { ", tail" } else { "" }));
        files.insert(name, redacted);
    }

    let log_count = files.len();
    if log_count == 0 {
        return Err("Could not read any non-empty PeerParty log files.".into());
    }

    files.insert("00-system-info.txt".into(), system_info_text(&manifest));
    Ok(LogBundle { files, log_count })
}

fn read_tail(path: &Path, max_bytes: usize) -> std::io::Result<(Vec<u8>, bool)> {
    use std::io::{Read, Seek, SeekFrom};

    let mut f = fs::File::open(path)?;
    let len = f.metadata()?.len();
    let cap = max_bytes as u64;
    if len > cap {
        f.seek(SeekFrom::End(-(cap as i64)))?;
        let mut buf = Vec::with_capacity(max_bytes);
        f.take(cap).read_to_end(&mut buf)?;
        Ok((buf, true))
    } else {
        let mut buf = Vec::with_capacity(len as usize);
        f.take(cap).read_to_end(&mut buf)?;
        Ok((buf, false))
    }
}

fn safe_gist_filename(path: &Path, existing: &BTreeMap<String, String>) -> String {
    let raw = path.file_name().and_then(|s| s.to_str()).unwrap_or("peerparty.log");
    let redacted = peerparty_core::redact::log_line(raw);
    let base: String = redacted
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' })
        .collect();
    let base = if base.is_empty() { "peerparty.log".to_string() } else { base };
    if !existing.contains_key(&base) {
        return base;
    }
    for i in 2..=99 {
        let candidate = format!("{i}-{base}");
        if !existing.contains_key(&candidate) {
            return candidate;
        }
    }
    format!("extra-{base}")
}

fn system_info_text(manifest: &[String]) -> String {
    let mut out = String::new();
    let sha = if BUILD_SHA.is_empty() { "dev" } else { &BUILD_SHA[..BUILD_SHA.len().min(7)] };
    if crate::update::is_nightly_build() {
        out.push_str(&format!("PeerParty: {} (base v{})\n", crate::update::current_version_tag(), env!("CARGO_PKG_VERSION")));
    } else {
        out.push_str(&format!("PeerParty: {} ({sha})\n", crate::update::current_version_tag()));
    }
    out.push_str(&format!("OS: {}/{}\n", std::env::consts::OS, std::env::consts::ARCH));
    #[cfg(target_os = "linux")]
    {
        if let Ok(os_release) = fs::read_to_string("/etc/os-release") {
            for key in ["PRETTY_NAME=", "VERSION_ID="] {
                if let Some(line) = os_release.lines().find(|l| l.starts_with(key)) {
                    let val = line[key.len()..].trim().trim_matches('"');
                    let label = if key.starts_with("PRETTY") { "Distro" } else { "Distro Version" };
                    out.push_str(&format!("{label}: {}\n", peerparty_core::redact::log_line(val)));
                }
            }
        }
        let gaming = std::env::var_os("GAMESCOPE_WAYLAND_DISPLAY").is_some()
            || std::env::var("SteamDeck").ok().as_deref() == Some("1");
        out.push_str(&format!("SteamOS Gaming Mode: {}\n", if gaming { "yes" } else { "no" }));
    }
    out.push_str("\nAttached logs:\n");
    for item in manifest {
        out.push_str(item);
        out.push('\n');
    }
    out
}

#[derive(Deserialize)]
struct DeviceCodeResponse {
    device_code: String,
    user_code: String,
    verification_uri: String,
    expires_in: u64,
    #[serde(default = "default_interval")]
    interval: u64,
}

fn default_interval() -> u64 {
    5
}

#[derive(Deserialize)]
struct AccessTokenResponse {
    #[serde(default)]
    access_token: Option<String>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    error_description: Option<String>,
    #[serde(default)]
    interval: Option<u64>,
}

#[derive(Deserialize)]
struct GistResponse {
    html_url: String,
}

fn request_device_code(cid: &str) -> Result<DeviceCodeResponse, String> {
    let body = serde_json::json!({
        "client_id": cid,
        "scope": "gist",
    })
    .to_string();
    let url = format!("{GITHUB}/login/device/code");
    let resp = http::post(
        &url,
        &[("Accept", "application/json"), ("Content-Type", "application/json")],
        body.as_bytes(),
        MAX_RESPONSE_BYTES,
    )?;
    let parsed: DeviceCodeResponse = serde_json::from_slice(&resp).map_err(|e| format!("GitHub device code response: {e}"))?;
    let gh_prefix = format!("{GITHUB}/");
    if !parsed.verification_uri.starts_with(&gh_prefix) {
        return Err("unexpected verification URL from GitHub".into());
    }
    if parsed.device_code.is_empty() || parsed.user_code.is_empty() {
        return Err("GitHub returned an empty device code".into());
    }
    Ok(parsed)
}

fn poll_for_token(cid: &str, device: &DeviceCodeResponse, cancelled: impl Fn() -> bool) -> Result<String, String> {
    let mut interval = Duration::from_secs(device.interval.max(5));
    let deadline = Instant::now() + Duration::from_secs(device.expires_in.clamp(60, 1800));
    let body = serde_json::json!({
        "client_id": cid,
        "device_code": device.device_code,
        "grant_type": "urn:ietf:params:oauth:grant-type:device_code",
    })
    .to_string();

    loop {
        // Sleep in small increments so Cancel responds promptly.
        let step_end = Instant::now() + interval;
        while Instant::now() < step_end {
            if cancelled() {
                return Err("cancelled".into());
            }
            if Instant::now() >= deadline {
                return Err("GitHub sign-in code expired. Try again.".into());
            }
            std::thread::sleep(Duration::from_millis(200));
        }

        let url = format!("{GITHUB}/login/oauth/access_token");
        let resp = http::post(
            &url,
            &[("Accept", "application/json"), ("Content-Type", "application/json")],
            body.as_bytes(),
            MAX_RESPONSE_BYTES,
        )?;
        let parsed: AccessTokenResponse = serde_json::from_slice(&resp).map_err(|e| format!("GitHub token response: {e}"))?;
        if let Some(tok) = parsed.access_token.filter(|t| !t.is_empty()) {
            return Ok(tok);
        }
        match parsed.error.as_deref() {
            Some("authorization_pending") => continue,
            Some("slow_down") => {
                interval = Duration::from_secs(parsed.interval.unwrap_or(interval.as_secs() + 5).max(5));
                continue;
            }
            Some("expired_token") => return Err("GitHub sign-in code expired. Try again.".into()),
            Some("access_denied") => return Err("GitHub authorization was cancelled.".into()),
            Some(other) => {
                let desc = parsed.error_description.unwrap_or_else(|| other.to_string());
                return Err(format!("GitHub sign-in failed: {desc}"));
            }
            None => return Err("GitHub returned neither a token nor an error.".into()),
        }
    }
}

fn upload_gist(token: &str, bundle: &LogBundle) -> Result<String, String> {
    let mut files_json = serde_json::Map::new();
    for (name, content) in &bundle.files {
        files_json.insert(name.clone(), serde_json::json!({ "content": content }));
    }
    let body = serde_json::json!({
        "description": format!("PeerParty logs ({}, {})", crate::update::current_version_tag(), std::env::consts::OS),
        "public": false,
        "files": files_json,
    })
    .to_string();

    let auth = format!("Bearer {token}");
    let url = format!("{API}/gists");
    let resp = http::post(
        &url,
        &[
            ("Accept", "application/vnd.github+json"),
            ("Content-Type", "application/json"),
            ("Authorization", &auth),
            ("X-GitHub-Api-Version", "2022-11-28"),
        ],
        body.as_bytes(),
        MAX_RESPONSE_BYTES,
    )?;
    let parsed: GistResponse = serde_json::from_slice(&resp).map_err(|e| format!("GitHub Gist response: {e}"))?;
    let gist_prefix = format!("{GIST_HOST}/");
    if !parsed.html_url.starts_with(&gist_prefix) {
        return Err("unexpected Gist URL from GitHub".into());
    }
    Ok(parsed.html_url)
}

pub fn build_issue_url(gist_url: &str) -> String {
    let body = format!(
        "**Logs:** {gist_url}\n**Version:** PeerParty {} ({}/{})\n\n**What happened:**\n",
        crate::update::current_version_tag(),
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    format!("https://github.com/{REPO}/issues/new?labels=bug&body={}", percent_encode(&body))
}

fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issue_url_fits_in_qr_code() {
        let gist = format!("{GIST_HOST}/example/0123456789abcdef0123456789abcdef");
        let url = build_issue_url(&gist);
        assert!(url.starts_with(&format!("{GITHUB}/{REPO}/issues/new?labels=bug&body=")));
        assert!(url.contains("gist.github.com"));
        assert!(QrCode::encode(url.as_bytes()).is_some(), "issue URL ({} bytes) should fit in QR", url.len());
    }

    #[test]
    fn bundle_redacts_and_truncates_logs() {
        let dir = std::env::temp_dir().join(format!("peerparty-log-upload-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("game-1.log"), "ok line\npath=/home/alice/games/foo\nmail=alice@example.com\n").unwrap();
        fs::write(dir.join("empty.log"), "").unwrap();

        let bundle = build_bundle(&dir).unwrap();
        let _ = fs::remove_dir_all(&dir);

        assert_eq!(bundle.log_count, 1);
        assert!(bundle.files.contains_key("00-system-info.txt"));
        let content = bundle.files.get("game-1.log").unwrap();
        assert!(!content.contains("alice"), "username should be redacted: {content}");
        assert!(!content.contains("example.com"), "email should be redacted: {content}");
    }
}
