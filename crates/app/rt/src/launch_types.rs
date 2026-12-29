//! Launch configuration types, error definitions, child environment builder, and input bindings.

use std::collections::BTreeMap;
use std::env;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::path::{Path, PathBuf};

use peerparty_protocol::session::LayoutPreset;

pub use crate::launch_inputs::{
    InstanceInputMode, InstanceInputs, KbmDeviceBinding, PadPortBinding, SlotInput,
};

use crate::store::Prefs;

/// Why a game didn't start.
#[derive(Debug)]
pub enum LaunchError {
    /// The game's program (or the one a .bat runs) isn't there.
    Missing {
        /// Path that could not be found.
        path: PathBuf,
        /// OS error message.
        error: String,
    },
    /// It isn't a Windows program.
    NotProgram(PathBuf),
    /// A Windows program for a machine other than x64 or x86.
    Machine(u16),
    /// The game must run as administrator (ERROR_ELEVATION_REQUIRED).
    Elevation(String),
    /// The system refused to start it: the English line, and its own message (already
    /// in the system's language).
    Os {
        /// English diagnostic message.
        english: String,
        /// Localized OS error message.
        error: String,
    },
    /// The room code in the settings isn't one.
    Room(String),
    /// The hook couldn't be put in the game.
    Inject(String),
    /// The game uses anti-cheat (anticheat.rs): its file that says so.
    AntiCheat {
        /// Executable path that was refused.
        exe: PathBuf,
        /// Anti-cheat file or marker that was detected.
        found: String,
    },
    /// Anything else: its English line, with no reason of its own.
    Other(String),
}

impl LaunchError {
    /// A program that can't be opened: missing, else the system's reason.
    pub fn missing(path: &Path, e: &std::io::Error) -> LaunchError {
        if e.kind() == std::io::ErrorKind::NotFound {
            LaunchError::Missing {
                path: path.to_path_buf(),
                error: e.to_string(),
            }
        } else {
            LaunchError::os(format!("{}: {e}", path.display()), e)
        }
    }

    /// An OS error from starting the game: one that must run as administrator, else
    /// the system's own message.
    pub fn os(english: String, e: &std::io::Error) -> LaunchError {
        match e.raw_os_error() {
            Some(740) => LaunchError::Elevation(english),
            _ => LaunchError::Os {
                english,
                error: e.to_string(),
            },
        }
    }

    /// The reason and its value for the `peerparty-why:` line (None: only the English).
    pub fn why(&self) -> Option<(&'static str, String)> {
        Some(match self {
            LaunchError::Missing { path, .. } => ("missing", path.display().to_string()),
            LaunchError::NotProgram(path) => ("not_program", path.display().to_string()),
            LaunchError::Machine(_) => ("machine", String::new()),
            LaunchError::Elevation(_) => ("elevation", String::new()),
            LaunchError::Os { error, .. } => ("os", error.clone()),
            LaunchError::Room(_) => ("room", String::new()),
            LaunchError::Inject(_) => ("inject", String::new()),
            LaunchError::AntiCheat { found, .. } => ("anticheat", found.clone()),
            LaunchError::Other(_) => return None,
        })
    }
}

impl fmt::Display for LaunchError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            LaunchError::Missing { path, error } => write!(f, "{}: {error}", path.display()),
            LaunchError::NotProgram(path) => write!(f, "{} is not a PE file", path.display()),
            LaunchError::Machine(m) => write!(f, "unsupported machine type {m:#x}"),
            LaunchError::Room(room) => write!(
                f,
                "{room:?} isn't a room code (peerparty --new-room makes one)"
            ),
            LaunchError::AntiCheat { exe, found } => write!(
                f,
                "{} uses anti-cheat ({found}); peerparty doesn't start games that do (LEGAL.md)",
                exe.display()
            ),
            LaunchError::Elevation(s)
            | LaunchError::Os { english: s, .. }
            | LaunchError::Inject(s)
            | LaunchError::Other(s) => f.write_str(s),
        }
    }
}

impl From<String> for LaunchError {
    fn from(s: String) -> Self {
        LaunchError::Other(s)
    }
}

impl From<&str> for LaunchError {
    fn from(s: &str) -> Self {
        LaunchError::Other(s.to_string())
    }
}

/// How a game started through PeerParty ended: its exit code, when it could be read.
pub struct Exited(pub Option<u32>);

impl Exited {
    /// The code PeerParty exits with: the game's whole code (a crash's NTSTATUS too),
    /// 1 when it couldn't be read.
    pub fn code(&self) -> u32 {
        self.0.unwrap_or(1)
    }

