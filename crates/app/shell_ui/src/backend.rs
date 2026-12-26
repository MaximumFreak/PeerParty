//! Narrow backend trait and UI-facing DTOs decoupling `peerparty_shell_ui` from the
//! `app` binary crate (`scan`, `steamos`, `update`, `log_upload`, `platform`, `launch`,
//! `cli`, `covers`, `rfd`).

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, SystemTime};

use eframe::egui;
use peerparty_rt::launch_types::SlotInput;
pub use peerparty_rt::store::UpdateChannel;
use peerparty_rt::store::{GameOptions, Prefs};
use peerparty_sys::diagnostics::RunDiagnosis;

/// Structured error returned across the `AppBackend` trait boundary.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum BackendError {
    /// Operation is unsupported on this backend or platform.
    #[error("{0}")]
    Unsupported(String),
    /// SteamOS Gaming Mode registration or synchronization failed.
    #[error("{0}")]
    Steamos(String),
    /// Linux Gamescope-to-Plasma handoff failed.
    #[error("{0}")]
    Handoff(String),
    /// Generic backend failure.
    #[error("{0}")]
    Failed(String),
}

/// Where a discovered game came from.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum GameSource {
    /// Steam library.
    Steam,
    /// Epic Games Store.
    Epic,
    /// GOG Galaxy library.
    Gog,
    /// Xbox / Microsoft Store library.
    Xbox,
    /// User-configured folder scan.
    Folder,
    /// Manually added executable.
    Added,
}

impl GameSource {
    /// Sort priority for display ordering.
    pub fn order(self) -> u8 {
        match self {
            GameSource::Steam => 0,
            GameSource::Epic => 1,
            GameSource::Gog => 2,
            GameSource::Xbox => 3,
            GameSource::Folder => 4,
            GameSource::Added => 5,
        }
    }
}

/// Discovered game entry displayed in the Library grid/list.
#[derive(Clone, Debug)]
pub struct GameEntry {
    /// Display name of the game.
    pub name: String,
    /// Path to the primary executable.
    pub exe: PathBuf,
    /// Game installation directory.
    pub dir: PathBuf,
    /// Discovery source.
    pub source: GameSource,
    /// Optional vertical cover artwork path.
    pub cover: Option<PathBuf>,
    /// Optional hero/banner artwork path.
    pub art: Option<PathBuf>,
}

/// Incremental library scan event.
pub enum ScanEvent {
    /// A newly discovered game entry.
    Game(GameEntry),
    /// The scan has completed.
    Done,
}

pub use peerparty_protocol::detect::{CompatInfo, DetectedSdk};

/// Result of checking whether a Steam game has `steam_appid.txt`.
#[derive(Clone, Debug, Default)]
pub struct SteamIdLook {
    /// Whether the game appears to use Steamworks.
    pub uses_steam: bool,
    /// Candidate executable paths inspected.
    pub programs: Vec<PathBuf>,
}

/// Decoded RGBA icon bitmap.
#[derive(Clone, Debug)]
pub struct RgbaImageData {
    /// Packed RGBA8 pixel bytes.
    pub rgba: Vec<u8>,
    /// Width in pixels.
    pub w: u32,
    /// Height in pixels.
    pub h: u32,
}

/// Kind of per-player save data found for a game.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SaveSourceKind {
    /// Loose save files on disk.
    Files,
    /// Registry/preferences entries.
    Prefs,
    /// Steam Cloud / userdata saves.
    Steam,
    /// Epic Online Services saves.
    Eos,
    /// GOG Galaxy saves.
    Galaxy,
    /// PlayFab local state.
    PlayFab,
    /// Unity Gaming Services state.
    Ugs,
}

impl SaveSourceKind {
    /// Short display label for this save source kind.
    pub fn label(self) -> &'static str {
        match self {
            SaveSourceKind::Files => "Files",
            SaveSourceKind::Prefs => "Prefs",
            SaveSourceKind::Steam => "Steam",
            SaveSourceKind::Eos => "EOS",
            SaveSourceKind::Galaxy => "Galaxy",
            SaveSourceKind::PlayFab => "PlayFab",
            SaveSourceKind::Ugs => "UGS",
        }
    }
}

