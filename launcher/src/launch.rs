//! Starting a game through PeerParty, from what the command line asked (`Launch`, made by
//! cli.rs): the game the command names (`backend::resolve`), the player's settings for
//! it (ui.json, `--set` on top), the environment the game starts with (`ChildEnv`), and
//! the start itself, the system's part (`backend::start`).
//!
//! Nothing here changes this process's own environment: every variable the game gets is
//! in its `ChildEnv`, handed to the game when it is created.
//!
//! A start that fails says why as a `LaunchError`: its English line for the command line
//! and the logs, and a reason the launcher window says in the player's language (asked
//! for with `--why`: `peerparty-why: <reason>\t<value>`, read by `ui::why_text`).

use std::collections::BTreeMap;
use std::env;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use peerparty_protocol::env as penv;
use peerparty_protocol::session::{ANY_KEYBOARD, InputAssignment, LayoutPreset};

use crate::ui::store::{self, Prefs};
use crate::{anticheat, backend, gameroot, host, platform, steamid};

/// Why a game didn't start.
#[derive(Debug)]
#[cfg_attr(not(windows), allow(dead_code))]
pub enum LaunchError {
    /// The game's program (or the one a .bat runs) isn't there.
    Missing { path: PathBuf, error: String },
    /// It isn't a Windows program.
    NotProgram(PathBuf),
    /// A Windows program for a machine other than x64 or x86.
    Machine(u16),
    /// The game must run as administrator (ERROR_ELEVATION_REQUIRED).
    Elevation(String),
    /// The system refused to start it: the English line, and its own message (already
    /// in the system's language).
    Os { english: String, error: String },
    /// The room code in the settings isn't one.
    Room(String),
    /// The hook couldn't be put in the game.
    Inject(String),
    /// The game uses anti-cheat (anticheat.rs): its file that says so.
    AntiCheat { exe: PathBuf, found: String },
    /// Anything else: its English line, with no reason of its own.
    Other(String),
}

impl LaunchError {
    /// A program that can't be opened: missing, else the system's reason.
    pub fn missing(path: &Path, e: &std::io::Error) -> LaunchError {
        if e.kind() == std::io::ErrorKind::NotFound {
            LaunchError::Missing { path: path.to_path_buf(), error: e.to_string() }
        } else {
            LaunchError::os(format!("{}: {e}", path.display()), e)
        }
    }

    /// An OS error from starting the game: one that must run as administrator, else
    /// the system's own message.
    pub fn os(english: String, e: &std::io::Error) -> LaunchError {
        match e.raw_os_error() {
            Some(740) => LaunchError::Elevation(english),
            _ => LaunchError::Os { english, error: e.to_string() },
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
            LaunchError::Room(room) => write!(f, "{room:?} isn't a room code (peerparty --new-room makes one)"),
            LaunchError::AntiCheat { exe, found } => write!(f, "{} uses anti-cheat ({found}); peerparty doesn't start games that do (LEGAL.md)", exe.display()),
            LaunchError::Elevation(s) | LaunchError::Os { english: s, .. } | LaunchError::Inject(s) | LaunchError::Other(s) => f.write_str(s),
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
        Some((if c == 0xC000_0135 { "exit_dll" } else { "exit" }, format!("{c:#010X}")))
    }
}

/// The `peerparty-why:` line for a reason.
pub fn why_line(reason: &str, value: &str) -> String {
    format!("peerparty-why: {reason}\t{}", value.replace(['\t', '\r', '\n'], " "))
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
        if cfg!(windows) { k.to_ascii_uppercase() } else { k.to_string() }
    }

    /// A variable as the game will see it.
    pub fn get(&self, k: &str) -> Option<OsString> {
        match self.changes.get(&Self::fold(k)) {
            Some((_, v)) => v.clone(),
            None => env::var_os(k),
        }
    }

    pub fn is_set(&self, k: &str) -> bool {
        self.get(k).is_some()
    }

    pub fn set(&mut self, k: &str, v: impl AsRef<OsStr>) {
        self.changes.insert(Self::fold(k), (k.to_string(), Some(v.as_ref().to_os_string())));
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
    #[cfg_attr(not(unix), allow(dead_code))]
    pub fn set_if_not_explicit(&mut self, k: &str, v: impl AsRef<OsStr>) {
        if !self.changes.contains_key(&Self::fold(k)) {
            self.set(k, v);
        }
    }

    pub fn remove(&mut self, k: &str) {
        self.changes.insert(Self::fold(k), (k.to_string(), None));
    }

    /// The whole environment the game gets, in the system's order (by name, any case on
    /// Windows), each name once.
    #[cfg_attr(not(windows), allow(dead_code))]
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
            .map(|(k, v)| (k.to_string_lossy().into_owned(), v.to_string_lossy().into_owned()))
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
    pub instances: u32,
    pub layout: LayoutPreset,
    /// What each player plays with (`--inputs`), by player; missing ones are `Auto`.
    pub inputs: Vec<SlotInput>,
    /// Keep the PC's keyboard and mouse from reaching the games (`--no-kbm`, controllers
    /// only); overlay and session hotkeys still work.
    pub no_kbm: bool,
    /// Each player's name (`--names`), by player; blank or missing: the PC's naming
    /// (player 1 the PC's, player 2 the second player's name, players 3 and 4 theirs from
    /// Settings, else "<name> (3)").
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
        let s = raw.trim().to_ascii_lowercase();
        match s.as_str() {
            "0" | "display" => Some(FpsCap::Display),
            "1/2" | "half" => Some(FpsCap::Divisor(2)),
            "1/3" | "third" => Some(FpsCap::Divisor(3)),
            _ => s.parse::<u16>().ok().filter(|n| (15..=240).contains(n)).map(FpsCap::Fixed),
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
                Ok(if (15..=240).contains(&v) { FpsCap::Fixed(v as u16) } else { FpsCap::Display })
            }
            fn visit_i64<E>(self, v: i64) -> Result<FpsCap, E> {
                Ok(u64::try_from(v).ok().filter(|n| (15..=240).contains(n)).map_or(FpsCap::Display, |n| FpsCap::Fixed(n as u16)))
            }
            fn visit_str<E>(self, s: &str) -> Result<FpsCap, E> {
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

/// How a single physical keyboard or mouse is routed to a split-screen instance.
/// Keyboard and Mouse are completely independent so players can either pair them on
/// one instance OR split them across different instances (e.g., Keyboard 1 in Instance 1
/// and Mouse 1 in Instance 2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum KbmDeviceBinding {
    /// No device of this kind reaches this instance (blocks focus-stealing).
    None,
    /// Follows shared focus (click-to-focus / Ctrl+Alt+1..9) when not pinned elsewhere.
    #[default]
    Shared,
    /// Dedicated to one specific physical device (`kbm_device_key`).
    Pinned(u64),
}

/// One controller port inside a split-screen instance (`port 0` = P1 in-game, etc.).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PadPortBinding {
    /// Claims next unused controller on press (or boot pre-seated when unambiguous).
    #[default]
    Auto,
    /// Explicit controller seat (pre-seated at boot whenever unambiguous).
    AnyPad,
    /// Pinned to a specific physical controller (`xinput:N`, `wgi:HEX`, `hid:HEX`).
    Pinned(crate::host::pad::DevicePin),
}

/// Top-level input mode for one split-screen instance.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum InstanceInputMode {
    /// Zero-config default: 1 dynamic pad seat + shared KB/M while focused.
    #[default]
    Auto,
    /// Explicitly composed bindings (`keyboard`, `mouse`, `pads`).
    Custom,
    /// Watch-only copy (all input blocked).
    WatchOnly,
}

/// Complete composable input profile for one split-screen instance: independent keyboard
/// binding, independent mouse binding, and `0..=8` ordered controller ports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstanceInputs {
    pub mode: InstanceInputMode,
    pub keyboard: KbmDeviceBinding,
    pub mouse: KbmDeviceBinding,
    pub pads: Vec<PadPortBinding>,
}

impl Default for InstanceInputs {
    fn default() -> Self {
        Self::auto()
    }
}

impl InstanceInputs {
    pub fn auto() -> Self {
        InstanceInputs {
            mode: InstanceInputMode::Auto,
            keyboard: KbmDeviceBinding::Shared,
            mouse: KbmDeviceBinding::Shared,
            pads: vec![PadPortBinding::Auto],
        }
    }

    pub fn is_auto(&self) -> bool {
        self.mode == InstanceInputMode::Auto
            && self.keyboard == KbmDeviceBinding::Shared
            && self.mouse == KbmDeviceBinding::Shared
            && self.pads.as_slice() == [PadPortBinding::Auto]
    }

    pub fn kbm() -> Self {
        InstanceInputs {
            mode: InstanceInputMode::Custom,
            keyboard: KbmDeviceBinding::Shared,
            mouse: KbmDeviceBinding::Shared,
            pads: Vec::new(),
        }
    }

    pub fn controller() -> Self {
        InstanceInputs {
            mode: InstanceInputMode::Custom,
            keyboard: KbmDeviceBinding::Shared,
            mouse: KbmDeviceBinding::Shared,
            pads: vec![PadPortBinding::AnyPad],
        }
    }

    pub fn device(pin: crate::host::pad::DevicePin) -> Self {
        InstanceInputs {
            mode: InstanceInputMode::Custom,
            keyboard: KbmDeviceBinding::Shared,
            mouse: KbmDeviceBinding::Shared,
            pads: vec![PadPortBinding::Pinned(pin)],
        }
    }

    pub fn watch_only() -> Self {
        InstanceInputs {
            mode: InstanceInputMode::WatchOnly,
            keyboard: KbmDeviceBinding::None,
            mouse: KbmDeviceBinding::None,
            pads: Vec::new(),
        }
    }

    /// Whether this instance is dedicated to keyboard and/or mouse (shared or pinned) with no pads.
    pub fn is_kbm_only(&self) -> bool {
        self.mode != InstanceInputMode::WatchOnly
            && self.pads.is_empty()
            && (self.keyboard != KbmDeviceBinding::None || self.mouse != KbmDeviceBinding::None)
    }

    /// Whether this instance explicitly pins a physical keyboard or mouse.
    pub fn has_pinned_kbm(&self) -> bool {
        matches!(self.keyboard, KbmDeviceBinding::Pinned(_)) || matches!(self.mouse, KbmDeviceBinding::Pinned(_))
    }

    /// Whether this instance explicitly claims shared KB/M (classic `kbm` or `kbm+...`).
    pub fn wants_shared_kbm_focus(&self) -> bool {
        self.mode == InstanceInputMode::Custom
            && self.pads.is_empty()
            && (self.keyboard == KbmDeviceBinding::Shared || self.mouse == KbmDeviceBinding::Shared)
    }

