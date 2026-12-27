//! A split-screen copy of an Unreal game draws at its pane's size, and follows the pane
//! when it's resized (Layout Studio). Unreal keeps its window mode and resolution in
//! `<Project>\Saved\Config\<Platform>\GameUserSettings.ini` (`FullscreenMode`: 0
//! exclusive fullscreen, 1 fullscreen window, 2 windowed; `ResolutionSizeX`/`Y` and the
//! `LastUserConfirmed…` ones). In exclusive fullscreen the engine sizes its frames from
//! that setting and passes over its window's size changes, so a copy kept windowed in a
//! pane (video/fullscreen.rs) goes on drawing the size it started at, scaled into the
//! pane; in a fullscreen window it takes its window's size, and follows it. In a copy
//! with a pane:
//!
//! - the game opening that file to read opens a copy of it (`<data>\screen\<pid>\`) in
//!   which the window mode is a fullscreen window and the resolution the pane's. The
//!   monitor it's told of is the pane (window.rs), so its window is the pane, and a
//!   resize of the pane is one of the window it follows.
//! - the game writing it writes a file of ours. Once the game has closed it (or as the
//!   game exits), what it wrote goes to the real file with the screen values put back
//!   as they were there: split screen leaves the single-window settings as they were and
//!   keeps the rest (graphics, sound...).
//!
//! The real file is the one the copy's saves give it (vfs.rs): player 1's, or a later
//! player's own.
//!
//! Another engine does the same with
//! `…\Settings\options.txt` (`resolution = <w> <h>`, `screenMode`, `windowPosition`): it
//! makes its swap chain at the saved resolution at start-up without asking DXGI which
//! modes there are, so a copy that last ran in another layout, or whose resolution was
//! once dropped to a low default, draws a frame of the wrong size, stretched into its
//! pane. There only the resolution reads as the pane's; the window mode stays the
//! player's (fullscreen is kept windowed in the pane by video/fullscreen.rs, a borderless
//! window is the pane), and what the game writes goes back with the resolution and the
//! window's place as they were in the real file (or as written, when it had none).
//!
//! Any other game's settings file is handled the same way once screen_learn.rs has
//! learned where in it the game keeps its resolution (`Kind::Learned`): only those values
//! read as the pane's, and they go back as they were on a write.

use peerparty_core::sync::traced::Mutex;
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use super::vfs::Intent;
use crate::log;

/// Whether `path` is Unreal's saved settings file, `…\Saved\Config\<Platform>\GameUserSettings.ini`.
pub fn is_settings_ini(path: &str) -> bool {
    let mut parts = path.rsplit(['\\', '/']).filter(|p| !p.is_empty());
    let (Some(file), Some(_platform), Some(config), Some(saved)) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    file.eq_ignore_ascii_case("GameUserSettings.ini")
        && config.eq_ignore_ascii_case("Config")
        && saved.eq_ignore_ascii_case("Saved")
}

/// Which kind of screen settings file a path is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// Unreal's `…\Saved\Config\<Platform>\GameUserSettings.ini`.
    Unreal,
    /// An engine's `…\Settings\options.txt`.
    Options,
    /// A file screen_learn.rs learned the game keeps its resolution in.
    Learned,
}

impl Kind {
    fn what(self) -> &'static str {
        match self {
            Kind::Unreal => "Unreal settings",
            Kind::Options => "screen settings",
            Kind::Learned => "saved resolution",
        }
    }
}

/// Whether `path` is `…\<game>\Settings\options.txt`, where one engine keeps its
/// resolution (`resolution = <w> <h>`). Only its resolution line is ever changed, and
/// only when it is two numbers, so another game's file of that name reads as it is.
pub fn is_options_txt(path: &str) -> bool {
    let mut parts = path.rsplit(['\\', '/']).filter(|p| !p.is_empty());
    let (Some(file), Some(settings), Some(_game)) = (parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    file.eq_ignore_ascii_case("options.txt") && settings.eq_ignore_ascii_case("Settings")
}

/// The kind of screen settings file `path` is, if it is one.
pub(crate) fn settings_kind(path: &str) -> Option<Kind> {
    if is_settings_ini(path) {
        Some(Kind::Unreal)
    } else if is_options_txt(path) {
        Some(Kind::Options)
    } else {
        None
    }
}

/// A screen value of the settings file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Key {
    Mode,
    Width,
    Height,
    /// Width and height in one value (`resolution = <w> <h>`).
    Size,
    /// The window's place: only put back, a pane's isn't the single window's.
    Position,
}

