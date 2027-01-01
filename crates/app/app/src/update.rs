//! Update check and in-app updater from GitHub releases.
//!
//! On startup (and once a day while running, controlled by Settings > About, "Check for
//! updates", on to begin with) the launcher asks GitHub's API for the latest release on
//! the selected channel (Stable, Beta, or Nightly). When a newer release is found, an
//! update prompt appears in the launcher. Nothing installs by itself, and nothing
//! installs while a game runs through PeerParty.
//!
//! When the user chooses to update, PeerParty downloads the release's platform asset
//! (`peerparty.exe` on Windows, `PeerParty-Linux-SteamOS.AppImage` on Linux) directly over
//! HTTPS into a temporary staging file (using WinHTTP on Windows and `curl` on Linux,
//! never opening a web browser) and checks that it matches the release's magic header,
//! size, and SHA-256:
//!
//! - the SHA-256 GitHub publishes for the asset (the `digest` in the releases API, read
//!   over HTTPS), or, for a release without one,
//! - the one in a plain checksum file published beside it (`peerparty.exe.sha256`,
//!   `PeerParty-Linux-SteamOS.AppImage.sha256`, `peerparty-release.txt` or `SHA256SUMS`,
//!   core/src/release.rs), fetched from GitHub over HTTPS.
//!
//! A release with neither is announced but not installed from the window, which says so.
//! There is no signing key: the check is that the file is the one published in the
//! project's GitHub release.
//!
//! On install:
//! - Windows renames the running exe to `peerparty.exe.old`, copies the staged file into
//!   its place and starts it with `--updated`, putting the old one back if any step fails.
//! - Linux verifies the ELF AppImage, stages a copy beside the running AppImage (from
//!   `$APPIMAGE`, or `current_exe()` when unpacked), sets `0755`, atomically swaps it in,
//!   and starts the new binary with `--updated`, putting the old one back if any step fails.
//!
//! The new process deletes the `.old` file.
//!
//! A copy that came with another app's add-on (an `extension.yaml` beside it) is the
//! add-on's to update: the window only says that a newer PeerParty is out.

use peerparty_core::sync::Mutex;
use std::cmp::Ordering;
#[cfg(test)]
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::time::{Duration, Instant};

use peerparty_rt::t;
use peerparty_sys::release;

mod state;
use state::{
    ASSET, CHECK_GEN, CHECKSUM_FILES, DOWNLOAD_GEN, Expected, UpdateError, cancel_active_download,
    cancel_slot, state, verify,
};
pub use state::{Release, Status};

/// The project's repository on GitHub.
const REPO: &str = "MaximumFreak/PeerParty";
/// GitHub's API, kept apart from its paths: the release check would take the host
/// followed by `/repos` for a link to a repository named "repos".
const API: &str = "https://api.github.com";
/// Commit SHA embedded by `build.rs` (lowercase hex, or empty when built outside git).
const BUILD_SHA: &str = env!("PEERPARTY_BUILD_SHA");
/// Build channel embedded by `build.rs` (`"nightly"` for rolling nightly builds, else `""`).
const BUILD_CHANNEL: &str = env!("PEERPARTY_BUILD_CHANNEL");

/// True when this binary was built as a rolling Nightly release.
pub fn is_nightly_build() -> bool {
    BUILD_CHANNEL == "nightly"
}

/// Human-readable version for the running build: `nightly (<short-sha>)` on nightly
/// builds, or `CARGO_PKG_VERSION` (e.g. `1.5.4`) otherwise.
pub fn current_version() -> String {
    format_current_version(BUILD_CHANNEL, BUILD_SHA, env!("CARGO_PKG_VERSION"))
}

/// Prefixed version tag for badges and bug reports: `nightly (<short-sha>)` on nightly
/// builds, or `v<CARGO_PKG_VERSION>` (e.g. `v1.5.4`) otherwise.
pub fn current_version_tag() -> String {
    format_current_version_tag(BUILD_CHANNEL, BUILD_SHA, env!("CARGO_PKG_VERSION"))
}

