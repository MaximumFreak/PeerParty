//! Shared state, rule type, constants, and path/cache helpers for `saves::screen_learn`.
//!
//! Leaf module: `scan`, `guess`, and `screen_learn` depend downward on `state` rather
//! than forming circular imports.

use peerparty_core::sync::traced;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, OnceLock};
use std::time::{Duration, Instant};

use crate::log;

/// How long after the copy starts its reads are noted, and its frames looked for.
pub(super) const LEARN_FOR: Duration = Duration::from_secs(180);
/// Files and registry values noted at most.
pub(super) const MAX_FILES: usize = 64;
pub(super) const MAX_REG: usize = 128;
/// A settings file is small: larger ones aren't looked in.
pub(super) const MAX_FILE_BYTES: u64 = 256 * 1024;
/// More places matching the frames than this in one file (or the registry): not telling.
pub(super) const MAX_RULES: usize = 3;
/// A width and its height are this many lines apart at most.
pub(super) const NEAR_LINES: usize = 40;
/// How long after a new frame size the noted files are looked in: a game may read its
/// settings just after making its window.
pub(super) const LOOK_AFTER: Duration = Duration::from_secs(3);

pub(crate) const TEXT_EXTS: &[&str] = &[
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

/// Where a file keeps the game's resolution (keys lowercase).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Rule {
    /// Width and height under keys of their own (`ScreenWidth=`, `ScreenHeight=`).
    Pair(String, String),
    /// Both in one value (`resolution = 1024 768`, `"Resolution": "1920x1080"`).
    Joined(String),
}

impl Rule {
    pub(super) fn describe(&self) -> String {
        match self {
            Rule::Pair(a, b) => format!("{a}/{b}"),
            Rule::Joined(k) => k.clone(),
        }
    }
}

#[derive(Default)]
pub(super) struct Learned {
    /// (file id, rule).
    pub(super) files: Vec<(String, Rule)>,
    /// (key id, width value name, height value name), lowercase.
    pub(super) regs: Vec<(String, String, String)>,
    /// Runs a file's guess (`guess`) was tried in, and the files whose guess was
    /// confirmed, by file id.
    pub(super) tried: HashMap<String, u32>,
    pub(super) confirmed: HashSet<String>,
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
pub(super) struct ScreenLearnState {
    pub(super) learned: OnceLock<traced::Mutex<Learned>>,
    pub(super) any_files: AtomicBool,
    pub(super) any_regs: AtomicBool,
    pub(super) start: OnceLock<Instant>,
    pub(super) files: traced::Mutex<Vec<String>>,
    pub(super) files_full: AtomicBool,
    pub(super) regs: traced::Mutex<Vec<(String, String, u32)>>,
    pub(super) sizes: traced::Mutex<Vec<(u32, u32)>>,
    pub(super) skip: OnceLock<Vec<String>>,
    pub(super) nt_query_key: OnceLock<usize>,
    /// Registry values recognised (key id, name), lowercase: their writes are skipped.
    pub(super) guessed_regs: traced::Mutex<Vec<(String, String)>>,
    /// Files looked in this run, by id, and what was recognised (empty: nothing).
    pub(super) guesses: LazyLock<traced::Mutex<HashMap<String, Vec<Rule>>>>,
    pub(super) guess_full: AtomicBool,
    pub(super) any_guesses: AtomicBool,
    pub(super) confirmed: AtomicBool,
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

pub(super) static STATE: ScreenLearnState = ScreenLearnState::new();

/// A file's id: its last three path parts, lowercase, the same for every player's copy
/// of it (vfs.rs) and the real one.
pub(crate) fn file_id(path: &str) -> String {
    let mut parts = [""; 3];
    let mut n = 0usize;
    for (slot, p) in parts
        .iter_mut()
        .zip(path.rsplit(['\\', '/']).filter(|p| !p.is_empty()).take(3))
    {
        *slot = p;
        n += 1;
    }
    let slice = parts.get(..n).unwrap_or(&[]);
    let cap: usize = slice.iter().map(|p| p.len()).sum::<usize>() + n.saturating_sub(1);
    let mut out = String::with_capacity(cap);
    for (i, p) in slice.iter().rev().enumerate() {
        if i > 0 {
            out.push('\\');
        }
        for c in p.chars() {
            out.push(c.to_ascii_lowercase());
        }
    }
    out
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
pub(super) fn parse_cache(text: &str) -> Learned {
    let mut l = Learned::default();
    for line in text.lines() {
        let mut it = line.split('\t');
        match (it.next(), it.next(), it.next(), it.next(), it.next()) {
            (Some("file"), Some(id), Some("pair"), Some(a), Some(b)) if it.next().is_none() => {
                let r = Rule::Pair(a.to_owned(), b.to_owned());
                if !l.files.iter().any(|(i, x)| i == id && *x == r) {
                    l.files.push((id.to_owned(), r));
                }
            }
            (Some("file"), Some(id), Some("joined"), Some(k), None) => {
                let r = Rule::Joined(k.to_owned());
                if !l.files.iter().any(|(i, x)| i == id && *x == r) {
                    l.files.push((id.to_owned(), r));
                }
            }
            (Some("tried"), Some(id), None, None, None) => {
                *l.tried.entry(id.to_owned()).or_default() += 1;
            }
            (Some("confirmed"), Some(id), None, None, None) => {
                l.confirmed.insert(id.to_owned());
            }
            (Some("reg"), Some(id), Some(a), Some(b), None) => {
                let r = (id.to_owned(), a.to_owned(), b.to_owned());
                if !l.regs.contains(&r) {
                    l.regs.push(r);
                }
            }
            _ => {}
        }
    }
    l
}

pub(super) fn learned() -> &'static traced::Mutex<Learned> {
    STATE.learned.get_or_init(|| {
        // Our own read: not routed to a player's folder or a view.
        let l = {
            let _busy = crate::saves::Busy::enter();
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

pub(super) fn remember(line: &str) {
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

/// Pure helper: whether `path` may be a settings file worth noting.
pub(crate) fn text_like(path: &str) -> bool {
    let p = path.strip_prefix(r"\\?\").unwrap_or(path);
    let b = p.as_bytes();
    if !matches!(b, [d, b':', b'\\' | b'/', _, ..] if d.is_ascii_alphabetic()) {
        return false;
    }
    let name = p.rsplit(['\\', '/']).next().unwrap_or("");
    match name.rsplit_once('.') {
        Some((_, ext)) => TEXT_EXTS.iter().any(|e| e.eq_ignore_ascii_case(ext)),
        None => !name.is_empty(),
    }
}

/// Folders whose files aren't the game's settings: Windows', and PeerParty's own copies.
pub(super) fn not_the_games(lower: &str) -> bool {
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

/// The full name of registry key `key` (`\REGISTRY\USER\...`), or the predefined key's.
pub(super) fn key_path(key: isize) -> Option<String> {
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
