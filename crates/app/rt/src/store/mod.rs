//! What the window remembers (`%LOCALAPPDATA%\peerparty\ui.json`) and the launches
//! peerparty.exe records (`%LOCALAPPDATA%\peerparty\recent.tsv`, written by the launcher
//! for every game it starts, from this window, a .bat or a Steam launch option).
//!
//! ui.json has more than one writer: the launcher window, and the overlay of every copy
//! of a game that runs. Each save is a read, a merge and a write of the whole file under
//! an advisory lock (`ui.json.lock` beside it, `File::lock`), the write a temporary file
//! renamed over ui.json so a reader never sees half a file. What a writer merges in is
//! only what it changed since it last read or wrote the file (`merge3`): two saves at
//! once each keep the other's changes. The lock orders the writers that take it; nothing
//! waits on it to read.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::{self, File};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

mod options;

pub use options::{
    GameOptions, Hotkeys, LastGoodRun, MAX_COMPANION_SERVERS, Prefs, SplitToggles, UiPrefs,
    UpdateChannel, sdk_modes,
};

/// PeerParty's own folder (`platform::data_dir`: `%LOCALAPPDATA%\peerparty` on Windows,
/// `$XDG_DATA_HOME/peerparty` on Linux).
pub fn data_dir() -> PathBuf {
    crate::os::data_dir()
}

/// Returns a sibling temporary path derived from `dst`'s filename with the current PID
/// and a process-local monotonic sequence suffix.
pub fn unique_tmp_path(dst: &Path) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let mut name = dst.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".tmp.{}.{seq}", std::process::id()));
    dst.with_file_name(name)
}

/// Returns `true` when `dst` exists with the same byte length as `src` and a modification
/// time at least as recent as `src`.
pub fn is_copy_up_to_date(src: &Path, dst: &Path) -> bool {
    match (fs::metadata(src), fs::metadata(dst)) {
        (Ok(s), Ok(d)) => {
            s.len() == d.len()
                && s.modified()
                    .ok()
                    .is_some_and(|sm| d.modified().ok().is_some_and(|dm| dm >= sm))
        }
        _ => false,
    }
}

