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

use peerparty_core::sync::traced;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, OnceLock};
use std::time::{Duration, Instant};

use crate::log;

mod guess;
mod scan;

use guess::{confirm_guesses, games_own_key};
pub(crate) use guess::{display_h, display_w, guess_reg_side, guessed_for};
#[cfg(test)]
pub(crate) use guess::{display_mode, guess_rules, settings_named};

pub(crate) use scan::{Rule, restore_bytes, view_bytes};
#[cfg(test)]
pub(crate) use scan::{apply, find_rules, pair_of, restore};
use scan::{as_text, excluded, plausible_h, plausible_w};
#[cfg(not(test))]
use scan::{find_rules, pair_of};

#[cfg(test)]
mod tests;

/// How long after the copy starts its reads are noted, and its frames looked for.
const LEARN_FOR: Duration = Duration::from_secs(180);
/// Files and registry values noted at most.
const MAX_FILES: usize = 64;
const MAX_REG: usize = 128;
/// A settings file is small: larger ones aren't looked in.
const MAX_FILE_BYTES: u64 = 256 * 1024;
/// More places matching the frames than this in one file (or the registry): not telling.
const MAX_RULES: usize = 3;
/// A width and its height are this many lines apart at most.
const NEAR_LINES: usize = 40;
/// How long after a new frame size the noted files are looked in: a game may read its
/// settings just after making its window.
const LOOK_AFTER: Duration = Duration::from_secs(3);

// --- What was learned, per game ---

#[derive(Default)]
struct Learned {
    /// (file id, rule).
    files: Vec<(String, Rule)>,
    /// (key id, width value name, height value name), lowercase.
    regs: Vec<(String, String, String)>,
    /// Runs a file's guess (`guess`) was tried in, and the files whose guess was
    /// confirmed, by file id.
    tried: HashMap<String, u32>,
    confirmed: HashSet<String>,
}

fn init_guesses() -> traced::Mutex<HashMap<String, Vec<Rule>>> {
    traced::Mutex::new("saves.screen_learn.guesses", HashMap::new())
}

/// Process-global learned screen-resolution watching, caching, and on-sight guessing state.
///
/// # Lock ordering
/// Lock-free atomics (`any_files`, `any_regs`, `files_full`, `guess_full`, `any_guesses`,
/// `confirmed`) fast-path hot file/registry hooks without taking locks. All mutexes
/// (`learned`, `files`, `regs`, `sizes`, `guessed_regs`, `guesses`) are leaf locks and are
/// never nested with each other; `start`, `skip`, and `nt_query_key` are one-time
/// `OnceLock` caches. Never hold any lock while performing file I/O or spawning threads.
struct ScreenLearnState {
    learned: OnceLock<traced::Mutex<Learned>>,
    any_files: AtomicBool,
    any_regs: AtomicBool,
    start: OnceLock<Instant>,
    files: traced::Mutex<Vec<String>>,
    files_full: AtomicBool,
    regs: traced::Mutex<Vec<(String, String, u32)>>,
    sizes: traced::Mutex<Vec<(u32, u32)>>,
    skip: OnceLock<Vec<String>>,
    nt_query_key: OnceLock<usize>,
    /// Registry values recognised (key id, name), lowercase: their writes are skipped.
    guessed_regs: traced::Mutex<Vec<(String, String)>>,
    /// Files looked in this run, by id, and what was recognised (empty: nothing).
    guesses: LazyLock<traced::Mutex<HashMap<String, Vec<Rule>>>>,
    guess_full: AtomicBool,
    any_guesses: AtomicBool,
    confirmed: AtomicBool,
}

impl ScreenLearnState {
    const fn new() -> Self {
        Self {
            learned: OnceLock::new(),
            any_files: AtomicBool::new(false),
            any_regs: AtomicBool::new(false),
            start: OnceLock::new(),
            files: traced::Mutex::new("saves.screen_learn.files", Vec::new()),
            files_full: AtomicBool::new(false),
            regs: traced::Mutex::new("saves.screen_learn.regs", Vec::new()),
            sizes: traced::Mutex::new("saves.screen_learn.sizes", Vec::new()),
            skip: OnceLock::new(),
            nt_query_key: OnceLock::new(),
            guessed_regs: traced::Mutex::new("saves.screen_learn.guessed_regs", Vec::new()),
            guesses: LazyLock::new(init_guesses),
            guess_full: AtomicBool::new(false),
            any_guesses: AtomicBool::new(false),
            confirmed: AtomicBool::new(false),
        }
    }
}