    /// Canonical `+`-joined CLI/JSON token representation (identical to legacy single
    /// tokens `"auto"`, `"kbm"`, `"pad"`, `"xinput:0"`, etc. whenever representable).
    pub fn to_token(&self) -> String {
        if self.mode == InstanceInputMode::WatchOnly {
            return "none".into();
        }
        if self.mode == InstanceInputMode::Auto
            && self.keyboard == KbmDeviceBinding::Shared
            && self.mouse == KbmDeviceBinding::Shared
            && self.pads.as_slice() == [PadPortBinding::Auto]
        {
            return "auto".into();
        }
        if self.keyboard == KbmDeviceBinding::Shared && self.mouse == KbmDeviceBinding::Shared {
            match self.pads.as_slice() {
                [] => return "kbm".into(),
                [PadPortBinding::AnyPad] => return "pad".into(),
                [PadPortBinding::Pinned(pin)] => return pin.to_token(),
                _ => {}
            }
        }
        let mut parts: Vec<String> = Vec::new();
        match (self.keyboard, self.mouse) {
            (KbmDeviceBinding::Shared, KbmDeviceBinding::Shared) => parts.push("kbm".into()),
            (KbmDeviceBinding::None, KbmDeviceBinding::None) => {
                parts.push("nokbm".into());
            }
            (kb, ms) => {
                match kb {
                    KbmDeviceBinding::Pinned(k) => parts.push(format!("kb:{k:016x}")),
                    KbmDeviceBinding::Shared => parts.push("kb:shared".into()),
                    KbmDeviceBinding::None => {}
                }
                match ms {
                    KbmDeviceBinding::Pinned(m) => parts.push(format!("mouse:{m:016x}")),
                    KbmDeviceBinding::Shared => parts.push("mouse:shared".into()),
                    KbmDeviceBinding::None => {}
                }
            }
        }
        for p in self.pads.iter().take(peerparty_protocol::input_shm::MAX_PADS_PER_INSTANCE) {
            match *p {
                PadPortBinding::Auto => parts.push("auto".into()),
                PadPortBinding::AnyPad => parts.push("pad".into()),
                PadPortBinding::Pinned(pin) => parts.push(pin.to_token()),
            }
        }
        if parts.is_empty() { "nokbm".into() } else { parts.join("+") }
    }

    /// Parses a single or compound `+`-joined token string into `InstanceInputs`.
    pub fn parse(raw: &str) -> Option<InstanceInputs> {
        let trimmed = raw.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.is_empty() || lower == "auto" {
            return Some(InstanceInputs::auto());
        }
        if lower == "none" || lower == "watch" {
            return Some(InstanceInputs::watch_only());
        }
        if !trimmed.contains('+') {
            match lower.as_str() {
                "kbm" | "keyboard" | "mouse" => return Some(InstanceInputs::kbm()),
                "pad" | "controller" | "gamepad" => return Some(InstanceInputs::controller()),
                "nokbm" => {
                    return Some(InstanceInputs {
                        mode: InstanceInputMode::Custom,
                        keyboard: KbmDeviceBinding::None,
                        mouse: KbmDeviceBinding::None,
                        pads: Vec::new(),
                    });
                }
                _ => {}
            }
            if let Some(pin) = crate::host::pad::DevicePin::parse(trimmed) {
                return Some(InstanceInputs::device(pin));
            }
        }
        let mut kb: Option<KbmDeviceBinding> = None;
        let mut ms: Option<KbmDeviceBinding> = None;
        let mut pads: Vec<PadPortBinding> = Vec::new();
        let mut saw_kbm_part = false;
        let mut saw_nokbm = false;
        for part in trimmed.split('+') {
            let p = part.trim();
            let pl = p.to_ascii_lowercase();
            if pl.is_empty() {
                return None;
            }
            match pl.as_str() {
                "auto" => {
                    if pads.len() >= peerparty_protocol::input_shm::MAX_PADS_PER_INSTANCE {
                        return None;
                    }
                    pads.push(PadPortBinding::Auto);
                }
                "pad" | "controller" | "gamepad" => {
                    if pads.len() >= peerparty_protocol::input_shm::MAX_PADS_PER_INSTANCE {
                        return None;
                    }
                    pads.push(PadPortBinding::AnyPad);
                }
                "kbm" => {
                    kb = Some(KbmDeviceBinding::Shared);
                    ms = Some(KbmDeviceBinding::Shared);
                    saw_kbm_part = true;
                }
                "nokbm" => {
                    kb = Some(KbmDeviceBinding::None);
                    ms = Some(KbmDeviceBinding::None);
                    saw_nokbm = true;
                }
                "kb:shared" => {
                    kb = Some(KbmDeviceBinding::Shared);
                    saw_kbm_part = true;
                }
                "kb:none" => {
                    kb = Some(KbmDeviceBinding::None);
                    saw_kbm_part = true;
                }
                "mouse:shared" => {
                    ms = Some(KbmDeviceBinding::Shared);
                    saw_kbm_part = true;
                }
                "mouse:none" => {
                    ms = Some(KbmDeviceBinding::None);
                    saw_kbm_part = true;
                }
                _ if pl.starts_with("kb:") => {
                    let hex = pl.strip_prefix("kb:")?;
                    let key = u64::from_str_radix(hex, 16).ok().filter(|&k| k != 0)?;
                    kb = Some(KbmDeviceBinding::Pinned(key));
                    saw_kbm_part = true;
                }
                _ if pl.starts_with("mouse:") => {
                    let hex = pl.strip_prefix("mouse:")?;
                    let key = u64::from_str_radix(hex, 16).ok().filter(|&k| k != 0)?;
                    ms = Some(KbmDeviceBinding::Pinned(key));
                    saw_kbm_part = true;
                }
                _ => {
                    let pin = crate::host::pad::DevicePin::parse(p)?;
                    if pads.len() >= peerparty_protocol::input_shm::MAX_PADS_PER_INSTANCE {
                        return None;
                    }
                    pads.push(PadPortBinding::Pinned(pin));
                }
            }
        }
        // When a user specifies only `kb:<hex>` (split KB/mouse) or only `mouse:<hex>`,
        // the unspecified half defaults to `None` so it doesn't silently stay shared!
        // When only pads were specified (`xinput:0+xinput:1`), KB/M defaults to `Shared`
        // (matching single-pad behavior) unless `nokbm` was explicitly given.
        let (keyboard, mouse) = if saw_kbm_part || saw_nokbm {
            (kb.unwrap_or(KbmDeviceBinding::None), ms.unwrap_or(KbmDeviceBinding::None))
        } else {
            (kb.unwrap_or(KbmDeviceBinding::Shared), ms.unwrap_or(KbmDeviceBinding::Shared))
        };
        let mode = if keyboard == KbmDeviceBinding::None && mouse == KbmDeviceBinding::None && pads.is_empty() && !saw_nokbm {
            InstanceInputMode::WatchOnly
        } else if keyboard == KbmDeviceBinding::Shared && mouse == KbmDeviceBinding::Shared && pads.as_slice() == [PadPortBinding::Auto] {
            InstanceInputMode::Auto
        } else {
            InstanceInputMode::Custom
        };
        Some(InstanceInputs { mode, keyboard, mouse, pads })
    }

    /// Converts back to the canonical `SlotInput` variant (preserving legacy variants
    /// whenever equivalent).
    pub fn into_slot_input(self) -> SlotInput {
        if self.mode == InstanceInputMode::Auto
            && self.keyboard == KbmDeviceBinding::Shared
            && self.mouse == KbmDeviceBinding::Shared
            && self.pads.as_slice() == [PadPortBinding::Auto]
        {
            return SlotInput::Auto;
        }
        if self.mode == InstanceInputMode::Custom
            && self.keyboard == KbmDeviceBinding::Shared
            && self.mouse == KbmDeviceBinding::Shared
        {
            match self.pads.as_slice() {
                [] => return SlotInput::KeyboardMouse,
                [PadPortBinding::AnyPad] => return SlotInput::Controller,
                [PadPortBinding::Pinned(pin)] => return SlotInput::Device(*pin),
                _ => {}
            }
        }
        SlotInput::Custom(Box::new(self))
    }
}

/// What a split-screen player plays with (`--inputs auto,kbm,pad,xinput:0+xinput:1,kb:...,mouse:...`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SlotInput {
    /// A controller, the first one used that no other player has; the keyboard and
    /// mouse too while their pane has the focus. A player who has been playing with the
    /// keyboard and mouse is passed over by a controller while another player has none.
    #[default]
    Auto,
    /// The keyboard and mouse, never a controller.
    KeyboardMouse,
    /// Any controller; pre-seated at boot when unambiguous; the keyboard and mouse only
    /// while their pane has the focus.
    Controller,
    /// A specific pinned physical controller, wheel, or flight stick (`xinput:N`, `wgi:ID`, `hid:ID`).
    Device(crate::host::pad::DevicePin),
    /// Composable multi-device profile: independent keyboard/mouse bindings (including
    /// split KB & mouse), 0..=8 controller ports per instance, or watch-only (`none`).
    Custom(Box<InstanceInputs>),
}

impl SlotInput {
    pub fn named(name: &str) -> Option<SlotInput> {
        InstanceInputs::parse(name).map(InstanceInputs::into_slot_input)
    }

    pub fn to_arg(&self) -> String {
        match self {
            SlotInput::Auto => "auto".into(),
            SlotInput::KeyboardMouse => "kbm".into(),
            SlotInput::Controller => "pad".into(),
            SlotInput::Device(pin) => pin.to_token(),
            SlotInput::Custom(p) => p.to_token(),
        }
    }

    /// Expands any `SlotInput` into its unified composable `InstanceInputs` profile.
    pub fn to_profile(&self) -> InstanceInputs {
        match self {
            SlotInput::Auto => InstanceInputs::auto(),
            SlotInput::KeyboardMouse => InstanceInputs::kbm(),
            SlotInput::Controller => InstanceInputs::controller(),
            SlotInput::Device(pin) => InstanceInputs::device(*pin),
            SlotInput::Custom(p) => (**p).clone(),
        }
    }

    /// Whether this player is explicitly assigned one or more controllers (any or pinned).
    pub fn is_controller(&self) -> bool {
        match self {
            SlotInput::Controller | SlotInput::Device(_) => true,
            SlotInput::Custom(p) => p.pads.iter().any(|b| !matches!(b, PadPortBinding::Auto)),
            _ => false,
        }
    }