    /// The reason for the `peerparty-why:` line, for a game that ended with an error.
    pub fn why(&self) -> Option<(&'static str, String)> {
        let c = self.0.filter(|&c| c != 0)?;
        Some((
            if c == 0xC000_0135 { "exit_dll" } else { "exit" },
            format!("{c:#010X}"),
        ))
    }
}

/// The `peerparty-why:` line for a reason.
pub fn why_line(reason: &str, value: &str) -> String {
    format!(
        "peerparty-why: {reason}\t{}",
        value.replace(['\t', '\r', '\n'], " ")
    )
}

/// The environment a game starts with: this process's own, with PeerParty's changes on
/// top (a variable set, or taken away). Names are matched as the system matches them:
/// any case on Windows.
#[derive(Clone, Default)]
pub struct ChildEnv {
    /// By `fold`ed name: the name as written, and its value (None: taken away).
    changes: BTreeMap<String, (String, Option<OsString>)>,
}

impl ChildEnv {
    fn fold(k: &str) -> String {
        if cfg!(windows) {
            k.to_ascii_uppercase()
        } else {
            k.to_string()
        }
    }

    /// A variable as the game will see it.
    pub fn get(&self, k: &str) -> Option<OsString> {
        match self.changes.get(&Self::fold(k)) {
            Some((_, v)) => v.clone(),
            None => env::var_os(k),
        }
    }

    /// Returns `true` if `k` will be present in the child environment.
    pub fn is_set(&self, k: &str) -> bool {
        self.get(k).is_some()
    }

    /// Sets environment variable `k` to `v` in the child environment.
    pub fn set(&mut self, k: &str, v: impl AsRef<OsStr>) {
        self.changes.insert(
            Self::fold(k),
            (k.to_string(), Some(v.as_ref().to_os_string())),
        );
    }

    /// Sets `k` unless it's set already (by the environment PeerParty was started in, or
    /// a .bat's own): those win.
    pub fn set_default(&mut self, k: &str, v: impl AsRef<OsStr>) {
        if !self.is_set(k) {
            self.set(k, v);
        }
    }

    /// Sets `k` unless it was explicitly set or removed on this `ChildEnv`, overriding any
    /// ambient value inherited from PeerParty's own process environment (such as Steam
    /// Gaming Mode's shortcut `SteamAppId` / `SteamGameId`).
    pub fn set_if_not_explicit(&mut self, k: &str, v: impl AsRef<OsStr>) {
        if !self.changes.contains_key(&Self::fold(k)) {
            self.set(k, v);
        }
    }

    /// Removes `k` unless it was explicitly set or removed on this `ChildEnv`, preventing
    /// ambient values inherited from PeerParty's own process environment from leaking into
    /// child processes.
    pub fn remove_if_not_explicit(&mut self, k: &str) {
        if !self.changes.contains_key(&Self::fold(k)) {
            self.remove(k);
        }
    }

    /// Marks environment variable `k` as removed from the child environment.
    pub fn remove(&mut self, k: &str) {
        self.changes.insert(Self::fold(k), (k.to_string(), None));
    }

    /// The whole environment the game gets, in the system's order (by name, any case on
    /// Windows), each name once.
    pub fn vars(&self) -> Vec<(OsString, OsString)> {
        let mut all: BTreeMap<String, (OsString, OsString)> = BTreeMap::new();
        for (k, v) in env::vars_os() {
            let name = Self::fold(&k.to_string_lossy());
            if !self.changes.contains_key(&name) {
                all.insert(name, (k, v));
            }
        }
        for (name, (k, v)) in &self.changes {
            if let Some(v) = v {
                all.insert(name.clone(), (k.into(), v.clone()));
            }
        }
        all.into_values().collect()
    }

    /// The changes on a `Command`, which starts from this process's environment.
    #[cfg(unix)]
    pub fn apply(&self, cmd: &mut std::process::Command) {
        for (k, v) in self.changes.values() {
            match v {
                Some(v) => cmd.env(k, v),
                None => cmd.env_remove(k),
            };
        }
    }

