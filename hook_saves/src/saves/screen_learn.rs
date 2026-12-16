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

/// Where a file keeps the game's resolution (keys lowercase).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Rule {
    /// Width and height under keys of their own (`ScreenWidth=`, `ScreenHeight=`).
    Pair(String, String),
    /// Both in one value (`resolution = 1024 768`, `"Resolution": "1920x1080"`).
    Joined(String),
}

impl Rule {
    fn describe(&self) -> String {
        match self {
            Rule::Pair(a, b) => format!("{a}/{b}"),
            Rule::Joined(k) => k.clone(),
        }
    }
}

fn plausible_w(v: u32) -> bool {
    (320..=16384).contains(&v)
}

fn plausible_h(v: u32) -> bool {
    (200..=16384).contains(&v)
}

/// Words in a key that name something other than the screen that has a size.
const EXCLUDED: &[&str] = &[
    "min",
    "max",
    "reference",
    "design",
    "font",
    "icon",
    "thumb",
    "texture",
    "shadow",
    "capture",
    "record",
    "screenshot",
    "minimap",
    "cursor",
    "border",
    "margin",
    "padding",
    "button",
    "panel",
    "column",
    "tile",
    "grid",
    "sprite",
    "image",
    "photo",
    "movie",
    "cinematic",
    "scale",
    "percent",
    "chat",
    "console",
    "editor",
    "debug",
    "crop",
    "offset",
    "pos",
    "map",
    "atlas",
    "buffer",
    "cache",
    "particle",
    "decal",
];

fn excluded(k: &str) -> bool {
    EXCLUDED.iter().any(|x| k.contains(x))
}

/// Whether a key holding both numbers names the screen's size.
fn screenish(k: &str) -> bool {
    [
        "res", "size", "mode", "screen", "display", "window", "video", "dim",
    ]
    .iter()
    .any(|x| k.contains(x))
}

/// Pure helper: whether keys `a` and `b` (lowercase) are a width and its height.
pub(crate) fn pair_of(a: &str, b: &str) -> bool {
    if a == b || excluded(a) || excluded(b) {
        return false;
    }
    for (w, h, need_context) in [
        ("width", "height", false),
        ("w", "h", true),
        ("x", "y", true),
    ] {
        let mut from = 0;
        while let Some(off) = a[from..].find(w) {
            let i = from + off;
            if format!("{}{}{}", &a[..i], h, &a[i + w.len()..]) == b {
                let rest = format!("{}{}", &a[..i], &a[i + w.len()..]);
                if !need_context || ["res", "size", "dim"].iter().any(|c| rest.contains(c)) {
                    return true;
                }
            }
            from = i + w.len();
        }
    }
    // Source's `setting.defaultres` / `setting.defaultresheight`.
    b.strip_suffix("height")
        .is_some_and(|base| base == a && a.contains("res"))
}

/// A number in the text, the key before it, and the number joined to it in one value.
#[derive(Clone, Debug)]
struct Num {
    start: usize,
    end: usize,
    value: u32,
    key: Option<String>,
    line: usize,
    joined: Option<(usize, usize, u32)>,
}

fn is_ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'.'
}

/// What may come between a key and its value: `=`, `:`, quotes, tags, brackets, spaces.
const SEPS: &[u8] = b" \t=:\"'<>,[({";

fn is_joiner(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'x' | b'X' | b'*' | b',' | b';')
}

/// A whole number standing on its own at `i`: its end and value.
fn digits_at(t: &[u8], i: usize) -> Option<(usize, u32)> {
    let mut e = i;
    while e < t.len() && t[e].is_ascii_digit() {
        e += 1;
    }
    if e == i || e - i > 5 {
        return None;
    }
    if let Some(&n) = t.get(e) {
        if n == b'_' || (n.is_ascii_alphabetic() && n != b'x' && n != b'X') {
            return None;
        }
        if n == b'.' && t.get(e + 1).is_some_and(u8::is_ascii_digit) {
            return None;
        }
    }
    let v = std::str::from_utf8(&t[i..e]).ok()?.parse().ok()?;
    Some((e, v))
}

/// The second number of a value holding exactly two (`1024 768`, `1920x1080`,
/// `1920, 1080`) after the first ending at `e`.
fn joined_after(t: &[u8], e: usize) -> Option<(usize, usize, u32)> {
    let mut j = e;
    while j < t.len() && j - e < 3 && is_joiner(t[j]) {
        j += 1;
    }
    if j == e || !t.get(j).is_some_and(u8::is_ascii_digit) {
        return None;
    }
    let (be, bv) = digits_at(t, j)?;
    // A third number after them: a list, not a resolution.
    let mut k = be;
    while k < t.len() && k - be < 3 && is_joiner(t[k]) {
        k += 1;
    }
    if k > be && t.get(k).is_some_and(u8::is_ascii_digit) {
        return None;
    }
    Some((j, be, bv))
}