    /// The copy's input in its spec: player `slot`'s controller seat, or the keyboard
    /// and mouse (`ANY_KEYBOARD`) with no controller.
    pub fn assignment(&self, slot: u32) -> InputAssignment {
        match self {
            SlotInput::KeyboardMouse => InputAssignment::KeyboardMouse { device_id: ANY_KEYBOARD },
            SlotInput::Custom(p)
                if p.mode == InstanceInputMode::WatchOnly
                    || (p.pads.is_empty() && p.keyboard == KbmDeviceBinding::None && p.mouse == KbmDeviceBinding::None) =>
            {
                InputAssignment::None
            }
            SlotInput::Custom(p) if p.pads.is_empty() => InputAssignment::KeyboardMouse {
                device_id: match p.keyboard {
                    KbmDeviceBinding::Pinned(k) => k,
                    _ => ANY_KEYBOARD,
                },
            },
            SlotInput::Auto | SlotInput::Controller | SlotInput::Device(_) | SlotInput::Custom(_) => InputAssignment::Controller { index: slot },
        }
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
        Some(match name.to_ascii_lowercase().as_str() {
            "horizontal" => LayoutPreset::Horizontal,
            "vertical" => LayoutPreset::Vertical,
            "top2" | "2+1" | "two_top" => LayoutPreset::TopTwo,
            "bottom2" | "1+2" | "two_bottom" => LayoutPreset::BottomTwo,
            "grid" | "grid2x2" => LayoutPreset::Grid2x2,
            "monitors" | "multi" | "screens" => LayoutPreset::MultiMonitor,
            _ => return None,
        })
    }

    /// `--inputs`' list: one per player, comma-separated.
    pub fn inputs_named(list: &str) -> Option<Vec<SlotInput>> {
        let v = list.split(',').map(SlotInput::named).collect::<Option<Vec<_>>>()?;
        (v.len() <= Self::MAX_INSTANCES as usize).then_some(v)
    }

    /// Player `slot`'s input.
    pub fn input(&self, slot: u32) -> SlotInput {
        self.inputs.get(slot as usize).cloned().unwrap_or_default()
    }

    /// `--names`' list: one per player, comma-separated (blank: the PC's naming).
    pub fn names_listed(list: &str) -> Option<Vec<String>> {
        let v: Vec<String> = list.split(',').map(|n| n.trim().chars().take(32).collect()).collect();
        (v.len() <= Self::MAX_INSTANCES as usize).then_some(v)
    }

    /// Player `slot`'s own name, if the session gave one.
    pub fn name(&self, slot: u32) -> Option<String> {
        self.names.get(slot as usize).filter(|n| !n.trim().is_empty()).cloned()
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
            self.names[slot as usize] = saved.chars().take(32).collect();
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
        }
    }
}

/// A game to start, as the command line asked.
#[derive(Default)]
pub struct Launch {
    pub first: PathBuf,
    pub args: Vec<OsString>,
    pub log_dir: Option<PathBuf>,
    pub multi_instance: bool,
    pub copy_saves: bool,
    /// Started by peerparty on Linux, inside Proton (backend/linux/launch.rs): that
    /// process hosts the overlay, and the hook's connection to it is already in the
    /// environment (`PEERPARTY_IPC`).
    pub hosted: bool,
    /// `--set key=value`, `--room`, `--public`: settings for this run.
    pub sets: Vec<(String, String)>,
    pub split: Option<SplitScreen>,
    /// `--player N`: one copy, as player N (0 is player 1): that player's saves, name and
    /// identity.
    pub player: Option<u32>,
}

/// Starts the game `l` names with PeerParty, hosts it, and returns how it ended.
pub fn start(l: Launch) -> Result<Exited, LaunchError> {
    let mut env = ChildEnv::default();
    // The game itself: a .bat's program on Windows (its variables go into `env`), the
    // game inside Steam's Proton command on Linux. `listed` is what the player chose (a
    // .bat stays the game's name in Settings and Recent).
    let target = backend::resolve(l.first, l.args, &mut env)?;
    let (exe, listed, packaged) = (target.exe.clone(), target.listed.clone(), target.packaged());
    // Before anything runs in the game (anticheat.rs).
    if let Some(found) = anticheat::refuse(&exe) {
        return Err(LaunchError::AntiCheat { exe, found });
    }

    // Hosted, the logs go where the peerparty outside Proton keeps them.
    let outside = l.hosted.then(|| env.get(penv::LOG_DIR).map(PathBuf::from)).flatten();
    let custom_log_dir = l.log_dir.is_some() || outside.is_some();
    let log_dir = l.log_dir.or(outside).unwrap_or_else(platform::logs_dir);
    fs::create_dir_all(&log_dir).map_err(|e| format!("{}: {e}", log_dir.display()))?;
    if !custom_log_dir {
        let removed = prune_logs(&log_dir, MAX_KEPT_LOGS);
        if removed > 0 {
            eprintln!("peerparty: pruned {removed} old log file(s) in {}", log_dir.display());
        }
    }
    // Where the game's saves with PeerParty's stand-ins go, when not the usual place.
    if let Some(line) = crate::portable::describe(&platform::data_dir()) {
        eprintln!("{line}");
    }

    // The player's settings for this game (the launcher window's, ui.json), with
    // `--set` on top. Variables already set (a .bat's own) win over both.
    let settings = store::Settings::load();
    let mut game = settings.options(&store::key_of(&listed));
    // `--set network=official|peerparty`: the game page's network switch, for this run.
    for (k, v) in &l.sets {
        if k.eq_ignore_ascii_case("network") {
            game.official_servers = penv::official_network(v);
        } else if let Some(id) = k.to_ascii_lowercase().strip_prefix("screen.") {
            set_screen_method(&mut game, id, v);
        }
    }
    // The game's folder: programs started from it get PeerParty too (the hook's
    // child.rs), and PeerParty runs until the last of them ends (tree.rs). Not for a
    // packaged game, which follows its own package's programs.
    let root = match env.get(penv::GAME_ROOT) {
        _ if packaged => None,
        Some(r) => Some(PathBuf::from(r)),
        None => gameroot::find(&exe, &settings.folders).map(|(r, how)| {
            eprintln!("peerparty: the game's folder is {} (from {how}); programs started from it get peerparty too", r.display());
            env.set(penv::GAME_ROOT, &r);
            r
        }),
    };
    // Steam sets SteamAppId itself; started outside Steam, the game needs it (steamid.rs).
    let id_known = env.is_set("SteamAppId") || packaged;
    let steam = if id_known { steamid::Game::none() } else { steamid::Game::look(&exe, root.as_deref()) };
    let appid = if id_known { None } else { steam.app_id(&exe) };
    if let Some(id) = &appid {
        eprintln!("peerparty: Steam app id {id}");
        env.set("SteamAppId", id);
        env.set("SteamGameId", id);
    } else if !id_known && steam.uses_steam {
        eprintln!(
            "peerparty: this game uses Steam, but its Steam app id wasn't found (it isn't in a Steam library, and no steam_appid.txt is in its folder): Steam may refuse to start it, or it plays without Steam multiplayer. Put a steam_appid.txt holding the id (the number in the address of its Steam store page) next to {}",
            exe.display()
        );
    }
    let mut prefs = settings.prefs.effective_for(&game);
    for (k, v) in l.sets.iter().filter(|(k, _)| !k.eq_ignore_ascii_case("network") && !k.to_ascii_lowercase().starts_with("screen.")) {
        apply_set(&mut prefs, k, v);
    }
    if !l.hosted {
        settings_env(&mut env, &prefs, &game).map_err(|e| log_failure(&log_dir, &exe, e))?;
    }
    env.set(penv::LOG_DIR, &log_dir);
    // The hook tells its LAN peers which PeerParty it is, commit included (net.rs).
    env.set_default(penv::VERSION, format!("{} ({})", env!("CARGO_PKG_VERSION"), option_env!("PEERPARTY_DESCRIBE").unwrap_or("no git")));
    // For the hook's child following, which needs us for a child of the other bitness.
    if let Ok(me) = env::current_exe() {
        env.set(penv::EXE, me);
    }
    if l.multi_instance || l.split.is_some() {
        env.set(penv::MULTI_INSTANCE, "1");
    }
    // Tells the hook it is in a game started by peerparty (the hook's own tests run without it).
    env.set(penv::ACTIVE, "1");
    // Hosted runs (`peerparty.exe --hosted` invoked inside Proton by Linux `peerparty`)
    // inherit the outer host's save slot, seed, copy-saves, instance, and input-shm
    // variables intact — never clobber them from the Wine prefix's missing settings.
    let _held = if l.hosted {
        None
    } else {
        // Only a start given `--copy-saves` copies: one left in the environment is cleared.
        if l.copy_saves {
            env.set(penv::COPY_SAVES, "1");
        } else {
            env.remove(penv::COPY_SAVES);
        }

        // Players' saves (saves.rs): which player this run is, its saves set up before the
        // game starts, held while it runs.
        let (held, lone) = players_saves(Want { split: l.split.as_ref(), player: l.player, multi: l.multi_instance, copy_saves: l.copy_saves }, &listed, &exe, root.as_deref(), &game, &prefs, &mut env).map_err(|e| log_failure(&log_dir, &exe, e))?;
        if let Some(slot) = lone {
            env.set(penv::PLAYER_SLOT, slot.to_string());
        } else {
            env.remove(penv::PLAYER_SLOT);
        }
        Some(held)
    };

    if let Some(split) = &l.split {
        // The first player's id is on disk before any copy looks for it (core's
        // `Identity::ensure_first`). Under Proton the copies keep theirs inside Wine.
        #[cfg(windows)]
        peerparty_core::Identity::ensure_first(&peerparty_core::Identity::default_dir());
        let mut split = split.clone();
        split.fill_names(&prefs);
        return backend::start_session(target, env, &split, prefs, &log_dir, root.as_deref()).map_err(|e| log_failure(&log_dir, &exe, e));
    }
    // The overlay's connection to the hook. On Linux it is also how `--invite` reaches
    // the game (backend/linux/control.rs), so it is made whether the overlay is on or not.
    let pipe = (!l.hosted && (prefs.overlay || cfg!(unix))).then(|| host::pipe::Pipe::for_game(env.get(penv::IPC).as_deref())).flatten();
    if let Some(p) = &pipe {
        connect(&mut env, p);
    }
    backend::start(target, env, pipe, prefs, &log_dir, root.as_deref()).map_err(|e| log_failure(&log_dir, &exe, e))
}

