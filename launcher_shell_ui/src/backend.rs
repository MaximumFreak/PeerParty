//! Narrow backend trait and UI-facing DTOs decoupling `launcher_shell_ui` from the
//! `launcher` binary crate (`launcher_scan`, `launcher_steamos`, `update`, `log_upload`,
//! `platform`, `launch`, `cli`, `covers`, `rfd`).

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, SystemTime};

use eframe::egui;
use peerparty_launcher_rt::launch_types::SlotInput;
pub use peerparty_launcher_rt::store::UpdateChannel;
use peerparty_launcher_rt::store::{GameOptions, Prefs};
use peerparty_launcher_sys::diagnostics::RunDiagnosis;

/// Where a discovered game came from.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum GameSource {
    Steam,
    Epic,
    Gog,
    Xbox,
    Folder,
    Added,
}

impl GameSource {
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
    pub name: String,
    pub exe: PathBuf,
    pub dir: PathBuf,
    pub source: GameSource,
    pub cover: Option<PathBuf>,
    pub art: Option<PathBuf>,
}

/// Incremental library scan event.
pub enum ScanEvent {
    Game(GameEntry),
    Done,
}

/// Multiplayer SDK detected in a game's folder.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DetectedSdkKind {
    Steamworks,
    Eos,
    PlayFab,
    Galaxy,
    Photon,
    Ugs,
    Vivox,
}

impl DetectedSdkKind {
    pub fn label(self) -> &'static str {
        match self {
            DetectedSdkKind::Steamworks => "Steamworks",
            DetectedSdkKind::Eos => "EOS",
            DetectedSdkKind::PlayFab => "PlayFab",
            DetectedSdkKind::Galaxy => "GOG Galaxy",
            DetectedSdkKind::Photon => "Photon",
            DetectedSdkKind::Ugs => "Unity Gaming Services",
            DetectedSdkKind::Vivox => "Vivox",
        }
    }
}

/// Static compatibility scan result for one installed game.
#[derive(Clone, Debug, Default)]
pub struct CompatInfo {
    pub sdks: Vec<DetectedSdkKind>,
    pub anticheat: Option<String>,
}

impl CompatInfo {
    pub fn is_multiplayer_ready(&self) -> bool {
        self.anticheat.is_none() && !self.sdks.is_empty()
    }

    pub fn sdk_summary(&self) -> String {
        let mut out = String::new();
        for (i, sdk) in self.sdks.iter().enumerate() {
            if i > 0 {
                out.push_str(" \u{00B7} ");
            }
            out.push_str(sdk.label());
        }
        out
    }
}

/// Result of checking whether a Steam game has `steam_appid.txt`.
#[derive(Clone, Debug, Default)]
pub struct SteamIdLook {
    pub uses_steam: bool,
    pub programs: Vec<PathBuf>,
}

/// Decoded RGBA icon bitmap.
#[derive(Clone, Debug)]
pub struct RgbaImageData {
    pub rgba: Vec<u8>,
    pub w: u32,
    pub h: u32,
}

/// Kind of per-player save data found for a game.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SaveSourceKind {
    Files,
    Prefs,
    Steam,
    Eos,
    Galaxy,
    PlayFab,
    Ugs,
}

