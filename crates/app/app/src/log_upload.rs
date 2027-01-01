//! One-click GitHub log upload using OAuth Device Flow.
//!
//! No server or embedded secret is needed: Device Flow uses only the public OAuth App
//! `client_id` (`gist` scope), the user approves on their phone (via QR code) or desktop
//! browser, and PeerParty uploads the most recent redacted logs as a secret GitHub Gist
//! under the user's account. The `gist`-only token is saved locally (DPAPI-encrypted on
//! Windows, `0600` file in PeerParty's data folder on Linux/SteamOS) so subsequent uploads
//! are one tap without re-entering a code, with a Sign out option and automatic 401/403
//! fallback to Device Flow if revoked. A pre-filled bug-report link (and QR code) is then
//! shown with the Gist URL already embedded.

use peerparty_core::sync::Mutex;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::backend::http;
use peerparty_sys::qr::QrCode;

mod bundle;
mod token;

pub use bundle::LogUploadError;
use bundle::{LogBundle, build_bundle, collect_log_paths};
pub use token::{forget_saved_token, has_saved_token};
use token::{is_auth_error, is_forbidden_error, load_saved_token, save_token, token_path};
#[cfg(test)]
use token::{load_token_from, save_token_to};

/// Public GitHub OAuth App Client ID (Device Flow enabled, no client secret used).
const DEFAULT_CLIENT_ID: &str = "Ov23li5MZrq3DIhsVC9O";
const REPO: &str = "MaximumFreak/PeerParty";
// Kept apart from their paths (as in update.rs) so the link check doesn't mistake
// `/login/device` or `/gists` for a repository link.
const GITHUB: &str = "https://github.com";
const API: &str = "https://api.github.com";
const GIST_HOST: &str = "https://gist.github.com";

const MAX_RESPONSE_BYTES: usize = 128 * 1024;
// GitHub's POST /gists response echoes every uploaded file's JSON-escaped content.
const MAX_GIST_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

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
static UPLOAD_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

struct UploadGuard;

impl UploadGuard {
    fn try_acquire() -> Option<Self> {
        UPLOAD_IN_FLIGHT
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self)
    }
}

impl Drop for UploadGuard {
    fn drop(&mut self) {
        UPLOAD_IN_FLIGHT.store(false, Ordering::Release);
    }
}

fn state() -> &'static Mutex<Option<Status>> {
    STATE.get_or_init(|| Mutex::new(None))
}

fn set_status(generation: u64, next: Status, wake: &(dyn Fn() + Send + Sync)) -> bool {
    {
        let mut guard = state().lock();
        if GEN.load(Ordering::Acquire) != generation {
            return false;
        }
        *guard = Some(next);
    }
    wake();
    true
}

pub fn status() -> Option<Status> {
    state().lock().clone()
}

pub fn cancel() {
    let mut guard = state().lock();
    GEN.fetch_add(1, Ordering::AcqRel);
    *guard = None;
}

pub fn client_id() -> String {
    std::env::var(peerparty_protocol::env::GITHUB_CLIENT_ID)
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
    let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(wake);
    let generation = {
        let mut guard = state().lock();
        if matches!(*guard, Some(Status::Uploading { .. }))
            || UPLOAD_IN_FLIGHT.load(Ordering::Acquire)
        {
            return;
        }
        let gen_id = GEN.fetch_add(1, Ordering::AcqRel) + 1;
        *guard = Some(Status::RequestingCode);
        gen_id
    };
    wake();
    let wake_thread = Arc::clone(&wake);
    if let Err(e) = std::thread::Builder::new()
        .name("peerparty-log-upload".into())
        .spawn(move || {
            if let Err(e) = run_flow(generation, &crate::platform::logs_dir(), &*wake_thread) {
                set_status(generation, Status::Failed(e.0), &*wake_thread);
            }
        })
    {
        set_status(
            generation,
            Status::Failed(format!("could not start log upload thread: {e}")),
            &*wake,
        );
    }
}