/// Metadata for a single save backup snapshot.
#[derive(Clone, Debug)]
pub struct SaveBackupInfo {
    /// Unique backup identifier.
    pub id: String,
    /// Human-readable backup label.
    pub label: String,
    /// Timestamp when the backup was created.
    pub created: SystemTime,
    /// Total size in bytes.
    pub size: u64,
}

/// Summary of discovered saves and backups for one player slot.
#[derive(Clone, Debug)]
pub struct SavePlayerInfo {
    /// Player slot index.
    pub slot: u32,
    /// Number of save files found.
    pub files: usize,
    /// Total save size in bytes.
    pub bytes: u64,
    /// Most recent modification time, if any.
    pub newest: Option<SystemTime>,
    /// Save source categories present.
    pub kinds: Vec<SaveSourceKind>,
    /// Available backup snapshots.
    pub backups: Vec<SaveBackupInfo>,
    /// Primary save folder path, if applicable.
    pub folder: Option<PathBuf>,
    /// Whether this player slot is currently running.
    pub running: bool,
}

impl SavePlayerInfo {
    /// Returns `true` if any save sources were detected for this slot.
    pub fn has_saves(&self) -> bool {
        !self.kinds.is_empty()
    }
}

/// Aggregated save inspection result for a game.
#[derive(Clone, Debug)]
pub struct GameSavesData {
    /// Canonical game identifier.
    pub id: String,
    /// Identity path used for save scoping.
    pub identity: PathBuf,
    /// Per-player save summaries.
    pub players: Vec<SavePlayerInfo>,
}

/// Errors produced by save management operations.
#[derive(Clone, Debug, thiserror::Error)]
pub enum SaveOpError {
    /// The target player slot is currently running.
    #[error("Player {0} is running")]
    Running(u32),
    /// Source and destination slots are identical.
    #[error("Same player")]
    Same,
    /// The requested player slot index is invalid.
    #[error("Invalid player {0}")]
    BadPlayer(u32),
    /// Save data exceeded the safety size limit.
    #[error("{what} is too large ({mb} MB)")]
    TooBig {
        /// Description of the oversized item.
        what: String,
        /// Approximate size in megabytes.
        mb: u64,
    },
    /// Requested backup ID does not exist.
    #[error("Backup not found: {0}")]
    NoBackup(String),
    /// Underlying I/O or platform error.
    #[error("{0}")]
    Io(String),
}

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

impl UpdateRelease {
    /// Returns `true` if this release supports in-place installation.
    pub fn installable(&self) -> bool {
        self.installable
    }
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

/// Normalized and fingerprinted room code metadata.
#[derive(Clone, Debug)]
pub struct RoomCodeInfo {
    /// Canonical normalized room code.
    pub normalized: String,
    /// Short fingerprint for display/comparison.
    pub fingerprint: String,
}

/// Preview of an update check for a specific channel.
#[derive(Clone, Debug)]
pub struct UpdatePreview {
    /// Update channel queried.
    pub channel: UpdateChannel,
    /// Current status on that channel.
    pub status: UpdateStatus,
}

/// Current state of the diagnostic log upload flow.
#[derive(Clone, Debug)]
pub enum LogUploadStatus {
    /// No upload in progress.
    Idle,
    /// Requesting a device-authorization code.
    RequestingCode,
    /// Waiting for the user to authorize via browser.
    AwaitingAuth {
        /// One-time device code to enter.
        user_code: String,
        /// Verification URL.
        verification_uri: String,
    },
    /// Uploading collected log files.
    Uploading {
        /// Number of files being uploaded.
        file_count: usize,
    },
    /// Upload completed successfully.
    Done {
        /// URL of the created gist.
        gist_url: String,
        /// URL of the filed issue.
        issue_url: String,
        /// Number of uploaded files.
        file_count: usize,
    },
    /// Upload failed with an error message.
    Failed(String),
}

/// Result of registering PeerParty for SteamOS Gaming Mode.
#[derive(Clone, Debug)]
pub struct SteamosInstallReport {
    /// Whether PeerParty is now registered in Steam.
    pub registered: bool,
    /// Number of shortcut profiles updated.
    pub profiles_updated: usize,
    /// Human-readable summary message.
    pub summary: String,
}

/// Parameters required to construct launch arguments for a game instance.
#[derive(Clone)]
pub struct LaunchArgsRequest<'a> {
    /// Path to the game executable.
    pub exe: &'a Path,
    /// Optional explicit game directory override.
    pub game_dir: Option<&'a Path>,
    /// Display name of the game.
    pub game_name: &'a str,
    /// Per-game options.
    pub options: &'a GameOptions,
    /// Global user preferences.
    pub prefs: &'a Prefs,
    /// Zero-based player index to launch.
    pub player: u8,
    /// Total split-screen player count.
    pub split_players: u8,
    /// Per-slot input bindings.
    pub slot_inputs: &'a [SlotInput],
    /// Optional Steam app ID.
    pub app_id: Option<u32>,
}

