//! Platform integration, version info, paths, window state, and native file dialogs.

use std::path::{Path, PathBuf};

use eframe::egui;

/// Platform-level backend operations: version metadata, OS paths, browser/file-manager
/// actions, window foreground hints, process closing, and native dialogs.
pub trait PlatformBackend: Send + Sync + 'static {
    /// Formatted version tag (e.g. `v1.2.3`).
    fn version_tag(&self) -> String {
        format!("v{}", env!("CARGO_PKG_VERSION"))
    }
    /// Current semantic version string without leading `v`.
    fn current_version(&self) -> String {
        env!("CARGO_PKG_VERSION").to_string()
    }
    /// Installs image loaders on the given `egui::Context`.
    fn install_image_loaders(&self, _ctx: &egui::Context) {}
    /// Current OS user display name.
    fn user_name(&self) -> String {
        "Player".to_string()
    }
    /// Directory containing application logs.
    fn logs_dir(&self) -> PathBuf {
        peerparty_rt::os::data_dir().join("logs")
    }
    /// Application data directory.
    fn data_dir(&self) -> PathBuf {
        peerparty_rt::os::data_dir()
    }
    /// Opens an external URL in the user's browser.
    fn open_url(&self, _url: &str) {}
    /// Reveals a path in the OS file manager.
    fn reveal(&self, _path: &Path) {}
    /// Returns whether the launcher window is currently in the foreground.
    fn in_front(&self) -> bool {
        true
    }
    /// Hints the OS integration layer whether the app is backgrounded.
    fn set_background(&self, _back: bool) {}
    /// Attempts to gracefully close a game process by PID.
    fn close_game(&self, _pid: u32) -> bool {
        false
    }
    /// Opens a native folder picker dialog.
    fn pick_folder(&self, _title: &str) -> Option<PathBuf> {
        None
    }
    /// Opens a native executable picker dialog.
    fn pick_exe(&self, _dir: Option<&Path>, _title: &str) -> Option<PathBuf> {
        None
    }
    /// Opens a native save-location dialog for a batch launcher script.
    fn pick_save_bat(&self, _dir: &Path, _default_name: &str, _title: &str) -> Option<PathBuf> {
        None
    }
    /// Opens a native folder picker dialog for save backups.
    fn pick_save_backup_dir(&self, _title: &str) -> Option<PathBuf> {
        None
    }
}