/// The key a value at `start` belongs to: the name before it on its line, past `=`, `:`,
/// quotes, tags and brackets (lowercase).
fn key_before(t: &[u8], start: usize) -> Option<String> {
    let mut j = start;
    while j > 0 && SEPS.contains(&t[j - 1]) {
        j -= 1;
        if start - j > 64 {
            return None;
        }
    }
    let end = j;
    while j > 0 && is_ident(t[j - 1]) && end - j <= 96 {
        j -= 1;
    }
    let k = &t[j..end];
    let first = k
        .iter()
        .position(|b| b.is_ascii_alphabetic() || *b == b'_')?;
    let k = &k[first..];
    (!k.is_empty() && k.len() <= 64).then(|| String::from_utf8_lossy(k).to_ascii_lowercase())
}

fn numbers(t: &[u8]) -> Vec<Num> {
    let mut out = Vec::new();
    let (mut i, mut line) = (0usize, 0usize);
    while i < t.len() {
        let b = t[i];
        if b == b'\n' {
            line += 1;
            i += 1;
            continue;
        }
        if !b.is_ascii_digit() {
            i += 1;
            continue;
        }
        let prev = if i > 0 { t[i - 1] } else { b'\n' };
        let glued =
            prev.is_ascii_alphanumeric() || matches!(prev, b'_' | b'.' | b'-' | b'+' | b'#');
        let mut e = i;
        while e < t.len() && t[e].is_ascii_digit() {
            e += 1;
        }
        if !glued && let Some((end, value)) = digits_at(t, i) {
            let joined = joined_after(t, end);
            out.push(Num {
                start: i,
                end,
                value,
                key: key_before(t, i),
                line,
                joined,
            });
            if let Some((_, be, _)) = joined {
                i = be;
                continue;
            }
        }
        i = e;
    }
    out
}

type Span = (usize, usize, u32);

/// Each place `rule` is in, in order: the width's span and value, the height's.
fn occurrences(nums: &[Num], rule: &Rule) -> Vec<(Span, Span)> {
    match rule {
        Rule::Joined(k) => nums
            .iter()
            .filter(|n| n.key.as_deref() == Some(k.as_str()))
            .filter_map(|n| {
                n.joined
                    .map(|(bs, be, bv)| ((n.start, n.end, n.value), (bs, be, bv)))
            })
            .collect(),
        Rule::Pair(a, b) => {
            let mut used = vec![false; nums.len()];
            let mut out = Vec::new();
            for n in nums
                .iter()
                .filter(|n| n.key.as_deref() == Some(a.as_str()) && n.joined.is_none())
            {
                let best = nums
                    .iter()
                    .enumerate()
                    .filter(|(j, m)| {
                        !used[*j]
                            && m.key.as_deref() == Some(b.as_str())
                            && m.joined.is_none()
                            && n.line.abs_diff(m.line) <= NEAR_LINES
                    })
                    .min_by_key(|(_, m)| (n.line.abs_diff(m.line), n.start.abs_diff(m.start)))
                    .map(|(j, m)| (j, (m.start, m.end, m.value)));
                if let Some((j, span)) = best {
                    used[j] = true;
                    out.push(((n.start, n.end, n.value), span));
                }
            }
            out
        }
    }
}

/// Pure helper: the places in text `t` that hold exactly the frames' `w`×`h` and look
/// like the game's resolution.
pub(crate) fn find_rules(t: &[u8], w: u32, h: u32) -> Vec<Rule> {
    let nums = numbers(t);
    let mut rules: Vec<Rule> = Vec::new();
    let mut add = |r: Rule| {
        if !rules.contains(&r) {
            rules.push(r);
        }
    };
    for n in &nums {
        let Some(k) = n.key.as_deref() else { continue };
        if excluded(k) {
            continue;
        }
        if let Some((_, _, bv)) = n.joined {
            if n.value == w && bv == h && screenish(k) {
                add(Rule::Joined(k.to_owned()));
            }
            continue;
        }
        if n.value != w {
            continue;
        }
        for m in &nums {
            if let Some(mk) = m.key.as_deref()
                && m.joined.is_none()
                && m.value == h
                && n.line.abs_diff(m.line) <= NEAR_LINES
                && pair_of(k, mk)
            {
                add(Rule::Pair(k.to_owned(), mk.to_owned()));
            }
        }
    }
    rules
}

fn splice(t: &[u8], mut edits: Vec<Span>) -> Vec<u8> {
    edits.sort_by_key(|e| e.0);
    edits.dedup_by_key(|e| e.0);
    let mut out = Vec::with_capacity(t.len() + 16);
    let mut at = 0;
    for (s, e, v) in edits {
        if s < at {
            continue;
        }
        out.extend_from_slice(&t[at..s]);
        out.extend_from_slice(v.to_string().as_bytes());
        at = e;
    }
    out.extend_from_slice(&t[at..]);
    out
}