static STATE: ScreenLearnState = ScreenLearnState::new();

/// A file's id: its last three path parts, lowercase, the same for every player's copy
/// of it (vfs.rs) and the real one.
pub(crate) fn file_id(path: &str) -> String {
    let parts: Vec<&str> = path
        .rsplit(['\\', '/'])
        .filter(|p| !p.is_empty())
        .take(3)
        .collect();
    parts
        .iter()
        .rev()
        .map(|p| p.to_ascii_lowercase())
        .collect::<Vec<_>>()
        .join("\\")
}

fn cache_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let mut hash: u32 = 0x811c_9dc5;
    for b in exe.to_string_lossy().to_lowercase().bytes() {
        hash ^= u32::from(b);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    let game = crate::util::local_store::component(&crate::util::local_store::game_name()?);
    Some(
        crate::util::local_store::peerparty_dir()?
            .join("screen-learned")
            .join(format!("{game}-{hash:08x}.txt")),
    )
}

/// Pure helper: the learned places in a cache file's text.
fn parse_cache(text: &str) -> Learned {
    let mut l = Learned::default();
    for line in text.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        match f.as_slice() {
            ["file", id, "pair", a, b] => {
                let r = Rule::Pair((*a).to_owned(), (*b).to_owned());
                if !l.files.iter().any(|(i, x)| i == id && *x == r) {
                    l.files.push(((*id).to_owned(), r));
                }
            }
            ["file", id, "joined", k] => {
                let r = Rule::Joined((*k).to_owned());
                if !l.files.iter().any(|(i, x)| i == id && *x == r) {
                    l.files.push(((*id).to_owned(), r));
                }
            }
            ["tried", id] => *l.tried.entry((*id).to_owned()).or_default() += 1,
            ["confirmed", id] => {
                l.confirmed.insert((*id).to_owned());
            }
            ["reg", id, a, b] => {
                let r = ((*id).to_owned(), (*a).to_owned(), (*b).to_owned());
                if !l.regs.contains(&r) {
                    l.regs.push(r);
                }
            }
            _ => {}
        }
    }
    l
}

fn learned() -> &'static traced::Mutex<Learned> {
    STATE.learned.get_or_init(|| {
        // Our own read: not routed to a player's folder or a view.
        let l = {
            let _busy = super::Busy::enter();
            cache_path()
                .and_then(|p| std::fs::read_to_string(p).ok())
                .map(|t| parse_cache(&t))
                .unwrap_or_default()
        };
        STATE
            .any_files
            .store(!l.files.is_empty(), Ordering::Relaxed);
        STATE.any_regs.store(!l.regs.is_empty(), Ordering::Relaxed);
        if !l.files.is_empty() || !l.regs.is_empty() {
            log!(
                "screen: {} learned place(s) of this game's resolution: read as its pane's",
                l.files.len() + l.regs.len()
            );
        }
        traced::Mutex::new("saves.screen_learn.learned", l)
    })
}

fn remember(line: &str) {
    use std::io::Write;
    let Some(p) = cache_path() else { return };
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&p)
    {
        let _ = writeln!(f, "{line}");
    }
}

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

pub(super) const TEXT_EXTS: &[&str] = &[
    "ini",
    "cfg",
    "conf",
    "config",
    "txt",
    "json",
    "xml",
    "yaml",
    "yml",
    "toml",
    "properties",
    "prefs",
    "settings",
    "set",
    "opt",
    "options",
    "lua",
    "vdf",
    "dat2",
];