    /// PeerParty's own variables and Steam's ids, as text, for a game started by Windows
    /// on PeerParty's behalf (a packaged game, packaged.rs).
    #[cfg(windows)]
    pub fn peerparty_vars(&self) -> Vec<(String, String)> {
        self.vars()
            .into_iter()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.to_string_lossy().into_owned(),
                )
            })
            .filter(|(k, _)| k.starts_with("PEERPARTY_") || k == "SteamAppId" || k == "SteamGameId")
            .collect()
    }

    /// `CreateProcessW`'s environment block (with `CREATE_UNICODE_ENVIRONMENT`):
    /// `name=value` strings, each ending in a zero, and a zero after the last.
    #[cfg(windows)]
    pub fn block(&self) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        let mut block = Vec::new();
        for (k, v) in self.vars() {
            block.extend(k.encode_wide());
            block.push(u16::from(b'='));
            block.extend(v.encode_wide());
            block.push(0);
        }
        if block.is_empty() {
            block.push(0);
        }
        block.push(0);
        block
    }
}

/// How split-screen copies 2..N are launched after player 1 (`--stagger`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StaggerMode {
    /// Wait until the previous copy renders its first frame or opens its viewport (or
    /// 12 s at most) so shader compilation and disk I/O don't collide at start-up.
    #[default]
    Smart,
    /// Wait a fixed number of seconds between copies (`0` = start all copies at once).
    Fixed(u32),
}

impl StaggerMode {
    /// Parses a `--stagger` value (`""`/`"smart"`/`"auto"`, or seconds `0..=60`).
    pub fn parse(s: &str) -> Option<StaggerMode> {
        let s = s.trim();
        if s.is_empty() || s.eq_ignore_ascii_case("smart") || s.eq_ignore_ascii_case("auto") {
            return Some(StaggerMode::Smart);
        }
        let secs: u32 = s.parse().ok()?;
        (secs <= 60).then_some(StaggerMode::Fixed(secs))
    }
}

/// Several copies of the game sharing the screen, each in a pane (`--split-screen`).
#[derive(Clone, Debug, PartialEq)]
pub struct SplitScreen {
    /// Number of game instances to launch in the split-screen session.
    pub instances: u32,
    /// Pane layout preset used to arrange the instances.
    pub layout: LayoutPreset,
    /// What each player plays with (`--inputs`), by player; missing ones are `Auto`.
    pub inputs: Vec<SlotInput>,
    /// Keep the PC's keyboard and mouse from reaching the games (`--no-kbm`, controllers
    /// only); overlay and session hotkeys still work.
    pub no_kbm: bool,
    /// Each player's name (`--names`), by player; blank or missing: the PC's naming
    /// (player 1 the PC's, player 2 the second player's name, players 3 and 4 theirs from
    /// Settings, else "`<name>` (3)").
    pub names: Vec<String>,
    /// The monitor the session's window opens on (`--monitor`, from 1:
    /// `MonitorBounds::all`'s numbers); None is the main one.
    pub monitor: Option<u32>,
    /// When copies 2..N are started after copy 1 (`--stagger`).
    pub stagger: StaggerMode,
    /// Turn off compositor-locked frame pacing (`--no-sync`; on by default so copies
    /// don't render faster than the split-screen window displays them).
    pub no_sync: bool,
    /// Per-pane render resolution percentage (`--render-scale 50..=100`; 100 = native).
    pub render_scale: u8,
    /// Turn off Contrast Adaptive Sharpening (CAS) when upscaling panes (`--no-upscale`).
    pub no_upscale: bool,
    /// Per-copy FPS cap (`--fps 0|1/2|1/3|15..=240`; default = match display refresh).
    pub fps: FpsCap,
    /// Turn off fair-share GPU memory budget reporting (`--no-vram-budget`).
    pub no_vram_budget: bool,
    /// Turn off CPU core partitioning and worker thread scaling (`--no-cpu-balance`).
    pub no_cpu_balance: bool,
    /// Route each copy's audio to the PipeWire sink linked to its display (`--audio-per-display`).
    pub audio_per_display: bool,
    /// Optional per-player audio output tokens (`--audio-outputs auto,default,<sink>,...`).
    pub audio_outputs: Vec<String>,
    /// Enable the Companion Screen virtual Display 2 streaming server (`--companion`).
    pub companion: bool,
}

/// Per-copy split-screen frame rate cap (`--fps`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FpsCap {
    /// Match the display's full refresh rate (compositor `Present(1, 0)`).
    #[default]
    Display,
    /// Integer divisor of the display refresh rate (`2` = 1/2, `3` = 1/3) via the
    /// compositor's DXGI sync interval (`Present(d, 0)`): locks directly to hardware
    /// VBlanks with no pulldown judder or timer drift on fixed-refresh displays.
    Divisor(u8),
    /// Explicit fixed FPS cap (`15..=240`).
    Fixed(u16),
}

