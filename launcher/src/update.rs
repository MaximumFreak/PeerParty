//! Update check and update from the GitHub releases.
//!
//! Once a day (Settings > About, "Check for updates", on to begin with) the launcher
//! window asks GitHub's API for the latest release on the selected channel (Stable,
//! Beta, or Nightly). A newer one is announced in the window. Nothing installs by
//! itself, and nothing installs while a game runs through PeerParty.
//!
//! PeerParty never downloads a program itself: an app that fetches an exe and starts it
//! is what antivirus heuristics call a downloader. "Download" opens the release's
//! platform asset (`peerparty.exe` on Windows, `peerparty-linux-x86_64.tar.gz` on Linux)
//! in the browser, which scans and saves it like any download. The window then finds it
//! in the Downloads folder (or is shown where it was saved) and checks it matches the
//! release's size and SHA-256:
//!
//! - the SHA-256 GitHub publishes for the asset (the `digest` in the releases API, read
//!   over HTTPS), or, for a release without one,
//! - the one in a plain checksum file published beside it (`peerparty.exe.sha256`,
//!   `peerparty-linux-x86_64.tar.gz.sha256`, `peerparty-release.txt` or `SHA256SUMS`,
//!   core/src/release.rs), fetched from GitHub over HTTPS.
//!
//! A release with neither is announced but not installed from the window, which says so.
//! There is no signing key: the check is that the file is the one published in the
//! project's GitHub release.
//!
//! On "Install and restart":
//! - Windows renames the running exe to `peerparty.exe.old`, copies the new one into its
//!   place and starts it with `--updated`, putting the old one back if any step fails.
//! - Linux extracts the verified `.tar.gz` into a staging folder beside the running
//!   binary, checks the ELF magic (and optional sibling `peerparty.exe` for Proton),
//!   atomically swaps them in, sets `0755`, and starts the new binary with `--updated`.
//! The new process deletes the `.old` file.
//!
//! A copy that came with another app's add-on (an `extension.yaml` beside it) is the
//! add-on's to update: the window only says that a newer PeerParty is out.

use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::{release, t};

/// The project's repository on GitHub.
const REPO: &str = "MaximumFreak/PeerParty";
/// GitHub's API, kept apart from its paths: the release check would take the host
/// followed by `/repos` for a link to a repository named "repos".
const API: &str = "https://api.github.com";
/// Commit SHA embedded by `build.rs` (lowercase hex, or empty when built outside git).
const BUILD_SHA: &str = env!("PEERPARTY_BUILD_SHA");

/// The release asset that is PeerParty on this platform.
#[cfg(windows)]
const ASSET: &str = "peerparty.exe";
#[cfg(target_os = "linux")]
const ASSET: &str = "peerparty-linux-x86_64.tar.gz";
#[cfg(not(any(windows, target_os = "linux")))]
const ASSET: &str = "peerparty.exe";

/// Plain checksum files a release may carry beside the asset, for when GitHub has no
/// digest for it; the first one present is used.
#[cfg(windows)]
const CHECKSUM_FILES: &[&str] = &["peerparty.exe.sha256", "peerparty-release.txt", "SHA256SUMS", "SHA256SUMS.txt"];
#[cfg(target_os = "linux")]
const CHECKSUM_FILES: &[&str] = &["peerparty-linux-x86_64.tar.gz.sha256", "SHA256SUMS", "SHA256SUMS.txt"];
#[cfg(not(any(windows, target_os = "linux")))]
const CHECKSUM_FILES: &[&str] = &["peerparty.exe.sha256", "peerparty-release.txt", "SHA256SUMS", "SHA256SUMS.txt"];

/// How often the window asks GitHub.
pub const EVERY: Duration = Duration::from_secs(24 * 3600);
/// How long to watch the Downloads folder after "Download".
const WATCH_FOR: Duration = Duration::from_secs(30 * 60);
/// Whether this platform's release asset can be downloaded and installed in-app.
const INSTALLS_HERE: bool = cfg!(any(windows, target_os = "linux"));

/// Which GitHub release track to follow.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    #[default]
    Stable,
    Beta,
    Nightly,
}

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