/// Pure helper: text `t` with `rules`' places the pane's `w`×`h` (where they hold a
/// plausible screen size), and what changed.
pub(crate) fn apply(t: &[u8], rules: &[Rule], w: u32, h: u32) -> (Vec<u8>, Vec<String>) {
    let nums = numbers(t);
    let mut edits = Vec::new();
    let mut changed = Vec::new();
    for r in rules {
        for (a, b) in occurrences(&nums, r) {
            if !plausible_w(a.2) || !plausible_h(b.2) {
                continue;
            }
            if (a.2, b.2) != (w, h) {
                changed.push(format!("{} {}x{}->{w}x{h}", r.describe(), a.2, b.2));
            }
            edits.push((a.0, a.1, w));
            edits.push((b.0, b.1, h));
        }
    }
    (splice(t, edits), changed)
}

/// Pure helper: what the game wrote, `written`, with `rules`' places as `before` (the
/// real file) has them, in order; kept as written where it has none.
pub(crate) fn restore(written: &[u8], before: &[u8], rules: &[Rule]) -> Vec<u8> {
    let (wn, bn) = (numbers(written), numbers(before));
    let mut edits = Vec::new();
    for r in rules {
        let old = occurrences(&bn, r);
        for (i, (a, b)) in occurrences(&wn, r).into_iter().enumerate() {
            if let Some((oa, ob)) = old.get(i) {
                edits.push((a.0, a.1, oa.2));
                edits.push((b.0, b.1, ob.2));
            }
        }
    }
    splice(written, edits)
}

/// A file's bytes as text the scanner reads: UTF-16 (with its byte-order mark) as
/// UTF-8, anything ASCII-based as it is; a binary file (NUL bytes) is none.
fn as_text(bytes: &[u8]) -> Option<(bool, Vec<u8>)> {
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        if rest.len() % 2 != 0 {
            return None;
        }
        let w: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_le_bytes(c))
            .collect();
        return String::from_utf16(&w).ok().map(|s| (true, s.into_bytes()));
    }
    if bytes.contains(&0) {
        return None;
    }
    Some((false, bytes.to_vec()))
}

fn from_text(utf16: bool, t: Vec<u8>) -> Vec<u8> {
    if !utf16 {
        return t;
    }
    // Only ASCII digits changed in text that came from a string: still UTF-8.
    let s = String::from_utf8_lossy(&t);
    [0xFF, 0xFE]
        .into_iter()
        .chain(s.encode_utf16().flat_map(u16::to_le_bytes))
        .collect()
}

/// A learned file's bytes as a copy in a `w`×`h` pane reads them, and what changed.
pub(crate) fn view_bytes(
    bytes: &[u8],
    rules: &[Rule],
    w: u32,
    h: u32,
) -> Option<(Vec<u8>, Vec<String>)> {
    let (u, t) = as_text(bytes)?;
    let (out, changed) = apply(&t, rules, w, h);
    Some((from_text(u, out), changed))
}

/// What the game wrote to a learned file, with its resolution as the real file had it.
pub(crate) fn restore_bytes(written: &[u8], before: &[u8], rules: &[Rule]) -> Option<Vec<u8>> {
    let (u, wt) = as_text(written)?;
    let bt = as_text(before).map(|x| x.1).unwrap_or_default();
    Some(from_text(u, restore(&wt, &bt, rules)))
}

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
        let was = super::BUSY.with(|b| b.replace(true));
        let l = cache_path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .map(|t| parse_cache(&t))
            .unwrap_or_default();
        super::BUSY.with(|b| b.set(was));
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
    let _ = std::thread::Builder::new()
        .name("peerparty-screen-learn".into())
        .spawn(move || {
            super::BUSY.with(|b| b.set(true));
            std::thread::sleep(LOOK_AFTER);
            let _ = std::panic::catch_unwind(|| learn(w, h));
        });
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
        let m = unsafe { GetModuleHandleW(crate::sys::win::wide("ntdll.dll").as_ptr()) };
        crate::sys::win::proc_addr(m, c"NtQueryKey").unwrap_or(0)
    });
    if f == 0 {
        return None;
    }
    let q: QueryKey = unsafe { std::mem::transmute(f) };
    let mut buf = [0u32; 512];
    let mut got = 0u32;
    // KeyNameInformation: the name's length in bytes, then the name.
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

/// A read of registry value `name` under `key` (and subkey `sub`) succeeded with `data`
/// (`len` bytes of type `kind`) in a copy with a pane: a learned one reads as the pane's,
/// another that may be a screen size is noted while learning.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub fn reg_read(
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
        || unsafe { *len } != 4
        || (!kind.is_null() && unsafe { *kind } != 4)
    {
        return;
    }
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

// --- Recognising a saved resolution on sight (`guess`) ---