impl FpsCap {
    /// Parses `--fps` (`0`, `1/2` / `half`, `1/3` / `third`, or `15..=240`).
    pub fn parse(raw: &str) -> Option<FpsCap> {
        let s = raw.trim();
        if s == "0" || s.eq_ignore_ascii_case("display") {
            Some(FpsCap::Display)
        } else if s == "1/2" || s.eq_ignore_ascii_case("half") {
            Some(FpsCap::Divisor(2))
        } else if s == "1/3" || s.eq_ignore_ascii_case("third") {
            Some(FpsCap::Divisor(3))
        } else {
            s.parse::<u16>()
                .ok()
                .filter(|n| (15..=240).contains(n))
                .map(FpsCap::Fixed)
        }
    }

    /// CLI value for `--fps` (`None` when matching the display refresh).
    pub fn to_arg(self) -> Option<String> {
        match self {
            FpsCap::Display => None,
            FpsCap::Divisor(d) => Some(format!("1/{}", d.clamp(2, 3))),
            FpsCap::Fixed(n) => Some(n.clamp(15, 240).to_string()),
        }
    }

    /// Compositor DXGI sync interval (`1` for full refresh or fixed caps, `2` for 1/2,
    /// `3` for 1/3).
    pub fn sync_divisor(self) -> u8 {
        match self {
            FpsCap::Divisor(d) => d.clamp(2, 3),
            FpsCap::Display | FpsCap::Fixed(_) => 1,
        }
    }
}

impl serde::Serialize for FpsCap {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match *self {
            FpsCap::Display => serializer.serialize_u16(0),
            FpsCap::Divisor(2) => serializer.serialize_str("1/2"),
            FpsCap::Divisor(3) => serializer.serialize_str("1/3"),
            FpsCap::Divisor(d) => serializer.serialize_str(&format!("1/{}", d.clamp(2, 3))),
            FpsCap::Fixed(n) => serializer.serialize_u16(n.clamp(15, 240)),
        }
    }
}

impl<'de> serde::Deserialize<'de> for FpsCap {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visit;
        impl serde::de::Visitor<'_> for Visit {
            type Value = FpsCap;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("0, \"1/2\", \"1/3\", or an FPS integer in 15..=240")
            }
            fn visit_u64<E>(self, v: u64) -> Result<FpsCap, E> {
                Ok(if (15..=240).contains(&v) {
                    FpsCap::Fixed(v as u16)
                } else {
                    FpsCap::Display
                })
            }
            fn visit_i64<E>(self, v: i64) -> Result<FpsCap, E> {
                Ok(u64::try_from(v)
                    .ok()
                    .filter(|n| (15..=240).contains(n))
                    .map_or(FpsCap::Display, |n| FpsCap::Fixed(n as u16)))
            }
            fn visit_str<E>(self, s: &str) -> Result<FpsCap, E> {
                // Intentional legacy config tolerance: unrecognized FPS strings fall back to Display.
                Ok(FpsCap::parse(s).unwrap_or(FpsCap::Display))
            }
            fn visit_none<E>(self) -> Result<FpsCap, E> {
                Ok(FpsCap::Display)
            }
            fn visit_unit<E>(self) -> Result<FpsCap, E> {
                Ok(FpsCap::Display)
            }
        }
        deserializer.deserialize_any(Visit)
    }
}

impl SplitScreen {
    /// Copies in one split-screen session (matches `protocol::session::MAX_PANES` / `saves::MAX_PLAYERS`).
    pub const MAX_INSTANCES: u32 = peerparty_protocol::saves::MAX_PLAYERS;

    /// A layout's name on the command line (or `slots:...` for a saved custom layout).
    pub fn layout_named(name: &str) -> Option<LayoutPreset> {
        if let Some(slots) = LayoutPreset::parse_slots(name) {
            return Some(LayoutPreset::Slots(slots));
        }
        Some(if name.eq_ignore_ascii_case("horizontal") {
            LayoutPreset::Horizontal
        } else if name.eq_ignore_ascii_case("vertical") {
            LayoutPreset::Vertical
        } else if name.eq_ignore_ascii_case("top2")
            || name == "2+1"
            || name.eq_ignore_ascii_case("two_top")
        {
            LayoutPreset::TopTwo
        } else if name.eq_ignore_ascii_case("bottom2")
            || name == "1+2"
            || name.eq_ignore_ascii_case("two_bottom")
        {
            LayoutPreset::BottomTwo
        } else if name.eq_ignore_ascii_case("grid") || name.eq_ignore_ascii_case("grid2x2") {
            LayoutPreset::Grid2x2
        } else if name.eq_ignore_ascii_case("monitors")
            || name.eq_ignore_ascii_case("multi")
            || name.eq_ignore_ascii_case("screens")
        {
            LayoutPreset::MultiMonitor
        } else {
            return None;
        })
    }