/// What the download must be.
#[derive(Clone, Debug, PartialEq)]
struct Expected {
    sha256: [u8; 32],
    /// GitHub's size for the asset, when it gave one.
    size: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    /// Without the leading `v` (or `nightly (abc1234)` for nightly builds).
    pub version: String,
    /// The release's page, with its notes.
    pub page: String,
    url: String,
    /// `None`: it can't be checked, so it isn't installed from here; `why` says why
    /// (no `why`: the release publishes no SHA-256 for the asset).
    expected: Option<Expected>,
    /// Already in the player's language.
    pub why: Option<String>,
    /// Full or short lowercase commit SHA for Nightly releases.
    commit: Option<String>,
}

impl Release {
    /// Whether the window can download, check and install it.
    pub fn installable(&self) -> bool {
        self.expected.is_some()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Checking,
    UpToDate,
    Available(Release),
    /// The browser is downloading it; watching the Downloads folder.
    Waiting(Release),
    /// Downloaded and checked, ready to install.
    Ready(Release, PathBuf),
    /// The new binary is in place and starting; this window is closing.
    Restarting,
    /// What went wrong, in the player's language.
    Failed(String),
}

static CHECK_GEN: AtomicU64 = AtomicU64::new(0);

fn state() -> &'static Mutex<Option<Status>> {
    static S: OnceLock<Mutex<Option<Status>>> = OnceLock::new();
    S.get_or_init(Default::default)
}

/// The last check's result, or `None` before any.
pub fn status() -> Option<Status> {
    state().lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn set(s: Status) {
    *state().lock().unwrap_or_else(|e| e.into_inner()) = Some(s);
}

/// Clears any cached check result and invalidates any in-flight check (used when switching channels).
pub fn reset() {
    CHECK_GEN.fetch_add(1, AtomicOrdering::SeqCst);
    *state().lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Whether an update is under way (a check, or between "Download" and the restart).
pub fn busy() -> bool {
    matches!(status(), Some(Status::Checking | Status::Waiting(_) | Status::Ready(..) | Status::Restarting))
}

/// A newer release found by the last check.
pub fn available() -> Option<Release> {
    match status() {
        Some(Status::Available(r) | Status::Waiting(r) | Status::Ready(r, _)) => Some(r),
        _ => None,
    }
}

/// This copy came with another app's add-on, which updates it.
pub fn in_addon() -> bool {
    std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("extension.yaml").is_file())).unwrap_or(false)
}

pub fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// A newer release, for the window's preview pictures.
#[cfg(test)]
pub fn preview() {
    let expected = Some(Expected { sha256: [0; 32], size: Some(1) });
    set(Status::Available(Release {
        version: "0.2.0".into(),
        page: releases_page(),
        url: String::new(),
        expected,
        why: None,
        commit: None,
    }));
}

/// Asks GitHub on its own thread; `wake` runs when the answer is in [`status`].
pub fn check_in_background(channel: Channel, wake: impl Fn() + Send + 'static) {
    if busy() {
        return;
    }
    let gen_id = CHECK_GEN.fetch_add(1, AtomicOrdering::SeqCst) + 1;
    set(Status::Checking);
    std::thread::spawn(move || {
        let next = match latest(channel) {
            Ok(Some(r)) => Status::Available(r),
            Ok(None) => Status::UpToDate,
            Err(e) => Status::Failed(t!("update.failed", why = e)),
        };
        if CHECK_GEN.load(AtomicOrdering::SeqCst) == gen_id {
            set(next);
            wake();
        }
    });
}

fn latest(channel: Channel) -> Result<Option<Release>, String> {
    let body = crate::backend::http::get(&channel_url(channel), "application/vnd.github+json", 1 << 20).map_err(|e| t!("update.err_reach", error = e))?;
    let json: serde_json::Value = serde_json::from_slice(&body).map_err(|_| t!("update.err_answer"))?;
    let (mut r, sums) = match channel {
        Channel::Stable => parse(&json, false),
        Channel::Beta => pick_beta(&json),
        Channel::Nightly => parse(&json, true),
    }
    .ok_or_else(|| t!("update.err_no_release"))?;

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
                Some((sha256, listed)) if listed.is_none_or(|l| size.is_none_or(|s| s == l)) => r.expected = Some(Expected { sha256, size: size.or(listed) }),
                _ => r.why = Some(t!("update.err_sum_bad").to_string()),
            },
        }
    }
    Ok(Some(r))
}

