//! A later player's own saves (players 2–4), and where player 1's are.
//!
//! In a later player's copy, a path the game uses that falls in a save zone
//! (protocol/src/saves.rs `classify`) is sent to the same path in the player's own folder,
//! `<data>\saves\<game>\player-N\fs\<Zone>\...`, never beside player 1's:
//!
//! - **Windows' data folders, Steam's userdata, folders the player named**: the player's
//!   folder only, nothing read through from player 1's. A folder the game writes into is
//!   made when the game first writes there (a game takes `persistentDataPath` to exist
//!   because player 1's does). With "Start new players from Player 1's saves" (`SAVE_SEED`)
//!   a game's folder (`seed_root`) the player has none of yet starts as a copy of player
//!   1's, the first time the game touches it (the launcher copies the ones it knows of
//!   before the game starts; this is for the rest).
//! - **The game's own folder**: read through. The player reads the game's files there
//!   until it writes one: then the file is copied into its folder first and the write
//!   goes there (and every read after). A file it deletes is noted (`whiteouts.txt`) and
//!   is gone for it, still there for player 1. Folders named for saves (`Saves`,
//!   `Profile`, `SteamData`...) aren't read through: the player's own or nothing. The
//!   game's files are never written.
//!
//! In player 1's copy with `SAVE_WATCH`, nothing is redirected: the zone folders the game
//! writes to are noted in `player-1\discovered.txt`, for the launcher to copy them to
//! other players.
//!
//! An older PeerParty kept a later player's save beside player 1's (`<save>.peerparty-N`):
//! the first time a game's folder is used here with none of its own yet, such a folder
//! is copied in, so that progress carries over.

use peerparty_core::sync::{RwLock, traced};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};

use peerparty_protocol::saves::{self as layout, CompiledRoots, Discovered, Roots, Zone};

use crate::log;

mod watch;
#[cfg(test)]
use watch::real_root;
use watch::{first_use, watch};
pub use watch::{listing_gap, load_noted, note, noted_registry, written_by_first};

#[cfg(test)]
pub(crate) mod tests;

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
    fn writes(self) -> bool {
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

/// Process-global save VFS routing, copy-up, whiteout, and discovery state.
///
/// # Lock ordering
/// Lock-free `Acquire`/`Release` fast-path flags (`vfs_active`, `own_any`, `whiteouts_any`,
/// `noted_game_dir_any`) gate `RwLock` reads on hooked Win32 file/registry paths so empty
/// sets never contend on a lock or risk loader-lock recursion:
/// 1. `super::STATE.copying` -> `seeded` / `own` / `whiteouts` (in `first_use` and
///    `game_dir_route`, serializing initial seeding and copy-up).
/// 2. `noted_game_dir` (write) -> `noted_registry` (only in `load_noted`).
/// 3. `state`, `own`, `whiteouts`, `noted` — independent locks, never nested with each
///    other. Write guards update their paired `*_any` / `vfs_active` atomic with `Release`
///    before releasing the write lock.
///
/// Never hold any VFS lock across Win32 file/registry I/O that could re-enter hooks.
struct VfsState {
    state: RwLock<Option<Arc<State>>>,
    vfs_active: AtomicBool,
    /// Seed roots handled this run (lowercase `zone\rel`).
    seeded: LazyLock<traced::Mutex<HashSet<String>>>,
    /// Paths in the game's folder (lowercase rel) the player has a file or folder of its own
    /// for, and the ones it deleted.
    own: LazyLock<RwLock<HashSet<String>>>,
    own_any: AtomicBool,
    whiteouts: LazyLock<RwLock<HashSet<String>>>,
    whiteouts_any: AtomicBool,
    /// Player 1's lines noted this run (`discovered.txt` holds them all).
    noted: LazyLock<traced::Mutex<HashSet<Discovered>>>,
    listing_gap: AtomicBool,
    /// Folders in the game's folder player 1 wrote saves into (from `discovered.txt`): a
    /// later player doesn't read through to them.
    noted_game_dir: LazyLock<RwLock<HashSet<String>>>,
    noted_game_dir_any: AtomicBool,
    /// Registry keys player 1's game was seen writing (`Software\<vendor>\<product>`,
    /// lowercase): a later player never reads them through (registry.rs).
    noted_registry: LazyLock<traced::Mutex<HashSet<String>>>,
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
            noted: LazyLock::new(init_noted),
            listing_gap: AtomicBool::new(false),
            noted_game_dir: LazyLock::new(RwLock::default),
            noted_game_dir_any: AtomicBool::new(false),
            noted_registry: LazyLock::new(init_noted_registry),
        }
    }
}