/// Copies `src` to `dst` via a sibling temporary file and atomic rename, optionally
/// applying Unix permission bits `mode` before renaming. Removes the temp file on error.
pub fn copy_atomic(src: &Path, dst: &Path, mode: Option<u32>) -> std::io::Result<()> {
    if let Some(parent) = dst.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let tmp = unique_tmp_path(dst);
    let copy_res = fs::copy(src, &tmp).and_then(|_| {
        #[cfg(unix)]
        if let Some(m) = mode {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&tmp, fs::Permissions::from_mode(m))?;
        }
        #[cfg(not(unix))]
        let _ = mode;
        fs::rename(&tmp, dst)
    });
    if let Err(e) = copy_res {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

fn atomic_write_inner(path: &Path, bytes: &[u8], private: bool) -> std::io::Result<()> {
    use std::io::Write;
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt;

    if let Some(dir) = path.parent()
        && !dir.as_os_str().is_empty()
    {
        fs::create_dir_all(dir)?;
    }
    let tmp = unique_tmp_path(path);
    let write_res = (|| -> std::io::Result<()> {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        if private {
            opts.mode(0o600);
        }
        #[cfg(not(unix))]
        let _ = private;
        let mut f = opts.open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

/// Writes `bytes` to `path` via a unique sibling temp file (`create_new(true)` with PID and
/// atomic counter suffix), `sync_all()`, and atomic rename so a crash mid-write never leaves
/// a truncated file behind. Removes the temp file on any error.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    atomic_write_inner(path, bytes, false)
}

/// Same as [`atomic_write`], but creates the temporary file with mode `0o600` on Unix so
/// sensitive payloads (such as saved tokens) are never world- or group-readable.
pub fn atomic_write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    atomic_write_inner(path, bytes, true)
}

/// A game's identity across scans: its exe path, case folded.
pub fn key_of(exe: &Path) -> String {
    exe.to_string_lossy().to_lowercase()
}

/// Persisted launcher settings stored in `ui.json`.
#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Folders whose subfolders are games. `platform::default_games_dir` to begin with;
    /// the player can remove it.
    pub folders: Vec<PathBuf>,
    /// Programs added with "Add a game…".
    pub added: Vec<PathBuf>,
    /// Game keys hidden from the library view.
    pub hidden: Vec<String>,
    /// Per-game options keyed by case-folded executable path.
    pub games: HashMap<String, GameOptions>,
    /// Seconds between starting player 1 and player 2.
    pub second_delay: u32,
    /// Whether the library uses list view instead of grid view.
    pub list_view: bool,
    /// What the window does once it has started a game: "minimize" (out of the game's
    /// way) or "keep".
    pub after_launch: String,
    /// The first-run setup has been done (or skipped). A ui.json from before it existed
    /// counts as done.
    pub onboarded: bool,
    /// The window's settings layout this file was written with (`UI_VERSION`); 0 is a
    /// file from before the redesign.
    pub ui_version: u32,
    /// Ask GitHub once a day whether a newer PeerParty is out (update.rs).
    pub check_updates: bool,
    /// Which GitHub release channel to check (Stable, Beta, or Nightly).
    pub update_channel: UpdateChannel,
    /// When it last asked (seconds since 1970).
    pub update_checked: u64,
    /// The SteamOS "Add to Steam Gaming Mode" prompt was dismissed with "Don't ask again".
    pub steamos_prompt_dismissed: bool,
    /// Build version tag when the SteamOS prompt was dismissed; launching a newer/different
    /// build while unregistered shows the prompt again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steamos_prompt_dismissed_version: Option<String>,
    /// Global preferences applied across games unless overridden.
    pub prefs: Prefs,
    /// Where the window was and its size, the last time it settled (moved, resized,
    /// maximized). None: starts maximized on first run (centred at default size on restore).
    pub window: Option<WindowPlace>,
    /// The file is there and couldn't be read (another program had it, say): these are
    /// defaults standing in, and saving them would put defaults over the player's real
    /// settings. Nothing is saved until a read works.
    #[serde(skip)]
    pub unread: bool,
}

/// The launcher window's place, in egui points: the outer top-left corner and the
/// inside's size (what the viewport builder takes back). A maximized window keeps the
/// size it had before, for when it's restored.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowPlace {
    /// Outer top-left X coordinate in logical points.
    pub x: f32,
    /// Outer top-left Y coordinate in logical points.
    pub y: f32,
    /// Inner width in logical points.
    pub w: f32,
    /// Inner height in logical points.
    pub h: f32,
    /// Whether the window was maximized.
    pub maximized: bool,
    /// Monitor DPI recorded when `x/y/w/h` were saved (used on mixed-DPI Windows setups
    /// so logical coordinates restore unambiguously onto the exact monitor they came from).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dpi: Option<u32>,
}

/// `Settings::ui_version` now. 3: voice with strangers became off unless turned on; a
/// file from before has it switched off once, since "on" there was only the old default.
pub const UI_VERSION: u32 = 3;

/// The waits the window offers between starting one copy and the next, in seconds.
pub const SECOND_DELAYS: [u32; 10] = [3, 5, 8, 10, 12, 15, 20, 30, 45, 60];

impl Default for Settings {
    fn default() -> Self {
        Settings {
            folders: vec![crate::os::default_games_dir()],
            added: Vec::new(),
            hidden: Vec::new(),
            games: HashMap::new(),
            second_delay: 12,
            list_view: false,
            after_launch: "minimize".into(),
            onboarded: false,
            ui_version: UI_VERSION,
            check_updates: true,
            update_channel: UpdateChannel::Stable,
            update_checked: 0,
            steamos_prompt_dismissed: false,
            steamos_prompt_dismissed_version: None,
            prefs: Prefs::default(),
            window: None,
            unread: false,
        }
    }
}

