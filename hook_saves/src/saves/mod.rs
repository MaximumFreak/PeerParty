//! Starting a save from another id's, for games that key their saves by user id.
//! Also `file_name`, for the stores that keep files a game names (EOS, Galaxy).
//!
//! Three cases, one mechanism:
//!
//! - **`--copy-saves`**: a second copy of a game on one PC starts from the first copy's
//!   progress, for testing multiplayer that a fresh save hasn't unlocked yet. A second
//!   copy plays under a LAN identity (a LAN SteamID, EOS id and PlayFab id), so a game
//!   that keys its saves by user id looks in a folder or file named after the LAN id
//!   and finds nothing. The first copy's save is copied whole, every run asked for:
//!   what the second copy had there is moved aside first to `<save>.peerparty-before`
//!   (the run before's to `-2`, then `-3`; older ones go), never merged file by file,
//!   so the second copy can't end up with half of each. Only a run started with
//!   `--copy-saves` copies; the launcher's switch for it resets after each start.
//! - **A SteamID of its own for this PC** (steamlan's `own_id_on`): the game's saves keyed
//!   by SteamID or account id are new ones, under the new id. The first time the game
//!   looks for one, an existing save is *copied* to the new name, once ever: only while
//!   nothing exists under the new name, so the game's progress under PeerParty is its
//!   own from then on. The copy comes from the save under an earlier PeerParty SteamID
//!   for this PC, if there is one (ids used to be random; the core lists them in
//!   `slot-0.previous`), else from steam_api's SteamID. A PC that ran a build which
//!   deleted `slot-0.id` without listing it has no list: there the save's neighbours
//!   named after another PeerParty SteamID (account 0x7800_0000 and up) are candidates, except
//!   steam_api's and every slot's now and second copies' earlier ones; the one with the
//!   newest file is taken, each candidate and the choice logged (`guess_earlier`). The original is only read,
//!   never written, renamed or deleted, so a game that rejects the copy (a save that
//!   names its owner inside) can only lose the copy. `PEERPARTY_STEAM_SAVES=0` (the
//!   launcher's "Start from the game's existing saves" switched off) leaves the new
//!   saves empty.
//! - **Earlier ids of the first copy**: saves keyed by its EOS id or PlayFab id start,
//!   the same once-only way, from the ones under the ids it had before (`slot-0.previous`).
//!
//! How: the first time the game touches a path holding one of the ids as a whole path
//! component or a file name token delimited by anything but a letter or digit
//! (`<id>\slot1.sav`, `<id>_save.dat`), the same path with the source id is copied over
//! it, the whole folder or the file, wherever it lives. Saves that aren't keyed by id
//! are shared already and need nothing.
//!
//! kernelbase's file entry points are hooked (kernel32's forward there): CreateFileW/A,
//! CreateFile2, GetFileAttributesW/A/ExW/ExA, FindFirstFileExW/A and CreateDirectoryW/A
//! cover how .NET, Unity and native games open or probe a save. They're only armed when
//! needed: at kernelbase's load for `--copy-saves`, for a SteamID of its own once the
//! game has asked for its SteamID, and when the LAN comes up for a first copy with
//! earlier ids (so a game without Steam, or one that keeps its SteamID, on a PC that
//! never had random ids, has no file hooks). The hooks only look at the path; the
//! game's call goes on unchanged.
//!
//! **A later player's own saves** (vfs.rs): players 2–4 keep theirs in PeerParty's data
//! folder, `<data>\saves\<game>\player-N`, from the hook's start when the launcher
//! says which player a copy is (`PEERPARTY_PLAYER_SLOT`, a split-screen session's spec),
//! else from when the LAN gives it a later slot. Its registry keys are its own too
//! (registry.rs), and its Steam Remote Storage (steam/remote.rs). Player 1 keeps the real
//! ones; with `PEERPARTY_SAVE_WATCH` its copy notes where they are, for the launcher's
//! save manager. `PEERPARTY_SEPARATE_SAVES=0` shares player 1's.
//!
//! - hooks.rs: the file calls.
//! - vfs.rs: where each path goes.
//! - registry.rs: `HKCU\Software\<vendor>` keys.
//! - screen_ini.rs: a game's saved screen settings (Unreal's, an engine's options.txt)
//!   in a split-screen pane.
//! - screen_learn.rs: where any other game keeps its resolution, learned in split screen.