/// Writes why the game didn't start to a log of its own in the log folder
/// (`<exe>-<date>-<time>-launcher.log`), and hands the error back. Started from the
/// launcher window or another program, PeerParty's output is seen by no one, and the
/// hook, which writes the game's log, never ran.
fn log_failure(log_dir: &Path, exe: &Path, e: LaunchError) -> LaunchError {
    let stem = exe.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let [year, month, day, hour, minute, second] = platform::local_time();
    let path = log_dir.join(format!("{stem}-{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}-launcher.log"));
    let why = e.why().map(|(r, v)| format!(" [{r}{}{v}]", if v.is_empty() { "" } else { ": " })).unwrap_or_default();
    let text = format!(
        "[launcher {hour:02}:{minute:02}:{second:02}] PeerParty {} ({})
[launcher {hour:02}:{minute:02}:{second:02}] {} didn't start: {e}{why}
",
        env!("CARGO_PKG_VERSION"),
        option_env!("PEERPARTY_DESCRIBE").unwrap_or("no git"),
        exe.display()
    );
    let text = peerparty_core::redact::log_line(&text);
    use std::io::Write;
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = f.write_all(text.as_bytes());
        eprintln!("peerparty: why it didn't start is in {}", path.display());
    }
    e
}

/// Sets up the players' saves for a start: the game's id for them, the per-game save
/// settings, which player a lone copy is (`--player`, a `--multi-instance` copy: the
/// first player no other run holds) and copies from player 1's asked for, made before the
/// game starts. Returns the players held for the run (released when it ends) and the
/// player a lone copy is (`PEERPARTY_PLAYER_SLOT`; a session's copies get theirs each).
/// What a start asks of the players' saves.
struct Want<'a> {
    split: Option<&'a SplitScreen>,
    player: Option<u32>,
    multi: bool,
    copy_saves: bool,
}

fn players_saves(
    l: Want,
    listed: &std::path::Path,
    exe: &std::path::Path,
    root: Option<&std::path::Path>,
    game: &store::GameOptions,
    prefs: &Prefs,
    env: &mut ChildEnv,
) -> Result<(Vec<crate::saves::PlayerLock>, Option<u32>), LaunchError> {
    use peerparty_protocol::saves::MAX_PLAYERS;
    let listed = std::path::absolute(listed).unwrap_or_else(|_| listed.to_path_buf());
    let saves = crate::saves::GameSaves::for_game(&store::key_of(&listed), Some(exe), root);
    saves.note_start(exe, root, &game.save_paths);
    env.set(penv::SAVE_GAME, &saves.id);
    let shared = game.save_mode.eq_ignore_ascii_case("shared");
    if shared {
        env.set_default(penv::SEPARATE_SAVES, "0");
    }
    if !game.save_paths.is_empty() {
        env.set_default(penv::SAVE_PATHS, game.save_paths.join(";"));
    }
    if !game.shared_save_paths.is_empty() {
        env.set_default(penv::SHARED_SAVE_PATHS, game.shared_save_paths.join(";"));
    }
    let seed = game.seed_saves || l.copy_saves;
    if seed {
        env.set(penv::SAVE_SEED, "1");
    } else {
        env.remove(penv::SAVE_SEED);
    }
    // Player 1's copy notes where its saves are when other players are in play.
    let many = game.players >= 2 || l.split.is_some() || l.multi || l.player.is_some_and(|p| p > 0);
    if many || saves.later_players_have_saves() {
        env.set(penv::SAVE_WATCH, "1");
    }
    let session = l.split.as_ref().map(|s| s.instances.min(MAX_PLAYERS));
    // Copies first: the players aren't held yet.
    if !shared {
        let later: Vec<u32> = match (session, l.player) {
            (Some(n), _) => (1..n).collect(),
            (None, Some(p)) if p > 0 => vec![p],
            _ => Vec::new(),
        };
        for p in later {
            copy_from_first(&saves, p, l.copy_saves, seed);
        }
    }
    if let Some(n) = session {
        let mut held = Vec::new();
        for p in 0..n {
            held.push(saves.lock_player(p).map_err(|e| LaunchError::Other(format!("player {}: {e}", p + 1)))?);
        }
        return Ok((held, None));
    }
    if let Some(p) = l.player {
        let lock = saves.lock_player(p).map_err(|_| LaunchError::Other(format!("player {} is already playing this game; start another player (--player)", p + 1)))?;
        // Its name: the one set for that player, else the PC's numbering of copies.
        let name = if p == 0 { "" } else { prefs.local_name(p).trim() };
        let mut spec = peerparty_protocol::session::InstanceSpec::solo(peerparty_protocol::session::InstanceId(0), p);
        spec.identity_override = (!name.is_empty()).then(|| name.to_string());
        env.set(penv::INSTANCE, spec.to_json().to_string());
        eprintln!("peerparty: playing as player {} ({}): that player's saves, registry and Steam Cloud files", p + 1, if name.is_empty() { "its usual name" } else { name });
        return Ok((vec![lock], Some(p)));
    }
    if l.multi {
        return Ok(match saves.lock_first_free(0) {
            Some((p, lock)) => {
                if p > 0 && !shared {
                    copy_from_first(&saves, p, l.copy_saves, seed);
                }
                eprintln!("peerparty: this copy is player {} (the first no other copy of the game is)", p + 1);
                (vec![lock], Some(p))
            }
            None => {
                eprintln!("peerparty: every player ({MAX_PLAYERS}) is playing this game already; this copy's saves are the ones its LAN slot gives");
                (Vec::new(), None)
            }
        });
    }
    // Alone: player 1, when no other run is.
    Ok(match saves.lock_player(0) {
        Ok(lock) => (vec![lock], Some(0)),
        Err(_) => (Vec::new(), None),
    })
}

/// Before a later player's copy starts: player 1's saves copied to it, when asked
/// (`--copy-saves`: replacing its own, kept as a backup; "Start new players from Player
/// 1's saves": only while it has none). A game folder not known yet is copied by the
/// hook when the game first uses it.
fn copy_from_first(saves: &crate::saves::GameSaves, slot: u32, replace: bool, seed: bool) {
    if !replace && !seed {
        return;
    }
    let has = saves.inspect().get(slot as usize).is_some_and(|p| p.has_saves());
    if !replace && has {
        eprintln!("peerparty: player {} has saves of its own; player 1's aren't copied over them", slot + 1);
        return;
    }
    if saves.discovered().is_empty() {
        eprintln!("peerparty: where player 1's saves are isn't known yet: player {}'s start as a copy of player 1's as the game opens them", slot + 1);
        return;
    }
    match saves.copy(0, slot) {
        Ok(r) => eprintln!(
            "peerparty: player 1's saves copied to player {} ({} files, {} registry keys{}){}",
            slot + 1,
            r.files,
            r.keys,
            r.backup.map(|b| format!("; its own kept as backup {b}")).unwrap_or_default(),
            if r.notes.is_empty() { String::new() } else { format!(": {}", r.notes.join("; ")) }
        ),
        Err(e) => eprintln!("peerparty: player 1's saves weren't copied to player {} ({e}); the game copies them as it opens them", slot + 1),
    }
}

/// Maximum number of `.log` files retained in the default `%TEMP%\peerparty\logs` folder.
const MAX_KEPT_LOGS: usize = 30;