impl Settings {
    fn path() -> PathBuf {
        data_dir().join("ui.json")
    }

    /// Loads persisted settings from `ui.json`, falling back to defaults if missing or unreadable.
    pub fn load() -> Settings {
        Self::load_from(&Self::path())
    }

    /// Reads the settings at `path`. A file that's there but doesn't read (cut short,
    /// edited by hand) is kept beside it as `ui.json.bad` first: the defaults that take
    /// its place are saved over it at the next change, and with it would go the room
    /// code, the game folders and every game's own settings.
    fn load_from(path: &Path) -> Settings {
        match Self::read(path) {
            Ok(s) => s,
            // No file is a first run. Anything else is a file we mustn't replace.
            Err(Unread::Missing) => Settings::default(),
            Err(Unread::Held) => Settings {
                unread: true,
                ..Settings::default()
            },
            Err(Unread::Broken(bytes)) => {
                if bytes.iter().any(|b| !b.is_ascii_whitespace()) {
                    let _ = fs::write(path.with_extension("json.bad"), &bytes);
                }
                Settings::default()
            }
        }
    }

    /// The settings at `path` as they are, brought up to `UI_VERSION`.
    fn read(path: &Path) -> Result<Settings, Unread> {
        let bytes = fs::read(path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                Unread::Missing
            } else {
                Unread::Held
            }
        })?;
        let text = String::from_utf8(bytes).map_err(|e| Unread::Broken(e.into_bytes()))?;
        let Some(mut s) = Self::parse(&text) else {
            return Err(Unread::Broken(text.into_bytes()));
        };
        if s.ui_version == 0 {
            // Someone who used PeerParty before the first-run setup existed: they've set
            // it up already.
            s.onboarded = true;
        }
        if s.ui_version < 3 {
            s.prefs.public_voice = false;
        }
        s.prefs.overlay_scale = if s.prefs.overlay_scale.is_finite() {
            s.prefs.overlay_scale.clamp(0.75, 1.5)
        } else {
            Prefs::default().overlay_scale
        };
        // The wait before a second copy is one the window offers. An older window let it
        // be dragged up to 120 s, and this one showed anything past 60 as 12 s while the
        // second copy still waited the whole time: past the last choice it is the 12 s
        // shown, between two choices the longer one.
        if !SECOND_DELAYS.contains(&s.second_delay) {
            s.second_delay = SECOND_DELAYS
                .iter()
                .copied()
                .find(|d| *d >= s.second_delay)
                .unwrap_or(Settings::default().second_delay);
        }
        s.ui_version = UI_VERSION;
        Ok(s)
    }

    fn parse(text: &str) -> Option<Settings> {
        let v: serde_json::Value = serde_json::from_str(text).ok()?;
        let missing_version = v.get("ui_version").is_none();
        let mut s: Settings = serde_json::from_value(v).ok()?;
        if missing_version {
            s.ui_version = 0;
        }
        for game in s.games.values_mut() {
            game.normalize_companion_servers();
        }
        Some(s)
    }

    /// These settings (ours, edited since `base` was read) with what another process
    /// saved since (`disk`, the file as it is now): ours where we changed something,
    /// the file's everywhere else. The same merge `save_over` writes.
    pub fn merged_with(&self, base: &Settings, disk: &Settings) -> Settings {
        merge3_into(base, self, disk).unwrap_or_else(|| self.clone())
    }

    /// Saves what changed here since `base` (what this window last read or wrote) over
    /// the file as it is now, under the lock: a change another writer made meanwhile
    /// stays. Returns the settings as saved, the next save's `base`.
    pub fn save_over(&self, base: &Settings) -> Settings {
        self.save_over_at(&Self::path(), base)
    }

    fn save_over_at(&self, path: &Path, base: &Settings) -> Settings {
        if self.unread {
            return self.clone();
        }
        locked(path, || {
            let merged = match Self::read(path) {
                Ok(disk) => merge3_into(base, self, &disk).unwrap_or_else(|| self.clone()),
                Err(Unread::Missing) => self.clone(),
                Err(Unread::Held) => return self.clone(),
                Err(Unread::Broken(bytes)) => {
                    if bytes.iter().any(|b| !b.is_ascii_whitespace()) {
                        let _ = fs::write(path.with_extension("json.bad"), &bytes);
                    }
                    self.clone()
                }
            };
            merged.write_to(path);
            merged
        })
        .unwrap_or_else(|_| self.clone())
    }

    /// Reads the settings, changes them with `f` and writes them back, all under the
    /// lock (an overlay's save). Settings that couldn't be read aren't written.
    pub fn update(f: impl FnOnce(&mut Settings)) {
        Self::update_at(&Self::path(), f);
    }

    fn update_at(path: &Path, f: impl FnOnce(&mut Settings)) {
        let _ = locked(path, || {
            let mut s = Self::load_from(path);
            if !s.unread {
                f(&mut s);
                s.write_to(path);
            }
        });
    }

    /// The whole file, through a temporary file of this process's own renamed over it.
    fn write_to(&self, path: &Path) {
        let text = match serde_json::to_string_pretty(self) {
            Ok(text) => text,
            Err(e) => {
                crate::logging::shell_note(&format!(
                    "store: failed to serialize {}: {e}",
                    path.display()
                ));
                return;
            }
        };
        if let Err(e) = atomic_write(path, text.as_bytes()) {
            crate::logging::shell_note(&format!("store: failed to write {}: {e}", path.display()));
        }
    }

    /// An overlay's settings changes for the game `key`: what it changed since `base`
    /// (its prefs at its last save) goes over these. A game's own answers stay, and the
    /// global ones they stand in for too: what the overlay changed for this game alone
    /// isn't written over every other game's.
    pub fn apply_overlay_edit(&mut self, key: &str, base: &Prefs, edited: &Prefs) {
        let mut disk = self.prefs.clone();
        let mut p = merge3_into(base, edited, &disk).unwrap_or_else(|| edited.clone());
        for (own, field) in self.options(key).own_answers() {
            if own.is_some() {
                *field(&mut p) = *field(&mut disk);
            }
        }
        self.prefs = p;
    }

    /// When ui.json last changed.
    pub fn modified() -> Option<std::time::SystemTime> {
        fs::metadata(Self::path()).and_then(|m| m.modified()).ok()
    }

    /// A game's options by its program's key: the found program's, or the one chosen
    /// in its place ("Change…"), which is what peerparty.exe is started with.
    pub fn options(&self, key: &str) -> GameOptions {
        if let Some(o) = self.games.get(key) {
            return o.clone();
        }
        self.games
            .values()
            .find(|o| o.exe.as_deref().is_some_and(|e| key_of(e) == key))
            .cloned()
            .unwrap_or_default()
    }
}

