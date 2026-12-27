//! Auto-updater state machine and release metadata.

use std::path::{Path, PathBuf};

pub use peerparty_rt::store::UpdateChannel;

/// Release metadata for an available application update.
#[derive(Clone, Debug)]
pub struct UpdateRelease {
    /// Semantic version string.
    pub version: String,
    /// Git release tag.
    pub tag: String,
    /// Release page URL.
    pub url: String,
    /// Markdown release notes.
    pub notes: String,
    /// Direct download URL for the installer/archive asset.
    pub asset_url: Option<String>,
    /// Asset filename.
    pub asset_name: Option<String>,
    /// Expected asset size in bytes.
    pub asset_size: Option<u64>,
    /// Expected SHA-256 hex digest.
    pub sha256: Option<String>,
    /// Whether this release is marked as a prerelease.
    pub prerelease: bool,
    /// Whether this build can be installed in place.
    pub installable: bool,
}

/// Current state of the auto-updater workflow.
#[derive(Clone, Debug)]
pub enum UpdateStatus {
    /// Checking for a newer release.
    Checking,
    /// Current version is up to date.
    UpToDate,
    /// A newer release is available.
    Available(UpdateRelease),
    /// Downloading release `(release, downloaded_bytes, total_bytes)`.
    Downloading(UpdateRelease, u64, Option<u64>),
    /// Downloaded and verified at the given path.
    Ready(UpdateRelease, PathBuf),
    /// Restarting to apply the update.
    Restarting,
    /// Update check or download failed.
    Failed(String),
}

/// Preview of an update check for a specific channel.
#[derive(Clone, Debug)]
pub struct UpdatePreview {
    /// Update channel queried.
    pub channel: UpdateChannel,
    /// Current status on that channel.
    pub status: UpdateStatus,
}

/// Backend operations driving application update checks, downloads, and installs.
pub trait UpdateBackend: Send + Sync + 'static {
    /// Returns the current auto-update status, if initialized.
    fn update_status(&self) -> Option<UpdateStatus> {
        None
    }
    /// Returns the currently available update release, if any.
    fn update_available(&self) -> Option<UpdateRelease> {
        None
    }
    /// Returns `true` if an update check or download is active.
    fn update_busy(&self) -> bool {
        false
    }
    /// Returns `true` if the updater is running inside an add-on bundle.
    fn update_in_addon(&self) -> bool {
        false
    }
    /// Returns the current timestamp in seconds for update scheduling.
    fn update_now_secs(&self) -> u64 {
        0
    }
    /// Returns the update polling interval in seconds.
    fn update_every_secs(&self) -> u64 {
        86_400
    }
    /// Returns a preview update status for the UI.
    fn update_preview(&self) -> Option<UpdatePreview> {
        None
    }
    /// Starts an asynchronous update check on `channel`.
    fn update_check(&self, _channel: UpdateChannel, _wake: Box<dyn Fn() + Send + Sync>) {}
    /// Starts downloading `release`.
    fn update_download(&self, _release: &UpdateRelease, _wake: Box<dyn Fn() + Send + Sync>) {}
    /// Installs a downloaded update from `path`.
    fn update_install(&self, _release: &UpdateRelease, _path: &Path) -> bool {
        false
    }
    /// Cancels an active update check or download.
    fn update_cancel(&self) {}
    /// Resets the updater state machine.
    fn update_reset(&self) {}
}