mod adopt;
mod copy;
pub(crate) mod hooks;
pub mod registry;
pub mod screen_ini;
pub mod screen_learn;
#[cfg(test)]
mod tests;
pub mod vfs;

pub use adopt::{
    adopt_earlier_ids, adopt_legacy_steam, adopt_steam, earlier_own_steam_ids, first_slot,
    learn_lan,
};
pub use copy::{set_aside_unreadable, write_whole};
pub use hooks::attach_kernelbase;

use adopt::{guess_earlier, guess_gfwl};
use copy::{copy_fresh, is_empty_dir, replace, size_of_tree, worth_copying};

use peerparty_core::sync::RwLock;
use peerparty_core::sync::traced::Mutex;
use std::cell::Cell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

use crate::log;
use crate::sys::read;

/// `--copy-saves`, or a later player starting from player 1's saves (`SAVE_SEED`).
pub fn enabled() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_COPY_SAVES.with(std::cell::Cell::get) {
        return on;
    }
    let c = crate::config::HookConfig::global();
    c.saves.copy_saves || c.saves.save_seed
}

#[cfg(test)]
thread_local! {
    /// `--copy-saves` for a test on this thread, over the process's settings.
    static TEST_COPY_SAVES: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Whether a game given a SteamID of its own starts from the saves under steam_api's
/// (`PEERPARTY_STEAM_SAVES`, on unless 0).
pub fn adopt_on() -> bool {
    crate::config::HookConfig::global().saves.steam_saves != Some(false)
}

/// A larger save than this (a folder of replays, say) isn't copied: copying runs inside
/// the game's own file call.
const MAX_COPY: u64 = 1 << 30;

/// One id as it appears in paths, and where its save starts from.
#[derive(Clone, Debug, PartialEq)]
struct Pair {
    /// The id the game builds paths from now.
    ours: String,
    /// Pre-lowercased `ours` for zero-allocation hot-path matching.
    ours_lower: String,
    /// The id whose save it starts from.
    from: String,
    /// Copy only while nothing exists under `ours` (a SteamID of its own, earlier ids);
    /// otherwise (`--copy-saves`) the source replaces it whole, the one there kept as a
    /// backup (`replace`).
    once: bool,
    /// steam_api's own save, the last thing a SteamID of its own starts from: tried only
    /// once no earlier PeerParty SteamID's save is found (`guess_earlier`).
    fallback: bool,
}

fn init_done() -> Mutex<HashSet<String>> {
    Mutex::new("saves.done", HashSet::new())
}

/// Process-global save-pair adoption, copy serialization, and player-slot state.
///
/// # Lock ordering
/// Lock-free atomics (`active`, `unmatched_shown`, `own_slot`, `slot_given`, `write_next`)
/// and TLS `BUSY` guard the hot hooked file paths without locking:
/// 1. `copying` -> `done` (in `before_open`) or `copying` -> `vfs::VFS.seeded` (in
///    `vfs::first_use`), serializing save copy-up across threads.
/// 2. `pairs`, `guess`, `guess_gfwl` — leaf locks, never nested with `copying` or each
///    other. `active` is updated with `Release` after `pairs` is populated.
pub(super) struct SavesState {
    /// A SteamID of its own for this PC (`adopt_steam`): the id, and the SteamIDs whose saves
    /// are never taken for an earlier one of its own (steam_api's, this PC's slots' now).
    guess: Mutex<Option<(u64, Vec<u64>)>>,
    /// A synthetic GFWL XUID for this PC (`adopt_earlier_ids`): the XUID, and other slots'
    /// XUIDs that are never taken as player 1's existing save.
    guess_gfwl: Mutex<Option<(u64, Vec<u64>)>>,
    pairs: RwLock<Vec<Pair>>,
    active: AtomicBool,
    unmatched_shown: AtomicUsize,
    /// Roots already handled this run (the side the game uses now).
    done: LazyLock<Mutex<HashSet<String>>>,
    /// Held while a save is looked at and copied: a second thread touching the same save
    /// meanwhile (a loader thread opening the file the main thread's touch is copying)
    /// waits for the copy to finish rather than opening it half written.
    pub(super) copying: Mutex<()>,
    /// The slot of a copy whose saves are its own (1 and up); 0 while off.
    own_slot: AtomicU32,
    /// Whether the slot came from the launcher (`PEERPARTY_PLAYER_SLOT`, a session's spec):
    /// then the LAN's slot doesn't move the saves.
    slot_given: AtomicBool,
    write_next: std::sync::atomic::AtomicU64,
}

impl SavesState {
    const fn new() -> Self {
        Self {
            guess: Mutex::new("saves.guess", None),
            guess_gfwl: Mutex::new("saves.guess_gfwl", None),
            pairs: RwLock::new(Vec::new()),
            active: AtomicBool::new(false),
            unmatched_shown: AtomicUsize::new(0),
            done: LazyLock::new(init_done),
            copying: Mutex::new("saves.copying", ()),
            own_slot: AtomicU32::new(0),
            slot_given: AtomicBool::new(false),
            write_next: std::sync::atomic::AtomicU64::new(0),
        }
    }
}

pub(super) static STATE: SavesState = SavesState::new();

thread_local! {
    /// Set while PeerParty itself is copying, so its own file calls pass straight through.
    static BUSY: Cell<bool> = const { Cell::new(false) };
}

/// RAII guard marking this thread's file calls as PeerParty's own so hooks pass through,
/// guaranteeing `BUSY` is restored even if a panic unwinds.
pub(super) struct Busy(bool);

impl Busy {
    pub(super) fn enter() -> Self {
        Self(BUSY.with(|b| b.replace(true)))
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        let was = self.0;
        BUSY.with(|b| b.set(was));
    }
}

fn add(ours: &str, from: &str, once: bool) -> bool {
    add_pair(ours, from, once, false)
}

fn add_pair(ours: &str, from: &str, once: bool, fallback: bool) -> bool {
    if ours.is_empty()
        || (from.is_empty() && !(once && fallback))
        || ours.eq_ignore_ascii_case(from)
    {
        return false;
    }
    let mut p = STATE.pairs.write();
    if p.iter()
        .any(|q| q.ours.eq_ignore_ascii_case(ours) && q.from.eq_ignore_ascii_case(from))
    {
        return false;
    }
    p.push(Pair {
        ours: ours.to_string(),
        ours_lower: ours.to_ascii_lowercase(),
        from: from.to_string(),
        once,
        fallback,
    });
    STATE.active.store(true, Ordering::Release);
    true
}

/// `--copy-saves`: paths containing `lan` get `main`'s copy first. Several mains for one
/// LAN id are tried in the order learned, the first that exists winning.
pub fn learn(lan: &str, main: &str) {
    // `--copy-saves` replaces the copy's save each run; starting from player 1's
    // (`SAVE_SEED`) copies only while it has none.
    if enabled()
        && add(
            lan,
            main,
            !crate::config::HookConfig::global().saves.copy_saves,
        )
    {
        log!("saves: paths with {lan} start from {main}'s copy");
    }
}

/// Where `path`'s save comes from, in the order to try: (root, source, once, fallback),
/// the root being the path up to the end of the component holding the id.
fn sources_of(path: &str, pairs: &[Pair]) -> Vec<(String, String, bool, bool)> {
    let lower = path.to_ascii_lowercase();
    let mut out = Vec::new();
    for pair in pairs {
        let needle = pair.ours_lower.as_str();
        let mut from = 0;
        while let Some(i) = lower[from..].find(needle).map(|i| i + from) {
            let end = i + needle.len();
            let before = lower[..i].chars().next_back();
            let after = lower[end..].chars().next();
            let edge = |c: Option<char>| c.is_none_or(|c| !c.is_ascii_alphanumeric());
            if edge(before) && edge(after) {
                let next = |at: usize| path[at..].find(['\\', '/']).map_or(path.len(), |j| at + j);
                let mut stop = next(end);
                // Steam's folder for an account holds every game's files: under it, only
                // this game's folder (`userdata\<account>\<app id>`) is the save.
                if lower[..i]
                    .trim_end_matches(['\\', '/'])
                    .rsplit(['\\', '/'])
                    .next()
                    == Some("userdata")
                    && stop < path.len()
                {
                    stop = next(stop + 1);
                }
                let root = path[..stop].to_string();
                let source = if pair.from.is_empty() {
                    String::new()
                } else {
                    format!("{}{}{}", &path[..i], pair.from, &path[end..stop])
                };
                out.push((root, source, pair.once, pair.fallback));
                break;
            }
            from = end;
        }
    }
    out
}

/// A path the game opens or probes: copy its save in first, if it has one to start from.
fn seen(path: &str) {
    // One spelling per save ("C:/x", "x" from the game's folder, "\\?\C:\x"), so DONE
    // knows a save it has copied whichever way the game names it next (under
    // --copy-saves a second copy would replace what this run has saved since).
    let full = vfs::full_path(path).unwrap_or_else(|| path.to_string());
    let path = match full.strip_prefix(r"\\?\") {
        Some(rest) if !rest.to_ascii_uppercase().starts_with(r"UNC\") => rest,
        _ => full.as_str(),
    };
    // Matched in place: this runs for every file the game opens, and the ids are
    // only copied for the rare line below.
    let found = sources_of(path, &STATE.pairs.read());
    if found
        .first()
        .is_some_and(|(root, ..)| !worth_copying(root, std::env::var("TEMP").ok().as_deref()))
    {
        return;
    }
    let Some((root, _, once, _)) = found.first().cloned() else {
        // Say which save-like paths the game uses that carry none of the ids, so a game
        // that names its saves some other way shows up in the log.
        if STATE.unmatched_shown.load(Ordering::Relaxed) < 40 {
            let lower = path.to_ascii_lowercase();
            if (lower.contains("savegame") || lower.contains("my games"))
                && STATE.unmatched_shown.fetch_add(1, Ordering::Relaxed) < 40
            {
                let ids = STATE
                    .pairs
                    .read()
                    .iter()
                    .map(|p| p.ours.clone())
                    .collect::<Vec<_>>()
                    .join(", ");
                log!("saves: the game's save path {path} holds none of the ids {ids}");
            }
        }
        return;
    };
    let _copying = crate::sys::lock(&STATE.copying);
    if !lock_sdk(&STATE.done, "saves.done").insert(root.to_ascii_lowercase()) {
        return;
    }
    // A later player's id-keyed save is in its own folder: the copy goes there, from
    // its own earlier one if it has it, else player 1's.
    let root_p = sandboxed(&root).unwrap_or_else(|| PathBuf::from(&root));
    // Never over a save the new id has; an empty folder is no save yet.
    if once && root_p.exists() && !is_empty_dir(&root_p) {
        log!(
            "saves: {} is the game's own already; nothing copied",
            root_p.display()
        );
        return;
    }
    let tried: Vec<&(String, String, bool, bool)> = found
        .iter()
        .filter(|f| f.0.eq_ignore_ascii_case(&root))
        .collect();
    // The order: the save under an id listed as an earlier one, one told from its
    // neighbours (a SteamID of its own only), then steam_api's.
    let want_dir = if root.len() < path.len() || root_p.is_dir() {
        Some(true)
    } else if root_p.is_file() {
        Some(false)
    } else {
        None
    };
    let own_first = |p: &str| {
        sandboxed(p)
            .filter(|s| s.exists())
            .unwrap_or_else(|| PathBuf::from(p))
    };
    let source = tried
        .iter()
        .filter(|f| !f.1.is_empty())
        .map(|f| (own_first(&f.1), f.3))
        .find(|(p, fallback)| !fallback && p.exists())
        .map(|(p, _)| p);
    let source = source.or_else(|| {
        if once && tried.iter().any(|f| f.3) {
            guess_earlier(&root_p).or_else(|| guess_gfwl(&root_p, want_dir))
        } else {
            None
        }
    });
    let source = source.or_else(|| {
        tried
            .iter()
            .find(|f| f.3 && !f.1.is_empty() && Path::new(&f.1).exists())
            .map(|f| PathBuf::from(&f.1))
    });
    let Some(source_p) = source else {
        let listed: Vec<&str> = found
            .iter()
            .map(|f| f.1.as_str())
            .filter(|s| !s.is_empty())
            .collect();
        log!(
            "saves: {root} has nothing to start from ({})",
            listed.join(", ")
        );
        return;
    };
    let source = source_p.display().to_string();
    // Either way the copy runs inside the game's file call.
    if size_of_tree(&source_p, MAX_COPY) > MAX_COPY {
        log!(
            "saves: {source} is over {} MB; not copied to {root}",
            MAX_COPY >> 20
        );
        return;
    }
    if once {
        if root_p.is_dir() {
            // Empty (above): copy_fresh puts the copy in its place.
            let _ = std::fs::remove_dir(&root_p);
        }
        match copy_fresh(&source_p, &root_p) {
            Ok(n) => log!(
                "saves: {source} -> {} ({n} files copied, once)",
                root_p.display()
            ),
            Err(e) => log!(
                "saves: copying {source} -> {} failed: {e}",
                root_p.display()
            ),
        }
        return;
    }
    match replace(&source_p, &root_p) {
        Ok((n, Some(b))) => log!(
            "saves: {source} -> {} ({n} files copied; what was there is now {})",
            root_p.display(),
            b.display()
        ),
        Ok((n, None)) => log!("saves: {source} -> {} ({n} files copied)", root_p.display()),
        Err(e) => log!(
            "saves: replacing {} with {source} failed ({e}); it is as it was",
            root_p.display()
        ),
    }
}

fn contains_ascii_ci_u16(hay: &[u16], needle_lower: &[u8]) -> bool {
    if needle_lower.is_empty() || !needle_lower.is_ascii() {
        return true;
    }
    let n = needle_lower.len();
    if hay.len() < n {
        return false;
    }
    let first = needle_lower[0];
    let first_upper = first.to_ascii_uppercase();
    for i in 0..=hay.len() - n {
        let c = hay[i];
        if c != first as u16 && c != first_upper as u16 {
            continue;
        }
        if hay[i + 1..i + n]
            .iter()
            .zip(&needle_lower[1..])
            .all(|(&h, &b)| h <= 0x7f && (h as u8).to_ascii_lowercase() == b)
        {
            return true;
        }
    }
    false
}

fn contains_ascii_ci_u8(hay: &[u8], needle_lower: &[u8]) -> bool {
    if needle_lower.is_empty() || !needle_lower.is_ascii() {
        return true;
    }
    let n = needle_lower.len();
    if hay.len() < n {
        return false;
    }
    let first = needle_lower[0];
    let first_upper = first.to_ascii_uppercase();
    for i in 0..=hay.len() - n {
        let c = hay[i];
        if c != first && c != first_upper {
            continue;
        }
        if hay[i + 1..i + n]
            .iter()
            .zip(&needle_lower[1..])
            .all(|(&h, &b)| h.to_ascii_lowercase() == b)
        {
            return true;
        }
    }
    false
}

fn is_abs_win_u16(s: &[u16]) -> bool {
    (s.len() >= 3
        && s[0] <= 0x7f
        && (s[0] as u8).is_ascii_alphabetic()
        && s[1] == b':' as u16
        && (s[2] == b'\\' as u16 || s[2] == b'/' as u16))
        || (s.len() >= 2
            && (s[0] == b'\\' as u16 || s[0] == b'/' as u16)
            && (s[1] == b'\\' as u16 || s[1] == b'/' as u16))
}

fn is_abs_win_u8(s: &[u8]) -> bool {
    (s.len() >= 3 && s[0].is_ascii_alphabetic() && s[1] == b':' && (s[2] == b'\\' || s[2] == b'/'))
        || (s.len() >= 2 && (s[0] == b'\\' || s[0] == b'/') && (s[1] == b'\\' || s[1] == b'/'))
}

/// Fast zero-allocation pre-filter for `touch`: skips `read::wstr` (`VirtualQuery`),
/// `GetFullPathNameW`, and all string allocations for absolute paths that contain none
/// of `PAIRS`'s ids (and no save-like hint while `UNMATCHED_SHOWN < 40`). Relative paths
/// fall through so `GetFullPathNameW` resolves CWD.
///
/// # Safety
/// `name` may be any pointer; low/null pointers are rejected before reading and reads are
/// bounded by `readable_end`.
unsafe fn might_match_w(name: *const u16) -> bool {
    if (name as usize) < 0x10000 {
        return false;
    }
    if !name.is_aligned() {
        return true;
    }
    let Some(end) = crate::sys::win::readable_end(name as usize) else {
        return false;
    };
    let max_len = (end.saturating_sub(name as usize) / std::mem::size_of::<u16>()).min(32768);
    let mut len = 0usize;
    // SAFETY: `len < max_len` stays inside the readable region reported by `readable_end`, and `name` is aligned.
    while len < max_len && unsafe { *name.add(len) } != 0 {
        len += 1;
    }
    if len == 0 || len == max_len {
        return false;
    }
    // SAFETY: The loop above verified `name[..len]` is aligned and readable without NUL terminators.
    let s = unsafe { std::slice::from_raw_parts(name, len) };
    if !is_abs_win_u16(s) {
        return true;
    }
    let pairs = STATE.pairs.read();
    if pairs
        .iter()
        .any(|p| contains_ascii_ci_u16(s, p.ours_lower.as_bytes()))
    {
        return true;
    }
    STATE.unmatched_shown.load(Ordering::Relaxed) < 40
        && (contains_ascii_ci_u16(s, b"savegame") || contains_ascii_ci_u16(s, b"my games"))
}

/// As `might_match_w`, for an ANSI (`*const u8`) path.
///
/// # Safety
/// `name` may be any pointer; low/null pointers are rejected before reading and reads are
/// bounded by `readable_end`.
unsafe fn might_match_a(name: *const u8) -> bool {
    if (name as usize) < 0x10000 {
        return false;
    }
    let Some(end) = crate::sys::win::readable_end(name as usize) else {
        return false;
    };
    let max_len = end.saturating_sub(name as usize).min(32768);
    let mut len = 0usize;
    // SAFETY: `len < max_len` stays inside the readable region reported by `readable_end`.
    while len < max_len && unsafe { *name.add(len) } != 0 {
        len += 1;
    }
    if len == 0 || len == max_len {
        return false;
    }
    // SAFETY: The loop above verified `name[..len]` is mapped and readable.
    let s = unsafe { std::slice::from_raw_parts(name, len) };
    if !is_abs_win_u8(s) {
        return true;
    }
    let pairs = STATE.pairs.read();
    if pairs
        .iter()
        .any(|p| contains_ascii_ci_u8(s, p.ours_lower.as_bytes()))
    {
        return true;
    }
    STATE.unmatched_shown.load(Ordering::Relaxed) < 40
        && (contains_ascii_ci_u8(s, b"savegame") || contains_ascii_ci_u8(s, b"my games"))
}

/// Called with every path the game opens or probes.
fn touch(name: *const u16) {
    if !STATE.active.load(Ordering::Acquire) || name.is_null() || BUSY.with(|b| b.get()) {
        return;
    }
    BUSY.with(|b| b.set(true));
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: `name` is the non-null UTF-16 path passed to the hooked Win32 API.
        if unsafe { might_match_w(name) }
            && let Some(path) = read::wstr(name as usize)
        {
            seen(&path);
        }
    });
    BUSY.with(|b| b.set(false));
}