/// A width and its height are this many lines apart at most, for a guess.
const GUESS_NEAR: usize = 3;
/// Places recognised in one file at most (a windowed and a fullscreen resolution).
const MAX_GUESSES: usize = 2;
/// Files read to recognise a resolution in, per run.
const MAX_GUESS_FILES: usize = 48;
/// Runs a guess may go unconfirmed in before it's dropped.
const GUESS_TRIES: u32 = 3;

/// Pure helper: a width that may be a display mode's.
pub(crate) fn display_w(v: u32) -> bool {
    (640..=7680).contains(&v)
}

/// Pure helper: a height that may be a display mode's.
pub(crate) fn display_h(v: u32) -> bool {
    (480..=4320).contains(&v)
}

/// Pure helper: a size that may be a display mode, 5:4 to 32:9.
pub(crate) fn display_mode(w: u32, h: u32) -> bool {
    display_w(w)
        && display_h(h)
        && u64::from(w) * 100 >= u64::from(h) * 120
        && u64::from(w) * 100 <= u64::from(h) * 360
}

/// Whether `k` (lowercase) has `res` as a word of its own: `res`, `resx`, `res_w`,
/// `x_res`, `defaultres`, `resolution` (not `resource`, `rest`, `result`).
fn res_word(k: &str) -> bool {
    if k.contains("resolution") || k.ends_with("res") {
        return true;
    }
    let b = k.as_bytes();
    let mut from = 0;
    while let Some(off) = k[from..].find("res") {
        let i = from + off;
        let before = i == 0 || !b[i - 1].is_ascii_alphabetic();
        let after = b.get(i + 3).is_none_or(|c| {
            matches!(c, b'x' | b'y' | b'w' | b'h' | b'_' | b'.' | b'-' | b' ') || c.is_ascii_digit()
        });
        if before && after {
            return true;
        }
        from = i + 3;
    }
    false
}

/// Whether a key or section name (lowercase) says it's about the screen.
pub(crate) fn screen_word(k: &str) -> bool {
    res_word(k)
        || [
            "screen",
            "display",
            "window",
            "video",
            "fullscreen",
            "backbuffer",
            "viewport",
            "render",
            "gfx",
            "graphic",
            "monitor",
        ]
        .iter()
        .any(|x| k.contains(x))
}

/// The name of the section around line `line` of `t`: the nearest `[name]`, `name {` /
/// `"name": {` or `<name>` above it, lowercase (None: none within 30 lines).
fn section_of(lines: &[&[u8]], line: usize) -> Option<String> {
    for l in lines[..line.min(lines.len())].iter().rev().take(30) {
        let s = String::from_utf8_lossy(l);
        let s = s.trim();
        let header = (s.starts_with('[') && s.ends_with(']'))
            || s.ends_with('{')
            || (s.starts_with('<')
                && !s.starts_with("</")
                && !s.starts_with("<?")
                && !s.starts_with("<!")
                && s.ends_with('>')
                && !s.ends_with("/>")
                && !s[1..].contains('<'));
        if header {
            let name: String = s
                .chars()
                .take(64)
                .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '.')
                .collect();
            return Some(name.to_ascii_lowercase());
        }
    }
    None
}

/// Pure helper: the places in text `t` that are its saved resolution on sight, with no
/// frames to go by (see the module comment); none when more than `MAX_GUESSES`.
pub(crate) fn guess_rules(t: &[u8]) -> Vec<Rule> {
    let nums = numbers(t);
    let lines: Vec<&[u8]> = t.split(|b| *b == b'\n').collect();
    let mut rules: Vec<Rule> = Vec::new();
    let mut add = |r: Rule| {
        if !rules.contains(&r) {
            rules.push(r);
        }
    };
    for n in &nums {
        let Some(k) = n.key.as_deref() else { continue };
        if excluded(k) {
            continue;
        }
        if let Some((_, _, bv)) = n.joined {
            if display_mode(n.value, bv) && screen_word(k) {
                add(Rule::Joined(k.to_owned()));
            }
            continue;
        }
        if !display_w(n.value) {
            continue;
        }
        for m in &nums {
            let Some(mk) = m.key.as_deref() else { continue };
            if m.joined.is_some()
                || n.line.abs_diff(m.line) > GUESS_NEAR
                || !display_mode(n.value, m.value)
                || !pair_of(k, mk)
            {
                continue;
            }
            if (screen_word(k) && screen_word(mk))
                || section_of(&lines, n.line.min(m.line)).is_some_and(|s| screen_word(&s))
            {
                add(Rule::Pair(k.to_owned(), mk.to_owned()));
            }
        }
    }
    // Every place of every rule must hold a display mode: one holding anything else
    // isn't a resolution as this reads it.
    let ok = rules.iter().all(|r| {
        occurrences(&nums, r)
            .iter()
            .all(|(a, b)| display_mode(a.2, b.2))
    });
    if !ok || rules.len() > MAX_GUESSES {
        Vec::new()
    } else {
        rules
    }
}

