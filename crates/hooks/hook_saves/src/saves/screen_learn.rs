//! Saved resolutions found by watching, for any game, in a split-screen copy. Unity's
//! registry values (screen_prefs.rs), Unreal's `GameUserSettings.ini` and one
//! engine's `Settings\options.txt` (screen_ini.rs) are known by name; any other game that keeps
//! its resolution in a settings file or registry values of its own and starts at it is
//! learned:
//!
//! - **Watching.** For the first `LEARN_FOR` of a run, the text files the game opens to
//!   read (ini, cfg, txt, json, xml, ... or no extension, up to `MAX_FILE_BYTES`) and the
//!   registry DWORDs it reads whose names look like a size (width, height, res, size,
//!   dim) are noted: the paths and values only, nothing is changed.
//! - **Evidence.** Each new size the game's frames come at in its window (from 640x480
//!   up) is looked for in them, a few seconds later and off the game's threads. A place
//!   is taken for the game's resolution only when it holds exactly that width and height
//!   as a pair of keys that differ only in width/height (`ScreenWidth`/`ScreenHeight`,
//!   `ResX`/`ResY`, `x_res`/`y_res`, `defaultres`/`defaultresheight`; x/y and w/h need a
//!   res, size or dim in the name), or as one value of a resolution-like key holding just
//!   the two numbers (`resolution = 1024 768`, `"Resolution": "1920x1080"`,
//!   `[1920, 1080]`). Keys naming something else that has a size (min/max, UI design and
//!   reference sizes, textures, shadows, fonts, icons, thumbnails, screenshots, captures,
//!   cursors, minimaps, borders, panels, scale, position...) are never taken, and a file
//!   with more than `MAX_RULES` such places is left alone as not telling.
//! - **Applying.** What was learned is kept per game (`<data>\screen-learned\`) and holds
//!   for every player: on later runs (and later reads in this one) the game reads the file
//!   through screen_ini.rs with those values the pane's, and only while they are a
//!   plausible screen size, everything else byte for byte as it was. What it writes goes
//!   back to its file with those values as they were there, so the single-window
//!   settings stay. A learned registry value reads as the pane's and isn't written from
//!   split screen.
//!
//! - **Recognising, on the first run** (`guess`). Before anything is learned, a settings
//!   file the game opens (by its name and kind: `*.ini`, `*.cfg`, a `config`, `settings`,
//!   `video`, `display`... json, xml or txt) is read once and looked in for a saved
//!   resolution without frames to go by. Only what can hardly be anything else is taken: a
//!   width/height pair of keys within 3 lines whose names or section say screen
//!   (`ResolutionWidth`, `ScreenHeight`, `resx`, `Width=` under `[Display]` or `"Video": {`),
//!   or a resolution key holding the two (`resolution=1920x1080`), with values that are a
//!   display mode (640x480 to 7680x4320, as wide as 5:4 to 32:9), at most 2 places per
//!   file. The same for registry DWORDs of the game's own key named that way. They read as
//!   the pane's at once, and go back as they were on a write. A guess is confirmed when the
//!   game's frames come at the pane's size; one tried in 3 runs without that is dropped.
//!
//! What isn't recognised on the first run starts at its saved size; its window is then
//! sized to its frames (video/fullscreen.rs) so the mouse is right, and is learned for the
//! next run.

use std::sync::atomic::Ordering;
use std::time::Instant;

use crate::log;

mod guess;
mod scan;
mod state;

use guess::{confirm_guesses, games_own_key};
pub(crate) use guess::{display_h, display_w, guess_reg_side, guessed_for};
#[cfg(test)]
pub(crate) use guess::{display_mode, guess_rules, settings_named};

#[cfg(test)]
pub(crate) use scan::{apply, find_rules, pair_of, restore};
use scan::{as_text, excluded, plausible_h, plausible_w};
pub(crate) use scan::{decode_utf16_le, encode_utf16_le_bom, restore_bytes, view_bytes};
#[cfg(not(test))]
use scan::{find_rules, pair_of};

#[cfg(test)]
use state::parse_cache;
use state::{
    LEARN_FOR, LOOK_AFTER, MAX_FILE_BYTES, MAX_FILES, MAX_REG, MAX_RULES, STATE, key_path, learned,
    not_the_games, remember,
};
pub(crate) use state::{Rule, TEXT_EXTS, file_id, text_like};