/// Keeps the newest `keep` `.log` files in `dir` and removes older ones. Non-`.log` files,
/// subdirectories, and files currently held open by a running game are left untouched.
fn prune_logs(dir: &Path, keep: usize) -> usize {
    let Ok(entries) = fs::read_dir(dir) else { return 0 };
    let mut logs: Vec<(PathBuf, std::time::SystemTime)> = Vec::new();
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        if !ft.is_file() {
            continue;
        }
        let path = entry.path();
        if !path.extension().and_then(OsStr::to_str).is_some_and(|e| e.eq_ignore_ascii_case("log")) {
            continue;
        }
        let modified = entry.metadata().and_then(|m| m.modified()).unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        logs.push((path, modified));
    }
    if logs.len() <= keep {
        return 0;
    }
    // Newest first; break timestamp ties deterministically by filename (which embeds YYYYMMDD-HHMMSS).
    logs.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.0.cmp(&a.0)));
    let mut removed = 0;
    for (path, _) in logs.into_iter().skip(keep) {
        if fs::remove_file(path).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// The hook's connection to `pipe`: ours is the only one the game gets (and
/// `PEERPARTY_IPC=tcp` was a request, not an endpoint).
pub fn connect(env: &mut ChildEnv, pipe: &host::pipe::Pipe) {
    env.remove(penv::PIPE);
    env.remove(penv::IPC);
    env.set(pipe.env_key(), pipe.endpoint.to_env_string());
}

/// Whether a run plays on the official servers: the game page's switch (or `--set
/// network=official`), or `PEERPARTY_NETWORK` already set to it (a .bat's own).
pub fn official_servers(env: &ChildEnv, game: &store::GameOptions) -> bool {
    game.official_servers || env.get(penv::NETWORK).is_some_and(|v| penv::official_network(&v.to_string_lossy()))
}

/// Resolves Player 1's name for `PEERPARTY_NAME`: `prefs.name` when set, else on Unix
/// the host system user name (`platform::user_name()`) so Windows games running under
/// Proton/Wine inherit the Linux user name (matching the Players UI default) instead of
/// Wine's hardcoded `USERNAME=steamuser`.
fn resolved_default_name(pref: &str, host_user: &str, use_host_fallback: bool) -> Option<String> {
    let trimmed = pref.trim();
    if !trimmed.is_empty() {
        return Some(trimmed.to_string());
    }
    if use_host_fallback {
        let host = host_user.trim();
        if !host.is_empty() {
            return Some(host.to_string());
        }
    }
    None
}

/// The player's settings as the hook reads them, each unless the environment already
/// says (a .bat's own variables, a test's).
fn settings_env(env: &mut ChildEnv, prefs: &Prefs, game: &store::GameOptions) -> Result<(), LaunchError> {
    screen_env(env, game);
    if official_servers(env, game) {
        return official_env(env, prefs, game);
    }
    if let Some(name) = resolved_default_name(&prefs.name, &crate::platform::user_name(), cfg!(unix)) {
        env.set_default(penv::NAME, &name);
    }
    if !prefs.other_name.trim().is_empty() {
        env.set_default(penv::OTHER_NAME, prefs.other_name.trim());
    }
    // How a split-screen session shows its copies: the game's own choice, unless the
    // environment says.
    if !game.compositor.trim().is_empty() {
        env.set_default(penv::COMPOSITOR, game.compositor.trim());
    }
    env.set_default(penv::INVITES, if prefs.auto_accept { "auto" } else { "ask" });
    env.set_default(penv::DRAW, &prefs.draw);
    if !prefs.voice {
        env.set_default(penv::VOICE, "0");
    }
    if !prefs.steam_saves {
        env.set_default(penv::STEAM_SAVES, "0");
    }
    if !game.game_key.is_empty() {
        env.set_default(penv::GAME, &game.game_key);
    }
    // Internet play: the room code, checked here so a typo says so at once.
    let room = prefs.room.trim();
    let room_off = room.is_empty() || room == "0" || room.eq_ignore_ascii_case("off");
    if !room_off && !env.is_set(penv::ROOM) {
        let code = peerparty_core::inet::RoomCode::parse(room).ok_or_else(|| LaunchError::Room(room.to_string()))?;
        env.set(penv::ROOM, code.to_string());
        eprintln!("peerparty: internet play on, room {}", code.fingerprint());
    }
    // Public sessions: anyone online with PeerParty and this game.
    if prefs.public && !env.is_set(penv::PUBLIC) {
        env.set(penv::PUBLIC, "1");
        eprintln!("peerparty: public sessions on (anyone online playing this game through peerparty can see and join your games; IP addresses are never shown)");
    }
    let public_name = prefs.public_name.trim();
    if !public_name.is_empty() {
        env.set_default(penv::PUBLIC_NAME, public_name);
    }
    // The internet switch: off keeps the room and public sessions set up (so the overlay
    // can switch them on mid-game) but starts with them off.
    if !prefs.internet && !env.is_set(penv::INTERNET) && (env.is_set(penv::ROOM) || env.is_set(penv::PUBLIC)) {
        env.set(penv::INTERNET, "0");
        eprintln!("peerparty: internet play switched off: local network only (switch it on in the overlay's Internet page, or Settings)");
    }
    // Voice with public players: off unless turned on (an environment value wins).
    env.set_default(penv::PUBLIC_VOICE, if prefs.public_voice { "1" } else { "0" });
    if !game.skip.is_empty() {
        let mut skip: Vec<String> = penv::parse_list(&env.get(penv::SKIP).unwrap_or_default().to_string_lossy()).into_iter().map(String::from).collect();
        skip.extend(game.skip.iter().cloned());
        env.set(penv::SKIP, skip.join(","));
    }
    for (sdk, _, _) in store::sdk_modes() {
        env.set_default(&penv::mode_env_key(sdk), prefs.mode(game, sdk));
    }
    Ok(())
}

/// `--set screen.<id>=off|on` (`screen.all=...` for every one): split screen's way `id`
/// of fitting the game to its pane, for this run.
pub fn set_screen_method(game: &mut store::GameOptions, id: &str, v: &str) {
    let on = matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes");
    let ids: Vec<&str> = if id == "all" { peerparty_protocol::catalog::SCREEN_METHODS.to_vec() } else { vec![id] };
    for id in ids {
        if !peerparty_protocol::catalog::SCREEN_METHODS.contains(&id) {
            eprintln!("peerparty: unknown setting screen.{id} (one of: all, {})", peerparty_protocol::catalog::SCREEN_METHODS.join(", "));
            continue;
        }
        game.screen_off.retain(|s| !s.eq_ignore_ascii_case(id));
        if !on {
            game.screen_off.push(id.to_string());
        }
    }
}

/// The game's split-screen fitting methods turned off (`PEERPARTY_SCREEN_OFF`), added to
/// any the environment already turns off.
fn screen_env(env: &mut ChildEnv, game: &store::GameOptions) {
    if game.screen_off.is_empty() {
        return;
    }
    let mut off: Vec<String> = penv::parse_list(&env.get(penv::SCREEN_OFF).unwrap_or_default().to_string_lossy()).into_iter().map(String::from).collect();
    for id in &game.screen_off {
        if !off.iter().any(|s| s.eq_ignore_ascii_case(id)) {
            off.push(id.clone());
        }
    }
    eprintln!("peerparty: split screen's ways of fitting the game to its pane turned off: {}", off.join(", "));
    env.set(penv::SCREEN_OFF, off.join(","));
}

/// `settings_env` for Official Servers: the game talks to its own online services
/// untouched. Every networking layer is off and every service set to its official
/// servers (set, not defaulted: the switch is the one control here, over the game's
/// Advanced services and parts and any such variable), with no internet play and no
/// voice. What only this PC needs is kept: names, the overlay, saves, split screen.
/// The hook does the same from `PEERPARTY_NETWORK` alone (hook/src/config/mod.rs).
fn official_env(env: &mut ChildEnv, prefs: &Prefs, game: &store::GameOptions) -> Result<(), LaunchError> {
    env.set(penv::NETWORK, "official");
    eprintln!("peerparty: Official Servers: peerparty's networking is off for this game, which uses its own online servers (split screen, controllers, saves and the overlay still work)");
    if let Some(name) = resolved_default_name(&prefs.name, &crate::platform::user_name(), cfg!(unix)) {
        env.set_default(penv::NAME, &name);
    }
    if !prefs.other_name.trim().is_empty() {
        env.set_default(penv::OTHER_NAME, prefs.other_name.trim());
    }
    if !game.compositor.trim().is_empty() {
        env.set_default(penv::COMPOSITOR, game.compositor.trim());
    }
    env.set_default(penv::DRAW, &prefs.draw);
    if !prefs.steam_saves {
        env.set_default(penv::STEAM_SAVES, "0");
    }
    env.set(penv::INVITES, "ask");
    env.set(penv::VOICE, "0");
    env.set(penv::PUBLIC_VOICE, "0");
    for k in [penv::ROOM, penv::PUBLIC, penv::INTERNET, penv::PUBLIC_NAME] {
        env.remove(k);
    }
    // The game's own parts turned off (the local ones still count), then every
    // networking layer.
    let mut skip: Vec<String> = penv::parse_list(&env.get(penv::SKIP).unwrap_or_default().to_string_lossy()).into_iter().map(String::from).collect();
    for id in game.skip.iter().map(String::as_str).chain(peerparty_protocol::catalog::network_layers().map(|l| l.id)) {
        if !skip.iter().any(|s| s.eq_ignore_ascii_case(id)) {
            skip.push(id.to_string());
        }
    }
    env.set(penv::SKIP, skip.join(","));
    for (sdk, _, _) in store::sdk_modes() {
        env.set(&penv::mode_env_key(sdk), "official");
    }
    Ok(())
}

/// `--set key=value`: one setting for this run (`auto_accept=on`, `overlay=off`,
/// `voice=off`, `steam_saves=off`, `public_voice=off`, `internet=off`,
/// `language=de`, `effects=off`, `mode.photon=official`, ...).
pub fn apply_set(p: &mut Prefs, k: &str, v: &str) {
    let on = matches!(v.to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes" | "auto");
    match k {
        "name" => p.name = v.to_string(),
        "other_name" => p.other_name = v.to_string(),
        "third_name" => p.third_name = v.to_string(),
        "fourth_name" => p.fourth_name = v.to_string(),
        k if k.starts_with("player_name.") || k.starts_with("name.") => {
            let suffix = k.split_once('.').map_or("", |(_, s)| s);
            if let Ok(n) = suffix.parse::<u32>()
                && (1..=peerparty_protocol::saves::MAX_PLAYERS).contains(&n)
            {
                p.set_local_name(n - 1, v.to_string());
            } else {
                eprintln!("peerparty: unknown setting {k}");
            }
        }
        "auto_accept" | "invites" => p.auto_accept = on,
        "overlay" => p.overlay = on,
        "voice" => p.voice = on,
        "steam_saves" => p.steam_saves = on,
        "toasts" => p.toasts = on,
        "draw" => p.draw = v.to_string(),
        "room" => p.room = v.to_string(),
        "public" => p.public = on,
        "public_name" => p.public_name = v.to_string(),
        "public_voice" => p.public_voice = on,
        "internet" => p.internet = on,
        "language" => p.language = v.to_string(),
        "effects" => p.effects = on,
        k if k.starts_with("mode.") => {
            p.modes.insert(k["mode.".len()..].to_string(), v.to_string());
        }
        _ => eprintln!("peerparty: unknown setting {k}"),
    }
}

/// What an exit code usually means: the NTSTATUS of a crash, or a runtime's
/// unhandled-exception code. `None` for an ordinary code the game chose itself.
fn exit_meaning(code: u32) -> Option<&'static str> {
    Some(match code {
        0 => "normal exit",
        0xC000_0005 => "crash: access violation",
        0xC000_0409 => "crash: fail fast / stack buffer overrun (__fastfail)",
        0xC000_0374 => "crash: heap corruption",
        0xC000_00FD => "crash: stack overflow",
        0xC000_001D => "crash: illegal instruction",
        0xC000_0094 => "crash: integer divide by zero",
        0xC000_0135 => "a DLL it needs wasn't found",
        0xC000_0142 => "a DLL failed to initialize",
        0xC000_013A => "stopped with Ctrl+C or its console closed",
        0x4001_0004 => "ended by a debugger or another program",
        0x8000_0003 => "crash: breakpoint",
        0xE043_4352 => "crash: unhandled .NET exception",
        0xE06D_7363 => "crash: unhandled C++ exception",
        _ => return None,
    })
}

/// The line PeerParty logs when the game exits.
pub fn exit_line(code: Option<u32>, ran: Option<std::time::Duration>) -> String {
    let ran = ran.map(|d| format!(" after {:.1} s", d.as_secs_f64())).unwrap_or_default();
    match code {
        None => format!("game exited{ran}; its exit code couldn't be read"),
        Some(c) => {
            let what = exit_meaning(c).map(|m| format!(", {m}")).unwrap_or_default();
            format!("game exited{ran} with exit code {c} ({c:#010X}){what}")
        }
    }
}

/// Says how the game ended (`exit_line`) on the command line and in the hook's log for
/// its process, and hands back that end.
pub fn report_exit(log_dir: &Path, exe: &Path, pid: u32, code: Option<u32>, ran: Option<std::time::Duration>) -> Exited {
    let line = exit_line(code, ran);
    eprintln!("peerparty: {line}");
    log_exit(log_dir, exe, pid, &line);
    Exited(code)
}

/// Appends `line` to the hook's log for that process (`<exe>-<date>-<time>-<pid>.log` in
/// the log folder). If the hook never opened one (the game died before it loaded),
/// a log of that name is started for the line alone.
pub fn log_exit(log_dir: &Path, exe: &Path, pid: u32, line: &str) {
    use std::io::Write;
    let stem = exe.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let [year, month, day, hour, minute, second] = platform::local_time();
    let path = find_log(log_dir, pid).unwrap_or_else(|| log_dir.join(format!("{stem}-{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}-{pid}.log")));
    let clock = format!("{hour:02}:{minute:02}:{second:02}");
    // What PeerParty didn't answer this run (the hook's `gap:` lines), in one place.
    let gaps: Vec<String> = fs::read_to_string(&path)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_once("] gap: ").map(|(_, g)| g.to_string()))
        .collect();
    let line = peerparty_core::redact::log_line(line);
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = write!(f, "[launcher {clock}] {line}\r\n");
        if !gaps.is_empty() {
            let _ = write!(f, "[launcher {clock}] peerparty didn't answer {} kind(s) of call this run:\r\n", gaps.len());
            for g in &gaps {
                let g = peerparty_core::redact::log_line(g);
                let _ = write!(f, "[launcher {clock}]   gap: {g}\r\n");
            }
        }
    }
}