    /// `--inputs`' list: one per player, comma-separated.
    pub fn inputs_named(list: &str) -> Option<Vec<SlotInput>> {
        let v = list
            .split(',')
            .map(SlotInput::named)
            .collect::<Option<Vec<_>>>()?;
        (v.len() <= Self::MAX_INSTANCES as usize).then_some(v)
    }

    /// Player `slot`'s input.
    pub fn input(&self, slot: u32) -> SlotInput {
        self.inputs.get(slot as usize).cloned().unwrap_or_default()
    }

    /// `--names`' list: one per player, comma-separated (blank: the PC's naming).
    pub fn names_listed(list: &str) -> Option<Vec<String>> {
        let v: Vec<String> = list
            .split(',')
            .map(|n| n.trim().chars().take(32).collect())
            .collect();
        (v.len() <= Self::MAX_INSTANCES as usize).then_some(v)
    }

    /// Player `slot`'s own name, if the session gave one.
    pub fn name(&self, slot: u32) -> Option<String> {
        self.names
            .get(slot as usize)
            .filter(|n| !n.trim().is_empty())
            .cloned()
    }

    /// Players 3..N with no `--names` of their own get the ones in Settings
    /// (`Prefs::local_name`); players 1 and 2 have theirs from the environment
    /// (`PEERPARTY_NAME`, `PEERPARTY_OTHER_NAME`).
    pub fn fill_names(&mut self, prefs: &Prefs) {
        let cap = self.instances.min(Self::MAX_INSTANCES);
        for slot in 2..cap {
            let saved = prefs.local_name(slot).trim();
            if saved.is_empty() || self.name(slot).is_some() {
                continue;
            }
            if self.names.len() <= slot as usize {
                self.names.resize(slot as usize + 1, String::new());
            }
            if let Some(entry) = self.names.get_mut(slot as usize) {
                *entry = saved.chars().take(32).collect();
            }
        }
    }
}

impl Default for SplitScreen {
    fn default() -> Self {
        SplitScreen {
            instances: 2,
            layout: LayoutPreset::Horizontal,
            inputs: Vec::new(),
            no_kbm: false,
            names: Vec::new(),
            monitor: None,
            stagger: StaggerMode::Smart,
            no_sync: false,
            render_scale: 100,
            no_upscale: false,
            fps: FpsCap::Display,
            no_vram_budget: false,
            no_cpu_balance: false,
            audio_per_display: false,
            audio_outputs: Vec::new(),
            companion: false,
        }
    }
}

/// A game to start, as the command line asked.
#[derive(Default)]
pub struct Launch {
    /// Path to the game executable or batch script to launch.
    pub first: PathBuf,
    /// Extra arguments forwarded to the game process.
    pub args: Vec<OsString>,
    /// Optional override directory for hook and session logs.
    pub log_dir: Option<PathBuf>,
    /// Whether this launch runs as an additional isolated instance on this PC.
    pub multi_instance: bool,
    /// Whether to seed player 2+ saves from player 1's saves for this launch.
    pub copy_saves: bool,
    /// Started by peerparty on Linux, inside Proton (backend/linux/launch.rs): that
    /// process hosts the overlay, and the hook's connection to it is already in the
    /// environment (`PEERPARTY_IPC`).
    pub hosted: bool,
    /// `--set key=value`, `--room`, `--public`: settings for this run.
    pub sets: Vec<(String, String)>,
    /// Split-screen session configuration, if launching multiple panes in one window.
    pub split: Option<SplitScreen>,
    /// `--player N`: one copy, as player N (0 is player 1): that player's saves, name and
    /// identity.
    pub player: Option<u32>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn child_env_remove_if_not_explicit_respects_explicit_overrides() {
        let mut env = ChildEnv::default();
        env.set("SteamGameId", "12345");
        env.remove_if_not_explicit("SteamGameId");
        assert_eq!(env.get("SteamGameId"), Some(OsString::from("12345")));

        let mut env2 = ChildEnv::default();
        env2.remove_if_not_explicit("SteamGameId");
        assert_eq!(env2.get("SteamGameId"), None);
    }
}
