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

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use peerparty_protocol::saves::{self as layout, CompiledRoots, Roots, Zone};

use super::copy::{copy_fresh, write_whole};
use super::state::{Busy, lock_copy, lock_sdk};
use crate::log;

mod state;
mod watch;
pub use state::{Intent, Route, State, full_path, state};
use state::{VFS, with_full_path_raw};
#[cfg(test)]
use watch::real_root;
use watch::{first_use, watch};
pub use watch::{listing_gap, load_noted, note, noted_registry, written_by_first};

#[cfg(test)]
pub(crate) mod tests;

/// A file in the game's folder bigger than this isn't copied in on a write (a game
/// opening its archives for writing): the player shares the game's.
const COPY_UP_MAX: u64 = 256 << 20;
/// Maximum number of per-player `GameDir` ownership entries tracked in memory.
const MAX_OWN_ENTRIES: usize = 20_000;
/// Maximum number of per-player `GameDir` whiteout entries tracked in memory and on disk.
const MAX_WHITEOUTS_ENTRIES: usize = 20_000;

/// Fast lock-free check for whether `start` has populated `STATE`.
pub fn active() -> bool {
    VFS.vfs_active.load(Ordering::Acquire)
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
    let s = String::from_utf16_lossy(buf.get(..n).unwrap_or(&buf))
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
    lock_sdk(&VFS.seeded, "saves.vfs.seeded").clear();
    lock_sdk(&VFS.noted, "saves.vfs.noted").clear();
    {
        let mut g = VFS.noted_game_dir.write();
        g.clear();
        VFS.noted_game_dir_any.store(false, Ordering::Release);
    }
    lock_sdk(&VFS.noted_registry, "saves.vfs.noted_registry").clear();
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
    let mut own_left = MAX_OWN_ENTRIES;
    walk(&base, &base, &mut own, &mut own_left);
    VFS.own_any.store(!own.is_empty(), Ordering::Release);
    let mut w = VFS.whiteouts.write();
    w.clear();
    const MAX_WHITEOUTS_BYTES: u64 = 4 * 1024 * 1024;
    if let Ok(text) = crate::util::local_store::read_to_string_bounded(
        &st.player.join(layout::WHITEOUTS),
        MAX_WHITEOUTS_BYTES,
    ) {
        w.extend(
            text.lines()
                .map(|l| l.trim().to_lowercase())
                .filter(|l| !l.is_empty())
                .take(MAX_WHITEOUTS_ENTRIES),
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
    let _io = lock_sdk(&VFS.whiteouts_io, "saves.vfs.whiteouts_io");
    let text: String = {
        let w = VFS.whiteouts.read();
        let mut v: Vec<&String> = w.iter().collect();
        v.sort();
        let mut out = String::with_capacity(v.iter().map(|l| l.len() + 2).sum());
        for l in v {
            out.push_str(l);
            out.push_str("\r\n");
        }
        out
    };
    let path = st.player.join(layout::WHITEOUTS);
    if let Err(e) =
        std::fs::create_dir_all(&st.player).and_then(|()| write_whole(&path, text.as_bytes()))
    {
        log!("saves: {} couldn't be written ({e})", path.display());
    }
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

/// Runs `f` on `rel` lowercased using a 512-byte stack buffer for ASCII paths,
/// falling back to `rel.to_lowercase()` only for longer or non-ASCII paths.
fn with_lower_key<R>(rel: &str, f: impl FnOnce(&str) -> R) -> R {
    if rel.len() <= 512 && rel.is_ascii() {
        let mut buf = [0u8; 512];
        for (dst, src) in buf.iter_mut().zip(rel.as_bytes()) {
            *dst = src.to_ascii_lowercase();
        }
        if let Some(key) = buf
            .get(..rel.len())
            .and_then(|b| std::str::from_utf8(b).ok())
        {
            return f(key);
        }
    }
    let key = rel.to_lowercase();
    f(&key)
}

/// Checks whether `rel` (lowercased) is in any of the active `GameDir` tracking sets
/// without heap-allocating for ASCII relative paths up to 512 bytes.
fn game_dir_tracked(rel: &str, any_noted: bool, any_own: bool, any_white: bool) -> bool {
    with_lower_key(rel, |key| {
        (any_noted && VFS.noted_game_dir.read().contains(key))
            || (any_own && VFS.own.read().contains(key))
            || (any_white && VFS.whiteouts.read().contains(key))
    })
}

/// The game's own folder: read through until written (module comment).
fn game_dir_route(st: &State, rel: &str, real: &str, intent: Intent) -> Route {
    if matches!(intent, Intent::Read) {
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
    with_lower_key(rel, |key| {
        let sandbox_cell = std::cell::OnceCell::new();
        let sandbox =
            || sandbox_cell.get_or_init(|| layout::sandbox_path(&st.fs, Zone::GameDir, rel));
        let strict = layout::strict_in_game_dir(rel)
            || (VFS.noted_game_dir_any.load(Ordering::Acquire)
                && VFS.noted_game_dir.read().contains(key));
        let own = VFS.own_any.load(Ordering::Acquire) && VFS.own.read().contains(key);
        let deleted =
            VFS.whiteouts_any.load(Ordering::Acquire) && VFS.whiteouts.read().contains(key);
        let to = || Route::To(as_game_path(sandbox()));
        let mine = |st: &State| {
            {
                let mut o = VFS.own.write();
                if o.len() < MAX_OWN_ENTRIES {
                    o.insert(key.to_owned());
                    VFS.own_any.store(true, Ordering::Release);
                } else if !o.contains(key) {
                    crate::log_throttled!(8, |_| {
                        log!(
                            "gap: saves: player {}'s game-dir ownership table reached {MAX_OWN_ENTRIES} entries; not tracking {key}",
                            st.slot + 1
                        );
                    });
                }
            }
            let removed = {
                let mut w = VFS.whiteouts.write();
                let removed = w.remove(key);
                if removed {
                    VFS.whiteouts_any.store(!w.is_empty(), Ordering::Release);
                }
                removed
            };
            if removed {
                save_whiteouts(st);
            }
        };
        match intent {
            Intent::Read => Route::Same,
            Intent::Write | Intent::WriteExisting | Intent::MoveFrom => {
                if own || strict || deleted {
                    // Moving from or modifying a whiteouted (deleted) path that the player does
                    // not own must fail without clearing the whiteout or recording phantom ownership.
                    if matches!(intent, Intent::MoveFrom | Intent::WriteExisting) && !own && deleted
                    {
                        return to();
                    }
                    ensure_parent(sandbox());
                    mine(st);
                    return to();
                }
                let _copying = lock_copy(key);
                let own_now = VFS.own_any.load(Ordering::Acquire) && VFS.own.read().contains(key);
                let deleted_now =
                    VFS.whiteouts_any.load(Ordering::Acquire) && VFS.whiteouts.read().contains(key);
                if own_now || deleted_now {
                    if matches!(intent, Intent::MoveFrom | Intent::WriteExisting)
                        && !own_now
                        && deleted_now
                    {
                        return to();
                    }
                    ensure_parent(sandbox());
                    mine(st);
                    return to();
                }
                if sandbox().exists() {
                    mine(st);
                    return to();
                }
                match std::fs::metadata(real) {
                    Ok(m) if m.is_dir() => {
                        let _ = std::fs::create_dir_all(sandbox());
                        mine(st);
                        to()
                    }
                    Ok(m) if m.len() > COPY_UP_MAX => {
                        crate::log_throttled!(8, |_| {
                            log!(
                                "gap: saves: {real} is {} MB, too big to copy for player {}: it writes the game's own",
                                m.len() >> 20,
                                st.slot + 1
                            );
                        });
                        Route::Same
                    }
                    Ok(_) => {
                        let sb = sandbox();
                        ensure_parent(sb);
                        match copy_fresh(Path::new(real), sb) {
                            Ok(_) => {
                                log!(
                                    "saves: player {} writes {real}: copied into its own folder first ({})",
                                    st.slot + 1,
                                    sb.display()
                                );
                                mine(st);
                                to()
                            }
                            Err(e) => {
                                if matches!(intent, Intent::MoveFrom | Intent::WriteExisting) {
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
                        if matches!(intent, Intent::MoveFrom | Intent::WriteExisting) {
                            return to();
                        }
                        ensure_parent(sandbox());
                        mine(st);
                        to()
                    }
                }
            }
            Intent::Create | Intent::Mkdir => {
                ensure_parent(sandbox());
                mine(st);
                to()
            }
            Intent::Delete | Intent::RemoveDir => {
                let there = Path::new(real).exists();
                if own {
                    let mut o = VFS.own.write();
                    o.remove(key);
                    VFS.own_any.store(!o.is_empty(), Ordering::Release);
                }
                if there && !strict {
                    let inserted = {
                        let mut w = VFS.whiteouts.write();
                        if w.len() < MAX_WHITEOUTS_ENTRIES {
                            let inserted = w.insert(key.to_owned());
                            if inserted {
                                VFS.whiteouts_any.store(true, Ordering::Release);
                            }
                            inserted
                        } else {
                            if !w.contains(key) {
                                crate::log_throttled!(8, |_| {
                                    log!(
                                        "gap: saves: player {}'s whiteout table reached {MAX_WHITEOUTS_ENTRIES} entries; not tracking {key}",
                                        st.slot + 1
                                    );
                                });
                            }
                            false
                        }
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
    })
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
                if w.len() < MAX_WHITEOUTS_ENTRIES {
                    let inserted = w.insert(key);
                    if inserted {
                        VFS.whiteouts_any.store(true, Ordering::Release);
                    }
                    inserted
                } else {
                    if !w.contains(&key) {
                        crate::log_throttled!(8, |_| {
                            log!(
                                "gap: saves: player {}'s whiteout table reached {MAX_WHITEOUTS_ENTRIES} entries; not tracking {key}",
                                st.slot + 1
                            );
                        });
                    }
                    false
                }
            };
            if inserted {
                save_whiteouts(&st);
            }
        }
    }
}