static VFS: VfsState = VfsState::new();
/// A file in the game's folder bigger than this isn't copied in on a write (a game
/// opening its archives for writing): the player shares the game's.
const COPY_UP_MAX: u64 = 256 << 20;

/// Fast lock-free check for whether `start` has populated `STATE`.
pub fn active() -> bool {
    VFS.vfs_active.load(Ordering::Acquire)
}

/// The copy's state, once `start` ran.
pub fn state() -> Option<Arc<State>> {
    VFS.state.read().clone()
}

/// This game's id for its saves: the launcher's, else one from the exe's path.
pub fn game_id() -> String {
    crate::config::HookConfig::global()
        .saves
        .save_game
        .clone()
        .unwrap_or_else(|| {
            let exe = std::env::current_exe()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            layout::game_id(&exe)
        })
}

/// The real folders the zones start at, in this process.
pub fn roots() -> Roots {
    let c = crate::config::HookConfig::global();
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
    let profile = env("USERPROFILE");
    let under_profile = |rest: &str| {
        profile
            .as_ref()
            .map(|p| format!("{}\\{rest}", p.trim_end_matches('\\')))
    };
    let mut shared: Vec<String> = ["TEMP", "TMP"].iter().filter_map(|k| env(k)).collect();
    shared.extend(
        crate::util::local_store::peerparty_dir().map(|d| d.to_string_lossy().into_owned()),
    );
    shared.extend(
        [
            &c.sdk.galaxy_dir,
            &c.sdk.playfab_dir,
            &c.sdk.ugs_dir,
            &c.sdk.rallyhere_dir,
            &c.sdk.demonware_dir,
            &c.log.log_dir,
        ]
        .into_iter()
        .flatten()
        .map(|d| d.to_string_lossy().into_owned()),
    );
    shared.extend(c.saves.shared_save_paths.iter().cloned());
    let game_dir = c.process.game_root.clone().or_else(|| {
        std::env::current_exe()
            .ok()?
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
    });
    Roots {
        local_low: shell_folder("{A520A1A4-1780-4FF6-BD18-167343C5AF16}")
            .or_else(|| under_profile(r"AppData\LocalLow")),
        local: env("LOCALAPPDATA").or_else(|| shell_folder("Local AppData")),
        roaming: env("APPDATA").or_else(|| shell_folder("AppData")),
        documents: shell_folder("Personal").or_else(|| under_profile("Documents")),
        saved_games: shell_folder("{4C5C32FF-BB9D-43B0-B5B4-2D72E54EAAA4}")
            .or_else(|| under_profile("Saved Games")),
        game_dir,
        extra: c.saves.save_paths.clone(),
        shared,
    }
}

/// One of the user's folders as Explorer has it (`User Shell Folders`, expanded): the
/// Documents folder may be moved (to another drive, a synced folder) and still be the one
/// games use.
fn shell_folder(name: &str) -> Option<String> {
    use windows_sys::Win32::System::Registry::{
        HKEY_CURRENT_USER, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegGetValueW,
    };
    let w = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let key = w(r"Software\Microsoft\Windows\CurrentVersion\Explorer\User Shell Folders");
    let value = w(name);
    let mut buf = vec![0u16; 1024];
    let mut len = (buf.len() * 2) as u32;
    // SAFETY: `key` and `value` are NUL-terminated UTF-16 buffers, `buf` is a live writable
    // buffer whose byte capacity is passed in `len`, and `flags` restricts output to string types.
    let rc = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ,
            std::ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut len,
        )
    };
    if rc != 0 {
        return None;
    }
    let n = (len as usize / 2).min(buf.len());
    let s = String::from_utf16_lossy(&buf[..n])
        .trim_end_matches('\0')
        .to_string();
    (!s.is_empty() && !s.contains('%')).then_some(s)
}