fn screen_key(kind: Kind, k: &str) -> Option<Key> {
    let is = |names: &[&str]| names.iter().any(|n| n.eq_ignore_ascii_case(k));
    if kind == Kind::Learned {
        return None;
    }
    if kind == Kind::Options {
        return if is(&["resolution"]) {
            Some(Key::Size)
        } else if is(&["windowPosition"]) {
            Some(Key::Position)
        } else {
            None
        };
    }
    if is(&[
        "FullscreenMode",
        "LastConfirmedFullscreenMode",
        "PreferredFullscreenMode",
    ]) {
        Some(Key::Mode)
    } else if is(&[
        "ResolutionSizeX",
        "LastUserConfirmedResolutionSizeX",
        "DesiredScreenWidth",
    ]) {
        Some(Key::Width)
    } else if is(&[
        "ResolutionSizeY",
        "LastUserConfirmedResolutionSizeY",
        "DesiredScreenHeight",
    ]) {
        Some(Key::Height)
    } else if is(&["WindowPosX", "WindowPosY"]) {
        Some(Key::Position)
    } else {
        None
    }
}

/// Unreal's `EWindowMode::WindowedFullscreen`.
const FULLSCREEN_WINDOW: &str = "1";

enum Edit {
    Keep,
    Set(String),
    Drop,
}

/// `text` with each `key=value` line edited by `edit(key, value)`; line endings kept, and
/// the spacing around `=` (`resolution                = 1024 768`).
fn rewrite(text: &str, mut edit: impl FnMut(&str, &str) -> Edit) -> String {
    let mut out = String::with_capacity(text.len() + 32);
    for line in text.split_inclusive('\n') {
        let body = line.trim_end_matches(['\r', '\n']);
        let Some((k, v)) = body.split_once('=') else {
            out.push_str(line);
            continue;
        };
        match edit(k.trim(), v.trim()) {
            Edit::Keep => out.push_str(line),
            Edit::Set(new) => {
                out.push_str(k);
                out.push('=');
                out.push_str(&v[..v.len() - v.trim_start().len()]);
                out.push_str(&new);
                out.push_str(&line[body.len()..]);
            }
            Edit::Drop => {}
        }
    }
    out
}

/// `<w> <h>`, when `v` is two numbers.
fn parse_size(v: &str) -> Option<(u32, u32)> {
    let mut it = v.split_whitespace();
    let (w, h) = (it.next()?.parse().ok()?, it.next()?.parse().ok()?);
    it.next().is_none().then_some((w, h))
}

/// The settings file as a copy in a `w`×`h` pane reads it, and the values that changed
/// (`key old->new`).
pub(crate) fn pane_view(kind: Kind, text: &str, w: u32, h: u32) -> (String, Vec<String>) {
    let mut changed = Vec::new();
    let out = rewrite(text, |k, v| {
        let new = match screen_key(kind, k) {
            Some(Key::Mode) => FULLSCREEN_WINDOW.to_owned(),
            Some(Key::Width) => w.to_string(),
            Some(Key::Height) => h.to_string(),
            Some(Key::Size) if parse_size(v).is_some() => format!("{w} {h}"),
            Some(Key::Size) => return Edit::Keep,
            Some(Key::Position) | None => return Edit::Keep,
        };
        if new == v {
            return Edit::Keep;
        }
        changed.push(format!("{k} {v}->{new}"));
        Edit::Set(new)
    });
    (out, changed)
}

/// What the game wrote, with its screen values back as `before` (the real file) has
/// them. Where it has none: left out of an Unreal file (the engine's default stays), and
/// kept as written in an options.txt (that engine reads a missing resolution as its
/// lowest default, and the next read in a pane is the pane's again anyway).
pub(crate) fn restore(kind: Kind, written: &str, before: &str) -> String {
    let mut saved: HashMap<String, String> = HashMap::new();
    rewrite(before, |k, v| {
        if screen_key(kind, k).is_some() {
            saved
                .entry(k.to_ascii_lowercase())
                .or_insert_with(|| v.to_owned());
        }
        Edit::Keep
    });
    rewrite(written, |k, _| match screen_key(kind, k) {
        None => Edit::Keep,
        Some(_) => match saved.get(&k.to_ascii_lowercase()) {
            Some(v) => Edit::Set(v.clone()),
            None if kind == Kind::Options => Edit::Keep,
            None => Edit::Drop,
        },
    })
}

/// How the file's text is stored: Unreal writes UTF-16 with a byte-order mark when the
/// text needs it, else plain bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Enc {
    Utf16,
    Utf8Bom,
    Plain,
}