#[cfg(test)]
mod tests;

/// The learned places of the file at `path` (none: read as it is).
pub(crate) fn rules_for(path: &str) -> Vec<Rule> {
    if !crate::config::screen_on("learned") {
        return Vec::new();
    }
    let l = learned();
    if !STATE.any_files.load(Ordering::Relaxed) {
        return Vec::new();
    }
    let id = file_id(path);
    super::lock_sdk(l, "saves.screen_learn.learned")
        .files
        .iter()
        .filter(|(i, _)| *i == id)
        .map(|(_, r)| r.clone())
        .collect()
}

/// Fast lock-free check for whether learned file rules exist (or the cache has not been
/// loaded yet).
pub(crate) fn has_file_rules() -> bool {
    STATE.learned.get().is_none() || STATE.any_files.load(Ordering::Relaxed)
}

/// Fast lock-free check for whether the initial file-learning window is still open and has
/// capacity for more files.
pub(crate) fn is_learning() -> bool {
    !STATE.files_full.load(Ordering::Relaxed) && learning()
}

/// Fast lock-free check for whether on-sight guessing can still match or inspect files.
pub(crate) fn guess_active() -> bool {
    !STATE.guess_full.load(Ordering::Acquire) || STATE.any_guesses.load(Ordering::Acquire)
}

// --- Watching ---

fn learning() -> bool {
    STATE.start.get_or_init(Instant::now).elapsed() <= LEARN_FOR
}

/// The game opened `path` (its own copy, vfs.rs) to read while in a pane.
pub(crate) fn note_read(path: &str) {
    if !learning() || !text_like(path) || !crate::config::screen_on("learned") {
        return;
    }
    let lower = path.to_lowercase();
    if not_the_games(&lower) {
        return;
    }
    let mut f = super::lock_sdk(&STATE.files, "saves.screen_learn.files");
    if f.len() < MAX_FILES && !f.iter().any(|p| p.eq_ignore_ascii_case(path)) {
        f.push(path.to_owned());
    }
    if f.len() >= MAX_FILES {
        STATE.files_full.store(true, Ordering::Relaxed);
    }
}

/// The game's frames come at `w`×`h` in its window (video/mod.rs `report_viewport`, a
/// new size): the noted files and values are looked in for it, a little later and on a
/// thread of its own.
pub fn note_frames(w: u32, h: u32) {
    if crate::window::virtual_size() == Some((w, h)) {
        confirm_guesses();
    }
    if w < 640 || h < 480 || !learning() || !crate::config::screen_on("learned") {
        return;
    }
    {
        let mut s = super::lock_sdk(&STATE.sizes, "saves.screen_learn.sizes");
        if s.contains(&(w, h)) || s.len() >= 6 {
            return;
        }
        s.push((w, h));
    }
    if let Err(err) = std::thread::Builder::new()
        .name("peerparty-screen-learn".into())
        .spawn(move || {
            super::BUSY.with(|b| b.set(true));
            std::thread::sleep(LOOK_AFTER);
            if let Err(panic) = std::panic::catch_unwind(|| learn(w, h)) {
                let msg = panic
                    .downcast_ref::<&str>()
                    .copied()
                    .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
                    .unwrap_or("non-string panic payload");
                crate::log!("screen: peerparty-screen-learn panicked for {w}x{h}: {msg}");
            }
        })
    {
        crate::log!("screen: failed to spawn peerparty-screen-learn thread: {err}");
    }
}