fn format_current_version(channel: &str, sha: &str, pkg_ver: &str) -> String {
    if channel == "nightly" {
        if sha.len() >= 7 {
            format!("nightly ({})", &sha[..7])
        } else {
            "nightly".to_string()
        }
    } else {
        pkg_ver.to_string()
    }
}

fn format_current_version_tag(channel: &str, sha: &str, pkg_ver: &str) -> String {
    if channel == "nightly" {
        format_current_version(channel, sha, pkg_ver)
    } else {
        format!("v{pkg_ver}")
    }
}

/// How often the window re-checks GitHub while staying open.
pub const EVERY: Duration = Duration::from_secs(24 * 3600);
/// Upper bound on a release binary download when GitHub doesn't report a size.
const MAX_DOWNLOAD_BYTES: u64 = 256 * 1024 * 1024;
/// Whether this platform's release asset can be downloaded and installed in-app.
const INSTALLS_HERE: bool = cfg!(any(windows, target_os = "linux"));

pub use peerparty_rt::UpdateChannel as Channel;

/// The releases page, with each release's notes.
pub fn releases_page() -> String {
    format!("https://github.com/{REPO}/releases")
}

fn channel_url(channel: Channel) -> String {
    match channel {
        Channel::Stable => format!("{API}/repos/{REPO}/releases/latest"),
        Channel::Beta => format!("{API}/repos/{REPO}/releases?per_page=20"),
        Channel::Nightly => format!("{API}/repos/{REPO}/releases/tags/nightly"),
    }
}

/// The last check's result, or `None` before any.
pub fn status() -> Option<Status> {
    state().lock().clone()
}

fn set_if_check_active(gen_id: u64, s: Status) -> bool {
    let mut guard = state().lock();
    if CHECK_GEN.load(AtomicOrdering::SeqCst) != gen_id
        || matches!(
            *guard,
            Some(Status::Downloading(..) | Status::Ready(..) | Status::Restarting)
        )
    {
        return false;
    }
    *guard = Some(s);
    true
}

fn set_if_download_active(gen_id: u64, cancel_flag: &AtomicBool, s: Status) -> bool {
    let mut guard = state().lock();
    if DOWNLOAD_GEN.load(AtomicOrdering::SeqCst) != gen_id
        || cancel_flag.load(AtomicOrdering::Relaxed)
    {
        return false;
    }
    *guard = Some(s);
    true
}

/// Clears any cached check result and invalidates any in-flight check or download (used when switching channels).
/// Leaves [`Status::Restarting`] untouched while an install swap is in progress.
pub fn reset() {
    cancel_active_download();
    let prev = {
        let mut guard = state().lock();
        if matches!(*guard, Some(Status::Restarting)) {
            return;
        }
        CHECK_GEN.fetch_add(1, AtomicOrdering::SeqCst);
        DOWNLOAD_GEN.fetch_add(1, AtomicOrdering::SeqCst);
        guard.take()
    };
    if let Some(Status::Ready(_, path)) = prev {
        let _ = std::fs::remove_file(path);
    }
}

/// Whether an update is under way (a check, download, ready install, or restart).
pub fn busy() -> bool {
    matches!(
        status(),
        Some(Status::Checking | Status::Downloading(..) | Status::Ready(..) | Status::Restarting)
    )
}

/// A newer release found by the last check.
pub fn available() -> Option<Release> {
    match status() {
        Some(Status::Available(r) | Status::Downloading(r, ..) | Status::Ready(r, _)) => Some(r),
        _ => None,
    }
}

/// This copy came with another app's add-on, which updates it.
pub fn in_addon() -> bool {
    std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(|d| d.join("extension.yaml").is_file()))
        .unwrap_or(false)
}

pub fn now_secs() -> u64 {
    peerparty_rt::os::now_unix_secs()
}