/// The folder the hooks write their logs in, once a launch said (`set_log_dir`).
static LOG_DIR: std::sync::RwLock<Option<PathBuf>> = std::sync::RwLock::new(None);

/// Process-wide launcher/shell log file (`peerparty-shell-<date>-<time>-<pid>.log`),
/// created lazily on first `shell_note()` call so non-game issues (window sizing, GPU
/// shell lifecycle, focus/Game Bar, input routing) always leave a clear diagnostic trail.
static SHELL_LOG: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();

#[cfg(unix)]
mod crash_log {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};

    const MAX_PATH: usize = 512;
    static mut LOG_PATH_BUF: [u8; MAX_PATH] = [0; MAX_PATH];
    static LOG_PATH_READY: AtomicBool = AtomicBool::new(false);

    /// Records the resolved shell log path in a lock-free NUL-terminated buffer so the
    /// async-signal-safe fatal signal handler can append a crash line without allocating.
    pub(super) fn publish_path(path: &Path) {
        let bytes = OsStr::as_bytes(path.as_os_str());
        if bytes.is_empty() || bytes.len() >= MAX_PATH || bytes.contains(&0) {
            return;
        }
        if !LOG_PATH_READY.load(Ordering::Acquire) {
            unsafe {
                let dst = std::ptr::addr_of_mut!(LOG_PATH_BUF) as *mut u8;
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
                *dst.add(bytes.len()) = 0;
            }
            LOG_PATH_READY.store(true, Ordering::Release);
        }
    }

    fn signal_name(sig: libc::c_int) -> &'static [u8] {
        match sig {
            libc::SIGSEGV => b"SIGSEGV",
            libc::SIGBUS => b"SIGBUS",
            libc::SIGABRT => b"SIGABRT",
            libc::SIGILL => b"SIGILL",
            libc::SIGFPE => b"SIGFPE",
            libc::SIGTERM => b"SIGTERM",
            _ => b"SIGNAL",
        }
    }

    fn push_bytes(buf: &mut [u8], len: &mut usize, src: &[u8]) {
        let take = src.len().min(buf.len().saturating_sub(*len));
        buf[*len..*len + take].copy_from_slice(&src[..take]);
        *len += take;
    }

    fn push_u32(buf: &mut [u8], len: &mut usize, mut v: u32) {
        let mut tmp = [0u8; 10];
        let mut n = 0usize;
        if v == 0 {
            tmp[0] = b'0';
            n = 1;
        } else {
            while v > 0 && n < tmp.len() {
                tmp[n] = b'0' + (v % 10) as u8;
                v /= 10;
                n += 1;
            }
        }
        while n > 0 {
            n -= 1;
            if *len < buf.len() {
                buf[*len] = tmp[n];
                *len += 1;
            }
        }
    }

    extern "C" fn handle_fatal_signal(sig: libc::c_int) {
        if LOG_PATH_READY.load(Ordering::Acquire) {
            unsafe {
                let path = std::ptr::addr_of!(LOG_PATH_BUF) as *const libc::c_char;
                let fd = libc::open(path, libc::O_WRONLY | libc::O_CREAT | libc::O_APPEND, 0o644 as libc::c_uint);
                if fd >= 0 {
                    let mut line = [0u8; 128];
                    let mut n = 0usize;
                    push_bytes(&mut line, &mut n, b"[shell] fatal signal ");
                    push_bytes(&mut line, &mut n, signal_name(sig));
                    push_bytes(&mut line, &mut n, b" (");
                    push_u32(&mut line, &mut n, sig.max(0) as u32);
                    push_bytes(&mut line, &mut n, b") pid=");
                    push_u32(&mut line, &mut n, libc::getpid().max(0) as u32);
                    push_bytes(&mut line, &mut n, b"\r\n");
                    let _ = libc::write(fd, line.as_ptr().cast(), n);
                    let _ = libc::close(fd);
                }
            }
        }
        // SA_RESETHAND restored SIG_DFL before entry, so re-raising delivers the exact OS
        // signal and exit status without recursing.
        unsafe { libc::raise(sig) };
    }

    pub(super) fn install_signal_handlers() {
        for sig in [libc::SIGSEGV, libc::SIGBUS, libc::SIGABRT, libc::SIGILL, libc::SIGFPE, libc::SIGTERM] {
            unsafe {
                let mut sa: libc::sigaction = std::mem::zeroed();
                sa.sa_sigaction = handle_fatal_signal as *const () as usize;
                sa.sa_flags = libc::SA_RESETHAND | libc::SA_NODEFER;
                libc::sigemptyset(&mut sa.sa_mask);
                libc::sigaction(sig, &sa, std::ptr::null_mut());
            }
        }
    }
}

/// Installs a process-wide panic hook (and Unix async-signal-safe fatal signal handler) so
/// unexpected crashes in headless/Gaming Mode handoff sessions leave a diagnostic line in
/// `peerparty-shell-*.log` before terminating.
pub fn install_crash_handlers() {
    static INSTALLED: std::sync::Once = std::sync::Once::new();
    INSTALLED.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let thread = std::thread::current();
            let tname = thread.name().unwrap_or("<unnamed>");
            let loc = info
                .location()
                .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
                .unwrap_or_else(|| "<unknown>".into());
            let msg = info
                .payload()
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| info.payload().downcast_ref::<String>().map(String::as_str))
                .unwrap_or("<non-string panic>");
            shell_note(&format!("panic on thread {tname} at {loc}: {msg}"));
            prev(info);
        }));
        #[cfg(unix)]
        crash_log::install_signal_handlers();
    });
}

/// Where the hooks' logs go, for `note`.
pub fn set_log_dir(dir: &Path) {
    if let Ok(mut guard) = LOG_DIR.write() {
        *guard = Some(dir.to_path_buf());
    }
}

/// Appends a timestamped diagnostic line to the launcher/shell log in `%TEMP%\peerparty\logs`
/// (or `PEERPARTY_LOG_DIR`). Skipped during loopback unit tests unless `PEERPARTY_LOG_DIR`
/// is explicitly set.
pub fn shell_note(line: &str) {
    use std::io::Write;
    let path = SHELL_LOG.get_or_init(|| {
        let explicit = env::var_os(penv::LOG_DIR).filter(|v| !v.is_empty()).map(PathBuf::from);
        if explicit.is_none() && peerparty_core::loopback_only() {
            return None;
        }
        let dir = explicit.unwrap_or_else(platform::logs_dir);
        let _ = fs::create_dir_all(&dir);
        let _ = prune_logs(&dir, MAX_KEPT_LOGS);
        let [year, month, day, hour, minute, second] = platform::local_time();
        let pid = std::process::id();
        let p = dir.join(format!("peerparty-shell-{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}-{pid}.log"));
        #[cfg(unix)]
        crash_log::publish_path(&p);
        Some(p)
    });
    let Some(path) = path.as_ref() else { return };
    let [_, _, _, hour, minute, second] = platform::local_time();
    let line = peerparty_core::redact::log_line(line);
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = write!(f, "[shell {hour:02}:{minute:02}:{second:02}] {line}\r\n");
    }
}

/// A line from the launcher (the session's view of a copy: its panes, its frames) into
/// copy `pid`'s hook log, beside the hook's own: one place to read what happened. Left
/// out when that log isn't there yet.
pub fn note(pid: u32, line: &str) {
    use std::io::Write;
    let dir = LOG_DIR.read().ok().and_then(|g| g.clone());
    let Some(path) = dir.and_then(|d| find_log(&d, pid)) else { return };
    let [_, _, _, hour, minute, second] = platform::local_time();
    let line = peerparty_core::redact::log_line(line);
    if let Ok(mut f) = fs::OpenOptions::new().append(true).open(&path) {
        let _ = write!(f, "[launcher {hour:02}:{minute:02}:{second:02}] {line}\r\n");
    }
}

/// The newest log in `dir` written by process `pid` (the hook names its log after the
/// exe and ends it with `-<pid>.log`).
fn find_log(dir: &Path, pid: u32) -> Option<PathBuf> {
    let suffix = format!("-{pid}.log");
    fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(&suffix))
        .max_by_key(|e| e.metadata().and_then(|m| m.modified()).ok())
        .map(|e| e.path())
}

/// Notes the game in `recent.tsv` in PeerParty's folder (`platform::data_dir`: time,
/// exe), the launcher window's Recent list. A test run (`PEERPARTY_LOOPBACK=1`) isn't
/// noted.
///
/// Copies start at the same moment (two players on this PC, the tests), so the line is
/// appended in one write and the file is only ever replaced whole (a new file renamed
/// over it), never emptied and refilled: a launch that read it mid-rewrite used to write
/// back only its own line, and the rest of the list was gone.
pub fn remember(exe: &Path) {
    if peerparty_core::loopback_only() {
        return;
    }
    let dir = platform::data_dir();
    let _ = fs::create_dir_all(&dir);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    note_recent(&dir.join("recent.tsv"), &format!("{now}\t{}", exe.display()), RECENT_KEEP);
}

/// How many launches recent.tsv keeps (trimmed back to that once it has twice as many).
const RECENT_KEEP: usize = 200;

/// Appends `line` to `file` in one write, then, once the file has `2 * keep` lines, cuts
/// it to its last `keep` through a new file renamed over it: a reader sees the old file
/// or the new one, whole.
fn note_recent(file: &Path, line: &str, keep: usize) {
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(file) {
        use std::io::Write;
        let _ = f.write_all(format!("{line}\n").as_bytes());
    }
    let Ok(text) = fs::read_to_string(file) else { return };
    let lines: Vec<&str> = text.lines().filter(|l| !l.is_empty()).collect();
    if lines.len() < keep * 2 {
        return;
    }
    let tmp = file.with_extension(format!("tsv.{}.tmp", std::process::id()));
    if fs::write(&tmp, lines[lines.len() - keep..].join("\n") + "\n").is_err() || fs::rename(&tmp, file).is_err() {
        let _ = fs::remove_file(&tmp);
    }
}