enum SavedUpload {
    Done(String),
    NeedAuth,
}

fn try_upload_with_saved(saved: &str, bundle: &LogBundle) -> Result<SavedUpload, LogUploadError> {
    match upload_gist(saved, bundle) {
        Ok(url) => Ok(SavedUpload::Done(url)),
        Err(e) if is_auth_error(&e.0) => {
            crate::launch::shell_note(&format!(
                "log-upload: saved GitHub token rejected ({e}); clearing saved token"
            ));
            let _ = fs::remove_file(token_path());
            Ok(SavedUpload::NeedAuth)
        }
        Err(e) if is_forbidden_error(&e.0) => {
            crate::launch::shell_note(&format!(
                "log-upload: GitHub returned 403 ({e}); keeping saved token"
            ));
            Err(LogUploadError(
                "GitHub returned HTTP 403 (rate limit or permission error). Your sign-in was kept — wait a moment and try again, or sign out and reconnect if it persists.".into(),
            ))
        }
        Err(e) => Err(e),
    }
}

/// Synchronous CLI flow (`peerparty --upload-logs`), rendering QR codes in the terminal.
pub fn run_cli() -> Result<u32, LogUploadError> {
    let log_dir = crate::platform::logs_dir();
    let bundle = build_bundle(&log_dir)?;
    let file_count = bundle.log_count;
    eprintln!(
        "peerparty: bundled {file_count} redacted log file(s) from {}",
        log_dir.display()
    );

    let gist_url = if let Some(saved) = load_saved_token() {
        eprintln!("Uploading secret Gist using saved GitHub sign-in...");
        match try_upload_with_saved(&saved, &bundle)? {
            SavedUpload::Done(url) => Some(url),
            SavedUpload::NeedAuth => {
                eprintln!(
                    "Saved GitHub sign-in expired or was revoked; starting a fresh sign-in..."
                );
                None
            }
        }
    } else {
        None
    };

    let gist_url = match gist_url {
        Some(url) => url,
        None => {
            let device = request_device_code(&client_id())?;
            eprintln!();
            if let Some(qr) = QrCode::encode(device.verification_uri.as_bytes()) {
                eprint!("{}", qr.to_terminal());
            }
            eprintln!("Open: {}", device.verification_uri);
            eprintln!("Code: {}", device.user_code);
            eprintln!("Waiting for GitHub authorization...");

            let token = poll_for_token(&client_id(), &device, || false)?;
            save_token(&token);
            eprintln!("Uploading secret Gist...");
            upload_gist(&token, &bundle)?
        }
    };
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

fn run_flow(
    generation: u64,
    log_dir: &Path,
    wake: &(dyn Fn() + Send + Sync),
) -> Result<(), LogUploadError> {
    let bundle = build_bundle(log_dir)?;
    let file_count = bundle.log_count;
    let cid = client_id();

    if let Some(saved) = load_saved_token() {
        if !set_status(generation, Status::Uploading { file_count }, wake) {
            return Ok(());
        }
        match try_upload_with_saved(&saved, &bundle)? {
            SavedUpload::Done(gist_url) => {
                let issue_url = build_issue_url(&gist_url);
                set_status(
                    generation,
                    Status::Done {
                        gist_url,
                        issue_url,
                        file_count,
                    },
                    wake,
                );
                return Ok(());
            }
            SavedUpload::NeedAuth => {
                if !set_status(generation, Status::RequestingCode, wake) {
                    return Ok(());
                }
            }
        }
    }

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
    save_token(&token);
    if !set_status(generation, Status::Uploading { file_count }, wake) {
        return Ok(());
    }

    let gist_url = upload_gist(&token, &bundle)?;
    if GEN.load(Ordering::Acquire) != generation {
        return Ok(());
    }
    let issue_url = build_issue_url(&gist_url);
    set_status(
        generation,
        Status::Done {
            gist_url,
            issue_url,
            file_count,
        },
        wake,
    );
    Ok(())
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

fn request_device_code(cid: &str) -> Result<DeviceCodeResponse, LogUploadError> {
    let body = serde_json::json!({
        "client_id": cid,
        "scope": "gist",
    })
    .to_string();
    let url = format!("{GITHUB}/login/device/code");
    let resp = http::post(
        &url,
        &[
            ("Accept", "application/json"),
            ("Content-Type", "application/json"),
        ],
        body.as_bytes(),
        MAX_RESPONSE_BYTES,
    )?;
    let parsed: DeviceCodeResponse = serde_json::from_slice(&resp)
        .map_err(|e| LogUploadError(format!("GitHub device code response: {e}")))?;
    let gh_prefix = format!("{GITHUB}/");
    if !parsed.verification_uri.starts_with(&gh_prefix) {
        return Err(LogUploadError(
            "unexpected verification URL from GitHub".into(),
        ));
    }
    if parsed.device_code.is_empty() || parsed.user_code.is_empty() {
        return Err(LogUploadError(
            "GitHub returned an empty device code".into(),
        ));
    }
    Ok(parsed)
}

fn poll_for_token(
    cid: &str,
    device: &DeviceCodeResponse,
    cancelled: impl Fn() -> bool,
) -> Result<String, LogUploadError> {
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
                return Err(LogUploadError("cancelled".into()));
            }
            if Instant::now() >= deadline {
                return Err(LogUploadError(
                    "GitHub sign-in code expired. Try again.".into(),
                ));
            }
            std::thread::sleep(Duration::from_millis(200));
        }

        let url = format!("{GITHUB}/login/oauth/access_token");
        let resp = http::post(
            &url,
            &[
                ("Accept", "application/json"),
                ("Content-Type", "application/json"),
            ],
            body.as_bytes(),
            MAX_RESPONSE_BYTES,
        )?;
        let parsed: AccessTokenResponse = serde_json::from_slice(&resp)
            .map_err(|e| LogUploadError(format!("GitHub token response: {e}")))?;
        if let Some(tok) = parsed.access_token.filter(|t| !t.is_empty()) {
            return Ok(tok);
        }
        match parsed.error.as_deref() {
            Some("authorization_pending") => continue,
            Some("slow_down") => {
                interval =
                    Duration::from_secs(parsed.interval.unwrap_or(interval.as_secs() + 5).max(5));
                continue;
            }
            Some("expired_token") => {
                return Err(LogUploadError(
                    "GitHub sign-in code expired. Try again.".into(),
                ));
            }
            Some("access_denied") => {
                return Err(LogUploadError("GitHub authorization was cancelled.".into()));
            }
            Some(other) => {
                let desc = parsed
                    .error_description
                    .unwrap_or_else(|| other.to_string());
                return Err(LogUploadError(format!("GitHub sign-in failed: {desc}")));
            }
            None => {
                return Err(LogUploadError(
                    "GitHub returned neither a token nor an error.".into(),
                ));
            }
        }
    }
}

fn upload_gist(token: &str, bundle: &LogBundle) -> Result<String, LogUploadError> {
    let _in_flight = UploadGuard::try_acquire()
        .ok_or_else(|| LogUploadError("A log upload is already in progress.".into()))?;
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
        MAX_GIST_RESPONSE_BYTES,
    )?;
    let parsed: GistResponse = serde_json::from_slice(&resp)
        .map_err(|e| LogUploadError(format!("GitHub Gist response: {e}")))?;
    let gist_prefix = format!("{GIST_HOST}/");
    if !parsed.html_url.starts_with(&gist_prefix) {
        return Err(LogUploadError("unexpected Gist URL from GitHub".into()));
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
    format!(
        "https://github.com/{REPO}/issues/new?labels=bug&body={}",
        percent_encode(&body)
    )
}

fn percent_encode(s: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(s.len() * 2);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push('%');
                if let Some(&hi) = HEX.get((b >> 4) as usize) {
                    out.push(hi as char);
                }
                if let Some(&lo) = HEX.get((b & 0x0f) as usize) {
                    out.push(lo as char);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests;