/// Asks GitHub on its own thread; `wake` runs when the answer is in [`status`].
pub fn check_in_background(channel: Channel, wake: impl Fn() + Send + 'static) {
    let gen_id = {
        let mut guard = state().lock();
        if matches!(
            *guard,
            Some(
                Status::Checking | Status::Downloading(..) | Status::Ready(..) | Status::Restarting
            )
        ) {
            return;
        }
        let gen_id = CHECK_GEN.fetch_add(1, AtomicOrdering::SeqCst) + 1;
        *guard = Some(Status::Checking);
        gen_id
    };
    let wake = Arc::new(Mutex::new(wake));
    let wake_thread = Arc::clone(&wake);
    if let Err(e) = std::thread::Builder::new()
        .name("peerparty-update-check".into())
        .spawn(move || {
            let next = match latest(channel) {
                Ok(Some(r)) => Status::Available(r),
                Ok(None) => Status::UpToDate,
                Err(e) => Status::Failed(t!("update.failed", why = e)),
            };
            if set_if_check_active(gen_id, next) {
                (wake_thread.lock())();
            }
        })
        && set_if_check_active(gen_id, Status::Failed(t!("update.failed", why = e)))
    {
        (wake.lock())();
    }
}

fn latest(channel: Channel) -> Result<Option<Release>, UpdateError> {
    let body = crate::backend::http::get(
        &channel_url(channel),
        "application/vnd.github+json",
        1 << 20,
    )
    .map_err(|e| UpdateError(t!("update.err_reach", error = e)))?;
    let json: serde_json::Value = serde_json::from_slice(&body)
        .map_err(|_| UpdateError(t!("update.err_answer").to_string()))?;
    let (mut r, sums) = match channel {
        Channel::Stable => parse(&json, false),
        Channel::Beta => pick_beta(&json),
        Channel::Nightly => parse(&json, true),
    }
    .ok_or_else(|| UpdateError(t!("update.err_no_release").to_string()))?;

    let is_new = match channel {
        Channel::Stable | Channel::Beta => newer(&r.version, env!("CARGO_PKG_VERSION")),
        Channel::Nightly => nightly_is_newer(r.commit.as_deref(), BUILD_SHA, r.expected.as_ref()),
    };
    if !is_new {
        return Ok(None);
    }
    if !INSTALLS_HERE {
        return Ok(Some(for_platform(r, false)));
    }
    if r.expected.is_some() {
        return Ok(Some(r));
    }
    // No digest from GitHub: a newer release's plain checksum file, if it has one (a small
    // text file, never a program).
    if let Some((url, size)) = sums {
        match crate::backend::http::get(&url, "application/octet-stream", 64 * 1024) {
            Err(e) => r.why = Some(t!("update.err_sum_fetch", error = e)),
            Ok(text) => match release::read_checksum(&String::from_utf8_lossy(&text), ASSET) {
                Some((sha256, listed)) if listed.is_none_or(|l| size.is_none_or(|s| s == l)) => {
                    r.expected = Some(Expected {
                        sha256,
                        size: size.or(listed),
                    });
                }
                _ => r.why = Some(t!("update.err_sum_bad").to_string()),
            },
        }
    }
    Ok(Some(r))
}

type ParsedRelease = (Release, Option<(String, Option<u64>)>);

/// Picks the highest non-draft SemVer release (including prereleases, excluding `nightly`)
/// from GitHub's `/releases` list.
fn pick_beta(v: &serde_json::Value) -> Option<ParsedRelease> {
    let arr = v.as_array()?;
    let mut best: Option<ParsedRelease> = None;
    for item in arr {
        if item["draft"].as_bool().unwrap_or(false) {
            continue;
        }
        let tag = item["tag_name"].as_str().unwrap_or("");
        if tag.eq_ignore_ascii_case("nightly") || !looks_semver(tag) {
            continue;
        }
        let Some(candidate) = parse(item, false) else {
            continue;
        };
        let replace = match &best {
            None => true,
            Some((cur, _)) => newer(&candidate.0.version, &cur.version),
        };
        if replace {
            best = Some(candidate);
        }
    }
    best
}