fn decode(b: &[u8]) -> Option<(Enc, String)> {
    if let Some(rest) = b.strip_prefix(&[0xFF, 0xFE]) {
        return super::screen_learn::decode_utf16_le(rest).map(|s| (Enc::Utf16, s));
    }
    if let Some(rest) = b.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return std::str::from_utf8(rest)
            .ok()
            .map(|s| (Enc::Utf8Bom, s.to_owned()));
    }
    std::str::from_utf8(b)
        .ok()
        .map(|s| (Enc::Plain, s.to_owned()))
}

fn encode(enc: Enc, s: &str) -> Vec<u8> {
    match enc {
        Enc::Utf16 => super::screen_learn::encode_utf16_le_bom(s),
        Enc::Utf8Bom => [0xEF, 0xBB, 0xBF].into_iter().chain(s.bytes()).collect(),
        Enc::Plain => s.as_bytes().to_vec(),
    }
}

/// A settings file the game used in this copy.
#[derive(Clone)]
struct Entry {
    /// The real file (the copy's own, vfs.rs).
    real: PathBuf,
    /// Which kind of file it is.
    kind: Kind,
    /// Where a learned file keeps the resolution (`Kind::Learned`).
    rules: Vec<super::screen_learn::Rule>,
    /// Its file name, for our files' names.
    name: String,
    /// Its number, for our files' names.
    n: usize,
    /// Reads made: each gets a file of its own, as the game may still hold the last.
    reads: u32,
    /// When the game last opened our file to write, while what it wrote isn't in the
    /// real file yet.
    dirty: Option<Instant>,
}

fn init_files() -> Mutex<HashMap<String, Entry>> {
    Mutex::new("saves.screen_ini.files", HashMap::new())
}

/// Process-global virtualized screen-settings INI file state.
///
/// # Lock ordering
/// Single leaf lock `files`; never held while performing file I/O or spawning merge
/// threads. `used` and `merging` are lock-free atomics (`merging` uses `AcqRel`/`Release`
/// to serialize the background merge worker).
struct ScreenIniState {
    files: LazyLock<Mutex<HashMap<String, Entry>>>,
    used: AtomicBool,
    merging: AtomicBool,
}

impl ScreenIniState {
    const fn new() -> Self {
        Self {
            files: LazyLock::new(init_files),
            used: AtomicBool::new(false),
            merging: AtomicBool::new(false),
        }
    }
}

static STATE: ScreenIniState = ScreenIniState::new();
/// Our file is handed out to the game first and opened by it after: a merge waits this
/// long after that, so it doesn't take the file before the game has it.
const GRACE: Duration = Duration::from_millis(300);
const ERROR_SHARING_VIOLATION: i32 = 32;
const MAX_SCREEN_INI_BYTES: u64 = 4 * 1024 * 1024;

/// `<data>\screen\<pid>`: this copy's files.
fn dir() -> Option<PathBuf> {
    Some(
        crate::util::local_store::peerparty_dir()?
            .join("screen")
            .join(std::process::id().to_string()),
    )
}

/// Folders of copies that ended a day or more ago (one killed before it cleared its own).
fn clear_old(dir: &Path) {
    let Some(parent) = dir.parent() else { return };
    let Ok(list) = std::fs::read_dir(parent) else {
        return;
    };
    let day = Duration::from_secs(24 * 3600);
    for d in list.flatten() {
        let old = d
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|t| t.elapsed().is_ok_and(|e| e > day));
        if old && d.path() != dir {
            let _ = std::fs::remove_dir_all(d.path());
        }
    }
}

fn written_path(dir: &Path, e: &Entry) -> PathBuf {
    dir.join(format!("{}-written-{}", e.n, e.name))
}

#[derive(Clone, Copy)]
struct ActiveFlags {
    unreal: bool,
    options_txt: bool,
    learned: bool,
    has_learned_files: bool,
    learning: bool,
    guess: bool,
    guess_active: bool,
}

fn active_with(intent: Intent, f: ActiveFlags) -> bool {
    if !matches!(
        intent,
        Intent::Read | Intent::Write | Intent::WriteExisting | Intent::Create
    ) {
        return false;
    }
    f.unreal
        || f.options_txt
        || (f.learned && (f.has_learned_files || (intent == Intent::Read && f.learning)))
        || (f.guess && f.guess_active)
}