/// Sets this copy up as `slot`'s (0: player 1, watching when asked). Again with another
/// slot (the LAN gave it another), the folders follow.
pub fn start(slot: u32) {
    let _busy = Busy::enter();
    let Some(data) = crate::util::local_store::peerparty_dir() else {
        log!(
            "saves: no folder for PeerParty's data; player {}'s saves aren't kept apart",
            slot + 1
        );
        return;
    };
    let c = crate::config::HookConfig::global();
    let game = game_id();
    let roots = roots();
    let compiled = CompiledRoots::new(&roots);
    let st = State {
        slot,
        player: layout::player_dir(&data, &game, slot),
        fs: layout::fs_dir(&data, &game, slot),
        first: layout::player_dir(&data, &game, 0),
        roots,
        compiled,
        game,
        seed: c.saves.save_seed || c.saves.copy_saves,
    };
    crate::saves::lock_sdk(&VFS.seeded, "saves.vfs.seeded").clear();
    crate::saves::lock_sdk(&VFS.noted, "saves.vfs.noted").clear();
    {
        let mut g = VFS.noted_game_dir.write();
        g.clear();
        VFS.noted_game_dir_any.store(false, Ordering::Release);
    }
    crate::saves::lock_sdk(&VFS.noted_registry, "saves.vfs.noted_registry").clear();
    let show = |o: &Option<String>| o.clone().unwrap_or_else(|| "unknown".into());
    if slot == 0 {
        {
            let mut own = VFS.own.write();
            own.clear();
            VFS.own_any.store(false, Ordering::Release);
        }
        {
            let mut w = VFS.whiteouts.write();
            w.clear();
            VFS.whiteouts_any.store(false, Ordering::Release);
        }
        log!(
            "saves: player 1 keeps the real folders; where the game writes its saves is noted in {}",
            st.first.join(layout::DISCOVERED).display()
        );
    } else {
        log!(
            "saves: player {}'s saves are its own, in {} (game {}): LocalLow {}, Local {}, Roaming {}, Documents {}, Saved Games {}; the game's folder {} is read through; {}",
            slot + 1,
            st.fs.display(),
            st.game,
            show(&st.roots.local_low),
            show(&st.roots.local),
            show(&st.roots.roaming),
            show(&st.roots.documents),
            show(&st.roots.saved_games),
            show(&st.roots.game_dir),
            if st.seed {
                "a game folder it has none of yet starts as a copy of player 1's"
            } else {
                "it starts with none of player 1's (fresh)"
            }
        );
        if !st.roots.extra.is_empty() {
            log!(
                "saves: player {}'s folders named for the game: {}",
                slot + 1,
                st.roots.extra.join("; ")
            );
        }
        load_game_dir_files(&st);
    }
    let mut state_guard = VFS.state.write();
    *state_guard = Some(Arc::new(st));
    VFS.vfs_active.store(true, Ordering::Release);
}

/// What the player has in the game's folder already, and what it deleted there.
fn load_game_dir_files(st: &State) {
    let base = st.fs.join(Zone::GameDir.dir_name());
    let mut own = VFS.own.write();
    own.clear();
    fn walk(base: &Path, p: &Path, own: &mut HashSet<String>, left: &mut usize) {
        for e in std::fs::read_dir(p).into_iter().flatten().flatten() {
            if *left == 0 {
                return;
            }
            *left -= 1;
            let path = e.path();
            if e.file_name().to_string_lossy().ends_with(".peerparty-copy") {
                continue;
            }
            if let Ok(rel) = path.strip_prefix(base) {
                own.insert(rel.to_string_lossy().to_lowercase());
            }
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                walk(base, &path, own, left);
            }
        }
    }
    walk(&base, &base, &mut own, &mut 20_000);
    VFS.own_any.store(!own.is_empty(), Ordering::Release);
    let mut w = VFS.whiteouts.write();
    w.clear();
    if let Ok(text) = std::fs::read_to_string(st.player.join(layout::WHITEOUTS)) {
        w.extend(
            text.lines()
                .map(|l| l.trim().to_lowercase())
                .filter(|l| !l.is_empty())
                .take(20_000),
        );
    }
    VFS.whiteouts_any.store(!w.is_empty(), Ordering::Release);
    if !own.is_empty() || !w.is_empty() {
        log!(
            "saves: player {} has {} files of its own in the game's folder, and deleted {} there",
            st.slot + 1,
            own.len(),
            w.len()
        );
    }
}

