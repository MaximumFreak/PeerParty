//! Game library discovery, compatibility inspection, icons, and thumbnails.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};

pub use peerparty_protocol::detect::{CompatInfo, DetectedSdk};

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

/// Backend operations for game library scanning, compatibility inspection, and artwork loading.
pub trait LibraryBackend: Send + Sync + 'static {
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
    /// Constructs a [`GameEntry`] for a standalone executable path.
    fn loose_game(&self, exe: &Path, source: GameSource) -> GameEntry {
        let dir = exe.parent().unwrap_or(Path::new("")).to_path_buf();
        let name = exe
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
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