fn learn(w: u32, h: u32) {
    let files: Vec<String> = super::lock_sdk(&STATE.files, "saves.screen_learn.files").clone();
    let l = learned();
    for path in files {
        let Ok(bytes) =
            crate::util::local_store::read_bounded(std::path::Path::new(&path), MAX_FILE_BYTES)
        else {
            continue;
        };
        let Some((_, text)) = as_text(&bytes) else {
            continue;
        };
        let rules = find_rules(&text, w, h);
        if rules.is_empty() {
            continue;
        }
        if rules.len() > MAX_RULES {
            log!(
                "screen: {path} has {} places holding the game's {w}x{h}: too many to tell which is its resolution, left alone",
                rules.len()
            );
            continue;
        }
        let id = file_id(&path);
        for r in rules {
            let added = {
                let mut g = super::lock_sdk(l, "saves.screen_learn.learned");
                let known = g.files.iter().any(|(i, x)| *i == id && *x == r);
                if !known {
                    g.files.push((id.clone(), r.clone()));
                }
                !known
            };
            if added {
                STATE.any_files.store(true, Ordering::Relaxed);
                match &r {
                    Rule::Pair(a, b) => remember(&format!("file\t{id}\tpair\t{a}\t{b}")),
                    Rule::Joined(k) => remember(&format!("file\t{id}\tjoined\t{k}")),
                }
                log!(
                    "screen: learned that the game keeps its resolution in {path} ({}, it holds the {w}x{h} the game draws at): from now on a split-screen copy reads it as its pane's",
                    r.describe()
                );
            }
        }
    }
    let regs = super::lock_sdk(&STATE.regs, "saves.screen_learn.regs").clone();
    let mut pairs = Vec::new();
    for (k, a, av) in &regs {
        if *av != w {
            continue;
        }
        for (k2, b, bv) in &regs {
            if k2 == k
                && *bv == h
                && pair_of(a, b)
                && !pairs.contains(&(k.clone(), a.clone(), b.clone()))
            {
                pairs.push((k.clone(), a.clone(), b.clone()));
            }
        }
    }
    if pairs.len() > MAX_RULES {
        log!(
            "screen: {} pairs of registry values hold the game's {w}x{h}: too many to tell which is its resolution, left alone",
            pairs.len()
        );
        return;
    }
    for p in pairs {
        let added = {
            let mut g = super::lock_sdk(l, "saves.screen_learn.learned");
            let known = g.regs.contains(&p);
            if !known {
                g.regs.push(p.clone());
            }
            !known
        };
        if added {
            STATE.any_regs.store(true, Ordering::Relaxed);
            remember(&format!("reg\t{}\t{}\t{}", p.0, p.1, p.2));
            log!(
                "screen: learned that the game keeps its resolution in registry values {}\\{}/{} (they hold the {w}x{h} it draws at): from now on a split-screen copy reads them as its pane's",
                p.0,
                p.1,
                p.2
            );
        }
    }
}

// --- Registry ---

/// Pure helper: whether a registry value's name (lowercase) may be a screen size.
pub(crate) fn reg_sizeish(n: &str) -> bool {
    !n.starts_with("screenmanager")
        && ["width", "height", "res", "size", "dim"]
            .iter()
            .any(|x| n.contains(x))
        && !excluded(n)
}

/// A registry key's id: its last two parts, lowercase (`company\game`), the same for a
/// later player's own key (saves/registry.rs).
fn key_id(key: isize, sub: Option<&str>) -> String {
    let mut p = key_path(key).unwrap_or_default();
    if let Some(s) = sub.filter(|s| !s.is_empty()) {
        p.push('\\');
        p.push_str(s);
    }
    let mut it = p.rsplit('\\').filter(|x| !x.is_empty());
    let Some(last) = it.next() else {
        return String::new();
    };
    let prev = it.next();
    let cap = last.len() + prev.map_or(0, |x| x.len() + 1);
    let mut out = String::with_capacity(cap);
    if let Some(prev) = prev {
        out.push_str(prev);
        out.push('\\');
    }
    out.push_str(last);
    out.make_ascii_lowercase();
    out
}

/// Which side a learned registry value is (true: the width), for key `id`, name `n`.
fn learned_reg(id: &str, n: &str) -> Option<bool> {
    let l = learned();
    if !STATE.any_regs.load(Ordering::Relaxed) {
        return None;
    }
    super::lock_sdk(l, "saves.screen_learn.learned")
        .regs
        .iter()
        .find_map(|(k, a, b)| {
            if k != id {
                None
            } else if a == n {
                Some(true)
            } else if b == n {
                Some(false)
            } else {
                None
            }
        })
}