/// Fast lock-free check for whether `route` could match or record a file for `intent`.
/// Lets the hot `CreateFile` path skip `VirtualQuery` and string decoding when no
/// `screen_ini` target rules are active and learning is inactive.
pub(crate) fn active(intent: Intent) -> bool {
    if !matches!(
        intent,
        Intent::Read | Intent::Write | Intent::WriteExisting | Intent::Create
    ) {
        return false;
    }
    let cfg = crate::config::HookConfig::global();
    let learned = cfg.screen_on("learned");
    let guess = cfg.screen_on("guess");
    active_with(
        intent,
        ActiveFlags {
            unreal: cfg.screen_on("unreal"),
            options_txt: cfg.screen_on("options_txt"),
            learned,
            has_learned_files: learned && super::screen_learn::has_file_rules(),
            learning: learned && intent == Intent::Read && super::screen_learn::is_learning(),
            guess,
            guess_active: guess && super::screen_learn::guess_active(),
        },
    )
}

/// Where the game's open of `path` (the copy's own file, vfs.rs) goes while this copy is
/// in a pane: our file, or None for `path` itself. PeerParty's own file calls (saves/mod.rs
/// `BUSY`) are on while it runs.
pub fn route(path: &str, intent: Intent) -> Option<String> {
    let (w, h) = crate::window::virtual_size()?;
    if !matches!(
        intent,
        Intent::Read | Intent::Write | Intent::WriteExisting | Intent::Create
    ) {
        return None;
    }
    let known = settings_kind(path).filter(|k| match k {
        Kind::Unreal => crate::config::screen_on("unreal"),
        Kind::Options => crate::config::screen_on("options_txt"),
        Kind::Learned => true,
    });
    let (kind, rules) = match known {
        Some(k) => (k, Vec::new()),
        None => {
            let mut rules = super::screen_learn::rules_for(path);
            if rules.is_empty() {
                // Not learned yet: what's recognised on sight, the first run too.
                rules = super::screen_learn::guessed_for(path);
            }
            if rules.is_empty() {
                if intent == Intent::Read {
                    super::screen_learn::note_read(path);
                }
                return None;
            }
            if intent == Intent::Read {
                super::screen_learn::note_read(path);
            }
            (Kind::Learned, rules)
        }
    };
    let full = super::vfs::full_path(path)?;
    let dir = dir()?;
    if !STATE.used.swap(true, Ordering::Relaxed) {
        clear_old(&dir);
    }
    if let Err(e) = std::fs::create_dir_all(&dir) {
        log!(
            "window: {} couldn't be made ({e}): the game reads its {} as they are",
            dir.display(),
            kind.what()
        );
        return None;
    }
    let key = full.to_lowercase();
    let snap = {
        let mut files = super::lock_sdk(&STATE.files, "saves.screen_ini.files");
        let n = files.len();
        let name = Path::new(&full).file_name().map_or_else(
            || "settings".to_owned(),
            |f| f.to_string_lossy().into_owned(),
        );
        let e = files.entry(key.clone()).or_insert_with(|| Entry {
            real: PathBuf::from(&full),
            kind,
            rules: Vec::new(),
            name,
            n,
            reads: 0,
            dirty: None,
        });
        if kind == Kind::Learned {
            e.rules = rules;
        }
        e.clone()
    };
    if intent == Intent::Read {
        merge_entry(&key, &snap, &dir, true);
        return view(&key, &snap, &dir, w, h);
    }
    let ours = written_path(&dir, &snap);
    if matches!(intent, Intent::Write | Intent::WriteExisting) && !ours.exists() {
        let viewed = matches!(snap.kind, Kind::Options | Kind::Learned)
            .then(|| {
                crate::util::local_store::read_bounded(&snap.real, MAX_SCREEN_INI_BYTES)
                    .ok()
                    .and_then(|b| view_of(&snap, &b, w, h))
            })
            .flatten()
            .is_some_and(|(out, _)| std::fs::write(&ours, out).is_ok());
        if !viewed {
            let _ = std::fs::copy(&snap.real, &ours);
        }
    }
    let first = super::lock_sdk(&STATE.files, "saves.screen_ini.files")
        .get_mut(&key)?
        .dirty
        .replace(Instant::now())
        .is_none();
    let kept = match snap.kind {
        Kind::Options => "its resolution and window place",
        Kind::Learned => "its resolution",
        Kind::Unreal => "its window mode and resolution",
    };
    if first {
        crate::log_throttled!(3, |n| {
            log!(
                "window: the game saves its {} ({full}) to {}: they go to its own file once it's written, {kept} as they were there (call {n})",
                snap.kind.what(),
                ours.display()
            )
        });
    }
    start_merger();
    Some(ours.to_string_lossy().into_owned())
}