/// Why the settings file didn't read.
enum Unread {
    Missing,
    /// There, and held by another program (or not a file).
    Held,
    /// There, and not settings: its text.
    Broken(Vec<u8>),
}

/// The lock file beside the settings at `path` (`ui.json.lock`).
fn lock_path(path: &Path) -> PathBuf {
    path.with_extension("json.lock")
}

/// Runs `f` holding the advisory lock beside `path` (made if it isn't there), waiting for
/// whoever holds it now. The lock goes when `f` returns (or the process ends).
fn locked<T>(path: &Path, f: impl FnOnce() -> T) -> std::io::Result<T> {
    let lock = lock_path(path);
    if let Some(dir) = lock.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock)?;
    file.lock()?;
    let out = f();
    let _ = file.unlock();
    Ok(out)
}

/// `merge3` on values of a type, as that type again (None if the merge doesn't read
/// back as one).
fn merge3_into<T: Serialize + serde::de::DeserializeOwned>(
    base: &T,
    ours: &T,
    theirs: &T,
) -> Option<T> {
    let v = |x: &T| serde_json::to_value(x).ok();
    serde_json::from_value(merge3(&v(base)?, &v(ours)?, &v(theirs)?)).ok()
}

/// A three-way merge: what `ours` changed since `base` goes over `theirs`, which keeps
/// everything else. Objects (the settings, a game's options, the map of games) merge
/// key by key; anything else (a list, a number) is taken whole.
fn merge3(base: &Value, ours: &Value, theirs: &Value) -> Value {
    let (Value::Object(b), Value::Object(o), Value::Object(t)) = (base, ours, theirs) else {
        return if ours == base {
            theirs.clone()
        } else {
            ours.clone()
        };
    };
    let mut out = t.clone();
    for k in b.keys().chain(o.keys()).collect::<BTreeSet<_>>() {
        match (b.get(k), o.get(k), t.get(k)) {
            (bv, ov, _) if bv == ov => {}
            (_, None, _) => {
                out.remove(k);
            }
            (Some(bv), Some(ov), Some(tv)) => {
                out.insert(k.clone(), merge3(bv, ov, tv));
            }
            (_, Some(ov), _) => {
                out.insert(k.clone(), ov.clone());
            }
        }
    }
    Value::Object(out)
}

