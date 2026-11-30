//! Saved resolutions found by watching, for any game, in a split-screen copy. Unity's
//! registry values (screen_prefs.rs), Unreal's `GameUserSettings.ini` and Crate's
//! `Settings\options.txt` (screen_ini.rs) are known by name; any other game that keeps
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
//! The first split-screen run of a game whose resolution isn't known yet starts at its
//! saved size; its window is then sized to its frames (video/fullscreen.rs) so the mouse
//! is right, and the next run starts at the pane's.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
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
    "min", "max", "reference", "design", "font", "icon", "thumb", "texture", "shadow", "capture", "record", "screenshot", "minimap", "cursor",
    "border", "margin", "padding", "button", "panel", "column", "tile", "grid", "sprite", "image", "photo", "movie", "cinematic", "scale",
    "percent", "chat", "console", "editor", "debug", "crop", "offset", "pos", "map", "atlas", "buffer", "cache", "particle", "decal",
];

fn excluded(k: &str) -> bool {
    EXCLUDED.iter().any(|x| k.contains(x))
}

/// Whether a key holding both numbers names the screen's size.
fn screenish(k: &str) -> bool {
    ["res", "size", "mode", "screen", "display", "window", "video", "dim"].iter().any(|x| k.contains(x))
}

/// Pure helper: whether keys `a` and `b` (lowercase) are a width and its height.
pub(crate) fn pair_of(a: &str, b: &str) -> bool {
    if a == b || excluded(a) || excluded(b) {
        return false;
    }
    for (w, h, need_context) in [("width", "height", false), ("w", "h", true), ("x", "y", true)] {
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
    b.strip_suffix("height").is_some_and(|base| base == a && a.contains("res"))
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
    let first = k.iter().position(|b| b.is_ascii_alphabetic() || *b == b'_')?;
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
        let glued = prev.is_ascii_alphanumeric() || matches!(prev, b'_' | b'.' | b'-' | b'+' | b'#');
        let mut e = i;
        while e < t.len() && t[e].is_ascii_digit() {
            e += 1;
        }
        if !glued && let Some((end, value)) = digits_at(t, i) {
            let joined = joined_after(t, end);
            out.push(Num { start: i, end, value, key: key_before(t, i), line, joined });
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
            .filter_map(|n| n.joined.map(|(bs, be, bv)| ((n.start, n.end, n.value), (bs, be, bv))))
            .collect(),
        Rule::Pair(a, b) => {
            let mut used = vec![false; nums.len()];
            let mut out = Vec::new();
            for n in nums.iter().filter(|n| n.key.as_deref() == Some(a.as_str()) && n.joined.is_none()) {
                let best = nums
                    .iter()
                    .enumerate()
                    .filter(|(j, m)| !used[*j] && m.key.as_deref() == Some(b.as_str()) && m.joined.is_none() && n.line.abs_diff(m.line) <= NEAR_LINES)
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
        let w: Vec<u16> = rest.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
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
    [0xFF, 0xFE].into_iter().chain(s.encode_utf16().flat_map(u16::to_le_bytes)).collect()
}

/// A learned file's bytes as a copy in a `w`×`h` pane reads them, and what changed.
pub(crate) fn view_bytes(bytes: &[u8], rules: &[Rule], w: u32, h: u32) -> Option<(Vec<u8>, Vec<String>)> {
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
}

static LEARNED: OnceLock<Mutex<Learned>> = OnceLock::new();
static ANY_FILES: AtomicBool = AtomicBool::new(false);
static ANY_REGS: AtomicBool = AtomicBool::new(false);

/// A file's id: its last three path parts, lowercase, the same for every player's copy
/// of it (vfs.rs) and the real one.
pub(crate) fn file_id(path: &str) -> String {
    let parts: Vec<&str> = path.rsplit(['\\', '/']).filter(|p| !p.is_empty()).take(3).collect();
    parts.iter().rev().map(|p| p.to_ascii_lowercase()).collect::<Vec<_>>().join("\\")
}

fn cache_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let mut hash: u32 = 0x811c_9dc5;
    for b in exe.to_string_lossy().to_lowercase().bytes() {
        hash ^= u32::from(b);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    let game = crate::util::local_store::component(&crate::util::local_store::game_name()?);
    Some(crate::util::local_store::peerparty_dir()?.join("screen-learned").join(format!("{game}-{hash:08x}.txt")))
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

fn learned() -> &'static Mutex<Learned> {
    LEARNED.get_or_init(|| {
        // Our own read: not routed to a player's folder or a view.
        let was = super::BUSY.with(|b| b.replace(true));
        let l = cache_path().and_then(|p| std::fs::read_to_string(p).ok()).map(|t| parse_cache(&t)).unwrap_or_default();
        super::BUSY.with(|b| b.set(was));
        ANY_FILES.store(!l.files.is_empty(), Ordering::Relaxed);
        ANY_REGS.store(!l.regs.is_empty(), Ordering::Relaxed);
        if !l.files.is_empty() || !l.regs.is_empty() {
            log!("screen: {} learned place(s) of this game's resolution: read as its pane's", l.files.len() + l.regs.len());
        }
        Mutex::new(l)
    })
}

fn remember(line: &str) {
    use std::io::Write;
    let Some(p) = cache_path() else { return };
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&p) {
        let _ = writeln!(f, "{line}");
    }
}

/// The learned places of the file at `path` (none: read as it is).
pub(crate) fn rules_for(path: &str) -> Vec<Rule> {
    let l = learned();
    if !ANY_FILES.load(Ordering::Relaxed) {
        return Vec::new();
    }
    let id = file_id(path);
    crate::sys::lock(l).files.iter().filter(|(i, _)| *i == id).map(|(_, r)| r.clone()).collect()
}

// --- Watching ---

static START: OnceLock<Instant> = OnceLock::new();

fn learning() -> bool {
    START.get_or_init(Instant::now).elapsed() <= LEARN_FOR
}

static FILES: Mutex<Vec<String>> = Mutex::new(Vec::new());
static REGS: Mutex<Vec<(String, String, u32)>> = Mutex::new(Vec::new());
static SIZES: Mutex<Vec<(u32, u32)>> = Mutex::new(Vec::new());

const TEXT_EXTS: &[&str] = &[
    "ini", "cfg", "conf", "config", "txt", "json", "xml", "yaml", "yml", "toml", "properties", "prefs", "settings", "set", "opt", "options", "lua", "vdf", "dat2",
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
    static SKIP: OnceLock<Vec<String>> = OnceLock::new();
    let skip = SKIP.get_or_init(|| {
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
    if !learning() || !text_like(path) {
        return;
    }
    let lower = path.to_lowercase();
    if not_the_games(&lower) {
        return;
    }
    let mut f = crate::sys::lock(&FILES);
    if f.len() < MAX_FILES && !f.iter().any(|p| p.eq_ignore_ascii_case(path)) {
        f.push(path.to_owned());
    }
}

/// The game's frames come at `w`×`h` in its window (video/mod.rs `report_viewport`, a
/// new size): the noted files and values are looked in for it, a little later and on a
/// thread of its own.
pub(crate) fn note_frames(w: u32, h: u32) {
    if w < 640 || h < 480 || !learning() {
        return;
    }
    {
        let mut s = crate::sys::lock(&SIZES);
        if s.contains(&(w, h)) || s.len() >= 6 {
            return;
        }
        s.push((w, h));
    }
    let _ = std::thread::Builder::new().name("peerparty-screen-learn".into()).spawn(move || {
        super::BUSY.with(|b| b.set(true));
        std::thread::sleep(LOOK_AFTER);
        let _ = std::panic::catch_unwind(|| learn(w, h));
    });
}

fn learn(w: u32, h: u32) {
    let files: Vec<String> = crate::sys::lock(&FILES).clone();
    let l = learned();
    for path in files {
        let Ok(meta) = std::fs::metadata(&path) else { continue };
        if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else { continue };
        let Some((_, text)) = as_text(&bytes) else { continue };
        let rules = find_rules(&text, w, h);
        if rules.is_empty() {
            continue;
        }
        if rules.len() > MAX_RULES {
            log!("screen: {path} has {} places holding the game's {w}x{h}: too many to tell which is its resolution, left alone", rules.len());
            continue;
        }
        let id = file_id(&path);
        for r in rules {
            let added = {
                let mut g = crate::sys::lock(l);
                let known = g.files.iter().any(|(i, x)| *i == id && *x == r);
                if !known {
                    g.files.push((id.clone(), r.clone()));
                }
                !known
            };
            if added {
                ANY_FILES.store(true, Ordering::Relaxed);
                match &r {
                    Rule::Pair(a, b) => remember(&format!("file\t{id}\tpair\t{a}\t{b}")),
                    Rule::Joined(k) => remember(&format!("file\t{id}\tjoined\t{k}")),
                }
                log!("screen: learned that the game keeps its resolution in {path} ({}, it holds the {w}x{h} the game draws at): from now on a split-screen copy reads it as its pane's", r.describe());
            }
        }
    }
    let regs = crate::sys::lock(&REGS).clone();
    let mut pairs = Vec::new();
    for (k, a, av) in &regs {
        if *av != w {
            continue;
        }
        for (k2, b, bv) in &regs {
            if k2 == k && *bv == h && pair_of(a, b) && !pairs.contains(&(k.clone(), a.clone(), b.clone())) {
                pairs.push((k.clone(), a.clone(), b.clone()));
            }
        }
    }
    if pairs.len() > MAX_RULES {
        log!("screen: {} pairs of registry values hold the game's {w}x{h}: too many to tell which is its resolution, left alone", pairs.len());
        return;
    }
    for p in pairs {
        let added = {
            let mut g = crate::sys::lock(l);
            let known = g.regs.contains(&p);
            if !known {
                g.regs.push(p.clone());
            }
            !known
        };
        if added {
            ANY_REGS.store(true, Ordering::Relaxed);
            remember(&format!("reg\t{}\t{}\t{}", p.0, p.1, p.2));
            log!("screen: learned that the game keeps its resolution in registry values {}\\{}/{} (they hold the {w}x{h} it draws at): from now on a split-screen copy reads them as its pane's", p.0, p.1, p.2);
        }
    }
}

// --- Registry ---

/// Pure helper: whether a registry value's name (lowercase) may be a screen size.
pub(crate) fn reg_sizeish(n: &str) -> bool {
    !n.starts_with("screenmanager") && ["width", "height", "res", "size", "dim"].iter().any(|x| n.contains(x)) && !excluded(n)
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
    static F: OnceLock<usize> = OnceLock::new();
    let f = *F.get_or_init(|| {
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
    if unsafe { q(key, 3, buf.as_mut_ptr().cast(), (buf.len() * 4) as u32, &mut got) } < 0 {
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
    parts.iter().rev().map(|x| x.to_ascii_lowercase()).collect::<Vec<_>>().join("\\")
}

/// Which side a learned registry value is (true: the width), for key `id`, name `n`.
fn learned_reg(id: &str, n: &str) -> Option<bool> {
    let l = learned();
    if !ANY_REGS.load(Ordering::Relaxed) {
        return None;
    }
    crate::sys::lock(l).regs.iter().find_map(|(k, a, b)| {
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
pub(crate) fn reg_read(key: isize, sub: Option<String>, name: Option<String>, kind: *const u32, data: *mut u8, len: *const u32) {
    let Some(name) = name else { return };
    let lower = name.to_ascii_lowercase();
    if !reg_sizeish(&lower) {
        return;
    }
    if data.is_null() || len.is_null() || unsafe { *len } != 4 || (!kind.is_null() && unsafe { *kind } != 4) {
        return;
    }
    let v = unsafe { (data as *const u32).read_unaligned() };
    if !plausible_h(v) {
        return;
    }
    let id = key_id(key, sub.as_deref());
    if let Some(is_w) = learned_reg(&id, &lower) {
        let Some((pw, ph)) = crate::window::virtual_size() else { return };
        if is_w && !plausible_w(v) {
            return;
        }
        let nv = if is_w { pw } else { ph };
        unsafe { (data as *mut u32).write_unaligned(nv) };
        if nv != v {
            crate::log::throttled("screen: learned reg read", 4, |_| log!("screen: the game's saved {id}\\{name} ({v}) reads as its pane's {nv} (learned)"));
        }
        return;
    }
    if !learning() {
        return;
    }
    let mut r = crate::sys::lock(&REGS);
    if r.len() < MAX_REG && !r.iter().any(|(k, n, _)| *k == id && *n == lower) {
        r.push((id, lower, v));
    }
}

/// Whether a write of registry value `name` under `key` doesn't happen: a learned
/// resolution value isn't saved from split screen (the single-window one stays).
pub(crate) fn reg_skip_write(key: isize, name: Option<String>) -> bool {
    if !ANY_REGS.load(Ordering::Relaxed) && LEARNED.get().is_some() {
        return false;
    }
    let Some(name) = name else { return false };
    let lower = name.to_ascii_lowercase();
    if !reg_sizeish(&lower) || learned_reg(&key_id(key, None), &lower).is_none() {
        return false;
    }
    crate::log::throttled("screen: learned reg write", 2, |_| log!("screen: the game's resolution value {name} isn't saved from split screen (learned; the single-window one stays)"));
    true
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
        assert_eq!(rules("[Display]\r\nScreenWidth=1024\r\nScreenHeight=768\r\nFullscreen=1\r\n", 1024, 768), vec![pair("screenwidth", "screenheight")]);
        // XML elements and attributes.
        assert_eq!(rules("<Video>\n  <Width>1280</Width>\n  <Height>720</Height>\n</Video>\n", 1280, 720), vec![pair("width", "height")]);
        assert_eq!(rules(r#"<Resolution width="1920" height="1080" refresh="60"/>"#, 1920, 1080), vec![pair("width", "height")]);
        // JSON, on one line and nested.
        assert_eq!(rules(r#"{"graphics":{"resX":1600,"resY":900,"vsync":true}}"#, 1600, 900), vec![pair("resx", "resy")]);
        assert_eq!(rules("{\n  \"Resolution\": [1920, 1080],\n  \"Quality\": 3\n}", 1920, 1080), vec![Rule::Joined("resolution".into())]);
        // One value: Crate's options.txt, "WxH" strings, Source's cfg.
        assert_eq!(rules("resolution                = 1024 768\r\nrefreshRate = 100 1\r\n", 1024, 768), vec![Rule::Joined("resolution".into())]);
        assert_eq!(rules("ScreenMode=1\nResolution=\"1920x1080\"\n", 1920, 1080), vec![Rule::Joined("resolution".into())]);
        assert_eq!(rules("\"setting.defaultres\"\t\t\"1920\"\n\"setting.defaultresheight\"\t\t\"1080\"\n", 1920, 1080), vec![pair("setting.defaultres", "setting.defaultresheight")]);
        // YAML and Lua.
        assert_eq!(rules("display:\n  width: 2560\n  height: 1440\n", 2560, 1440), vec![pair("width", "height")]);
        assert_eq!(rules("screen_width = 800\nscreen_height = 600\n", 800, 600), vec![pair("screen_width", "screen_height")]);
    }

    #[test]
    fn other_sizes_and_numbers_are_not_taken() {
        // Not the frames' size, or only one side of it.
        assert!(rules("Width=1024\nHeight=600\n", 1024, 768).is_empty());
        // Sizes of other things.
        assert!(rules("ShadowMapWidth=1024\nShadowMapHeight=768\nUIReferenceWidth=1024\nUIReferenceHeight=768\n", 1024, 768).is_empty());
        assert!(rules("MaxWidth=1024\nMaxHeight=768\nWindowPosX=1024\nWindowPosY=768\n", 1024, 768).is_empty());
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
        let real = "; video\r\n[Display]\r\nScreenWidth = 1024\r\nScreenHeight = 768\r\nGamma=1.2\r\n";
        let r = vec![pair("screenwidth", "screenheight")];
        let (view, changed) = apply(real.as_bytes(), &r, 1720, 1440);
        assert_eq!(String::from_utf8(view.clone()).unwrap(), real.replace("1024", "1720").replace("768", "1440"));
        assert_eq!(changed, vec!["screenwidth/screenheight 1024x768->1720x1440".to_owned()]);
        // The game writes the pane's back with a setting changed: its resolution goes back.
        let written = String::from_utf8(view).unwrap().replace("Gamma=1.2", "Gamma=1.5");
        let merged = restore(written.as_bytes(), real.as_bytes(), &r);
        assert_eq!(String::from_utf8(merged).unwrap(), real.replace("Gamma=1.2", "Gamma=1.5"));
        // No real file yet: kept as written.
        assert_eq!(restore(written.as_bytes(), b"", &r), written.as_bytes());
        // A value that isn't a screen size (0: "native", -1) isn't changed.
        let auto = "ScreenWidth=0\nScreenHeight=0\n";
        assert_eq!(apply(auto.as_bytes(), &r, 1720, 1440).0, auto.as_bytes());
        // Joined, keeping its separator.
        let j = vec![Rule::Joined("resolution".into())];
        assert_eq!(apply(b"Resolution=\"1920x1080\"\n", &j, 1720, 1440).0, b"Resolution=\"1720x1440\"\n");
        assert_eq!(apply(b"resolution = 1024 768\n", &j, 1720, 1440).0, b"resolution = 1720 1440\n");
    }

    #[test]
    fn utf16_files_come_back_as_utf16() {
        let text = "[V]\r\nWidth=1024\r\nHeight=768\r\nName=Zo\u{eb}\r\n";
        let bytes: Vec<u8> = [0xFF, 0xFE].into_iter().chain(text.encode_utf16().flat_map(u16::to_le_bytes)).collect();
        let r = vec![pair("width", "height")];
        let (out, _) = view_bytes(&bytes, &r, 1720, 1440).unwrap();
        let want = text.replace("1024", "1720").replace("768", "1440");
        let want: Vec<u8> = [0xFF, 0xFE].into_iter().chain(want.encode_utf16().flat_map(u16::to_le_bytes)).collect();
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
        assert_eq!(file_id(r"C:\Users\p\AppData\Local\peerparty\saves\g\player-2\fs\Documents\My Games\X\cfg.ini"), r"my games\x\cfg.ini");
        assert_eq!(file_id(r"C:\Users\p\OneDrive\Documents\My Games\X\cfg.ini"), r"my games\x\cfg.ini");
        let l = parse_cache("file\tmy games\\x\\cfg.ini\tpair\tscreenwidth\tscreenheight\nfile\tmy games\\x\\cfg.ini\tpair\tscreenwidth\tscreenheight\nfile\ta\\b\\c.txt\tjoined\tresolution\nreg\tcompany\\game\twidth\theight\njunk\n");
        assert_eq!(l.files.len(), 2, "duplicates once");
        assert_eq!(l.regs, vec![("company\\game".to_owned(), "width".to_owned(), "height".to_owned())]);
        assert!(reg_sizeish("screenwidth") && reg_sizeish("resolution_h") && !reg_sizeish("screenmanager resolution width_h1") && !reg_sizeish("volume"));
    }

    #[test]
    fn too_many_matches_are_counted() {
        let t = "A.Width=1024\nA.Height=768\nB.ScreenWidth=1024\nB.ScreenHeight=768\nC.ResX=1024\nC.ResY=768\nD.ViewWidth=1024\nD.ViewHeight=768\n";
        assert!(rules(t, 1024, 768).len() > MAX_RULES);
    }
}