/// Parameters for [`AppBackend::analyze_run_logs`].
#[derive(Clone, Copy)]
pub struct RunLogAnalysisRequest<'a> {
    /// Path to the game executable.
    pub exe: &'a Path,
    /// Wall-clock start time of the session.
    pub started: SystemTime,
    /// Total duration of the session.
    pub dur: Duration,
    /// Exit code reported by the game process, if available.
    pub code: Option<i32>,
    /// Captured stderr output.
    pub stderr: &'a str,
    /// Whether official-server mode was enabled.
    pub official_servers: bool,
    /// Whether the user closed the session manually.
    pub user_closed: bool,
}

/// Parameters for [`AppBackend::linux_check_and_run_handoff`].
#[derive(Clone, Copy)]
pub struct LinuxHandoffRequest<'a> {
    /// Display name of the game.
    pub game_name: &'a str,
    /// Library discovery source of the game.
    pub source: GameSource,
    /// Whether official-server mode was enabled.
    pub official_servers: bool,
    /// Path to the target executable.
    pub exe: &'a Path,
    /// Launch command-line arguments.
    pub args: &'a [String],
    /// Selected split-screen layout preset name.
    pub split_layout: &'a str,
    /// Custom split-screen layout definition.
    pub split_custom_layout: &'a str,
    /// Target monitor index for split-screen.
    pub split_monitor: u8,
    /// Whether companion mode is enabled.
    pub split_companion: bool,
    /// Number of split-screen players.
    pub players: u8,
}