/// A launch entry recorded in `recent.tsv`.
pub struct Recent {
    /// Unix timestamp in seconds when the game was launched.
    pub when: u64,
    /// Path to the launched executable.
    pub exe: PathBuf,
}

/// Launches peerparty.exe recorded, newest first, one per program.
pub fn recent() -> Vec<Recent> {
    use std::io::Read;
    const MAX_RECENT_BYTES: u64 = 2 * 1024 * 1024;
    let Ok(file) = fs::File::open(data_dir().join("recent.tsv")) else {
        return Vec::new();
    };
    let mut text = String::new();
    if file
        .take(MAX_RECENT_BYTES)
        .read_to_string(&mut text)
        .is_err()
    {
        return Vec::new();
    }
    parse_recent(&text)
}

fn parse_recent(text: &str) -> Vec<Recent> {
    let mut out: Vec<Recent> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for line in text.lines().rev() {
        let mut parts = line.split('\t');
        let (Some(when), Some(exe)) = (parts.next(), parts.next()) else {
            continue;
        };
        let Ok(when) = when.parse() else { continue };
        let exe = PathBuf::from(exe);
        if !seen.insert(key_of(&exe)) {
            continue;
        }
        out.push(Recent { when, exe });
    }
    out
}

/// Splits extra arguments the way `CommandLineToArgvW` / the C runtime does:
/// whitespace separates, double quotes group (and are dropped), `2n` backslashes before
/// `"` emit `n` backslashes and toggle quoting, and `2n + 1` backslashes before `"` emit
/// `n` backslashes plus a literal `"`.
pub fn split_args(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut any = false;
    let mut backslashes = 0usize;
    for c in s.chars() {
        match c {
            '\\' => {
                backslashes += 1;
                any = true;
            }
            '"' => {
                cur.extend(std::iter::repeat_n('\\', backslashes / 2));
                if backslashes & 1 != 0 {
                    cur.push('"');
                } else {
                    quoted = !quoted;
                }
                backslashes = 0;
                any = true;
            }
            c if c.is_whitespace() && !quoted => {
                cur.extend(std::iter::repeat_n('\\', backslashes));
                backslashes = 0;
                if any || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
                any = false;
            }
            c => {
                cur.extend(std::iter::repeat_n('\\', backslashes));
                backslashes = 0;
                cur.push(c);
                any = true;
            }
        }
    }
    cur.extend(std::iter::repeat_n('\\', backslashes));
    if any || !cur.is_empty() {
        out.push(cur);
    }
    out
}

#[cfg(test)]
mod tests;