/// Records a succeeded read of registry value `name` under `key`/`sub` with `data`/`len`/`kind`
/// in a paned copy (serving learned values and noting screen-size candidates while learning).
/// # Safety
/// Non-null `kind`/`data`/`len` must point to readable/writable registry output memory.
pub unsafe fn reg_read(
    key: isize,
    sub: Option<String>,
    name: Option<String>,
    kind: *const u32,
    data: *mut u8,
    len: *const u32,
) {
    let Some(name) = name else { return };
    let lower = name.to_ascii_lowercase();
    if !reg_sizeish(&lower) {
        return;
    }
    if data.is_null()
        || len.is_null()
        // SAFETY: `len` is non-null and readable per caller contract.
        || unsafe { *len } != 4
        // SAFETY: `kind` is checked non-null and is readable per caller contract.
        || (!kind.is_null() && unsafe { *kind } != 4)
    {
        return;
    }
    // SAFETY: `data` is non-null and holds 4 readable bytes (`*len == 4`) per caller contract.
    let v = unsafe { (data as *const u32).read_unaligned() };
    if !plausible_h(v) {
        return;
    }
    let id = key_id(key, sub.as_deref());
    if let Some(is_w) = learned_reg(&id, &lower).filter(|_| crate::config::screen_on("learned")) {
        let Some((pw, ph)) = crate::window::virtual_size() else {
            return;
        };
        if is_w && !plausible_w(v) {
            return;
        }
        let nv = if is_w { pw } else { ph };
        // SAFETY: `data` is non-null and writable for 4 bytes (`*len == 4`) per caller contract.
        unsafe { (data as *mut u32).write_unaligned(nv) };
        if nv != v {
            crate::log_throttled!(4, |_| log!(
                "screen: the game's saved {id}\\{name} ({v}) reads as its pane's {nv} (learned)"
            ));
        }
        return;
    }
    if let Some(is_w) = guess_reg_side(&lower)
        && crate::config::screen_on("guess")
        && (if is_w { display_w(v) } else { display_h(v) })
        && games_own_key(key, sub.as_deref())
        && let Some((pw, ph)) = crate::window::virtual_size()
    {
        let nv = if is_w { pw } else { ph };
        // SAFETY: `data` is non-null and writable for 4 bytes (`*len == 4`) per caller contract.
        unsafe { (data as *mut u32).write_unaligned(nv) };
        let first = {
            let mut g = super::lock_sdk(&STATE.guessed_regs, "saves.screen_learn.guessed_regs");
            !g.contains(&(id.clone(), lower.clone())) && {
                g.push((id.clone(), lower.clone()));
                true
            }
        };
        if first {
            log!(
                "screen: the game's registry value {id}\\{name} ({v}) looks like its saved resolution: it reads as its pane's {nv} (recognised on sight; PEERPARTY_SCREEN_OFF=guess turns this off)"
            );
        }
        return;
    }
    if !learning() || !crate::config::screen_on("learned") {
        return;
    }
    let mut r = super::lock_sdk(&STATE.regs, "saves.screen_learn.regs");
    if r.len() < MAX_REG && !r.iter().any(|(k, n, _)| *k == id && *n == lower) {
        r.push((id, lower, v));
    }
}

/// Whether a write of registry value `name` under `key` doesn't happen: a learned
/// resolution value isn't saved from split screen (the single-window one stays).
pub fn reg_skip_write(key: isize, name: Option<String>) -> bool {
    if !STATE.any_regs.load(Ordering::Relaxed)
        && STATE.learned.get().is_some()
        && super::lock_sdk(&STATE.guessed_regs, "saves.screen_learn.guessed_regs").is_empty()
    {
        return false;
    }
    let Some(name) = name else { return false };
    let lower = name.to_ascii_lowercase();
    if !reg_sizeish(&lower) {
        return false;
    }
    let id = key_id(key, None);
    let guessed = super::lock_sdk(&STATE.guessed_regs, "saves.screen_learn.guessed_regs")
        .iter()
        .any(|(k, n)| *k == id && *n == lower);
    if !guessed && (learned_reg(&id, &lower).is_none() || !crate::config::screen_on("learned")) {
        return false;
    }
    crate::log_throttled!(2, |_| log!(
        "screen: the game's resolution value {name} isn't saved from split screen (learned; the single-window one stays)"
    ));
    true
}
