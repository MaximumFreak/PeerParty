//! Shared updater types, global check/download state, and release asset verification.

use peerparty_core::sync::Mutex;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, OnceLock};

use peerparty_rt::t;
use peerparty_sys::release;

/// The release asset that is PeerParty on this platform.
#[cfg(windows)]
pub(super) const ASSET: &str = "peerparty.exe";
#[cfg(target_os = "linux")]
pub(super) const ASSET: &str = "PeerParty-Linux-SteamOS.AppImage";
#[cfg(not(any(windows, target_os = "linux")))]
pub(super) const ASSET: &str = "peerparty.exe";

/// Plain checksum files a release may carry beside the asset, for when GitHub has no
/// digest for it; the first one present is used.
#[cfg(target_os = "linux")]
pub(super) const CHECKSUM_FILES: &[&str] = &[
    "PeerParty-Linux-SteamOS.AppImage.sha256",
    "SHA256SUMS",
    "SHA256SUMS.txt",
];
#[cfg(not(target_os = "linux"))]
pub(super) const CHECKSUM_FILES: &[&str] = &[
    "peerparty.exe.sha256",
    "peerparty-release.txt",
    "SHA256SUMS",
    "SHA256SUMS.txt",
];

/// What the download must be.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Expected {
    pub(super) sha256: [u8; 32],
    /// GitHub's size for the asset, when it gave one.
    pub(super) size: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    /// Without the leading `v` (or `nightly (abc1234)` for nightly builds).
    pub version: String,
    /// The release's page, with its notes.
    pub page: String,
    pub(super) url: String,
    /// `None`: it can't be checked, so it isn't installed from here; `why` says why
    /// (no `why`: the release publishes no SHA-256 for the asset).
    pub(super) expected: Option<Expected>,
    /// Already in the player's language.
    pub why: Option<String>,
    /// Full or short lowercase commit SHA for Nightly releases.
    pub(super) commit: Option<String>,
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
    /// Downloading the release directly in-app: `(release, bytes_downloaded, total_bytes)`.
    Downloading(Release, u64, Option<u64>),
    /// Downloaded and checked, ready to install.
    Ready(Release, PathBuf),
    /// The new binary is in place and starting; this window is closing.
    Restarting,
    /// What went wrong, in the player's language.
    Failed(String),
}

pub(super) static CHECK_GEN: AtomicU64 = AtomicU64::new(0);
pub(super) static DOWNLOAD_GEN: AtomicU64 = AtomicU64::new(0);

pub(super) fn cancel_slot() -> &'static Mutex<Option<Arc<AtomicBool>>> {
    static C: OnceLock<Mutex<Option<Arc<AtomicBool>>>> = OnceLock::new();
    C.get_or_init(Default::default)
}

pub(super) fn cancel_active_download() {
    if let Some(flag) = cancel_slot().lock().take() {
        flag.store(true, AtomicOrdering::SeqCst);
    }
}

pub(super) fn state() -> &'static Mutex<Option<Status>> {
    static S: OnceLock<Mutex<Option<Status>>> = OnceLock::new();
    S.get_or_init(Default::default)
}

pub(super) fn set(s: Status) {
    *state().lock() = Some(s);
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub(crate) struct UpdateError(pub(crate) String);

/// Whether `file` is `r`'s release asset: valid magic header, the release's SHA-256,
/// and its size when GitHub gave one.
pub(super) fn verify(r: &Release, file: &Path) -> Result<(), UpdateError> {
    let want = r.expected.as_ref().ok_or_else(|| {
        UpdateError(
            r.why
                .clone()
                .unwrap_or_else(|| t!("update.cant_check").to_string()),
        )
    })?;
    let is_valid = if cfg!(target_os = "linux") {
        let mut head = [0u8; 4];
        std::fs::File::open(file)
            .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut head))
            .is_ok()
            && head == *b"\x7fELF"
    } else {
        let mut head = [0u8; 2];
        std::fs::File::open(file)
            .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut head))
            .is_ok()
            && head == *b"MZ"
    };
    let (sha, size) =
        release::sha256_file(file).map_err(|e| UpdateError(format!("{}: {e}", file.display())))?;
    if !is_valid || want.size.is_some_and(|s| s != size) || sha != want.sha256 {
        return Err(UpdateError(t!(
            "update.err_mismatch",
            file = file.display(),
            version = r.version
        )));
    }
    Ok(())
}