/// The real file's bytes as a copy in a `w`×`h` pane reads them, and what changed (None:
/// not text PeerParty reads).
fn view_of(e: &Entry, bytes: &[u8], w: u32, h: u32) -> Option<(Vec<u8>, Vec<String>)> {
    if e.kind == Kind::Learned {
        return super::screen_learn::view_bytes(bytes, &e.rules, w, h);
    }
    let (enc, text) = decode(bytes)?;
    let (out, changed) = pane_view(e.kind, &text, w, h);
    Some((encode(enc, &out), changed))
}

/// What the game wrote, with its screen values as the real file (`before`) has them.
fn restored(e: &Entry, written: &[u8], before: &[u8]) -> Option<Vec<u8>> {
    if e.kind == Kind::Learned {
        return super::screen_learn::restore_bytes(written, before, &e.rules);
    }
    let (enc, text) = decode(written)?;
    let before = decode(before).map(|(_, t)| t).unwrap_or_default();
    Some(encode(enc, &restore(e.kind, &text, &before)))
}

/// A copy of the real file with the pane's screen values, for the game to read.
fn view(key: &str, e: &Entry, dir: &Path, w: u32, h: u32) -> Option<String> {
    let bytes = match crate::util::local_store::read_bounded(&e.real, MAX_SCREEN_INI_BYTES) {
        Ok(b) => b,
        Err(err) => {
            crate::log_throttled!(1, |_| {
                log!(
                    "window: the game's {} ({}) aren't there yet ({err}): it starts from its defaults",
                    e.kind.what(),
                    e.real.display()
                )
            });
            return None;
        }
    };
    let Some((out, changed)) = view_of(e, &bytes, w, h) else {
        log!(
            "window: the game's {} ({}) aren't text PeerParty reads: the game reads them as they are",
            e.kind.what(),
            e.real.display()
        );
        return None;
    };
    let reads = {
        let mut files = super::lock_sdk(&STATE.files, "saves.screen_ini.files");
        let entry = files.get_mut(key)?;
        entry.reads += 1;
        entry.reads
    };
    let path = dir.join(format!("{}-read{reads}-{}", e.n, e.name));
    if let Err(err) = std::fs::write(&path, out) {
        log!(
            "window: {} couldn't be written ({err}): the game reads its {} as they are",
            path.display(),
            e.kind.what()
        );
        return None;
    }
    if reads > 1 {
        let _ = std::fs::remove_file(dir.join(format!("{}-read{}-{}", e.n, reads - 1, e.name)));
    }
    crate::log_throttled!(3, |n| {
        let what = if changed.is_empty() {
            "already the pane's".to_owned()
        } else {
            changed.join(", ")
        };
        match e.kind {
            Kind::Unreal => log!(
                "window: the game reads its Unreal settings ({}) with a fullscreen window at its pane's {w}x{h} ({what}): in exclusive fullscreen Unreal keeps its size when the pane is resized, in a fullscreen window it follows (call {n})",
                e.real.display()
            ),
            Kind::Options => log!(
                "window: the game reads its screen settings ({}) with its pane's {w}x{h} as the resolution ({what}); its window mode stays its own (call {n})",
                e.real.display()
            ),
            Kind::Learned => log!(
                "screen: the game reads {} with its pane's {w}x{h} where it keeps its resolution (learned: {what}) (call {n})",
                e.real.display()
            ),
        }
    });
    Some(path.to_string_lossy().into_owned())
}