fn looks_semver(tag: &str) -> bool {
    let s = tag.trim_start_matches('v');
    let core = s.split(['-', '+']).next().unwrap_or("");
    let mut parts = core.split('.');
    parts
        .next()
        .is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        && parts
            .next()
            .is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

fn extract_commit(v: &serde_json::Value) -> Option<String> {
    let is_sha =
        |s: &str| s.len() >= 7 && s.len() <= 40 && s.bytes().all(|b| b.is_ascii_hexdigit());
    if let Some(t) = v["target_commitish"].as_str().map(str::trim)
        && is_sha(t)
    {
        return Some(t.to_ascii_lowercase());
    }
    if let Some(body) = v["body"].as_str() {
        for line in body.lines() {
            if let Some(rest) = line.trim().strip_prefix("Commit:") {
                let tok = rest
                    .trim()
                    .trim_matches('`')
                    .split_whitespace()
                    .next()
                    .unwrap_or("");
                if is_sha(tok) {
                    return Some(tok.to_ascii_lowercase());
                }
            }
        }
    }
    if let Some(name) = v["name"].as_str()
        && let Some(start) = name.rfind('(')
        && let Some(end) = name[start + 1..].find(')')
    {
        let tok = name[start + 1..start + 1 + end].trim();
        if is_sha(tok) {
            return Some(tok.to_ascii_lowercase());
        }
    }
    None
}

fn shas_match(a: &str, b: &str) -> bool {
    let (a, b) = (a.trim(), b.trim());
    if a.len() < 7 || b.len() < 7 {
        return false;
    }
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    long.get(..short.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(short))
}

fn nightly_is_newer(
    release_sha: Option<&str>,
    build_sha: &str,
    expected: Option<&Expected>,
) -> bool {
    if let Some(rel) = release_sha
        && !build_sha.is_empty()
    {
        return !shas_match(rel, build_sha);
    }
    // Fallback when built outside git (no BUILD_SHA): compare the installed binary's
    // SHA-256 against the nightly asset's digest so we don't re-offer the exact same build.
    if let Some(exp) = expected {
        #[cfg(target_os = "linux")]
        let target = install::linux_install_target()
            .ok()
            .or_else(|| std::env::current_exe().ok());
        #[cfg(not(target_os = "linux"))]
        let target = std::env::current_exe().ok();
        if let Some(exe) = target
            && let Ok((sha, _)) = release::sha256_file(&exe)
            && sha == exp.sha256
        {
            return false;
        }
    }
    true
}

/// The release in GitHub's answer, and when GitHub has no digest for the asset, the
/// address of a checksum file published beside it and the asset's size.
fn parse(v: &serde_json::Value, is_nightly: bool) -> Option<ParsedRelease> {
    let raw_tag = v["tag_name"].as_str()?;
    let commit = if is_nightly { extract_commit(v) } else { None };
    let version = if is_nightly {
        match commit.as_deref() {
            Some(c) => format!("nightly ({})", &c[..c.len().min(7)]),
            None => "nightly".to_string(),
        }
    } else {
        raw_tag.trim_start_matches('v').to_string()
    };
    // Downloads and release pages come from this project's GitHub repository only.
    let repo_prefix = format!("https://github.com/{REPO}/");
    let ok = |u: &str| {
        u.get(..repo_prefix.len())
            .is_some_and(|p| p.eq_ignore_ascii_case(&repo_prefix))
    };
    let page = v["html_url"]
        .as_str()
        .filter(|u| ok(u))
        .map(str::to_string)
        .unwrap_or_else(releases_page);
    let assets = v["assets"].as_array()?;
    let named = |name: &str| {
        assets.iter().find(|a| {
            a["name"]
                .as_str()
                .is_some_and(|n| n.eq_ignore_ascii_case(name))
        })
    };
    let asset = named(ASSET)?;
    let url = asset["browser_download_url"].as_str()?.to_string();
    let size = asset["size"].as_u64().filter(|&s| s > 0);
    let digest = asset["digest"]
        .as_str()
        .and_then(|d| d.strip_prefix("sha256:"))
        .and_then(peerparty_core::unhex::<32>);
    let sums = CHECKSUM_FILES
        .iter()
        .find_map(|n| named(n))
        .and_then(|a| a["browser_download_url"].as_str())
        .map(str::to_string);
    if !ok(&url) || sums.as_deref().is_some_and(|m| !ok(m)) {
        return None;
    }
    let expected = digest.map(|sha256| Expected { sha256, size });
    let sums = if expected.is_none() {
        sums.map(|u| (u, size))
    } else {
        None
    };
    Some((
        Release {
            version,
            page,
            url,
            expected,
            why: None,
            commit,
        },
        sums,
    ))
}

/// The release as this platform can take it: on unsupported OSes (`installs_here` false)
/// it is announced with its page and why it isn't installed from the window, never downloaded.
fn for_platform(mut r: Release, installs_here: bool) -> Release {
    if !installs_here {
        r.expected = None;
        r.why = Some(t!("update.err_platform").to_string());
    }
    r
}

fn semver_key(v: &str) -> (Vec<u32>, Option<String>) {
    let no_build = v.trim_start_matches('v').split('+').next().unwrap_or("");
    let (core, pre) = match no_build.split_once('-') {
        Some((c, p)) => (c, Some(p.to_ascii_lowercase())),
        None => (no_build, None),
    };
    let nums = core.split('.').map(|p| p.parse().unwrap_or(0)).collect();
    (nums, pre)
}

fn cmp_prerelease(a: &str, b: &str) -> Ordering {
    for (pa, pb) in a.split('.').zip(b.split('.')) {
        let ord = match (pa.parse::<u64>(), pb.parse::<u64>()) {
            (Ok(na), Ok(nb)) => na.cmp(&nb),
            (Ok(_), Err(_)) => Ordering::Less,
            (Err(_), Ok(_)) => Ordering::Greater,
            (Err(_), Err(_)) => pa.cmp(pb),
        };
        if ord != Ordering::Equal {
            return ord;
        }
    }
    a.split('.').count().cmp(&b.split('.').count())
}

/// Whether SemVer version `a` is newer than `b` ("0.1.10" > "0.1.9", "1.6.0" > "1.6.0-beta.2" > "1.6.0-beta.1").
pub fn newer(a: &str, b: &str) -> bool {
    let (na, pa) = semver_key(a);
    let (nb, pb) = semver_key(b);
    let len = na.len().max(nb.len());
    for i in 0..len {
        let va = na.get(i).copied().unwrap_or(0);
        let vb = nb.get(i).copied().unwrap_or(0);
        if va != vb {
            return va > vb;
        }
    }
    match (pa.as_deref(), pb.as_deref()) {
        (None, Some(_)) => true,
        (Some(_), None) | (None, None) => false,
        (Some(sa), Some(sb)) => cmp_prerelease(sa, sb) == Ordering::Greater,
    }
}

/// Records a failed update status message so the UI can surface it instead of silently
/// ignoring an unresolvable action. Leaves an active download, ready install, or restart
/// untouched so a stale UI action cannot clobber in-flight progress.
pub fn report_failed(reason: String) {
    let mut guard = state().lock();
    if matches!(
        *guard,
        Some(Status::Downloading(..) | Status::Ready(..) | Status::Restarting)
    ) {
        return;
    }
    *guard = Some(Status::Failed(reason));
}

/// Downloads `r` directly over HTTPS into a temporary staging file, reports progress via
/// [`status`], verifies its magic header, size, and SHA-256, and moves to [`Status::Ready`].
pub fn download(r: Release, wake: impl Fn() + Send + 'static) {
    if !r.installable() {
        return;
    }
    let expected_size = r.expected.as_ref().and_then(|e| e.size);
    let gen_id = {
        let mut guard = state().lock();
        if matches!(
            *guard,
            Some(Status::Downloading(..) | Status::Ready(..) | Status::Restarting)
        ) {
            return;
        }
        CHECK_GEN.fetch_add(1, AtomicOrdering::SeqCst);
        let gen_id = DOWNLOAD_GEN.fetch_add(1, AtomicOrdering::SeqCst) + 1;
        *guard = Some(Status::Downloading(r.clone(), 0, expected_size));
        gen_id
    };
    let cancel_flag = Arc::new(AtomicBool::new(false));
    {
        let mut slot = cancel_slot().lock();
        if DOWNLOAD_GEN.load(AtomicOrdering::SeqCst) != gen_id {
            return;
        }
        if let Some(prev) = slot.replace(Arc::clone(&cancel_flag)) {
            prev.store(true, AtomicOrdering::SeqCst);
        }
    }
    let cancel_flag_thread = Arc::clone(&cancel_flag);
    let wake = Arc::new(Mutex::new(wake));
    let wake_thread = Arc::clone(&wake);
    if let Err(e) = std::thread::Builder::new()
        .name("peerparty-update-dl".into())
        .spawn(move || {
            let staging_dir = crate::platform::data_dir();
            let _ = std::fs::create_dir_all(&staging_dir);
            let staging = staging_dir.join(format!(
                "peerparty-update-{}-{gen_id}.tmp",
                std::process::id()
            ));
            let _ = std::fs::remove_file(&staging);
            let max_bytes = expected_size
                .map(|s| s.saturating_add(1024 * 1024))
                .unwrap_or(MAX_DOWNLOAD_BYTES);
            let mut last_update = Instant::now();
            let mut on_progress = |downloaded: u64, http_total: Option<u64>| {
                if last_update.elapsed() >= Duration::from_millis(80) {
                    last_update = Instant::now();
                    if set_if_download_active(
                        gen_id,
                        &cancel_flag_thread,
                        Status::Downloading(r.clone(), downloaded, http_total.or(expected_size)),
                    ) {
                        (wake_thread.lock())();
                    }
                }
            };
            let dl = crate::backend::http::download_to_file(
                &r.url,
                &staging,
                max_bytes,
                &mut on_progress,
                &cancel_flag_thread,
            );
            match dl {
                Err(e) => {
                    let _ = std::fs::remove_file(&staging);
                    if set_if_download_active(
                        gen_id,
                        &cancel_flag_thread,
                        Status::Failed(t!("update.download_failed", why = e)),
                    ) {
                        (wake_thread.lock())();
                    }
                }
                Ok(_) => match verify(&r, &staging) {
                    Ok(()) => {
                        if set_if_download_active(
                            gen_id,
                            &cancel_flag_thread,
                            Status::Ready(r, staging.clone()),
                        ) {
                            (wake_thread.lock())();
                        } else {
                            let _ = std::fs::remove_file(&staging);
                        }
                    }
                    Err(e) => {
                        let _ = std::fs::remove_file(&staging);
                        if set_if_download_active(
                            gen_id,
                            &cancel_flag_thread,
                            Status::Failed(t!("update.download_failed", why = e)),
                        ) {
                            (wake_thread.lock())();
                        }
                    }
                },
            }
        })
        && set_if_download_active(
            gen_id,
            &cancel_flag,
            Status::Failed(t!("update.download_failed", why = e)),
        )
    {
        (wake.lock())();
    }
}

mod install;
pub use install::{cancel, clean_up, install};
#[cfg(test)]
use install::{clean_up_staging_in, old_path, staging_pid};
#[cfg(all(test, target_os = "linux"))]
use install::{copy_target_no_follow, remove_old_file};

#[cfg(test)]
mod tests;