/// As `touch`, for an ANSI path (the system code page).
fn touch_a(name: *const u8) {
    if !STATE.active.load(Ordering::Acquire) || name.is_null() || BUSY.with(|b| b.get()) {
        return;
    }
    BUSY.with(|b| b.set(true));
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: `name` is the non-null ANSI path passed to the hooked Win32 API.
        if unsafe { might_match_a(name) }
            && let Some(path) = ansi(name)
        {
            seen(&path);
        }
    });
    BUSY.with(|b| b.set(false));
}

fn ansi(p: *const u8) -> Option<String> {
    use windows_sys::Win32::Globalization::{CP_ACP, MultiByteToWideChar};
    if (p as usize) < 0x10000 {
        return None;
    }
    let end = crate::sys::win::readable_end(p as usize)?;
    let max = (end - p as usize).min(32768);
    let mut len = 0usize;
    // SAFETY: `len < max` stays inside the readable region reported by `readable_end`.
    while len < max && unsafe { *p.add(len) } != 0 {
        len += 1;
    }
    if len == 0 || len == max {
        return None;
    }
    // SAFETY: Sizing query only; `p` is readable for `len` bytes and output buffer is null with size 0.
    let n = unsafe { MultiByteToWideChar(CP_ACP, 0, p, len as i32, std::ptr::null_mut(), 0) };
    if n <= 0 {
        return None;
    }
    let mut w = vec![0u16; n as usize];
    // SAFETY: `p` is readable for `len` bytes and `w` has capacity for `n` UTF-16 code units.
    let n = unsafe { MultiByteToWideChar(CP_ACP, 0, p, len as i32, w.as_mut_ptr(), n) };
    (n > 0).then(|| String::from_utf16_lossy(&w[..n as usize]))
}

