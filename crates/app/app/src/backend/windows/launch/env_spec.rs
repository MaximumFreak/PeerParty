//! Launch target resolution, player identity/slot helpers, and pane spec construction.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use peerparty_protocol::env as penv;
use peerparty_protocol::session::{InstanceId, InstanceSpec};
use peerparty_rt::launch_types::{InstanceInputMode, InstanceInputs, PadPortBinding};

use super::inject::strip_verbatim;
use crate::backend::windows::{packaged, wrapper};
use crate::launch::{self, ChildEnv, LaunchError, SplitScreen};

/// The game the command line names, worked out before anything starts.
pub struct Target {
    /// What the player chose (a .bat stays the game's name in Settings and Recent).
    pub listed: PathBuf,
    /// The program that is the game: a .bat's own program, a packaged game's exe.
    pub exe: PathBuf,
    pub(super) args: Vec<OsString>,
    /// Where a .bat starts its program.
    pub(super) cwd: Option<PathBuf>,
    /// A Microsoft Store (GDK) game's package.
    pub(super) pkg: Option<packaged::Package>,
}

impl Target {
    /// A packaged game follows its own package's programs, not a folder of them.
    pub fn packaged(&self) -> bool {
        self.pkg.is_some()
    }
}

/// The game `first` (with its `args`): its full path, and for a .bat or .cmd the program
/// it runs (wrapper.rs, whose variables go into `env` for the game).
pub fn resolve(
    first: PathBuf,
    args: Vec<OsString>,
    env: &mut ChildEnv,
) -> Result<Target, LaunchError> {
    let exe = fs::canonicalize(&first).map_err(|e| LaunchError::missing(&first, &e))?;
    let exe = strip_verbatim(&exe);
    let listed = exe.clone();
    // A .bat or .cmd: the program it runs is the game (wrapper.rs).
    let (exe, args, cwd) = if wrapper::is_script(&exe) {
        let w = wrapper::read(&exe, &args).map_err(|e| LaunchError::Other(e.to_string()))?;
        let real = fs::canonicalize(&w.exe).map_err(|e| LaunchError::missing(&w.exe, &e))?;
        launch::shell_note(&format!(
            "{} runs {}: starting that",
            exe.display(),
            w.exe.display()
        ));
        for (k, v) in &w.vars {
            env.set(k, v);
        }
        (strip_verbatim(&real), w.args, w.cwd)
    } else {
        (exe, args, None)
    };
    // A packaged game's program can only be run, not read (its files allow execute but not
    // read data), and `--attach` works out its bitness from the running process.
    let pkg = packaged::find(&exe);
    if is_fake_epic_launcher_stub(&exe) {
        env.set_default(penv::FOLLOW, "1");
    }
    Ok(Target {
        listed,
        exe,
        args,
        cwd,
        pkg,
    })
}

/// Whether `exe` is Legendary/Heroic's fake `EpicGamesLauncher.exe` stub, which lives
/// outside the game folder and spawns the real game executable as a child process.
pub(super) fn is_fake_epic_launcher_stub(exe: &Path) -> bool {
    exe.file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case("EpicGamesLauncher.exe"))
}

/// Whether `PEERPARTY_FOLLOW` is enabled in the child environment (matching `hook_rt`).
pub(super) fn follow_all_env(env: &ChildEnv) -> bool {
    env.get(penv::FOLLOW)
        .and_then(|v| penv::parse_bool(&v.to_string_lossy()))
        .unwrap_or(false)
}

/// Parses `PEERPARTY_INSTANCE` from `env`, if present and valid.
pub(super) fn instance_spec_from_env(env: &ChildEnv) -> Option<InstanceSpec> {
    let raw = env.get(penv::INSTANCE)?;
    let json = peerparty_protocol::json::Json::parse(&raw.to_string_lossy())?;
    InstanceSpec::from_json(&json)
}

/// Resolves the 0-based player slot from `PEERPARTY_PLAYER_SLOT` (falling back to
/// `PEERPARTY_INSTANCE.slot`, else `0`).
pub(super) fn resolve_player_slot(env: &ChildEnv) -> u32 {
    env.get(penv::PLAYER_SLOT)
        .and_then(|v| v.to_string_lossy().trim().parse::<u32>().ok())
        .or_else(|| instance_spec_from_env(env).map(|s| s.slot))
        .unwrap_or(0)
}