/// Puts what the game wrote to our file in the real one, screen values as they were
/// there, once the game has closed it (`force`: now, without waiting for `GRACE`).
/// Whether nothing is left to do.
fn merge(e: &Entry, dir: &Path, force: bool) -> bool {
    let Some(since) = e.dirty else { return true };
    if !force && since.elapsed() < GRACE {
        return false;
    }
    let ours = written_path(dir, e);
    use std::os::windows::fs::OpenOptionsExt;
    let opened = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&ours);
    let mut bytes = Vec::new();
    match opened {
        Ok(f) => {
            if f.take(MAX_SCREEN_INI_BYTES.saturating_add(1))
                .read_to_end(&mut bytes)
                .is_err()
            {
                return false;
            }
        }
        Err(err) if err.raw_os_error() == Some(ERROR_SHARING_VIOLATION) => return false,
        Err(_) => return true,
    }
    let done = (|| {
        if bytes.is_empty() {
            return "nothing written: its own file left as it was".to_owned();
        }
        if (bytes.len() as u64) > MAX_SCREEN_INI_BYTES {
            return "too large: its own file left as it was".to_owned();
        }
        let before = crate::util::local_store::read_bounded(&e.real, MAX_SCREEN_INI_BYTES)
            .unwrap_or_default();
        let Some(merged) = restored(e, &bytes, &before) else {
            return "not text PeerParty reads: its own file left as it was".to_owned();
        };
        let kept = match e.kind {
            Kind::Options => "its resolution and window place as they were",
            Kind::Learned => "its resolution as it was",
            Kind::Unreal => "its window mode and resolution as they were",
        };
        match super::write_whole(&e.real, &merged) {
            Ok(()) => format!("in its own file, with {kept}"),
            Err(err) => format!("its own file couldn't be written ({err})"),
        }
    })();
    let _ = std::fs::remove_file(&ours);
    log!(
        "window: the game's saved {} ({}): {done}",
        e.kind.what(),
        e.real.display()
    );
    true
}

fn merge_entry(key: &str, snap: &Entry, dir: &Path, force: bool) -> bool {
    let done = merge(snap, dir, force);
    if done
        && snap.dirty.is_some()
        && let Some(e) = super::lock_sdk(&STATE.files, "saves.screen_ini.files").get_mut(key)
        && e.dirty == snap.dirty
    {
        e.dirty = None;
    }
    done
}

/// Merges what's waiting; whether anything still is.
fn merge_all(force: bool) -> bool {
    let Some(dir) = dir() else { return false };
    let pending: Vec<(String, Entry)> = super::lock_sdk(&STATE.files, "saves.screen_ini.files")
        .iter()
        .filter(|(_, e)| e.dirty.is_some())
        .map(|(k, e)| (k.clone(), e.clone()))
        .collect();
    pending
        .into_iter()
        .fold(false, |l, (k, s)| !merge_entry(&k, &s, &dir, force) || l)
}

/// A thread merging what the game writes once it has closed the file.
fn start_merger() {
    if STATE.merging.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("peerparty-unreal-ini".into())
        .spawn(|| {
            super::BUSY.with(|b| b.set(true));
            loop {
                std::thread::sleep(Duration::from_millis(250));
                if merge_all(false) {
                    continue;
                }
                STATE.merging.store(false, Ordering::Release);
                // One written between the look and the flag going down.
                let waiting = super::lock_sdk(&STATE.files, "saves.screen_ini.files")
                    .values()
                    .any(|e| e.dirty.is_some());
                if !waiting || STATE.merging.swap(true, Ordering::AcqRel) {
                    break;
                }
            }
        });
    if spawned.is_err() {
        STATE.merging.store(false, Ordering::Release);
    }
}