// ---- a later player's own saves ----

pub(crate) fn lock_sdk<'a, L: crate::sys::Lockable + ?Sized>(
    m: &'a L,
    name: &'static str,
) -> crate::sys::lock_order::OrderedGuard<L::Guard<'a>> {
    crate::sys::lock_order::lock_ordered(m, crate::sys::lock_order::LockLevel::SdkState, name)
}

/// Whether this copy's saves are its own (a later player's), known already.
pub fn own_saves() -> bool {
    STATE.own_slot.load(Ordering::Relaxed) != 0
}

/// Whether player 1's copy notes where its saves are (`PEERPARTY_SAVE_WATCH`).
pub fn watching() -> bool {
    vfs::state().is_some_and(|s| s.slot == 0)
}

/// The player this copy's saves are (0 for player 1, or while not kept apart).
pub fn save_slot() -> u32 {
    STATE.own_slot.load(Ordering::Relaxed)
}

/// At the hook's start: the player the launcher made this copy (`PEERPARTY_PLAYER_SLOT`,
/// or a split-screen session's spec), so its saves are its own before the game first
/// reads them. A game that reads its save before its LAN comes up would otherwise read,
/// and keep writing, player 1's. The hooks go in at kernelbase (watch.rs).
pub fn own_slot_from_host(slot: u32, why: &str) {
    let c = crate::config::HookConfig::global();
    if slot == u32::MAX {
        return;
    }
    if c.saves.separate_saves == Some(false) {
        if slot != 0 {
            log!(
                "saves: player {}'s saves are player 1's (PEERPARTY_SEPARATE_SAVES=0, \"Shared with Player 1\")",
                slot + 1
            );
        }
        return;
    }
    STATE.slot_given.store(true, Ordering::Relaxed);
    if slot == 0 {
        if c.saves.save_watch {
            vfs::start(0);
        }
        return;
    }
    STATE.own_slot.store(slot, Ordering::Relaxed);
    log!(
        "saves: this copy is player {} ({why}): its saves, registry and Steam Remote Storage are its own from the start",
        slot + 1
    );
    vfs::start(slot);
    vfs::load_noted();
    registry::seed_build_defaults();
}