/// Resolves the effective display name for `slot` (0-based) for per-copy argument
/// placeholders (`%PEERPARTY_NAME%`), matching PeerParty's split-screen and single-player
/// naming order (`--names` / Settings `identity_override`, `PEERPARTY_NAME`,
/// `PEERPARTY_OTHER_NAME`).
pub(super) fn resolve_player_name(
    env: &ChildEnv,
    split: Option<&SplitScreen>,
    slot: u32,
) -> String {
    if let Some(name) = split.and_then(|s| s.name(slot)) {
        return name;
    }
    if let Some(name) = instance_spec_from_env(env)
        .and_then(|s| s.identity_override)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        return name;
    }
    let env_name = |key: &str| {
        env.get(key)
            .map(|v| v.to_string_lossy().trim().to_string())
            .filter(|v| !v.is_empty())
    };
    let p1 = env_name(penv::NAME)
        .or_else(|| {
            let u = crate::platform::user_name();
            let t = u.trim();
            (!t.is_empty()).then(|| t.to_string())
        })
        .unwrap_or_else(|| "Player 1".to_string());
    match slot {
        0 => p1,
        1 => env_name(penv::OTHER_NAME).unwrap_or_else(|| format!("{p1} (2)")),
        _ => format!("{p1} ({})", slot + 1),
    }
}

/// `--attach`: run by Windows for a packaged (Microsoft Store) game (packaged.rs).
pub fn attach(rest: &[String]) -> Result<u32, LaunchError> {
    packaged::attach(rest).map_err(|e| LaunchError::Other(e.to_string()))
}

/// A split-screen copy's own Unity log, for a Unity game (`<exe>_Data` beside it) whose
/// arguments don't name one: every copy of a game writes the same `Player.log` under
/// LocalLow otherwise, their lines mixed mid-word, and nothing says which copy wrote an
/// error. It goes beside PeerParty's logs: `<game>-<start>-player<N>.unity.log`.
#[cfg(test)]
pub(super) fn unity_log_for(
    exe: &Path,
    args: &[OsString],
    log_dir: &Path,
    stamp: &str,
    player: u32,
    copies: u32,
) -> Option<PathBuf> {
    // A copy alone keeps the log the game is known to write.
    if copies < 2 {
        return None;
    }
    let os_stem = exe.file_stem()?;
    let stem = os_stem.to_string_lossy();
    if !exe.parent()?.join(format!("{stem}_Data")).is_dir() {
        return None;
    }
    if args.iter().any(|a| {
        a.to_string_lossy()
            .trim_start_matches('-')
            .eq_ignore_ascii_case("logFile")
    }) {
        return None;
    }
    Some(log_dir.join(format!("{stem}-{stamp}-player{player}.unity.log")))
}

/// The controller ports of a copy alone: every XInput seat.
const SOLO_PAD_PORTS: usize = 4;

/// A copy alone needs no device assignment: unless `--inputs` says otherwise it gets the
/// keyboard and mouse and every controller, as a game started without a session does.
pub(super) fn solo_inputs(split: &SplitScreen, count: u32) -> SplitScreen {
    let mut split = split.clone();
    if count == 1 && split.inputs.is_empty() {
        let mut profile = InstanceInputs::auto();
        profile.mode = InstanceInputMode::Custom;
        profile.pads = vec![PadPortBinding::Auto; SOLO_PAD_PORTS];
        split.inputs = vec![profile.into_slot_input()];
    }
    split
}

/// The spec of the copy in pane `slot`, before its pane is placed: which player it is (its
/// saves, name and identity) and what that pane's controls are. A copy alone may be
/// another player than the first (`--player`, "play as"): the launch then said so in
/// `PEERPARTY_PLAYER_SLOT`, with the name in `PEERPARTY_INSTANCE`.
pub(crate) fn copy_spec(
    env: &ChildEnv,
    split: &SplitScreen,
    slot: u32,
    count: u32,
    dwm: bool,
) -> InstanceSpec {
    let chosen = env
        .get(penv::PLAYER_SLOT)
        .filter(|_| count == 1)
        .and_then(|v| v.to_string_lossy().trim().parse::<u32>().ok());
    let mut spec = InstanceSpec::solo(InstanceId(slot), chosen.unwrap_or(slot));
    // The session's window draws the copy's frames itself (host/gpu.rs), unless told
    // to show the copies' windows.
    spec.compositor_capture = !dwm;
    // Compositor capture puts the session window in front of the game's real HWND,
    // so engines checking GetForegroundWindow() need focus_spoof even for 1 player.
    spec.focus_spoof = count > 1 || spec.compositor_capture;
    spec.input_assignment = split.input(slot).assignment(slot);
    spec.identity_override = split.name(slot).or_else(|| {
        instance_spec_from_env(env)
            .filter(|s| Some(s.slot) == chosen)
            .and_then(|s| s.identity_override)
    });
    spec
}

/// Environment defaults for a copy shown in the session's window, one of `count`.
pub(super) fn pane_env_defaults(env: &mut ChildEnv, count: u32, no_vram_budget: bool) {
    if !no_vram_budget && count >= 2 {
        env.set_default(penv::VRAM_SHARE, count.to_string());
    }
    // Its window never holds the OS focus, even alone: keep SDL2/SDL3 and FNA games
    // polling gamepads, staying unminimized, and using window-local mouse coords.
    crate::launch::set_pane_input_env_defaults(env);
}