fn save_whiteouts(st: &State) {
    let text: String = {
        let w = VFS.whiteouts.read();
        let mut v: Vec<&String> = w.iter().collect();
        v.sort();
        v.into_iter().map(|l| format!("{l}\r\n")).collect()
    };
    let path = st.player.join(layout::WHITEOUTS);
    if let Err(e) = std::fs::create_dir_all(&st.player)
        .and_then(|()| super::write_whole(&path, text.as_bytes()))
    {
        log!("saves: {} couldn't be written ({e})", path.display());
    }
}

/// Resolves a NUL-terminated wide path via `GetFullPathNameW` and passes the UTF-8 path
/// to `f`, using stack buffers on the common ASCII path (< 1024 code units) to avoid any
/// heap allocation.
///
/// # Safety
/// `w` must be a valid pointer to a NUL-terminated UTF-16 string readable for the duration
/// of this call.
unsafe fn with_full_path_raw<R>(w: *const u16, f: impl FnOnce(&str) -> R) -> Option<R> {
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
    if n < stack.len() {
        let slice = &stack[..n];
        if slice.iter().all(|c| *c <= 0x7f) {
            let mut ascii = [0u8; 1024];
            for (dst, src) in ascii.iter_mut().zip(slice) {
                *dst = *src as u8;
            }
            if let Ok(s) = std::str::from_utf8(&ascii[..n]) {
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
        if m < buf.len() {
            let s = String::from_utf16_lossy(&buf[..m]);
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

/// A sandbox path as the game gets it: long ones with the Win32 long-path prefix, so a
/// path that fit for player 1 still opens for player 2 under a deeper folder.
fn as_game_path(p: &Path) -> String {
    let s = p.to_string_lossy().into_owned();
    if s.len() >= 248 && !s.starts_with(r"\\") {
        format!(r"\\?\{s}")
    } else {
        s
    }
}

fn ensure_parent(p: &Path) {
    if let Some(parent) = p.parent()
        && !parent.is_dir()
        && let Err(e) = std::fs::create_dir_all(parent)
    {
        log!("saves: {} couldn't be made ({e})", parent.display());
    }
}

use super::Busy;

/// Where the game's call with `path` goes (module comment). The file calls made here
/// pass straight through (`Busy`).
pub fn route(path: &str, intent: Intent) -> Route {
    let Some(st) = state() else {
        return Route::Same;
    };
    let _busy = Busy::enter();
    if st.slot == 0 {
        if intent.writes() {
            watch(&st, path);
        }
        return Route::Same;
    }
    let Some(full) = full_path(path) else {
        return Route::Same;
    };
    route_full(&st, &full, intent)
}

/// Wide-string fast path for `route`, avoiding the UTF-16 -> UTF-8 -> UTF-16 round-trip
/// (and skipping string decoding completely on Player 1 read-only calls).
///
/// # Safety
/// `name` must be null or a valid pointer to a NUL-terminated UTF-16 string readable for
/// the duration of this call.
pub(crate) unsafe fn route_w(name: *const u16, intent: Intent) -> Route {
    let Some(st) = state() else {
        return Route::Same;
    };
    let _busy = Busy::enter();
    if st.slot == 0 {
        if intent.writes()
            && let Some(path) = crate::sys::read::wstr(name as usize)
        {
            watch(&st, &path);
        }
        return Route::Same;
    }
    // SAFETY: `name` is valid (or null, which `GetFullPathNameW` rejects) per caller contract.
    unsafe { with_full_path_raw(name, |full| route_full(&st, full, intent)) }.unwrap_or(Route::Same)
}

fn route_full(st: &State, full: &str, intent: Intent) -> Route {
    let Some((zone, rel)) = st.compiled.classify_cow(full) else {
        return Route::Same;
    };
    if zone != Zone::GameDir {
        let sandbox = layout::sandbox_path(&st.fs, zone, &rel);
        first_use(st, zone, &rel, full);
        if matches!(
            intent,
            Intent::Write | Intent::Create | Intent::Mkdir | Intent::MoveFrom
        ) {
            ensure_parent(&sandbox);
        }
        return Route::To(as_game_path(&sandbox));
    }
    game_dir_route(st, &rel, full, intent)
}

/// Checks whether `rel` (lowercased) is in any of the active `GameDir` tracking sets
/// without heap-allocating for ASCII relative paths up to 512 bytes.
fn game_dir_tracked(rel: &str, any_noted: bool, any_own: bool, any_white: bool) -> bool {
    let check = |key: &str| {
        (any_noted && VFS.noted_game_dir.read().contains(key))
            || (any_own && VFS.own.read().contains(key))
            || (any_white && VFS.whiteouts.read().contains(key))
    };
    if rel.len() <= 512 && rel.is_ascii() {
        let mut buf = [0u8; 512];
        for (dst, src) in buf.iter_mut().zip(rel.as_bytes()) {
            *dst = src.to_ascii_lowercase();
        }
        if let Ok(key) = std::str::from_utf8(&buf[..rel.len()]) {
            return check(key);
        }
    }
    let key = rel.to_lowercase();
    check(&key)
}

/// The game's own folder: read through until written (module comment).
fn game_dir_route(st: &State, rel: &str, real: &str, intent: Intent) -> Route {
    enum WriteIntent {
        Write,
        WriteExisting,
        MoveFrom,
        Create,
        Mkdir,
        Delete,
        RemoveDir,
    }
    let write_intent = match intent {
        Intent::Read => {
            if layout::strict_in_game_dir(rel) {
                return Route::To(as_game_path(&layout::sandbox_path(
                    &st.fs,
                    Zone::GameDir,
                    rel,
                )));
            }
            let any_noted = VFS.noted_game_dir_any.load(Ordering::Acquire);
            let any_own = VFS.own_any.load(Ordering::Acquire);
            let any_white = VFS.whiteouts_any.load(Ordering::Acquire);
            if !any_noted && !any_own && !any_white {
                return Route::Same;
            }
            let redirect = game_dir_tracked(rel, any_noted, any_own, any_white);
            return if redirect {
                Route::To(as_game_path(&layout::sandbox_path(
                    &st.fs,
                    Zone::GameDir,
                    rel,
                )))
            } else {
                Route::Same
            };
        }
        Intent::Write => WriteIntent::Write,
        Intent::WriteExisting => WriteIntent::WriteExisting,
        Intent::MoveFrom => WriteIntent::MoveFrom,
        Intent::Create => WriteIntent::Create,
        Intent::Mkdir => WriteIntent::Mkdir,
        Intent::Delete => WriteIntent::Delete,
        Intent::RemoveDir => WriteIntent::RemoveDir,
    };
    let sandbox = layout::sandbox_path(&st.fs, Zone::GameDir, rel);
    let key = rel.to_lowercase();
    let strict = layout::strict_in_game_dir(rel)
        || (VFS.noted_game_dir_any.load(Ordering::Acquire)
            && VFS.noted_game_dir.read().contains(&key));
    let own = VFS.own_any.load(Ordering::Acquire) && VFS.own.read().contains(&key);
    let deleted = VFS.whiteouts_any.load(Ordering::Acquire) && VFS.whiteouts.read().contains(&key);
    let to = || Route::To(as_game_path(&sandbox));
    let mine = |st: &State| {
        {
            let mut o = VFS.own.write();
            o.insert(key.clone());
            VFS.own_any.store(true, Ordering::Release);
        }
        let removed = {
            let mut w = VFS.whiteouts.write();
            let removed = w.remove(&key);
            if removed {
                VFS.whiteouts_any.store(!w.is_empty(), Ordering::Release);
            }
            removed
        };
        if removed {
            save_whiteouts(st);
        }
    };
    match write_intent {
        WriteIntent::Write | WriteIntent::WriteExisting | WriteIntent::MoveFrom => {
            if own || strict || deleted {
                // Moving from or modifying a whiteouted (deleted) path that the player does
                // not own must fail without clearing the whiteout or recording phantom ownership.
                if matches!(
                    write_intent,
                    WriteIntent::MoveFrom | WriteIntent::WriteExisting
                ) && !own
                    && deleted
                {
                    return to();
                }
                ensure_parent(&sandbox);
                mine(st);
                return to();
            }
            let _copying = crate::sys::lock(&super::state::STATE.copying);
            let own_now = VFS.own_any.load(Ordering::Acquire) && VFS.own.read().contains(&key);
            let deleted_now =
                VFS.whiteouts_any.load(Ordering::Acquire) && VFS.whiteouts.read().contains(&key);
            if own_now || deleted_now {
                if matches!(
                    write_intent,
                    WriteIntent::MoveFrom | WriteIntent::WriteExisting
                ) && !own_now
                    && deleted_now
                {
                    return to();
                }
                ensure_parent(&sandbox);
                mine(st);
                return to();
            }
            if sandbox.exists() {
                mine(st);
                return to();
            }
            match std::fs::metadata(real) {
                Ok(m) if m.is_dir() => {
                    let _ = std::fs::create_dir_all(&sandbox);
                    mine(st);
                    to()
                }
                Ok(m) if m.len() > COPY_UP_MAX => {
                    crate::log_throttled!(8, |_| {
                        log!(
                            "gap: saves: {real} is {} MB, too big to copy for player {}: it writes the game's own",
                            m.len() >> 20,
                            st.slot + 1
                        )
                    });
                    Route::Same
                }
                Ok(_) => {
                    ensure_parent(&sandbox);
                    match super::copy_fresh(Path::new(real), &sandbox) {
                        Ok(_) => {
                            log!(
                                "saves: player {} writes {real}: copied into its own folder first ({})",
                                st.slot + 1,
                                sandbox.display()
                            );
                            mine(st);
                            to()
                        }
                        Err(e) => {
                            if matches!(
                                write_intent,
                                WriteIntent::MoveFrom | WriteIntent::WriteExisting
                            ) {
                                log!(
                                    "gap: saves: {real} couldn't be copied for player {} ({e}); not claiming ownership",
                                    st.slot + 1
                                );
                                return to();
                            }
                            log!(
                                "gap: saves: {real} couldn't be copied for player {} ({e}); it starts as a new file there",
                                st.slot + 1
                            );
                            mine(st);
                            to()
                        }
                    }
                }
                Err(_) => {
                    if matches!(
                        write_intent,
                        WriteIntent::MoveFrom | WriteIntent::WriteExisting
                    ) {
                        return to();
                    }
                    ensure_parent(&sandbox);
                    mine(st);
                    to()
                }
            }
        }
        WriteIntent::Create | WriteIntent::Mkdir => {
            ensure_parent(&sandbox);
            mine(st);
            to()
        }
        WriteIntent::Delete | WriteIntent::RemoveDir => {
            let there = Path::new(real).exists();
            if own {
                let mut o = VFS.own.write();
                o.remove(&key);
                VFS.own_any.store(!o.is_empty(), Ordering::Release);
            }
            if there && !strict {
                let inserted = {
                    let mut w = VFS.whiteouts.write();
                    let inserted = w.insert(key.clone());
                    if inserted {
                        VFS.whiteouts_any.store(true, Ordering::Release);
                    }
                    inserted
                };
                if inserted {
                    log!(
                        "saves: player {} deleted {real}: gone for it, kept for player 1",
                        st.slot + 1
                    );
                    save_whiteouts(st);
                }
                if !own {
                    return Route::Done;
                }
            }
            to()
        }
    }
}

/// A move's source is gone once the move is done: in the game's folder, the game's file
/// is now gone for the player too.
pub fn gone(path: &str) {
    let _busy = Busy::enter();
    let Some(st) = state().filter(|s| s.slot != 0) else {
        return;
    };
    let Some(full) = full_path(path) else { return };
    if let Some((Zone::GameDir, rel)) = st.compiled.classify_cow(&full) {
        let key = rel.to_lowercase();
        {
            let mut o = VFS.own.write();
            if o.remove(&key) {
                VFS.own_any.store(!o.is_empty(), Ordering::Release);
            }
        }
        if Path::new(&full).exists() {
            let inserted = {
                let mut w = VFS.whiteouts.write();
                let inserted = w.insert(key);
                if inserted {
                    VFS.whiteouts_any.store(true, Ordering::Release);
                }
                inserted
            };
            if inserted {
                save_whiteouts(&st);
            }
        }
    }
}