/// Pure helper: whether `path` is named like a settings file worth reading to recognise
/// a resolution in.
pub(crate) fn settings_named(path: &str) -> bool {
    if !text_like(path) {
        return false;
    }
    let name = path
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let (stem, ext) = name.rsplit_once('.').unwrap_or((name.as_str(), ""));
    if [
        "ini",
        "cfg",
        "conf",
        "config",
        "prefs",
        "settings",
        "set",
        "opt",
        "options",
        "properties",
    ]
    .contains(&ext)
    {
        return true;
    }
    if ![
        "json", "xml", "txt", "toml", "yaml", "yml", "lua", "vdf", "",
    ]
    .contains(&ext)
    {
        return false;
    }
    [
        "config",
        "setting",
        "option",
        "pref",
        "video",
        "display",
        "graphic",
        "screen",
        "user",
        "setup",
        "engine",
        "game",
        "profile",
        "system",
        "launcher",
        "default",
        "window",
        "render",
        "gfx",
        "resolution",
        "client",
    ]
    .iter()
    .any(|x| stem.contains(x))
}

/// What's recognised as the saved resolution in the file at `path`, read once a run
/// (`guess`; none: read as it is). Runs where PeerParty's own file calls aren't routed
/// (screen_ini.rs `route`).
pub(crate) fn guessed_for(path: &str) -> Vec<Rule> {
    if !crate::config::screen_on("guess")
        || !settings_named(path)
        || not_the_games(&path.to_lowercase())
    {
        return Vec::new();
    }
    let id = file_id(path);
    if let Some(r) = super::lock_sdk(&STATE.guesses, "saves.screen_learn.guesses").get(&id) {
        return r.clone();
    }
    if super::lock_sdk(&STATE.guesses, "saves.screen_learn.guesses").len() >= MAX_GUESS_FILES {
        return Vec::new();
    }
    let dropped = {
        let g = super::lock_sdk(learned(), "saves.screen_learn.learned");
        g.tried.get(&id).copied().unwrap_or(0) >= GUESS_TRIES && !g.confirmed.contains(&id)
    };
    let rules = if dropped {
        Vec::new()
    } else {
        let was = super::BUSY.with(|b| b.replace(true));
        let bytes = std::fs::metadata(path)
            .ok()
            .filter(|m| m.is_file() && m.len() <= MAX_FILE_BYTES)
            .and_then(|_| std::fs::read(path).ok());
        super::BUSY.with(|b| b.set(was));
        bytes
            .and_then(|b| as_text(&b))
            .map(|(_, t)| guess_rules(&t))
            .unwrap_or_default()
    };
    if !rules.is_empty() {
        STATE.any_guesses.store(true, Ordering::Release);
    }
    {
        let mut guesses = super::lock_sdk(&STATE.guesses, "saves.screen_learn.guesses");
        guesses.insert(id.clone(), rules.clone());
        if guesses.len() >= MAX_GUESS_FILES {
            STATE.guess_full.store(true, Ordering::Release);
        }
    }
    if !rules.is_empty() {
        let was = super::BUSY.with(|b| b.replace(true));
        remember(&format!("tried\t{id}"));
        super::BUSY.with(|b| b.set(was));
        let what: Vec<String> = rules.iter().map(Rule::describe).collect();
        log!(
            "screen: {path} looks like it holds the game's saved resolution ({}): a split-screen copy reads it as its pane's from the start (recognised on sight; PEERPARTY_SCREEN_OFF=guess turns this off)",
            what.join(", ")
        );
    }
    rules
}

/// The game's frames came at its pane's size: the files whose saved resolution was
/// recognised this run are kept as right (once a run, off the game's thread).
fn confirm_guesses() {
    let ids: Vec<String> = super::lock_sdk(&STATE.guesses, "saves.screen_learn.guesses")
        .iter()
        .filter(|(_, r)| !r.is_empty())
        .map(|(i, _)| i.clone())
        .collect();
    if ids.is_empty() || STATE.confirmed.swap(true, Ordering::Relaxed) {
        return;
    }
    let _ = std::thread::Builder::new().name("peerparty-screen-confirm".into()).spawn(move || {
        super::BUSY.with(|b| b.set(true));
        let l = learned();
        for id in ids {
            let new = super::lock_sdk(l, "saves.screen_learn.learned").confirmed.insert(id.clone());
            if new {
                remember(&format!("confirmed\t{id}"));
            }
        }
        log!("screen: the game draws at its pane's size: the saved resolution recognised on sight was right");
    });
}

/// Pure helper: which side a registry value (lowercase) recognised on sight as a saved
/// resolution is (true: the width), or None.
pub(crate) fn guess_reg_side(n: &str) -> Option<bool> {
    if n.starts_with("screenmanager") || excluded(n) || !screen_word(n) {
        return None;
    }
    if n.contains("width") {
        return Some(true);
    }
    if n.contains("height") {
        return Some(false);
    }
    let t = n.trim_end_matches(['_', '.', ' ']);
    let axis = t.chars().last()?;
    let rest = &t[..t.len() - axis.len_utf8()];
    if !(res_word(rest) || rest.contains("size")) {
        return None;
    }
    match axis {
        'x' | 'w' => Some(true),
        'y' | 'h' => Some(false),
        _ => None,
    }
}

