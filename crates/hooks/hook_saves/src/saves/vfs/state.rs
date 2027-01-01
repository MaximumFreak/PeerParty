//! Process-global save VFS routing state and path resolution helpers.
//!
//! Leaf module: `vfs` and `vfs::watch` depend downward on `super::state` rather than
//! creating a `vfs` <-> `vfs::watch` cycle.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, LazyLock};

use peerparty_core::sync::{RwLock, traced};
use peerparty_protocol::saves::{CompiledRoots, Discovered, Roots};

/// What the game is doing with a path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Intent {
    /// Reading or looking: opening to read, attributes, a listing.
    Read,
    /// Writing what's there, or creating it if missing (`OPEN_ALWAYS`, `CREATE_NEW`,
    /// `WritePrivateProfileString`): in the game's folder, an existing file is copied in first.
    Write,
    /// Modifying an existing file without creating one (`OPEN_EXISTING` with write access,
    /// `TRUNCATE_EXISTING`, `SetFileAttributes`): in the game's folder, an existing file is
    /// copied in first, while a whiteouted or missing file stays absent.
    WriteExisting,
    /// Making it anew (created, truncated, a copy's or move's destination).
    Create,
    /// Making a folder.
    Mkdir,
    /// Deleting a file.
    Delete,
    /// Removing a folder.
    RemoveDir,
    /// The source of a move: written (copied in first), then gone (`gone`).
    MoveFrom,
}

impl Intent {
    pub(super) fn writes(self) -> bool {
        !matches!(self, Intent::Read)
    }
}

/// Where the game's call goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    /// The path as the game gave it.
    Same,
    /// This path instead (full).
    To(String),
    /// Nothing to do, and the call is answered done (a delete of a file in the game's
    /// folder the player never had: it's gone for the player, player 1 keeps it).
    Done,
}

/// A copy's place: which player, and its folders.
pub struct State {
    /// 0: player 1 (watching only); 1 and up: a later player's own.
    pub slot: u32,
    /// Save root directories configured for this game.
    pub roots: Roots,
    /// Precompiled matchers derived from `roots`.
    pub compiled: CompiledRoots,
    /// Game identifier used to scope discovered save paths.
    pub game: String,
    /// `player-N`, and its `fs`.
    pub player: PathBuf,
    /// Redirected filesystem directory backing this player's saves.
    pub fs: PathBuf,
    /// Player 1's folder (`discovered.txt`).
    pub first: PathBuf,
    /// Whether player 1's saves should be copied into this player's folder on first access.
    pub seed: bool,
}

fn init_seeded() -> traced::Mutex<HashSet<String>> {
    traced::Mutex::new("saves.vfs.seeded", HashSet::new())
}

fn init_noted() -> traced::Mutex<HashSet<Discovered>> {
    traced::Mutex::new("saves.vfs.noted", HashSet::new())
}

fn init_noted_registry() -> traced::Mutex<HashSet<String>> {
    traced::Mutex::new("saves.vfs.noted_registry", HashSet::new())
}

fn init_whiteouts_io() -> traced::Mutex<()> {
    traced::Mutex::new("saves.vfs.whiteouts_io", ())
}

/// Process-global save VFS routing, copy-up, whiteout, and discovery state.
///
/// # Lock ordering
/// Lock-free `Acquire`/`Release` fast-path flags (`vfs_active`, `own_any`, `whiteouts_any`,
/// `noted_game_dir_any`) gate `RwLock` reads on hooked Win32 file/registry paths so empty
/// sets never contend on a lock or risk loader-lock recursion:
/// 1. `crate::saves::state::STATE.copying` -> `seeded` / `own` / `whiteouts` (in `first_use`
///    and `game_dir_route`, serializing initial seeding and copy-up).
/// 2. `whiteouts_io` -> `whiteouts` (read-only snapshot in `save_whiteouts`, dropped before
///    `write_whole` runs under `whiteouts_io` and `Busy`).
/// 3. `noted_game_dir` (write) -> `noted_registry` (only in `load_noted`).
/// 4. `state`, `own`, `whiteouts`, `noted` — independent locks, never nested with each
///    other. Write guards update their paired `*_any` / `vfs_active` atomic with `Release`
///    before releasing the write lock.
///
/// Never hold any VFS lock (other than `whiteouts_io` in `save_whiteouts`, which runs under
/// `Busy`) across Win32 file/registry I/O that could re-enter hooks.
pub(super) struct VfsState {
    pub(super) state: RwLock<Option<Arc<State>>>,
    pub(super) vfs_active: AtomicBool,
    /// Seed roots handled this run (lowercase `zone\rel`).
    pub(super) seeded: LazyLock<traced::Mutex<HashSet<String>>>,
    /// Paths in the game's folder (lowercase rel) the player has a file or folder of its own
    /// for, and the ones it deleted.
    pub(super) own: LazyLock<RwLock<HashSet<String>>>,
    pub(super) own_any: AtomicBool,
    pub(super) whiteouts: LazyLock<RwLock<HashSet<String>>>,
    pub(super) whiteouts_any: AtomicBool,
    /// Serializes `save_whiteouts` snapshot + `write_whole` so an older snapshot cannot
    /// overwrite a newer one.
    pub(super) whiteouts_io: LazyLock<traced::Mutex<()>>,
    /// Player 1's lines noted this run (`discovered.txt` holds them all).
    pub(super) noted: LazyLock<traced::Mutex<HashSet<Discovered>>>,
    pub(super) listing_gap: AtomicBool,
    /// Folders in the game's folder player 1 wrote saves into (from `discovered.txt`): a
    /// later player doesn't read through to them.
    pub(super) noted_game_dir: LazyLock<RwLock<HashSet<String>>>,
    pub(super) noted_game_dir_any: AtomicBool,
    /// Registry keys player 1's game was seen writing (`Software\<vendor>\<product>`,
    /// lowercase): a later player never reads them through (registry.rs).
    pub(super) noted_registry: LazyLock<traced::Mutex<HashSet<String>>>,
}