/// The game is exiting: what it wrote last goes to its own file, and this copy's files go.
pub fn on_exit() {
    if !STATE.used.load(Ordering::Relaxed) {
        return;
    }
    let _busy = super::Busy::enter();
    if merge_all(true) {
        log!(
            "window: the game exits with its last screen settings still open: they're left in {}",
            dir().map(|d| d.display().to_string()).unwrap_or_default()
        );
    } else if let Some(d) = dir() {
        let _ = std::fs::remove_dir_all(d);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAVED: &str = "[/Script/Game.MyGameUserSettings]\r\nbUseVSync=True\r\nResolutionSizeX=2560\r\nResolutionSizeY=1440\r\nLastUserConfirmedResolutionSizeX=2560\r\nLastUserConfirmedResolutionSizeY=1440\r\nWindowPosX=-1\r\nWindowPosY=-1\r\nFullscreenMode=0\r\nLastConfirmedFullscreenMode=0\r\nPreferredFullscreenMode=0\r\nVersion=5\r\n\r\n[ScalabilityGroups]\r\nsg.ShadowQuality=3\r\n";

    #[test]
    fn finds_unreal_settings_files_only() {
        assert!(is_settings_ini(
            r"C:\Users\p\AppData\Local\Lantern\Saved\Config\WindowsNoEditor\GameUserSettings.ini"
        ));
        assert!(is_settings_ini(
            r"\\?\C:\x\Saved\Config\Windows\gameusersettings.INI"
        ));
        assert!(is_settings_ini(
            "C:/x/Saved/Config/Windows/GameUserSettings.ini"
        ));
        assert!(!is_settings_ini(
            r"C:\x\Saved\Config\WindowsNoEditor\Engine.ini"
        ));
        assert!(!is_settings_ini(r"C:\x\Config\GameUserSettings.ini"));
        assert!(!is_settings_ini(
            r"C:\x\Lantern\Config\DefaultGameUserSettings.ini"
        ));
        assert!(!is_settings_ini("GameUserSettings.ini"));
    }

    #[test]
    fn pane_reads_a_fullscreen_window_of_its_size() {
        let (view, changed) = pane_view(Kind::Unreal, SAVED, 1147, 1440);
        assert!(
            view.contains("ResolutionSizeX=1147\r\n")
                && view.contains("LastUserConfirmedResolutionSizeX=1147\r\n"),
            "{view}"
        );
        assert!(view.contains("ResolutionSizeY=1440\r\n"));
        assert!(
            view.contains("\r\nFullscreenMode=1\r\n")
                && view.contains("LastConfirmedFullscreenMode=1")
                && view.contains("PreferredFullscreenMode=1")
        );
        // Everything else as it was, line endings too.
        assert!(
            view.contains("WindowPosX=-1\r\n")
                && view.contains("sg.ShadowQuality=3\r\n")
                && view.contains("Version=5\r\n\r\n[Scal")
        );
        assert_eq!(view.len(), SAVED.len());
        // Two widths and three modes; the height is the pane's already.
        assert_eq!(changed.len(), 5, "{changed:?}");
        assert!(changed.contains(&"FullscreenMode 0->1".to_owned()));
        // Already the pane's: nothing to say.
        let (again, none) = pane_view(Kind::Unreal, &view, 1147, 1440);
        assert_eq!(again, view);
        assert!(none.is_empty());
    }

    #[test]
    fn saved_settings_keep_the_single_window_screen() {
        let (view, _) = pane_view(Kind::Unreal, SAVED, 1147, 1440);
        // The game saves what it has, a graphics setting changed and the pane's place.
        let written = view
            .replace("sg.ShadowQuality=3", "sg.ShadowQuality=1")
            .replace("WindowPosX=-1", "WindowPosX=1720");
        let merged = restore(Kind::Unreal, &written, SAVED);
        assert_eq!(
            merged,
            SAVED.replace("sg.ShadowQuality=3", "sg.ShadowQuality=1")
        );
        // A value the real file never had isn't added: the engine's default stays.
        let fresh = restore(
            Kind::Unreal,
            "[S]\nFullscreenMode=1\nResolutionSizeX=1147\nbUseVSync=False\n",
            "",
        );
        assert_eq!(fresh, "[S]\nbUseVSync=False\n");
    }

    const OPTIONS: &str = "displayDamage             = true\r\nresolution                = 1024 768\r\nrefreshRate               = 100 1\r\nwindowPosition            = 0 0\r\nscreenMode                = 2\r\nsyncToRefresh             = true\r\n";

    #[test]
    fn finds_options_txt_settings_files_only() {
        assert!(is_options_txt(
            r"C:\Users\p\Cloud\Documents\My Games\Some Game\Settings\options.txt"
        ));
        assert!(is_options_txt(r"\\?\C:\x\Some Game\settings\Options.TXT"));
        assert!(is_options_txt(
            "C:/x/Other Game - Expansion/Settings/options.txt"
        ));
        assert!(!is_options_txt(r"C:\x\Some Game\options.txt"));
        assert!(!is_options_txt(r"C:\x\Some Game\Settings\keybindings.txt"));
        assert!(!is_options_txt(r"Settings\options.txt"));
        assert_eq!(
            settings_kind(r"C:\x\Some Game\Settings\options.txt"),
            Some(Kind::Options)
        );
        assert_eq!(
            settings_kind(r"C:\x\Saved\Config\Windows\GameUserSettings.ini"),
            Some(Kind::Unreal)
        );
        assert_eq!(settings_kind(r"C:\x\Saved\Config\Windows\Engine.ini"), None);
        // Our own copies of a file aren't taken for the game's.
        assert_eq!(
            settings_kind(r"C:\Users\p\AppData\Local\peerparty\screen\123\0-read1-options.txt"),
            None
        );
    }

    #[test]
    fn options_txt_reads_the_pane_resolution_and_keeps_the_mode() {
        let (view, changed) = pane_view(Kind::Options, OPTIONS, 1720, 1440);
        assert!(
            view.contains("resolution                = 1720 1440\r\n"),
            "{view}"
        );
        // The window mode (borderless here), refresh rate and window place stay.
        assert!(
            view.contains("screenMode                = 2\r\n")
                && view.contains("refreshRate               = 100 1\r\n")
        );
        assert!(view.contains("windowPosition            = 0 0\r\n"));
        assert_eq!(changed, vec!["resolution 1024 768->1720 1440".to_owned()]);
        let (again, none) = pane_view(Kind::Options, &view, 1720, 1440);
        assert_eq!(again, view);
        assert!(none.is_empty());
        // A resolution that isn't two numbers isn't touched.
        let odd = "resolution = auto\n";
        assert_eq!(pane_view(Kind::Options, odd, 1720, 1440).0, odd);
        // Unreal's keys mean nothing in an options.txt, and the other way round.
        let unreal_like = "ResolutionSizeX=2560\nFullscreenMode=0\n";
        assert_eq!(
            pane_view(Kind::Options, unreal_like, 1720, 1440).0,
            unreal_like
        );
        assert_eq!(pane_view(Kind::Unreal, OPTIONS, 1720, 1440).0, OPTIONS);
    }

    #[test]
    fn options_txt_saves_keep_the_single_window_resolution() {
        let (view, _) = pane_view(Kind::Options, OPTIONS, 1720, 1440);
        // The game saves a new window mode, the pane's place and a gameplay setting.
        let written = view
            .replace(
                "screenMode                = 2",
                "screenMode                = 0",
            )
            .replace(
                "windowPosition            = 0 0",
                "windowPosition            = 1720 0",
            )
            .replace(
                "displayDamage             = true",
                "displayDamage             = false",
            );
        let merged = restore(Kind::Options, &written, OPTIONS);
        assert_eq!(
            merged,
            OPTIONS
                .replace(
                    "screenMode                = 2",
                    "screenMode                = 0"
                )
                .replace(
                    "displayDamage             = true",
                    "displayDamage             = false"
                )
        );
        // No real file yet (a later player's first run): what it wrote is kept.
        let fresh = restore(
            Kind::Options,
            "resolution = 1720 1440\nscreenMode = 0\n",
            "",
        );
        assert_eq!(fresh, "resolution = 1720 1440\nscreenMode = 0\n");
    }

    #[test]
    fn encodings_come_back_as_they_were() {
        for enc in [Enc::Utf16, Enc::Utf8Bom, Enc::Plain] {
            let b = encode(enc, "[S]\r\nName=Zoë\r\n");
            assert_eq!(decode(&b), Some((enc, "[S]\r\nName=Zoë\r\n".to_owned())));
        }
        assert_eq!(decode(&[0xFF, 0xFE, 0x41]), None);
        assert_eq!(decode(&[0x80, 0x81]), None);
    }

    #[test]
    fn active_skips_when_no_target_rules_and_learning_inactive() {
        let none = ActiveFlags {
            unreal: false,
            options_txt: false,
            learned: false,
            has_learned_files: false,
            learning: false,
            guess: false,
            guess_active: false,
        };
        assert!(!active_with(Intent::Read, none));
        assert!(!active_with(Intent::Write, none));
        assert!(!active_with(Intent::Create, none));
        assert!(!active_with(Intent::Delete, none));

        // Learning only makes Read active, not Write/Create.
        let learn_only = ActiveFlags {
            learned: true,
            learning: true,
            ..none
        };
        assert!(active_with(Intent::Read, learn_only));
        assert!(!active_with(Intent::Write, learn_only));
        assert!(!active_with(Intent::Create, learn_only));

        // Learned file rules make Read/Write/Create active even when learning window ended.
        let learned_rules = ActiveFlags {
            learned: true,
            has_learned_files: true,
            ..none
        };
        assert!(active_with(Intent::Read, learned_rules));
        assert!(active_with(Intent::Write, learned_rules));
        assert!(active_with(Intent::Create, learned_rules));
        assert!(!active_with(Intent::Delete, learned_rules));

        // Exhausted guess with no hits is inactive; active guess is active.
        assert!(!active_with(
            Intent::Read,
            ActiveFlags {
                guess: true,
                guess_active: false,
                ..none
            }
        ));
        assert!(active_with(
            Intent::Read,
            ActiveFlags {
                guess: true,
                guess_active: true,
                ..none
            }
        ));

        // Built-in Unreal / options.txt targets activate Read/Write/Create.
        assert!(active_with(
            Intent::Read,
            ActiveFlags {
                unreal: true,
                ..none
            }
        ));
        assert!(active_with(
            Intent::Write,
            ActiveFlags {
                options_txt: true,
                ..none
            }
        ));
        assert!(active_with(
            Intent::WriteExisting,
            ActiveFlags {
                unreal: true,
                ..none
            }
        ));
    }
}