/// Narrow backend interface implemented by the `app` binary crate so `ShellUi`
/// owns all desktop & in-game UI panels without depending on `peerparty_scan`,
/// `peerparty_steamos`, `image`, `rfd`, or OS launch/update internals.
pub trait AppBackend: Send + Sync + 'static {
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

    /// Starts an asynchronous library scan across `folders`.
    fn scan_library(
        &self,
        _folders: &[PathBuf],
        _wake: Box<dyn Fn() + Send + Sync>,
    ) -> Receiver<ScanEvent> {
        let (tx, rx) = channel();
        let _ = tx.send(ScanEvent::Done);
        rx
    }

    /// Inspects multiplayer/SDK compatibility metadata for `exe` in `dir`.
    fn inspect_compat(&self, _exe: &Path, _dir: &Path) -> CompatInfo {
        CompatInfo::default()
    }
    /// Locates the root installation directory for `exe`.
    fn find_game_root(&self, _exe: &Path, _folders: &[PathBuf]) -> Option<(PathBuf, bool)> {
        None
    }
    /// Lists candidate executables inside `dir`.
    fn list_programs(&self, _dir: &Path) -> Vec<PathBuf> {
        Vec::new()
    }
    /// Lists candidate executables inside `root`.
    fn root_programs(&self, _root: &Path) -> Vec<PathBuf> {
        Vec::new()
    }
    /// Inspects whether a Steam game has a valid `steam_appid.txt`.
    fn steam_id_check(&self, _exe: &Path, _dir: &Path) -> (SteamIdLook, bool) {
        (SteamIdLook::default(), false)
    }
    /// Returns `true` if `steam_appid.txt` is missing for `exe`.
    fn steam_id_missing(&self, _look: &SteamIdLook, _exe: &Path) -> bool {
        false
    }
    /// Decodes and resizes an image thumbnail to `size`.
    fn load_image_thumbnail(&self, _path: &Path, _size: u32) -> Option<RgbaImageData> {
        None
    }
    /// Loads a game icon as RGBA8 pixels at `size`.
    fn load_icon_rgba(
        &self,
        _exe: &Path,
        _png: Option<&Path>,
        _size: usize,
    ) -> Option<RgbaImageData> {
        None
    }

    /// Inspects per-player save slots for a game.
    fn inspect_saves(
        &self,
        _key: &str,
        _exe: &Path,
        _game_dir: Option<&Path>,
    ) -> (Vec<SavePlayerInfo>, bool) {
        (Vec::new(), false)
    }
    /// Returns `true` if player slots beyond slot 0 have existing saves.
    fn has_later_player_saves(&self, _key: &str) -> bool {
        false
    }
    /// Copies saves from slot `from` to slot `to`.
    fn copy_save(
        &self,
        _key: &str,
        _exe: &Path,
        _game_dir: Option<&Path>,
        _from: u32,
        _to: u32,
    ) -> Result<usize, SaveOpError> {
        Ok(0)
    }
    /// Swaps saves between slots `a` and `b`.
    fn swap_saves(
        &self,
        _key: &str,
        _exe: &Path,
        _game_dir: Option<&Path>,
        _a: u32,
        _b: u32,
    ) -> Result<(), SaveOpError> {
        Ok(())
    }
    /// Resets saves for `slot`.
    fn reset_save(
        &self,
        _key: &str,
        _exe: &Path,
        _game_dir: Option<&Path>,
        _slot: u32,
    ) -> Result<(), SaveOpError> {
        Ok(())
    }
    /// Restores backup `id` into `slot`.
    fn restore_save(
        &self,
        _key: &str,
        _exe: &Path,
        _game_dir: Option<&Path>,
        _slot: u32,
        _id: &str,
    ) -> Result<(), SaveOpError> {
        Err(SaveOpError::Io("not supported".into()))
    }
    /// Deletes old save backups for `slot` and returns the count removed.
    fn clean_save_backups(
        &self,
        _key: &str,
        _exe: &Path,
        _game_dir: Option<&Path>,
        _slot: u32,
    ) -> usize {
        0
    }
    /// Registers an additional custom save directory for a game.
    fn add_save_folder(
        &self,
        _key: &str,
        _exe: &Path,
        _game_dir: Option<&Path>,
        _dir: &Path,
    ) -> Result<(), SaveOpError> {
        Err(SaveOpError::Io("not supported".into()))
    }

    /// Builds command-line launch arguments for one instance.
    fn build_launch_args(&self, _req: LaunchArgsRequest<'_>) -> Vec<String> {
        Vec::new()
    }
    /// Quotes a single argument using platform CRT escaping rules.
    fn crt_quote(&self, arg: &str) -> String {
        arg.to_string()
    }
    /// Spawns a new session process and invokes `on_exit` when it terminates.
    fn spawn_session(
        &self,
        _args: Vec<String>,
        _on_exit: Box<dyn FnOnce(Option<i32>, String) + Send>,
    ) -> Result<u32, std::io::Error> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "spawn_session unsupported in NoopAppBackend",
        ))
    }
    /// Signals acceptance or rejection of a pending invite.
    fn signal_invite(&self, _accept: bool) -> bool {
        false
    }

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

    /// Returns the current diagnostic log upload status.
    fn log_upload_status(&self) -> Option<LogUploadStatus> {
        None
    }
    /// Returns `true` if a log-upload authorization token is saved.
    fn log_upload_has_saved_token(&self) -> bool {
        false
    }
    /// Returns the number of recent logs eligible for upload.
    fn log_upload_recent_count(&self) -> usize {
        0
    }
    /// Starts the diagnostic log upload flow.
    fn start_log_upload(&self, _wake: Box<dyn Fn() + Send + Sync>) {}
    /// Cancels an in-progress diagnostic log upload.
    fn cancel_log_upload(&self) {}
    /// Clears the saved authorization token for log uploads.
    fn sign_out_log_upload(&self) {}

    /// Analyzes logs from a finished run to produce an optional diagnosis.
    fn analyze_run_logs(&self, _req: RunLogAnalysisRequest<'_>) -> Option<RunDiagnosis> {
        None
    }

    /// Returns `true` when running on SteamOS.
    fn steamos_is_steamos(&self) -> bool {
        false
    }
    /// Returns `true` when PeerParty is registered in SteamOS Gaming Mode.
    fn steamos_is_registered(&self) -> bool {
        false
    }
    /// Returns the SteamOS build identifier.
    fn steamos_build_id(&self) -> String {
        self.version_tag()
    }
    /// Returns `true` if the SteamOS registration prompt should be displayed.
    fn steamos_prompt_should_show(
        &self,
        _on_steamos: bool,
        _registered: bool,
        _dismissed: bool,
        _dismissed_ver: Option<&str>,
    ) -> bool {
        false
    }
    /// Installs/registers PeerParty into SteamOS Gaming Mode.
    fn steamos_install_self(&self) -> Result<SteamosInstallReport, BackendError> {
        Err(BackendError::Unsupported(
            "steamos install unsupported".into(),
        ))
    }
    /// Synchronizes SteamOS registration if needed.
    fn steamos_sync_if_needed(&self) -> Option<Result<String, BackendError>> {
        None
    }
    /// Returns `true` when the SteamOS on-screen keyboard should open.
    fn steamos_should_open_osk(&self, _typing: bool, _pad_mode: bool) -> bool {
        false
    }

    /// Returns `true` when running inside Gamescope on Linux.
    fn linux_in_gamescope(&self) -> bool {
        false
    }
    /// Returns seconds elapsed since the last Linux system suspend/resume.
    fn linux_suspend_secs(&self) -> u64 {
        0
    }
    /// Returns the number of connected DRM displays on Linux.
    fn linux_connected_drm_count(&self) -> usize {
        1
    }
    /// Returns metadata for connected DRM displays on Linux.
    fn linux_connected_drm_displays(&self) -> Vec<peerparty_rt::display::MonitorInfo> {
        Vec::new()
    }
    /// Lists selectable PipeWire/PulseAudio output sinks `(id, label)`.
    fn linux_audio_sinks(&self) -> Vec<(String, String)> {
        Vec::new()
    }
    /// Returns `true` if this host can hand off a split-screen launch to Plasma.
    fn linux_can_handoff_to_plasma(&self) -> bool {
        false
    }
    /// Attempts to hand off a split-screen launch to a Plasma desktop session.
    fn linux_check_and_run_handoff(
        &self,
        _req: LinuxHandoffRequest<'_>,
    ) -> Result<bool, BackendError> {
        Ok(false)
    }
    /// Updates the Gamescope application focus hint.
    fn set_gamescope_app_focus(&self, _focused: bool) {}

    /// Generates a new room code.
    fn generate_room_code(&self) -> String {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        format!("TEST-{n:04X}-{:04X}", n.wrapping_mul(0x9E37) & 0xFFFF)
    }

    /// Parses and validates a raw room code string.
    fn parse_room_code(&self, raw: &str) -> Option<RoomCodeInfo> {
        let trimmed = raw.trim();
        if trimmed.len() >= 4
            && trimmed
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-')
        {
            let fp: String = trimmed.chars().take(6).collect();
            Some(RoomCodeInfo {
                normalized: trimmed.to_string(),
                fingerprint: fp,
            })
        } else {
            None
        }
    }

    /// Returns the number of blocked peers.
    fn blocklist_len(&self) -> usize {
        0
    }

    /// Clears all blocked peers and returns the removed entries.
    fn blocklist_clear(&self) -> Result<Vec<(String, String)>, BackendError> {
        Ok(Vec::new())
    }

    /// Adds multiple peers to the blocklist and returns the updated entries.
    fn blocklist_add_many(
        &self,
        _entries: &[(String, String)],
    ) -> Result<Vec<(String, String)>, BackendError> {
        Ok(Vec::new())
    }

    /// Constructs a [`GameEntry`] for a standalone executable path.
    fn loose_game(&self, exe: &Path, source: GameSource) -> GameEntry {
        let dir = exe.parent().unwrap_or(Path::new("")).to_path_buf();
        let name = exe
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        GameEntry {
            name,
            exe: exe.to_path_buf(),
            dir,
            source,
            cover: None,
            art: None,
        }
    }
}

/// Default no-op [`AppBackend`] for standalone unit tests.
#[derive(Default)]
pub struct NoopAppBackend;

impl AppBackend for NoopAppBackend {}
