//! Launch configuration types, error definitions, child environment builder, and input bindings.

use std::collections::BTreeMap;
use std::env;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::path::{Path, PathBuf};

use peerparty_protocol::session::{ANY_KEYBOARD, InputAssignment, LayoutPreset};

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
            _ => s
                .parse::<u16>()
                .ok()
                .filter(|n| (15..=240).contains(n))
                .map(FpsCap::Fixed),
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
    Pinned(crate::DevicePin),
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
    /// Top-level input mode for the instance.
    pub mode: InstanceInputMode,
    /// Keyboard routing policy for the instance.
    pub keyboard: KbmDeviceBinding,
    /// Mouse routing policy for the instance.
    pub mouse: KbmDeviceBinding,
    /// Ordered controller port bindings (`port 0` = P1 in-game).
    pub pads: Vec<PadPortBinding>,
}

impl Default for InstanceInputs {
    fn default() -> Self {
        Self::auto()
    }
}

impl InstanceInputs {
    /// Returns the default auto profile (1 dynamic pad seat + shared KB/M while focused).
    pub fn auto() -> Self {
        InstanceInputs {
            mode: InstanceInputMode::Auto,
            keyboard: KbmDeviceBinding::Shared,
            mouse: KbmDeviceBinding::Shared,
            pads: vec![PadPortBinding::Auto],
        }
    }

    /// Returns `true` if this profile equals the default [`Self::auto`] profile.
    pub fn is_auto(&self) -> bool {
        self.mode == InstanceInputMode::Auto
            && self.keyboard == KbmDeviceBinding::Shared
            && self.mouse == KbmDeviceBinding::Shared
            && self.pads.as_slice() == [PadPortBinding::Auto]
    }

    /// Returns a custom profile using shared keyboard and mouse with no controller ports.
    pub fn kbm() -> Self {
        InstanceInputs {
            mode: InstanceInputMode::Custom,
            keyboard: KbmDeviceBinding::Shared,
            mouse: KbmDeviceBinding::Shared,
            pads: Vec::new(),
        }
    }

    /// Returns a custom profile with one explicit controller port and shared KB/M fallback.
    pub fn controller() -> Self {
        InstanceInputs {
            mode: InstanceInputMode::Custom,
            keyboard: KbmDeviceBinding::Shared,
            mouse: KbmDeviceBinding::Shared,
            pads: vec![PadPortBinding::AnyPad],
        }
    }

    /// Returns a custom profile pinned to a single physical controller `pin`.
    pub fn device(pin: crate::DevicePin) -> Self {
        InstanceInputs {
            mode: InstanceInputMode::Custom,
            keyboard: KbmDeviceBinding::Shared,
            mouse: KbmDeviceBinding::Shared,
            pads: vec![PadPortBinding::Pinned(pin)],
        }
    }

    /// Returns a watch-only profile that blocks all keyboard, mouse, and controller input.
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
        matches!(self.keyboard, KbmDeviceBinding::Pinned(_))
            || matches!(self.mouse, KbmDeviceBinding::Pinned(_))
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
        for p in self
            .pads
            .iter()
            .take(peerparty_protocol::input_shm::MAX_PADS_PER_INSTANCE)
        {
            match *p {
                PadPortBinding::Auto => parts.push("auto".into()),
                PadPortBinding::AnyPad => parts.push("pad".into()),
                PadPortBinding::Pinned(pin) => parts.push(pin.to_token()),
            }
        }
        if parts.is_empty() {
            "nokbm".into()
        } else {
            parts.join("+")
        }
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
            if let Some(pin) = crate::DevicePin::parse(trimmed) {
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
                    let pin = crate::DevicePin::parse(p)?;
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
            (
                kb.unwrap_or(KbmDeviceBinding::None),
                ms.unwrap_or(KbmDeviceBinding::None),
            )
        } else {
            (
                kb.unwrap_or(KbmDeviceBinding::Shared),
                ms.unwrap_or(KbmDeviceBinding::Shared),
            )
        };
        let mode = if keyboard == KbmDeviceBinding::None
            && mouse == KbmDeviceBinding::None
            && pads.is_empty()
            && !saw_nokbm
        {
            InstanceInputMode::WatchOnly
        } else if keyboard == KbmDeviceBinding::Shared
            && mouse == KbmDeviceBinding::Shared
            && pads.as_slice() == [PadPortBinding::Auto]
        {
            InstanceInputMode::Auto
        } else {
            InstanceInputMode::Custom
        };
        Some(InstanceInputs {
            mode,
            keyboard,
            mouse,
            pads,
        })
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
    Device(crate::DevicePin),
    /// Composable multi-device profile: independent keyboard/mouse bindings (including
    /// split KB & mouse), 0..=8 controller ports per instance, or watch-only (`none`).
    Custom(Box<InstanceInputs>),
}

impl SlotInput {
    /// Parses a `--inputs` token into a [`SlotInput`].
    pub fn named(name: &str) -> Option<SlotInput> {
        InstanceInputs::parse(name).map(InstanceInputs::into_slot_input)
    }

    /// Formats this input binding as a canonical `--inputs` CLI token.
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
            SlotInput::KeyboardMouse => InputAssignment::KeyboardMouse {
                device_id: ANY_KEYBOARD,
            },
            SlotInput::Custom(p)
                if p.mode == InstanceInputMode::WatchOnly
                    || (p.pads.is_empty()
                        && p.keyboard == KbmDeviceBinding::None
                        && p.mouse == KbmDeviceBinding::None) =>
            {
                InputAssignment::None
            }
            SlotInput::Custom(p) if p.pads.is_empty() => InputAssignment::KeyboardMouse {
                device_id: match p.keyboard {
                    KbmDeviceBinding::Pinned(k) => k,
                    _ => ANY_KEYBOARD,
                },
            },
            SlotInput::Auto
            | SlotInput::Controller
            | SlotInput::Device(_)
            | SlotInput::Custom(_) => InputAssignment::Controller { index: slot },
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