impl SaveSourceKind {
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

#[derive(Clone, Debug)]
pub struct SaveBackupInfo {
    pub id: String,
    pub label: String,
    pub created: SystemTime,
    pub size: u64,
}

#[derive(Clone, Debug)]
pub struct SavePlayerInfo {
    pub slot: u32,
    pub files: usize,
    pub bytes: u64,
    pub newest: Option<SystemTime>,
    pub kinds: Vec<SaveSourceKind>,
    pub backups: Vec<SaveBackupInfo>,
    pub folder: Option<PathBuf>,
    pub running: bool,
}

impl SavePlayerInfo {
    pub fn has_saves(&self) -> bool {
        !self.kinds.is_empty()
    }
}

#[derive(Clone, Debug)]
pub struct GameSavesData {
    pub id: String,
    pub identity: PathBuf,
    pub players: Vec<SavePlayerInfo>,
}

#[derive(Clone, Debug)]
pub enum SaveOpError {
    Running(u32),
    Same,
    BadPlayer(u32),
    TooBig { what: String, mb: u64 },
    NoBackup(String),
    Io(String),
}

impl std::fmt::Display for SaveOpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SaveOpError::Running(p) => write!(f, "Player {p} is running"),
            SaveOpError::Same => write!(f, "Same player"),
            SaveOpError::BadPlayer(p) => write!(f, "Invalid player {p}"),
            SaveOpError::TooBig { what, mb } => write!(f, "{what} is too large ({mb} MB)"),
            SaveOpError::NoBackup(name) => write!(f, "Backup not found: {name}"),
            SaveOpError::Io(e) => write!(f, "{e}"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct UpdateRelease {
    pub version: String,
    pub tag: String,
    pub url: String,
    pub notes: String,
    pub asset_url: Option<String>,
    pub asset_name: Option<String>,
    pub asset_size: Option<u64>,
    pub sha256: Option<String>,
    pub prerelease: bool,
    pub installable: bool,
}

impl UpdateRelease {
    pub fn installable(&self) -> bool {
        self.installable
    }
}

#[derive(Clone, Debug)]
pub enum UpdateStatus {
    Checking,
    UpToDate,
    Available(UpdateRelease),
    Downloading(UpdateRelease, u64, Option<u64>),
    Ready(UpdateRelease, PathBuf),
    Restarting,
    Failed(String),
}

#[derive(Clone, Debug)]
pub struct RoomCodeInfo {
    pub normalized: String,
    pub fingerprint: String,
}

#[derive(Clone, Debug)]
pub struct UpdatePreview {
    pub channel: UpdateChannel,
    pub status: UpdateStatus,
}

#[derive(Clone, Debug)]
pub enum LogUploadStatus {
    Idle,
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

#[derive(Clone, Debug)]
pub struct SteamosInstallReport {
    pub registered: bool,
    pub profiles_updated: usize,
    pub summary: String,
}

#[derive(Clone)]
pub struct LaunchArgsRequest<'a> {
    pub exe: &'a Path,
    pub game_dir: Option<&'a Path>,
    pub game_name: &'a str,
    pub options: &'a GameOptions,
    pub prefs: &'a Prefs,
    pub player: u8,
    pub split_players: u8,
    pub slot_inputs: &'a [SlotInput],
    pub app_id: Option<u32>,
}

/// Narrow backend interface implemented by the `launcher` binary crate so `ShellUi`
/// owns all desktop & in-game UI panels without depending on `launcher_scan`,
/// `launcher_steamos`, `image`, `rfd`, or OS launch/update internals.
pub trait LauncherBackend: Send + Sync + 'static {
    fn version_tag(&self) -> String {
        format!("v{}", env!("CARGO_PKG_VERSION"))
    }
    fn current_version(&self) -> String {
        env!("CARGO_PKG_VERSION").to_string()
    }
    fn install_image_loaders(&self, _ctx: &egui::Context) {}
    fn user_name(&self) -> String {
        "Player".to_string()
    }
    fn logs_dir(&self) -> PathBuf {
        peerparty_launcher_rt::os::data_dir().join("logs")
    }
    fn data_dir(&self) -> PathBuf {
        peerparty_launcher_rt::os::data_dir()
    }
    fn open_url(&self, _url: &str) {}
    fn reveal(&self, _path: &Path) {}
    fn in_front(&self) -> bool {
        true
    }
    fn set_background(&self, _back: bool) {}
    fn close_game(&self, _pid: u32) -> bool {
        false
    }
    fn pick_folder(&self, _title: &str) -> Option<PathBuf> {
        None
    }
    fn pick_exe(&self, _dir: Option<&Path>, _title: &str) -> Option<PathBuf> {
        None
    }
    fn pick_save_bat(&self, _dir: &Path, _default_name: &str, _title: &str) -> Option<PathBuf> {
        None
    }
    fn pick_save_backup_dir(&self, _title: &str) -> Option<PathBuf> {
        None
    }

    fn scan_library(
        &self,
        _folders: &[PathBuf],
        _wake: Box<dyn Fn() + Send + Sync>,
    ) -> Receiver<ScanEvent> {
        let (tx, rx) = channel();
        let _ = tx.send(ScanEvent::Done);
        rx
    }

    fn inspect_compat(&self, _exe: &Path, _dir: &Path) -> CompatInfo {
        CompatInfo::default()
    }
    fn find_game_root(&self, _exe: &Path, _folders: &[PathBuf]) -> Option<(PathBuf, bool)> {
        None
    }
    fn list_programs(&self, _dir: &Path) -> Vec<PathBuf> {
        Vec::new()
    }
    fn root_programs(&self, _root: &Path) -> Vec<PathBuf> {
        Vec::new()
    }
    fn steam_id_check(&self, _exe: &Path, _dir: &Path) -> (SteamIdLook, bool) {
        (SteamIdLook::default(), false)
    }
    fn steam_id_missing(&self, _look: &SteamIdLook, _exe: &Path) -> bool {
        false
    }
    fn load_image_thumbnail(&self, _path: &Path, _size: u32) -> Option<RgbaImageData> {
        None
    }
    fn load_icon_rgba(
        &self,
        _exe: &Path,
        _png: Option<&Path>,
        _size: usize,
    ) -> Option<RgbaImageData> {
        None
    }

    fn inspect_saves(
        &self,
        _key: &str,
        _exe: &Path,
        _game_dir: Option<&Path>,
    ) -> (Vec<SavePlayerInfo>, bool) {
        (Vec::new(), false)
    }
    fn has_later_player_saves(&self, _key: &str) -> bool {
        false
    }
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
    fn reset_save(
        &self,
        _key: &str,
        _exe: &Path,
        _game_dir: Option<&Path>,
        _slot: u32,
    ) -> Result<(), SaveOpError> {
        Ok(())
    }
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
    fn clean_save_backups(
        &self,
        _key: &str,
        _exe: &Path,
        _game_dir: Option<&Path>,
        _slot: u32,
    ) -> usize {
        0
    }
    fn add_save_folder(
        &self,
        _key: &str,
        _exe: &Path,
        _game_dir: Option<&Path>,
        _dir: &Path,
    ) -> Result<(), SaveOpError> {
        Err(SaveOpError::Io("not supported".into()))
    }

    fn build_launch_args(&self, _req: LaunchArgsRequest<'_>) -> Vec<String> {
        Vec::new()
    }
    fn crt_quote(&self, arg: &str) -> String {
        arg.to_string()
    }
    fn spawn_session(
        &self,
        _args: Vec<String>,
        _on_exit: Box<dyn FnOnce(Option<i32>, String) + Send>,
    ) -> Result<u32, std::io::Error> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "spawn_session unsupported in NoopLauncherBackend",
        ))
    }
    fn signal_invite(&self, _accept: bool) -> bool {
        false
    }

    fn update_status(&self) -> Option<UpdateStatus> {
        None
    }
    fn update_available(&self) -> Option<UpdateRelease> {
        None
    }
    fn update_busy(&self) -> bool {
        false
    }
    fn update_in_addon(&self) -> bool {
        false
    }
    fn update_now_secs(&self) -> u64 {
        0
    }
    fn update_every_secs(&self) -> u64 {
        86_400
    }
    fn update_preview(&self) -> Option<UpdatePreview> {
        None
    }
    fn update_check(&self, _channel: UpdateChannel, _wake: Box<dyn Fn() + Send + Sync>) {}
    fn update_download(&self, _release: &UpdateRelease, _wake: Box<dyn Fn() + Send + Sync>) {}
    fn update_install(&self, _release: &UpdateRelease, _path: &Path) -> bool {
        false
    }
    fn update_cancel(&self) {}
    fn update_reset(&self) {}

    fn log_upload_status(&self) -> Option<LogUploadStatus> {
        None
    }
    fn log_upload_has_saved_token(&self) -> bool {
        false
    }
    fn log_upload_recent_count(&self) -> usize {
        0
    }
    fn start_log_upload(&self, _wake: Box<dyn Fn() + Send + Sync>) {}
    fn cancel_log_upload(&self) {}
    fn sign_out_log_upload(&self) {}

    fn analyze_run_logs(
        &self,
        _exe: &Path,
        _started: SystemTime,
        _dur: Duration,
        _code: Option<i32>,
        _stderr: &str,
        _official_servers: bool,
        _user_closed: bool,
    ) -> Option<RunDiagnosis> {
        None
    }

    fn steamos_is_steamos(&self) -> bool {
        false
    }
    fn steamos_is_registered(&self) -> bool {
        false
    }
    fn steamos_build_id(&self) -> String {
        self.version_tag()
    }
    fn steamos_prompt_should_show(
        &self,
        _on_steamos: bool,
        _registered: bool,
        _dismissed: bool,
        _dismissed_ver: Option<&str>,
    ) -> bool {
        false
    }
    fn steamos_install_self(&self) -> Result<SteamosInstallReport, String> {
        Err("steamos install unsupported".into())
    }
    fn steamos_sync_if_needed(&self) -> Option<Result<String, String>> {
        None
    }
    fn steamos_should_open_osk(&self, _typing: bool, _pad_mode: bool) -> bool {
        false
    }

    fn linux_in_gamescope(&self) -> bool {
        false
    }
    fn linux_suspend_secs(&self) -> u64 {
        0
    }
    fn linux_connected_drm_count(&self) -> usize {
        1
    }
    fn linux_connected_drm_displays(&self) -> Vec<peerparty_launcher_rt::display::MonitorInfo> {
        Vec::new()
    }
    fn linux_audio_sinks(&self) -> Vec<(String, String)> {
        Vec::new()
    }
    fn linux_can_handoff_to_plasma(&self) -> bool {
        false
    }
    fn linux_check_and_run_handoff(
        &self,
        _game_name: &str,
        _source: GameSource,
        _official_servers: bool,
        _exe: &Path,
        _args: &[String],
        _split_layout: &str,
        _split_custom_layout: &str,
        _split_monitor: u8,
        _players: u8,
    ) -> Result<bool, String> {
        Ok(false)
    }
    fn set_gamescope_launcher_focus(&self, _focused: bool) {}

    fn generate_room_code(&self) -> String {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        format!("TEST-{n:04X}-{:04X}", n.wrapping_mul(0x9E37) & 0xFFFF)
    }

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

    fn blocklist_len(&self) -> usize {
        0
    }

    #[expect(
        clippy::result_unit_err,
        reason = "trait signature reports failure without structured error payload"
    )]
    fn blocklist_clear(&self) -> Result<Vec<(String, String)>, ()> {
        Ok(Vec::new())
    }

    #[expect(
        clippy::result_unit_err,
        reason = "trait signature reports failure without structured error payload"
    )]
    fn blocklist_add_many(
        &self,
        _entries: &[(String, String)],
    ) -> Result<Vec<(String, String)>, ()> {
        Ok(Vec::new())
    }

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

/// Default no-op [`LauncherBackend`] for standalone unit tests.
#[derive(Default)]
pub struct NoopLauncherBackend;

impl LauncherBackend for NoopLauncherBackend {}
