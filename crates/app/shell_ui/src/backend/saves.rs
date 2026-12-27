//! Per-player save discovery, backup, restore, copy, swap, and reset operations.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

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

/// Backend operations for inspecting and managing per-player game saves.
pub trait SavesBackend: Send + Sync + 'static {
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
        Err(SaveOpError::Io("not supported".into()))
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
        Err(SaveOpError::Io("not supported".into()))
    }
    /// Resets saves for `slot`.
    fn reset_save(
        &self,
        _key: &str,
        _exe: &Path,
        _game_dir: Option<&Path>,
        _slot: u32,
    ) -> Result<(), SaveOpError> {
        Err(SaveOpError::Io("not supported".into()))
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
}