/// Picks the highest non-draft SemVer release (including prereleases, excluding `nightly`)
/// from GitHub's `/releases` list.
fn pick_beta(v: &serde_json::Value) -> Option<(Release, Option<(String, Option<u64>)>)> {
    let arr = v.as_array()?;
    let mut best: Option<(Release, Option<(String, Option<u64>)>)> = None;
    for item in arr {
        if item["draft"].as_bool().unwrap_or(false) {
            continue;
        }
        let tag = item["tag_name"].as_str().unwrap_or("");
        if tag.eq_ignore_ascii_case("nightly") || !looks_semver(tag) {
            continue;
        }
        let Some(candidate) = parse(item, false) else { continue };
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
    parts.next().is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        && parts.next().is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

fn extract_commit(v: &serde_json::Value) -> Option<String> {
    let is_sha = |s: &str| s.len() >= 7 && s.len() <= 40 && s.bytes().all(|b| b.is_ascii_hexdigit());
    if let Some(t) = v["target_commitish"].as_str().map(str::trim)
        && is_sha(t)
    {
        return Some(t.to_ascii_lowercase());
    }
    if let Some(body) = v["body"].as_str() {
        for line in body.lines() {
            if let Some(rest) = line.trim().strip_prefix("Commit:") {
                let tok = rest.trim().trim_matches('`').split_whitespace().next().unwrap_or("");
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
    long.get(..short.len()).is_some_and(|p| p.eq_ignore_ascii_case(short))
}

fn nightly_is_newer(release_sha: Option<&str>, build_sha: &str, expected: Option<&Expected>) -> bool {
    if let Some(rel) = release_sha
        && !build_sha.is_empty()
    {
        return !shas_match(rel, build_sha);
    }
    // Fallback when built outside git (no BUILD_SHA): on Windows, compare the running exe's
    // SHA-256 against the nightly asset's digest so we don't re-offer the exact same exe.
    #[cfg(windows)]
    if let Some(exp) = expected
        && let Ok(exe) = std::env::current_exe()
        && let Ok((sha, _)) = release::sha256_file(&exe)
        && sha == exp.sha256
    {
        return false;
    }
    #[cfg(not(windows))]
    let _ = expected;
    true
}

/// The release in GitHub's answer, and when GitHub has no digest for the asset, the
/// address of a checksum file published beside it and the asset's size.
fn parse(v: &serde_json::Value, is_nightly: bool) -> Option<(Release, Option<(String, Option<u64>)>)> {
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
    let ok = |u: &str| u.get(..repo_prefix.len()).is_some_and(|p| p.eq_ignore_ascii_case(&repo_prefix));
    let page = v["html_url"].as_str().filter(|u| ok(u)).map(str::to_string).unwrap_or_else(releases_page);
    let assets = v["assets"].as_array()?;
    let named = |name: &str| assets.iter().find(|a| a["name"].as_str().is_some_and(|n| n.eq_ignore_ascii_case(name)));
    let asset = named(ASSET)?;
    let url = asset["browser_download_url"].as_str()?.to_string();
    let size = asset["size"].as_u64().filter(|&s| s > 0);
    let digest = asset["digest"].as_str().and_then(|d| d.strip_prefix("sha256:")).and_then(peerparty_core::unhex::<32>);
    let sums = CHECKSUM_FILES.iter().find_map(|n| named(n)).and_then(|a| a["browser_download_url"].as_str()).map(str::to_string);
    if !ok(&url) || sums.as_deref().is_some_and(|m| !ok(m)) {
        return None;
    }
    let expected = digest.map(|sha256| Expected { sha256, size });
    let sums = if expected.is_none() { sums.map(|u| (u, size)) } else { None };
    Some((Release { version, page, url, expected, why: None, commit }, sums))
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

/// Whether `file` is `r`'s release asset: valid magic header, the release's SHA-256,
/// and its size when GitHub gave one.
fn verify(r: &Release, file: &Path) -> Result<(), String> {
    let want = r.expected.as_ref().ok_or_else(|| r.why.clone().unwrap_or_else(|| t!("update.cant_check").to_string()))?;
    let mut head = [0u8; 2];
    let want_magic: [u8; 2] = if cfg!(target_os = "linux") { [0x1f, 0x8b] } else { *b"MZ" };
    let is_valid = std::fs::File::open(file).and_then(|mut f| std::io::Read::read_exact(&mut f, &mut head)).is_ok() && head == want_magic;
    let (sha, size) = release::sha256_file(file).map_err(|e| format!("{}: {e}", file.display()))?;
    if !is_valid || want.size.is_some_and(|s| s != size) || sha != want.sha256 {
        return Err(t!("update.err_mismatch", file = file.display(), version = r.version));
    }
    Ok(())
}

/// A finished, checked download of `r` in the Downloads folder (the browser may have
/// named it `peerparty (1).exe` or `peerparty-linux-x86_64 (1).tar.gz`).
fn find_download(r: &Release) -> Option<PathBuf> {
    let want = r.expected.as_ref()?;
    let suffix = if cfg!(target_os = "linux") { ".tar.gz" } else { ".exe" };
    std::fs::read_dir(crate::platform::downloads_dir()?).ok()?.flatten().map(|e| e.path()).find(|p| {
        let name = p.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
        name.starts_with("peerparty") && name.ends_with(suffix) && std::fs::metadata(p).is_ok_and(|md| want.size.is_none_or(|s| s == md.len())) && verify(r, p).is_ok()
    })
}

/// Start getting `r`: `open` has the browser download it, and this watches the
/// Downloads folder until the file is there and checks out. A copy downloaded earlier
/// is used as it is.
pub fn download(r: Release, open: impl FnOnce(&str), wake: impl Fn() + Send + 'static) {
    if !r.installable() || matches!(status(), Some(Status::Waiting(_) | Status::Ready(..) | Status::Restarting)) {
        return;
    }
    if let Some(f) = find_download(&r) {
        set(Status::Ready(r, f));
        return;
    }
    set(Status::Waiting(r.clone()));
    open(&r.url);
    std::thread::spawn(move || {
        let waiting = || matches!(status(), Some(Status::Waiting(ref w)) if *w == r);
        let until = Instant::now() + WATCH_FOR;
        while Instant::now() < until {
            std::thread::sleep(Duration::from_secs(2));
            // Cancelled, or the file was picked by hand.
            if !waiting() {
                return;
            }
            if let Some(f) = find_download(&r) {
                set(Status::Ready(r, f));
                wake();
                return;
            }
        }
        if waiting() {
            set(Status::Available(r));
            wake();
        }
    });
}

/// The downloaded file, picked by hand (saved somewhere other than Downloads). Checked
/// before it is offered.
pub fn use_file(r: Release, file: PathBuf) -> Result<(), String> {
    verify(&r, &file)?;
    set(Status::Ready(r, file));
    Ok(())
}

/// Stop waiting for the download.
pub fn cancel() {
    if let Some(Status::Waiting(r) | Status::Ready(r, _)) = status() {
        set(Status::Available(r));
    }
}

/// Puts the downloaded `file` in place of the running binary and starts it. On success the
/// window closes; on failure everything is as it was and [`status`] says why.
pub fn install(r: Release, file: PathBuf) -> bool {
    if other_copies().is_some() {
        set(Status::Failed(t!("update.install_failed", why = t!("update.err_games"))));
        return false;
    }
    set(Status::Restarting);
    match swap_in(&r, &file) {
        Ok(()) => true,
        Err(e) => {
            set(Status::Failed(t!("update.install_failed", why = e)));
            false
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn swap_in(r: &Release, file: &Path) -> Result<(), String> {
    // Checked again: the file may have changed since it was found.
    verify(r, file)?;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let old = old_path(&exe);
    let _ = std::fs::remove_file(&old);
    let cant = |e: std::io::Error| t!("update.err_replace", folder = exe.parent().unwrap_or(Path::new("")).display(), error = e, file = file.display());
    std::fs::rename(&exe, &old).map_err(cant)?;
    let back = || {
        let _ = std::fs::remove_file(&exe);
        let _ = std::fs::rename(&old, &exe);
    };
    if let Err(e) = std::fs::copy(file, &exe) {
        back();
        return Err(cant(e));
    }
    // The copy must be the checked file, byte for byte.
    if verify(r, &exe).is_err() {
        back();
        return Err(t!("update.err_copy").into());
    }
    if let Err(e) = std::process::Command::new(&exe).arg("--updated").spawn() {
        back();
        return Err(t!("update.err_start", error = e));
    }
    // Used up; left there, the next update's download would be saved as
    // "peerparty (1).exe".
    let _ = std::fs::remove_file(file);
    Ok(())
}

#[cfg(target_os = "linux")]
fn swap_in(r: &Release, file: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;

    verify(r, file)?;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let dir = exe.parent().ok_or_else(|| "cannot resolve install directory".to_string())?;
    let cant = |e: std::io::Error| t!("update.err_replace", folder = dir.display(), error = e, file = file.display());

    let stage = dir.join(format!(".peerparty-update-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&stage);
    std::fs::create_dir_all(&stage).map_err(cant)?;

    let res = (|| -> Result<(), String> {
        let out = std::process::Command::new("tar")
            .args(["-xzf"])
            .arg(file)
            .args(["-C"])
            .arg(&stage)
            .args(["--no-same-owner", "--no-same-permissions"])
            .output()
            .map_err(|e| format!("tar failed: {e}"))?;
        if !out.status.success() {
            return Err(format!("tar exited with {}: {}", out.status, String::from_utf8_lossy(&out.stderr).trim()));
        }

        let new_bin = [stage.join("peerparty-linux-x86_64/peerparty"), stage.join("peerparty")]
            .into_iter()
            .find(|p| p.symlink_metadata().is_ok_and(|m| m.file_type().is_file()))
            .ok_or_else(|| t!("update.err_copy").to_string())?;
        let mut elf = [0u8; 4];
        let is_elf = std::fs::File::open(&new_bin).and_then(|mut f| std::io::Read::read_exact(&mut f, &mut elf)).is_ok() && elf == *b"\x7fELF";
        if !is_elf {
            return Err(t!("update.err_copy").to_string());
        }
        std::fs::set_permissions(&new_bin, std::fs::Permissions::from_mode(0o755)).map_err(cant)?;

        let new_win = [stage.join("peerparty-linux-x86_64/peerparty.exe"), stage.join("peerparty.exe")]
            .into_iter()
            .find(|p| p.symlink_metadata().is_ok_and(|m| m.file_type().is_file()));
        if let Some(ref w) = new_win {
            let mut mz = [0u8; 2];
            let is_mz = std::fs::File::open(w).and_then(|mut f| std::io::Read::read_exact(&mut f, &mut mz)).is_ok() && mz == *b"MZ";
            if !is_mz {
                return Err(t!("update.err_copy").to_string());
            }
            let _ = std::fs::set_permissions(w, std::fs::Permissions::from_mode(0o755));
        }

        let old = old_path(&exe);
        let _ = std::fs::remove_file(&old);
        std::fs::rename(&exe, &old).map_err(cant)?;

        let win_dest = dir.join("peerparty.exe");
        let win_old = old_path(&win_dest);
        let mut swapped_win = false;
        let back = |swapped_win: bool| {
            let _ = std::fs::remove_file(&exe);
            let _ = std::fs::rename(&old, &exe);
            if swapped_win {
                let _ = std::fs::remove_file(&win_dest);
                let _ = std::fs::rename(&win_old, &win_dest);
            }
        };

        if let Err(e) = std::fs::rename(&new_bin, &exe) {
            back(false);
            return Err(cant(e));
        }
        if let Some(ref w) = new_win {
            let _ = std::fs::remove_file(&win_old);
            let had_win = win_dest.is_file();
            if had_win {
                let _ = std::fs::rename(&win_dest, &win_old);
            }
            if let Err(e) = std::fs::rename(w, &win_dest) {
                back(had_win);
                return Err(cant(e));
            }
            swapped_win = had_win;
            if !had_win {
                let _ = std::fs::remove_file(&win_old);
            }
        }
        if let Err(e) = std::process::Command::new(&exe).arg("--updated").spawn() {
            back(swapped_win);
            return Err(t!("update.err_start", error = e));
        }
        let _ = std::fs::remove_file(&win_old);
        let _ = std::fs::remove_file(file);
        Ok(())
    })();

    let _ = std::fs::remove_dir_all(&stage);
    res
}

fn old_path(exe: &Path) -> PathBuf {
    let mut name = exe.file_name().unwrap_or_default().to_os_string();
    name.push(".old");
    exe.with_file_name(name)
}

/// The binary an update replaced: deleted once nothing runs from it (the old window may
/// still be closing; a game started from it keeps it until the game ends, and then the
/// next start deletes it).
pub fn clean_up() {
    let Ok(exe) = std::env::current_exe() else { return };
    let old = old_path(&exe);
    if !old.exists() {
        return;
    }
    std::thread::spawn(move || {
        for _ in 0..30 {
            if std::fs::remove_file(&old).is_ok() || !old.exists() {
                return;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    });
}

/// Other running copies of this binary (games started from here, from a game library or
/// from a .bat), if any.
pub fn other_copies() -> Option<usize> {
    let me = std::env::current_exe().ok()?;
    let n = crate::platform::copies_running(&me);
    (n > 0).then_some(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_bytes() -> &'static [u8] {
        if cfg!(target_os = "linux") { b"\x1f\x8btar" } else { b"MZexe" }
    }

    fn sample_ext() -> &'static str {
        if cfg!(target_os = "linux") { ".tar.gz" } else { ".exe" }
    }

    #[test]
    fn compares_versions_by_number_and_prerelease() {
        assert!(newer("0.1.10", "0.1.9"));
        assert!(newer("0.2.0", "0.1.99"));
        assert!(!newer("0.1.0", "0.1.0"));
        assert!(!newer("0.0.9", "0.1.0"));
        assert!(newer("1.6.0", "1.6.0-beta.2"));
        assert!(!newer("1.6.0-beta.2", "1.6.0"));
        assert!(newer("1.6.0-beta.2", "1.6.0-beta.1"));
        assert!(newer("1.6.0-beta.10", "1.6.0-beta.2"));
        assert!(newer("1.6.0-rc.1", "1.6.0-beta.9"));
        assert!(newer("1.6.0-beta.1", "1.5.9"));
    }

    fn answer_for(tag: &str, prerelease: bool, target_commitish: &str) -> serde_json::Value {
        let sum_name = CHECKSUM_FILES[0];
        serde_json::json!({
            "tag_name": tag,
            "name": format!("PeerParty {tag}"),
            "draft": false,
            "prerelease": prerelease,
            "target_commitish": target_commitish,
            "html_url": format!("https://github.com/{REPO}/releases/tag/{tag}"),
            "assets": [
                {"name": "THIRD-PARTY-NOTICES.md", "browser_download_url": format!("https://github.com/{REPO}/releases/download/{tag}/notices"), "size": 10},
                {"name": ASSET, "browser_download_url": format!("https://github.com/{REPO}/releases/download/{tag}/{ASSET}"), "size": 5, "digest": format!("sha256:{}", peerparty_core::hex(&release::sha256(sample_bytes())))},
                {"name": sum_name, "browser_download_url": format!("https://github.com/{REPO}/releases/download/{tag}/{sum_name}"), "size": 80}
            ]
        })
    }

    fn answer() -> serde_json::Value {
        answer_for("v0.2.0", false, "main")
    }

    #[test]
    fn github_s_digest_makes_a_release_installable() {
        let (r, sums) = parse(&answer(), false).unwrap();
        assert_eq!(r.version, "0.2.0");
        assert_eq!(r.expected, Some(Expected { sha256: release::sha256(sample_bytes()), size: Some(5) }));
        assert!(r.installable());
        // With GitHub's digest the checksum file isn't needed.
        assert!(sums.is_none());
        // Downloads from anywhere but GitHub are refused.
        let mut v = answer();
        v["assets"][1]["browser_download_url"] = format!("https://example.com/{ASSET}").into();
        assert!(parse(&v, false).is_none());
        // Downloads from another GitHub repository are refused too.
        let mut other_repo = answer();
        other_repo["assets"][1]["browser_download_url"] = format!("https://github.com/{REPO}-fork/releases/download/v0.2.0/{ASSET}").into();
        assert!(parse(&other_repo, false).is_none());
        // An untrusted html_url falls back to this repository's releases page.
        let mut bad_page = answer();
        bad_page["html_url"] = "https://example.com/phish".into();
        let (r, _) = parse(&bad_page, false).unwrap();
        assert_eq!(r.page, releases_page());
    }

    #[test]
    fn beta_channel_picks_highest_semver_and_skips_nightly_and_drafts() {
        let mut draft = answer_for("v9.9.9", false, "main");
        draft["draft"] = serde_json::json!(true);
        let list = serde_json::json!([
            answer_for("nightly", true, "deadbeef1234567"),
            draft,
            answer_for("v1.5.0", false, "main"),
            answer_for("v1.6.0-beta.2", true, "main"),
            answer_for("v1.6.0-beta.1", true, "main"),
        ]);
        let (r, _) = pick_beta(&list).unwrap();
        assert_eq!(r.version, "1.6.0-beta.2");
    }

    #[test]
    fn nightly_channel_extracts_commit_and_detects_matching_build() {
        let rel = answer_for("nightly", true, "7f30131abcdef0123456789abcdef01234567890");
        let (r, _) = parse(&rel, true).unwrap();
        assert_eq!(r.version, "nightly (7f30131)");
        assert_eq!(r.commit.as_deref(), Some("7f30131abcdef0123456789abcdef01234567890"));
        assert!(!nightly_is_newer(r.commit.as_deref(), "7f30131abcdef0123456789abcdef01234567890", None));
        assert!(!nightly_is_newer(r.commit.as_deref(), "7f30131", None));
        assert!(nightly_is_newer(r.commit.as_deref(), "8a783ca", None));
    }

    #[test]
    fn without_a_digest_the_checksum_file_is_used_or_nothing_installs() {
        let mut v = answer();
        v["assets"][1].as_object_mut().unwrap().remove("digest");
        let (r, sums) = parse(&v, false).unwrap();
        assert!(!r.installable());
        assert_eq!(sums, Some((format!("https://github.com/{REPO}/releases/download/v0.2.0/{}", CHECKSUM_FILES[0]), Some(5))));
        // Neither: announced, not installable, and the reason is the window's own text.
        v["assets"].as_array_mut().unwrap().remove(2);
        let (r, sums) = parse(&v, false).unwrap();
        assert!(sums.is_none() && !r.installable() && r.why.is_none());
        let dir = std::env::temp_dir().join(format!("peerparty-update-none-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join(format!("peerparty{}", sample_ext()));
        std::fs::write(&f, sample_bytes()).unwrap();
        assert!(verify(&r, &f).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_download_must_match_the_release() {
        let dir = std::env::temp_dir().join(format!("peerparty-update-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let good = dir.join(format!("peerparty{}", sample_ext()));
        std::fs::write(&good, sample_bytes()).unwrap();
        let (mut r, _) = parse(&answer(), false).unwrap();
        assert!(verify(&r, &good).is_ok());
        let bad = dir.join(format!("peerparty (1){}", sample_ext()));
        let mut wrong = sample_bytes().to_vec();
        wrong[4] ^= 0xff;
        std::fs::write(&bad, &wrong).unwrap();
        assert!(verify(&r, &bad).is_err());
        // Wrong magic bytes, even with the right checksum.
        let text = dir.join(format!("peerparty (2){}", sample_ext()));
        std::fs::write(&text, b"hello").unwrap();
        r.expected = Some(Expected { sha256: release::sha256(b"hello"), size: Some(5) });
        assert!(verify(&r, &text).is_err());
        // The right checksum but another size.
        r.expected = Some(Expected { sha256: release::sha256(sample_bytes()), size: Some(6) });
        assert!(verify(&r, &good).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unsupported_platform_announces_without_installing() {
        let (r, _) = parse(&answer(), false).unwrap();
        assert!(r.installable());
        assert_eq!(for_platform(r.clone(), true), r);
        let other = for_platform(r.clone(), false);
        assert!(!other.installable());
        assert_eq!((other.version.as_str(), other.page.as_str()), ("0.2.0", r.page.as_str()));
        assert_eq!(other.why.as_deref(), Some(t!("update.err_platform")));
        assert!(find_download(&other).is_none());
        let dir = std::env::temp_dir().join(format!("peerparty-update-platform-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join(format!("peerparty{}", sample_ext()));
        std::fs::write(&f, sample_bytes()).unwrap();
        assert_eq!(verify(&other, &f), Err(t!("update.err_platform").to_string()));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(INSTALLS_HERE, cfg!(any(windows, target_os = "linux")));
    }

    #[test]
    fn the_old_exe_sits_beside_the_new_one() {
        assert_eq!(old_path(Path::new(r"C:\x\peerparty.exe")), Path::new(r"C:\x\peerparty.exe.old"));
    }
}