/// Pure helper: whether `path` may be a settings file worth noting.
pub(crate) fn text_like(path: &str) -> bool {
    let p = path.strip_prefix(r"\\?\").unwrap_or(path);
    let b = p.as_bytes();
    if b.len() < 4 || !b[0].is_ascii_alphabetic() || b[1] != b':' || !matches!(b[2], b'\\' | b'/') {
        return false;
    }
    let name = p.rsplit(['\\', '/']).next().unwrap_or("");
    match name.rsplit_once('.') {
        Some((_, ext)) => TEXT_EXTS.iter().any(|e| e.eq_ignore_ascii_case(ext)),
        None => !name.is_empty(),
    }
}

/// Folders whose files aren't the game's settings: Windows', and PeerParty's own copies.
fn not_the_games(lower: &str) -> bool {
    let skip = STATE.skip.get_or_init(|| {
        let mut v = Vec::new();
        if let Some(r) = std::env::var_os("SystemRoot") {
            v.push(format!("{}\\", r.to_string_lossy().to_lowercase()));
        }
        if let Some(d) = crate::util::local_store::peerparty_dir() {
            v.push(d.join("screen").to_string_lossy().to_lowercase());
        }
        v
    });
    let lower = lower.strip_prefix(r"\\?\").unwrap_or(lower);
    skip.iter().any(|s| lower.starts_with(s.as_str()))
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
            let _ = std::panic::catch_unwind(|| learn(w, h));
        })
    {
        crate::log!("screen: failed to spawn peerparty-screen-learn thread: {err}");
    }
}

fn learn(w: u32, h: u32) {
    let files: Vec<String> = super::lock_sdk(&STATE.files, "saves.screen_learn.files").clone();
    let l = learned();
    for path in files {
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else {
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

/// The full name of registry key `key` (`\REGISTRY\USER\...`), or the predefined key's.
fn key_path(key: isize) -> Option<String> {
    if key == 0 {
        return None;
    }
    let low = key as u32;
    if (low & 0xFFFF_FF00) == 0x8000_0000 && (key as i64) < 0 {
        return Some(format!("hkey{low:x}"));
    }
    type QueryKey = unsafe extern "system" fn(isize, u32, *mut u8, u32, *mut u32) -> i32;
    let f = *STATE.nt_query_key.get_or_init(|| {
        use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
        // SAFETY: `wide("ntdll.dll")` returns a live NUL-terminated UTF-16 buffer for this call.
        let m = unsafe { GetModuleHandleW(crate::sys::win::wide("ntdll.dll").as_ptr()) };
        crate::sys::win::proc_addr(m, c"NtQueryKey").unwrap_or(0)
    });
    if f == 0 {
        return None;
    }
    // SAFETY: `f` was resolved directly from `ntdll.dll!NtQueryKey`, matching `QueryKey`.
    let q: QueryKey = unsafe { std::mem::transmute(f) };
    let mut buf = [0u32; 512];
    let mut got = 0u32;
    // KeyNameInformation: the name's length in bytes, then the name.
    // SAFETY: `buf` is a live writable buffer whose byte capacity is passed to `NtQueryKey`.
    if unsafe {
        q(
            key,
            3,
            buf.as_mut_ptr().cast(),
            (buf.len() * 4) as u32,
            &mut got,
        )
    } < 0
    {
        return None;
    }
    let n = (buf[0] as usize / 2).min((buf.len() - 1) * 2);
    // SAFETY: `buf` holds a `u32` byte-length header followed by `(buf.len() - 1) * 2` UTF-16
    // code units, and `n` is clamped within that region.
    let w: &[u16] = unsafe { std::slice::from_raw_parts(buf.as_ptr().add(1).cast::<u16>(), n) };
    Some(String::from_utf16_lossy(w))
}

/// A registry key's id: its last two parts, lowercase (`company\game`), the same for a
/// later player's own key (saves/registry.rs).
fn key_id(key: isize, sub: Option<&str>) -> String {
    let mut p = key_path(key).unwrap_or_default();
    if let Some(s) = sub.filter(|s| !s.is_empty()) {
        p.push('\\');
        p.push_str(s);
    }
    let parts: Vec<&str> = p.rsplit('\\').filter(|x| !x.is_empty()).take(2).collect();
    parts
        .iter()
        .rev()
        .map(|x| x.to_ascii_lowercase())
        .collect::<Vec<_>>()
        .join("\\")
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