/// Whether registry key `key` (and `sub`) is a program's own under the user's or the
/// machine's `Software`, not Windows' or a driver's.
fn games_own_key(key: isize, sub: Option<&str>) -> bool {
    let mut p = key_path(key).unwrap_or_default().to_ascii_lowercase();
    if let Some(s) = sub.filter(|s| !s.is_empty()) {
        p.push('\\');
        p.push_str(&s.to_ascii_lowercase());
    }
    p.starts_with("\\registry\\")
        && p.contains("\\software\\")
        && ![
            "\\microsoft\\",
            "\\classes\\",
            "\\policies\\",
            "\\nvidia",
            "\\amd",
            "\\intel",
            "\\wow6432node\\microsoft",
        ]
        .iter()
        .any(|x| p.contains(x))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(t: &str, w: u32, h: u32) -> Vec<Rule> {
        find_rules(t.as_bytes(), w, h)
    }

    fn pair(a: &str, b: &str) -> Rule {
        Rule::Pair(a.into(), b.into())
    }

    #[test]
    fn saved_resolutions_are_recognised_on_sight() {
        let g = |t: &str| guess_rules(t.as_bytes());
        assert_eq!(
            g("[Display]\nWidth=1024\nHeight=768\n"),
            vec![pair("width", "height")]
        );
        assert_eq!(
            g("ResolutionWidth=1920\nResolutionHeight=1080\n"),
            vec![pair("resolutionwidth", "resolutionheight")]
        );
        assert_eq!(
            g("{\n \"video\": {\n  \"width\": 1280,\n  \"height\": 720\n }\n}"),
            vec![pair("width", "height")]
        );
        assert_eq!(
            g("<Graphics>\n<ScreenWidth>2560</ScreenWidth>\n<ScreenHeight>1440</ScreenHeight>\n"),
            vec![pair("screenwidth", "screenheight")]
        );
        assert_eq!(
            g("resolution = 1920x1080\n"),
            vec![Rule::Joined("resolution".into())]
        );
        assert_eq!(g("resx 1600\nresy 900\n"), vec![pair("resx", "resy")]);
        // Not a display mode, not about the screen, or not near enough.
        assert!(g("[Window]\nWidth=300\nHeight=200\n").is_empty());
        assert!(g("[Inventory]\nWidth=1024\nHeight=768\n").is_empty());
        assert!(g("Width=1024\nHeight=768\n").is_empty());
        assert!(g("IconWidth=1024\nIconHeight=768\n").is_empty());
        assert!(g("MaxScreenWidth=1920\nMaxScreenHeight=1080\n").is_empty());
        assert!(g("[Video]\nShadowWidth=2048\nShadowHeight=1024\n").is_empty());
        assert!(g("ScreenWidth=1920\n\n\n\n\nScreenHeight=1080\n").is_empty());
        assert!(
            g("screen = 1080x1920\n").is_empty(),
            "portrait: not a display mode as this reads it"
        );
        // Too many places: not telling.
        assert!(g("[Video]\nAWidth=1920\nAHeight=1080\nBWidth=1280\nBHeight=720\nCWidth=1600\nCHeight=900\n").is_empty());
        // A place that also holds something else isn't a resolution.
        assert!(
            g("[Display]\nWidth=1024\nHeight=768\n[Display]\nWidth=64\nHeight=64\n").is_empty()
        );
    }

    #[test]
    fn registry_values_are_recognised_on_sight() {
        assert_eq!(guess_reg_side("screenwidth"), Some(true));
        assert_eq!(guess_reg_side("resolutionheight"), Some(false));
        assert_eq!(guess_reg_side("resx"), Some(true));
        assert_eq!(guess_reg_side("res_y"), Some(false));
        assert_eq!(guess_reg_side("windowsizex"), Some(true));
        for n in [
            "width",
            "windowposx",
            "windowx",
            "iconwidth",
            "screenmanager resolution width_h182942802",
            "resourcewidth",
            "maxscreenwidth",
            "volume",
        ] {
            assert_eq!(guess_reg_side(n), None, "{n}");
        }
        assert!(display_mode(1920, 1080) && display_mode(1280, 1024) && display_mode(5120, 1440));
        assert!(!display_mode(1080, 1920) && !display_mode(320, 240) && !display_mode(8192, 4320));
    }

    #[test]
    fn settings_files_are_told_by_name() {
        for p in [
            r"C:\G\settings.ini",
            r"C:\G\Video.json",
            r"C:\Users\a\Documents\G\user.cfg",
            r"D:\G\GraphicsSettings.xml",
            r"C:\G\config",
        ] {
            assert!(settings_named(p), "{p}");
        }
        for p in [
            r"C:\G\data\items.json",
            r"C:\G\readme.txt",
            r"C:\G\level.dat",
            r"\\server\g\settings.ini",
        ] {
            assert!(!settings_named(p), "{p}");
        }
    }

    #[test]
    fn width_and_height_keys_are_paired() {
        for (a, b) in [
            ("screenwidth", "screenheight"),
            ("width", "height"),
            ("resolutionsizex", "resolutionsizey"),
            ("resx", "resy"),
            ("x_res", "y_res"),
            ("setting.defaultres", "setting.defaultresheight"),
            ("iresw", "iresh"),
            ("windowwidth", "windowheight"),
        ] {
            assert!(pair_of(a, b), "{a}/{b}");
        }
        for (a, b) in [
            ("windowx", "windowy"),
            ("posx", "posy"),
            ("x", "y"),
            ("w", "h"),
            ("uireferencewidth", "uireferenceheight"),
            ("shadowmapwidth", "shadowmapheight"),
            ("maxwidth", "maxheight"),
            ("width", "width"),
            ("screenwidth", "windowheight"),
        ] {
            assert!(!pair_of(a, b), "{a}/{b}");
        }
    }

    #[test]
    fn resolutions_are_found_in_common_formats() {
        // INI.
        assert_eq!(
            rules(
                "[Display]\r\nScreenWidth=1024\r\nScreenHeight=768\r\nFullscreen=1\r\n",
                1024,
                768
            ),
            vec![pair("screenwidth", "screenheight")]
        );
        // XML elements and attributes.
        assert_eq!(
            rules(
                "<Video>\n  <Width>1280</Width>\n  <Height>720</Height>\n</Video>\n",
                1280,
                720
            ),
            vec![pair("width", "height")]
        );
        assert_eq!(
            rules(
                r#"<Resolution width="1920" height="1080" refresh="60"/>"#,
                1920,
                1080
            ),
            vec![pair("width", "height")]
        );
        // JSON, on one line and nested.
        assert_eq!(
            rules(
                r#"{"graphics":{"resX":1600,"resY":900,"vsync":true}}"#,
                1600,
                900
            ),
            vec![pair("resx", "resy")]
        );
        assert_eq!(
            rules(
                "{\n  \"Resolution\": [1920, 1080],\n  \"Quality\": 3\n}",
                1920,
                1080
            ),
            vec![Rule::Joined("resolution".into())]
        );
        // One value: an engine's options.txt, "WxH" strings, Source's cfg.
        assert_eq!(
            rules(
                "resolution                = 1024 768\r\nrefreshRate = 100 1\r\n",
                1024,
                768
            ),
            vec![Rule::Joined("resolution".into())]
        );
        assert_eq!(
            rules("ScreenMode=1\nResolution=\"1920x1080\"\n", 1920, 1080),
            vec![Rule::Joined("resolution".into())]
        );
        assert_eq!(
            rules(
                "\"setting.defaultres\"\t\t\"1920\"\n\"setting.defaultresheight\"\t\t\"1080\"\n",
                1920,
                1080
            ),
            vec![pair("setting.defaultres", "setting.defaultresheight")]
        );
        // YAML and Lua.
        assert_eq!(
            rules("display:\n  width: 2560\n  height: 1440\n", 2560, 1440),
            vec![pair("width", "height")]
        );
        assert_eq!(
            rules("screen_width = 800\nscreen_height = 600\n", 800, 600),
            vec![pair("screen_width", "screen_height")]
        );
    }

    #[test]
    fn other_sizes_and_numbers_are_not_taken() {
        // Not the frames' size, or only one side of it.
        assert!(rules("Width=1024\nHeight=600\n", 1024, 768).is_empty());
        // Sizes of other things.
        assert!(rules("ShadowMapWidth=1024\nShadowMapHeight=768\nUIReferenceWidth=1024\nUIReferenceHeight=768\n", 1024, 768).is_empty());
        assert!(
            rules(
                "MaxWidth=1024\nMaxHeight=768\nWindowPosX=1024\nWindowPosY=768\n",
                1024,
                768
            )
            .is_empty()
        );
        // A list of modes, decimals, numbers inside names, negatives.
        assert!(rules("modes = 1024 768 1280 720\n", 1024, 768).is_empty());
        assert!(rules("Width=1024.5\nHeight=768.0\n", 1024, 768).is_empty());
        assert!(rules("tex1024=1\nb768=2\nWidth=-1024\nHeight=-768\n", 1024, 768).is_empty());
        // A joined value on a key that isn't the screen's.
        assert!(rules("aspect = 1024 768\n", 1024, 768).is_empty());
        // The two far apart.
        let far = format!("Width=1024\n{}Height=768\n", "x=1\n".repeat(60));
        assert!(rules(&far, 1024, 768).is_empty());
    }

    #[test]
    fn learned_places_read_as_the_pane_and_go_back_on_write() {
        let real =
            "; video\r\n[Display]\r\nScreenWidth = 1024\r\nScreenHeight = 768\r\nGamma=1.2\r\n";
        let r = vec![pair("screenwidth", "screenheight")];
        let (view, changed) = apply(real.as_bytes(), &r, 1720, 1440);
        assert_eq!(
            String::from_utf8(view.clone()).unwrap(),
            real.replace("1024", "1720").replace("768", "1440")
        );
        assert_eq!(
            changed,
            vec!["screenwidth/screenheight 1024x768->1720x1440".to_owned()]
        );
        // The game writes the pane's back with a setting changed: its resolution goes back.
        let written = String::from_utf8(view)
            .unwrap()
            .replace("Gamma=1.2", "Gamma=1.5");
        let merged = restore(written.as_bytes(), real.as_bytes(), &r);
        assert_eq!(
            String::from_utf8(merged).unwrap(),
            real.replace("Gamma=1.2", "Gamma=1.5")
        );
        // No real file yet: kept as written.
        assert_eq!(restore(written.as_bytes(), b"", &r), written.as_bytes());
        // A value that isn't a screen size (0: "native", -1) isn't changed.
        let auto = "ScreenWidth=0\nScreenHeight=0\n";
        assert_eq!(apply(auto.as_bytes(), &r, 1720, 1440).0, auto.as_bytes());
        // Joined, keeping its separator.
        let j = vec![Rule::Joined("resolution".into())];
        assert_eq!(
            apply(b"Resolution=\"1920x1080\"\n", &j, 1720, 1440).0,
            b"Resolution=\"1720x1440\"\n"
        );
        assert_eq!(
            apply(b"resolution = 1024 768\n", &j, 1720, 1440).0,
            b"resolution = 1720 1440\n"
        );
    }

    #[test]
    fn utf16_files_come_back_as_utf16() {
        let text = "[V]\r\nWidth=1024\r\nHeight=768\r\nName=Zo\u{eb}\r\n";
        let bytes: Vec<u8> = [0xFF, 0xFE]
            .into_iter()
            .chain(text.encode_utf16().flat_map(u16::to_le_bytes))
            .collect();
        let r = vec![pair("width", "height")];
        let (out, _) = view_bytes(&bytes, &r, 1720, 1440).unwrap();
        let want = text.replace("1024", "1720").replace("768", "1440");
        let want: Vec<u8> = [0xFF, 0xFE]
            .into_iter()
            .chain(want.encode_utf16().flat_map(u16::to_le_bytes))
            .collect();
        assert_eq!(out, want);
        // Binary files aren't text.
        assert!(view_bytes(b"W\0i\0d\0t\0h\0", &r, 1720, 1440).is_none());
    }

    #[test]
    fn settings_like_paths_and_cache_lines() {
        assert!(text_like(r"C:\Users\p\Documents\My Games\X\settings.ini"));
        assert!(text_like(r"\\?\C:\Games\X\config\video.JSON"));
        assert!(text_like(r"C:\Games\X\prefs"));
        assert!(!text_like(r"C:\Games\X\data.pak"));
        assert!(!text_like(r"\\.\pipe\x"));
        assert!(!text_like("CONIN$"));
        assert_eq!(
            file_id(
                r"C:\Users\p\AppData\Local\peerparty\saves\g\player-2\fs\Documents\My Games\X\cfg.ini"
            ),
            r"my games\x\cfg.ini"
        );
        assert_eq!(
            file_id(r"C:\Users\p\Cloud\Documents\My Games\X\cfg.ini"),
            r"my games\x\cfg.ini"
        );
        let l = parse_cache(
            "file\tmy games\\x\\cfg.ini\tpair\tscreenwidth\tscreenheight\nfile\tmy games\\x\\cfg.ini\tpair\tscreenwidth\tscreenheight\nfile\ta\\b\\c.txt\tjoined\tresolution\nreg\tcompany\\game\twidth\theight\njunk\n",
        );
        assert_eq!(l.files.len(), 2, "duplicates once");
        assert_eq!(
            l.regs,
            vec![(
                "company\\game".to_owned(),
                "width".to_owned(),
                "height".to_owned()
            )]
        );
        assert!(
            reg_sizeish("screenwidth")
                && reg_sizeish("resolution_h")
                && !reg_sizeish("screenmanager resolution width_h1")
                && !reg_sizeish("volume")
        );
    }

    #[test]
    fn too_many_matches_are_counted() {
        let t = "A.Width=1024\nA.Height=768\nB.ScreenWidth=1024\nB.ScreenHeight=768\nC.ResX=1024\nC.ResY=768\nD.ViewWidth=1024\nD.ViewHeight=768\n";
        assert!(rules(t, 1024, 768).len() > MAX_RULES);
    }
}