impl VfsState {
    const fn new() -> Self {
        Self {
            state: RwLock::new(None),
            vfs_active: AtomicBool::new(false),
            seeded: LazyLock::new(init_seeded),
            own: LazyLock::new(RwLock::default),
            own_any: AtomicBool::new(false),
            whiteouts: LazyLock::new(RwLock::default),
            whiteouts_any: AtomicBool::new(false),
            whiteouts_io: LazyLock::new(init_whiteouts_io),
            noted: LazyLock::new(init_noted),
            listing_gap: AtomicBool::new(false),
            noted_game_dir: LazyLock::new(RwLock::default),
            noted_game_dir_any: AtomicBool::new(false),
            noted_registry: LazyLock::new(init_noted_registry),
        }
    }
}

pub(super) static VFS: VfsState = VfsState::new();

/// The copy's state, once `start` ran.
pub fn state() -> Option<Arc<State>> {
    VFS.state.read().clone()
}

/// Resolves a NUL-terminated wide path via `GetFullPathNameW` and passes the UTF-8 path
/// to `f`, using stack buffers on the common ASCII path (< 1024 code units) to avoid any
/// heap allocation.
///
/// # Safety
/// `w` must be a valid pointer to a NUL-terminated UTF-16 string readable for the duration
/// of this call.
pub(super) unsafe fn with_full_path_raw<R>(w: *const u16, f: impl FnOnce(&str) -> R) -> Option<R> {
    use windows_sys::Win32::Storage::FileSystem::GetFullPathNameW;
    let mut stack = [0u16; 1024];
    // SAFETY: `w` is valid per caller contract and `stack` is writable for `stack.len()` UTF-16 code units.
    let n = unsafe {
        GetFullPathNameW(
            w,
            stack.len() as u32,
            stack.as_mut_ptr(),
            std::ptr::null_mut(),
        )
    } as usize;
    if n == 0 {
        return None;
    }
    if let Some(slice) = stack.get(..n) {
        if slice.iter().all(|c| *c <= 0x7f) {
            let mut ascii = [0u8; 1024];
            for (dst, src) in ascii.iter_mut().zip(slice) {
                *dst = *src as u8;
            }
            if let Some(s) = ascii.get(..n).and_then(|b| std::str::from_utf8(b).ok()) {
                return Some(f(s));
            }
        }
        let s = String::from_utf16_lossy(slice);
        return Some(f(&s));
    }
    if n > 1 << 16 {
        return None;
    }
    let mut buf = vec![0u16; n + 1];
    loop {
        // SAFETY: `w` is valid per caller contract and `buf` is writable for `buf.len()` UTF-16 code units.
        let m = unsafe {
            GetFullPathNameW(w, buf.len() as u32, buf.as_mut_ptr(), std::ptr::null_mut())
        } as usize;
        if m == 0 || m > 1 << 16 {
            return None;
        }
        if let Some(slice) = buf.get(..m)
            && m < buf.len()
        {
            let s = String::from_utf16_lossy(slice);
            return Some(f(&s));
        }
        buf.resize(m + 1, 0);
    }
}

/// The full path of `path` (relative to the current folder, `..` resolved), any length.
pub fn full_path(path: &str) -> Option<String> {
    let w: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
    // SAFETY: `w` is a live NUL-terminated UTF-16 buffer for the duration of this call.
    unsafe { with_full_path_raw(w.as_ptr(), str::to_owned) }
}