/// The LAN came up: a copy the launcher gave no player keeps its own saves when the LAN
/// made it a later one (`--multi-instance` started by hand).
pub fn learn_slot(lan: &peerparty_core::Lan) {
    let slot = lan.slot();
    if slot == u32::MAX || lan.server() {
        return;
    }
    if STATE.slot_given.load(Ordering::Relaxed) {
        let given = STATE.own_slot.load(Ordering::Relaxed);
        if given != slot {
            log!(
                "saves: the LAN gave this copy player {}'s slot, but it was started as player {}: its saves stay player {}'s",
                slot + 1,
                given + 1,
                given + 1
            );
        }
        return;
    }
    if slot == 0 || crate::config::HookConfig::global().saves.separate_saves == Some(false) {
        return;
    }
    if STATE.own_slot.swap(slot, Ordering::Relaxed) == slot {
        return;
    }
    log!(
        "saves: this copy is the PC's copy {} (from its LAN slot, after the game started): saves are its own from now on",
        slot + 1
    );
    vfs::start(slot);
    vfs::load_noted();
    registry::seed_build_defaults();
    // Called while the LAN is being set up: not from here (adopt_earlier_ids).
    std::thread::spawn(|| {
        arm_now();
        registry::arm_now();
    });
}

/// For an id-keyed save in a later player's copy: the player's own path for `real`.
fn sandboxed(real: &str) -> Option<PathBuf> {
    let st = vfs::state().filter(|s| s.slot != 0)?;
    let full = vfs::full_path(real)?;
    let (zone, rel) = st.compiled.classify_cow(&full)?;
    Some(peerparty_protocol::saves::sandbox_path(&st.fs, zone, &rel))
}

/// Arms the file hooks now, from kernelbase as it's loaded (also for a split-screen
/// copy without saves of its own to keep apart: its CreateFile keeps other players'
/// controllers from it, input/device.rs).
pub fn arm_now() {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    if hooks::armed() {
        return;
    }
    let name: Vec<u16> = "kernelbase.dll".encode_utf16().chain(Some(0)).collect();
    // SAFETY: `name` is a live NUL-terminated UTF-16 module name.
    let base = unsafe { GetModuleHandleW(name.as_ptr()) };
    if base.is_null() {
        log!("saves: kernelbase not found; saves aren't copied");
        return;
    }
    // SAFETY: `base` is the non-null loaded module base of `kernelbase.dll`.
    match unsafe { crate::sys::pe::exports(base.cast()) } {
        Ok(t) => {
            let n = crate::sys::detour::batch(|| attach_kernelbase(&t.code));
            log!("saves file hooks {n}");
        }
        Err(e) => log!("saves: kernelbase's exports unreadable ({e}); saves aren't copied"),
    }
}