/// `s` in quotes as the C runtime reads them back: a `"` inside is `\"`, and the
/// backslashes before a quote (the closing one too) are doubled.
pub fn crt_quote(s: &str) -> String {
    let mut out = String::from("\"");
    let mut backslashes = 0;
    for c in s.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                out.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            }
            _ => {
                out.extend(std::iter::repeat_n('\\', backslashes));
                out.push(c);
                backslashes = 0;
            }
        }
    }
    out.extend(std::iter::repeat_n('\\', backslashes * 2));
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Launches at the same moment each keep their line and the ones before them (a
    /// rewrite used to drop the list when another launch read it half written), and the
    /// file is trimmed to its newest lines.
    #[test]
    fn recent_launches_at_once_all_stay() {
        let dir = env::temp_dir().join(format!("peerparty-recent-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("recent.tsv");
        fs::write(&file, "1\tC:\\older.exe\n").unwrap();
        std::thread::scope(|s| {
            for t in 0..8 {
                let file = &file;
                s.spawn(move || {
                    for i in 0..20 {
                        note_recent(file, &format!("2\tC:\\game-{t}-{i}.exe"), 1000);
                    }
                });
            }
        });
        let text = fs::read_to_string(&file).unwrap();
        assert_eq!(text.lines().count(), 161, "every launch noted, none lost");
        assert!(text.starts_with("1\tC:\\older.exe\n"), "the earlier launches are still there");
        note_recent(&file, "3\tC:\\newest.exe", 80);
        let text = fs::read_to_string(&file).unwrap();
        assert_eq!(text.lines().count(), 80);
        assert!(text.ends_with("3\tC:\\newest.exe\n"));
        let _ = fs::remove_dir_all(&dir);
    }

    /// `--set internet=off|on` flips the internet switch for one run; it's on by default.
    #[test]
    fn set_switches_internet_play() {
        let mut p = Prefs::default();
        assert!(p.internet);
        apply_set(&mut p, "internet", "off");
        assert!(!p.internet);
        apply_set(&mut p, "internet", "on");
        assert!(p.internet);
        // Saved settings without the field read as on.
        let old: Prefs = serde_json::from_str(r#"{"room": "x"}"#).unwrap();
        assert!(old.internet);
    }

    #[test]
    fn exit_lines_name_crashes() {
        let ran = Some(std::time::Duration::from_millis(12_340));
        assert_eq!(exit_line(Some(0), ran), "game exited after 12.3 s with exit code 0 (0x00000000), normal exit");
        assert_eq!(
            exit_line(Some(0xC000_0005), None),
            "game exited with exit code 3221225477 (0xC0000005), crash: access violation"
        );
        assert_eq!(exit_line(Some(7), None), "game exited with exit code 7 (0x00000007)");
        assert!(exit_line(None, None).contains("couldn't be read"));
    }

    #[test]
    fn exit_goes_into_the_hooks_log_for_that_process() {
        let dir = env::temp_dir().join(format!("peerparty-exitlog-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let hook_log = dir.join("game-20261031-101010-4242.log");
        fs::write(&hook_log, "[   0.001 t1    ] peerparty hook loaded\r\n").unwrap();
        fs::write(dir.join("game-20261031-101010-14242.log"), "").unwrap();
        let game = Path::new("Games").join("game.exe");
        log_exit(&dir, &game, 4242, "game exited with exit code 0");
        let text = fs::read_to_string(&hook_log).unwrap();
        assert!(text.contains("hook loaded"), "{text}");
        assert!(text.contains("] game exited with exit code 0\r\n"), "{text}");
        assert_eq!(fs::read_to_string(dir.join("game-20261031-101010-14242.log")).unwrap(), "");
        // No hook log for that process: one is started for the line.
        log_exit(&dir, &game, 99, "game exited with exit code 1");
        let started = find_log(&dir, 99).unwrap();
        assert!(started.file_name().unwrap().to_string_lossy().starts_with("game-"));
        let _ = fs::remove_dir_all(&dir);
    }

    /// Each reason reads back in the window as it did when the reasons were noted in a
    /// global: the same English line, the same `peerparty-why:` line.
    #[test]
    fn reasons_keep_their_lines() {
        let gone = std::io::Error::from(std::io::ErrorKind::NotFound);
        let e = LaunchError::missing(Path::new(r"C:\x.exe"), &gone);
        assert_eq!(e.to_string(), format!(r"C:\x.exe: {gone}"));
        assert_eq!(e.why(), Some(("missing", r"C:\x.exe".to_string())));
        let elevated = std::io::Error::from_raw_os_error(740);
        assert!(matches!(LaunchError::os("CreateProcess failed".into(), &elevated), LaunchError::Elevation(_)));
        let denied = std::io::Error::from_raw_os_error(5);
        let e = LaunchError::os(format!("CreateProcess failed: {denied}"), &denied);
        assert_eq!(e.why(), Some(("os", denied.to_string())));
        assert_eq!(LaunchError::Room("PP1-x".into()).to_string(), r#""PP1-x" isn't a room code (peerparty --new-room makes one)"#);
        assert_eq!(LaunchError::Machine(0xaa64).to_string(), "unsupported machine type 0xaa64");
        assert_eq!(LaunchError::from("no -p").why(), None);
        assert_eq!(Exited(Some(0xC000_0135)).why(), Some(("exit_dll", "0xC0000135".to_string())));
        assert_eq!(Exited(Some(1)).why(), Some(("exit", "0x00000001".to_string())));
        assert_eq!((Exited(Some(0)).why(), Exited(None).why(), Exited(None).code()), (None, None, 1));
        assert_eq!(why_line("os", "two\tparts\r\n"), "peerparty-why: os\ttwo parts  ");
    }

    /// The game's environment: values already there win over the settings', removals
    /// take a variable away, and on Windows a name matches in any case.
    #[test]
    fn the_childs_environment_is_its_own() {
        let mut e = ChildEnv::default();
        // PATH is always set where tests run: a default doesn't replace it.
        let path = env::var_os("PATH").unwrap();
        e.set_default("PATH", "nope");
        assert_eq!(e.get("PATH"), Some(path.clone()));
        e.set("PEERPARTY_TEST_CHILD_ENV", "1");
        e.set_default("PEERPARTY_TEST_CHILD_ENV", "2");
        assert_eq!(e.get("PEERPARTY_TEST_CHILD_ENV"), Some("1".into()));
        assert!(env::var_os("PEERPARTY_TEST_CHILD_ENV").is_none(), "this process's own environment is untouched");
        e.remove("PATH");
        assert!(!e.is_set("PATH"));
        let vars = e.vars();
        assert!(vars.iter().any(|(k, v)| k == "PEERPARTY_TEST_CHILD_ENV" && v == "1"));
        assert!(!vars.iter().any(|(k, _)| k.eq_ignore_ascii_case("PATH")));
        if cfg!(windows) {
            assert_eq!(e.get("peerparty_test_child_env"), Some("1".into()));
        }
        #[cfg(windows)]
        {
            let block = e.block();
            assert_eq!(&block[block.len() - 2..], [0, 0]);
            let text = String::from_utf16_lossy(&block);
            assert!(text.contains("PEERPARTY_TEST_CHILD_ENV=1\0"));
        }
    }

    /// `--set screen.<id>=off` and the game page's switches reach the hook as
    /// `PEERPARTY_SCREEN_OFF`, on top of the environment's own, with Official Servers too.
    #[test]
    fn screen_methods_turned_off_reach_the_hook() {
        let mut game = store::GameOptions::default();
        set_screen_method(&mut game, "guess", "off");
        set_screen_method(&mut game, "frame_fit", "0");
        set_screen_method(&mut game, "nonsense", "off");
        assert_eq!(game.screen_off, vec!["guess".to_string(), "frame_fit".to_string()]);
        set_screen_method(&mut game, "guess", "on");
        assert_eq!(game.screen_off, vec!["frame_fit".to_string()]);
        let get = |e: &ChildEnv| e.get(penv::SCREEN_OFF).map(|v| v.to_string_lossy().into_owned());
        let mut e = ChildEnv::default();
        e.set(penv::SCREEN_OFF, "dpi");
        settings_env(&mut e, &Prefs::default(), &game).unwrap();
        assert_eq!(get(&e).as_deref(), Some("dpi,frame_fit"));
        game.official_servers = true;
        let mut e = ChildEnv::default();
        settings_env(&mut e, &Prefs::default(), &game).unwrap();
        assert_eq!(get(&e).as_deref(), Some("frame_fit"));
        set_screen_method(&mut game, "all", "off");
        assert_eq!(game.screen_off.len(), peerparty_protocol::catalog::SCREEN_METHODS.len());
        let mut none = store::GameOptions::default();
        none.screen_off.clear();
        let mut e = ChildEnv::default();
        settings_env(&mut e, &Prefs::default(), &none).unwrap();
        assert!(!e.is_set(penv::SCREEN_OFF));
    }

    /// Official Servers: every networking layer off and every service official, whatever
    /// the game's Advanced says, no internet play or voice, the game's own local parts
    /// still off; PeerParty Network leaves the game's Advanced as it is.
    #[test]
    fn official_servers_turn_peerpartys_networking_off() {
        let prefs = Prefs { room: "not a room code".into(), public: true, voice: true, public_voice: true, ..Prefs::default() };
        let mut game = store::GameOptions { skip: vec!["present".into()], ..Default::default() };
        game.modes.insert("photon".into(), "lan".into());
        game.official_servers = true;
        let mut e = ChildEnv::default();
        settings_env(&mut e, &prefs, &game).expect("a bad room code doesn't matter with Official Servers");
        let get = |e: &ChildEnv, k: &str| e.get(k).map(|v| v.to_string_lossy().into_owned());
        assert_eq!(get(&e, penv::NETWORK).as_deref(), Some("official"));
        let skip = get(&e, penv::SKIP).unwrap_or_default();
        for id in ["present", "steam", "eos", "photon", "ipfwd", "dns", "invite", "curl", "swap", "steamown", "xboxlive"] {
            assert!(penv::list_contains_ci(&skip, id), "{id} in {skip}");
        }
        assert!(!penv::list_contains_ci(&skip, "padblock"), "a local part stays on");
        for (sdk, _, _) in store::sdk_modes() {
            assert_eq!(get(&e, &penv::mode_env_key(sdk)).as_deref(), Some("official"), "{sdk}");
        }
        assert_eq!(get(&e, penv::VOICE).as_deref(), Some("0"));
        assert!(!e.is_set(penv::ROOM) && !e.is_set(penv::PUBLIC));
        // PeerParty Network: the game's own choices.
        game.official_servers = false;
        let prefs = Prefs { voice: true, ..Prefs::default() };
        let mut e = ChildEnv::default();
        settings_env(&mut e, &prefs, &game).unwrap();
        assert!(!official_servers(&e, &game));
        assert_eq!(get(&e, &penv::mode_env_key("photon")).as_deref(), Some("lan"));
        assert_eq!(get(&e, penv::SKIP).as_deref(), Some("present"));
        // A .bat's own PEERPARTY_NETWORK=official counts too.
        let mut e = ChildEnv::default();
        e.set(penv::NETWORK, "Official");
        assert!(official_servers(&e, &game));
    }

    #[test]
    fn default_player_name_falls_back_to_host_user_on_unix() {
        assert_eq!(resolved_default_name("Alice", "deck", true).as_deref(), Some("Alice"));
        assert_eq!(resolved_default_name("  Alice  ", "deck", false).as_deref(), Some("Alice"));
        assert_eq!(resolved_default_name("", "deck", true).as_deref(), Some("deck"));
        assert_eq!(resolved_default_name("   ", "deck", true).as_deref(), Some("deck"));
        assert_eq!(resolved_default_name("", "", true), None);
        assert_eq!(resolved_default_name("", "deck", false), None);

        // Explicit PEERPARTY_NAME in the environment still takes precedence via set_default.
        let mut e = ChildEnv::default();
        e.set(penv::NAME, "CustomEnv");
        settings_env(&mut e, &Prefs::default(), &store::GameOptions::default()).unwrap();
        assert_eq!(e.get(penv::NAME).map(|v| v.to_string_lossy().into_owned()).as_deref(), Some("CustomEnv"));
    }

    #[test]
    fn split_screen_layouts_by_name() {
        assert_eq!(SplitScreen::layout_named("Vertical"), Some(LayoutPreset::Vertical));
        assert_eq!(SplitScreen::layout_named("top2"), Some(LayoutPreset::TopTwo));
        assert_eq!(SplitScreen::layout_named("1+2"), Some(LayoutPreset::BottomTwo));
        assert_eq!(SplitScreen::layout_named("grid"), Some(LayoutPreset::Grid2x2));
        assert_eq!(SplitScreen::layout_named("diagonal"), None);
        assert_eq!(SplitScreen::default(), SplitScreen { instances: 2, layout: LayoutPreset::Horizontal, inputs: Vec::new(), no_kbm: false, names: Vec::new(), monitor: None, stagger: StaggerMode::Smart, no_sync: false, render_scale: 100, no_upscale: false, fps: FpsCap::Display, no_vram_budget: false, no_cpu_balance: false, audio_per_display: false, audio_outputs: Vec::new() });
        assert_eq!(FpsCap::parse("0"), Some(FpsCap::Display));
        assert_eq!(FpsCap::parse("1/2"), Some(FpsCap::Divisor(2)));
        assert_eq!(FpsCap::parse("half"), Some(FpsCap::Divisor(2)));
        assert_eq!(FpsCap::parse("1/3"), Some(FpsCap::Divisor(3)));
        assert_eq!(FpsCap::parse("third"), Some(FpsCap::Divisor(3)));
        assert_eq!(FpsCap::parse("60"), Some(FpsCap::Fixed(60)));
        assert_eq!(FpsCap::parse("1/4"), None);
        assert_eq!((FpsCap::Display.sync_divisor(), FpsCap::Divisor(2).sync_divisor(), FpsCap::Divisor(3).sync_divisor(), FpsCap::Fixed(60).sync_divisor()), (1, 2, 3, 1));
        assert_eq!(serde_json::to_string(&FpsCap::Display).unwrap(), "0");
        assert_eq!(serde_json::to_string(&FpsCap::Fixed(60)).unwrap(), "60");
        assert_eq!(serde_json::to_string(&FpsCap::Divisor(2)).unwrap(), "\"1/2\"");
        assert_eq!(serde_json::to_string(&FpsCap::Divisor(3)).unwrap(), "\"1/3\"");
        assert_eq!(serde_json::from_str::<FpsCap>("0").unwrap(), FpsCap::Display);
        assert_eq!(serde_json::from_str::<FpsCap>("60").unwrap(), FpsCap::Fixed(60));
        assert_eq!(serde_json::from_str::<FpsCap>("\"1/2\"").unwrap(), FpsCap::Divisor(2));
        assert_eq!(serde_json::from_str::<FpsCap>("\"1/3\"").unwrap(), FpsCap::Divisor(3));
    }

    #[test]
    fn prune_logs_keeps_newest_and_leaves_other_files_alone() {
        let dir = env::temp_dir().join(format!("peerparty-prune-logs-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("subdir")).unwrap();
        // Write 5 log files with ascending names (and timestamps/tie-break order) plus a non-log file.
        for i in 1..=5 {
            fs::write(dir.join(format!("game-2026010{i}-000000-{i}.log")), b"log").unwrap();
        }
        fs::write(dir.join("keep.txt"), b"note").unwrap();
        assert_eq!(prune_logs(&dir, 10), 0, "under cap removes nothing");
        assert_eq!(prune_logs(&dir, 2), 3, "removes 3 oldest .log files");
        let mut remaining: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        remaining.sort();
        assert_eq!(remaining, vec!["game-20260104-000000-4.log", "game-20260105-000000-5.log", "keep.txt", "subdir"]);
        let _ = fs::remove_dir_all(&dir);
    }

    /// A start that fails leaves its reason in the log folder, where a start from the
    /// launcher window can be looked into later.
    #[cfg(windows)]
    #[test]
    fn a_failed_start_is_logged() {
        let dir = env::temp_dir().join(format!("peerparty-failed-start-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let e = log_failure(&dir, Path::new(r"C:\Games\Made Up\Made Up.exe"), LaunchError::Inject("SuspendThread failed".into()));
        assert!(matches!(e, LaunchError::Inject(_)), "the error is handed back as it was");
        let logs: Vec<PathBuf> = fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).collect();
        assert_eq!(logs.len(), 1);
        let name = logs[0].file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with("Made Up-") && name.ends_with("-launcher.log"), "{name}");
        let text = fs::read_to_string(&logs[0]).unwrap();
        assert!(text.contains("didn't start: SuspendThread failed [inject]"), "{text}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn launcher_logs_redact_usernames_in_paths() {
        let dir = env::temp_dir().join(format!("peerparty-redact-log-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let exe = if cfg!(windows) { Path::new(r"C:\Users\Robin\Games\MadeUp.exe") } else { Path::new("/home/robin/Games/MadeUp.exe") };
        let _ = log_failure(&dir, exe, LaunchError::Inject(r"missing C:\Users\Robin\AppData\Local\peerparty\hook.dll".into()));
        let failure_log = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .find(|p| p.to_string_lossy().ends_with("-launcher.log"))
            .unwrap();
        let text = fs::read_to_string(&failure_log).unwrap();
        assert!(!text.contains("Robin") && !text.contains("robin"), "username leaked in launcher failure log: {text}");
        if cfg!(windows) {
            assert!(text.contains(r"C:\Users\<user>\Games\MadeUp.exe"), "{text}");
        } else {
            assert!(text.contains("/home/<user>/Games/MadeUp.exe"), "{text}");
        }
        assert!(text.contains(r"C:\Users\<user>\AppData\Local\peerparty\hook.dll"), "{text}");

        log_exit(&dir, exe, 7777, r"C:\Users\Robin\starter.exe ended; game went on in /home/alex/game");
        let exit_log = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .find(|p| p.to_string_lossy().ends_with("-7777.log"))
            .unwrap();
        let exit_text = fs::read_to_string(&exit_log).unwrap();
        assert!(!exit_text.contains("Robin") && !exit_text.contains("alex"), "username leaked in exit log: {exit_text}");
        assert!(exit_text.contains(r"C:\Users\<user>\starter.exe"), "{exit_text}");
        assert!(exit_text.contains("/home/<user>/game"), "{exit_text}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn split_screen_inputs_by_name() {
        assert_eq!(SplitScreen::inputs_named("kbm,PAD,auto"), Some(vec![SlotInput::KeyboardMouse, SlotInput::Controller, SlotInput::Auto]));
        assert_eq!(SplitScreen::inputs_named("kbm,wheel"), None);
        let max_pads = vec!["pad"; SplitScreen::MAX_INSTANCES as usize].join(",");
        assert_eq!(SplitScreen::inputs_named(&max_pads).map(|v| v.len()), Some(SplitScreen::MAX_INSTANCES as usize));
        let too_many = vec!["pad"; SplitScreen::MAX_INSTANCES as usize + 1].join(",");
        assert_eq!(SplitScreen::inputs_named(&too_many), None, "more than a session has");
        let split = SplitScreen { inputs: vec![SlotInput::KeyboardMouse], ..SplitScreen::default() };
        assert_eq!((split.input(0), split.input(1)), (SlotInput::KeyboardMouse, SlotInput::Auto));
        assert_eq!(SlotInput::KeyboardMouse.assignment(0), InputAssignment::KeyboardMouse { device_id: ANY_KEYBOARD });
        assert_eq!(SlotInput::Auto.assignment(2), InputAssignment::Controller { index: 2 });
    }

    /// Players 3..N take their names from Settings unless `--names` gave them one;
    /// players 1 and 2 never do (theirs come through the environment).
    #[test]
    fn players_three_and_four_get_their_saved_names() {
        let mut prefs = Prefs { third_name: " Robin ".into(), fourth_name: "Kim".into(), ..Prefs::default() };
        prefs.set_local_name(4, "Sam".into());
        prefs.set_local_name(7, "Alex".into());
        let mut split = SplitScreen { instances: 8, names: vec!["".into(), "".into(), "".into(), "Lee".into()], ..SplitScreen::default() };
        split.fill_names(&prefs);
        assert_eq!(
            (split.name(0), split.name(1), split.name(2), split.name(3), split.name(4), split.name(7)),
            (None, None, Some("Robin".into()), Some("Lee".into()), Some("Sam".into()), Some("Alex".into()))
        );
        let mut three = SplitScreen { instances: 3, ..SplitScreen::default() };
        three.fill_names(&prefs);
        assert_eq!(three.names, ["", "", "Robin"], "no fourth player, no fourth name");
        let mut two = SplitScreen::default();
        two.fill_names(&prefs);
        assert!(two.names.is_empty());
    }
}
