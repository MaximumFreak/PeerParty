//! `peerparty %command%` in a game's Steam launch options on Linux (SteamOS among
//! them): Steam's command for the game, run with PeerParty around it.
//!
//! The command is Steam's whole chain for a Proton game (its reaper, the runtime's
//! entry point, `proton waitforexitandrun <game.exe> <args>`) or a plain `<game.exe>`,
//! which runs under Wine. In it, the game's program is the first argument that is a
//! Windows program (`game_exe_in`). PeerParty:
//!
//! 1. Reads the player's settings for that game and puts them in the environment, which
//!    Proton hands to the game (main.rs, as on Windows). The paths the hook is given are
//!    Wine's (`linux_to_wine_path`: `/x/y` is `Z:\x\y`), PeerParty's folder among them
//!    when it is portable (portable.rs); else the hook uses the Wine prefix's own.
//! 2. Listens on loopback TCP for the hook (`Pipe::create_tcp`, `PEERPARTY_IPC`): a game
//!    under Wine can't open this side's named pipes, but it can reach 127.0.0.1. The
//!    overlay's frames go in a file in `$XDG_RUNTIME_DIR/peerparty` (host/frame.rs).
//! 3. Has Windows' peerparty.exe start the game inside the same Proton (`inject_via`):
//!    the game's program in the command becomes `peerparty.exe --hosted Z:\...\game.exe`,
//!    which starts the game with the hook as it does on Windows, and leaves the overlay
//!    to this process (`--hosted`). peerparty.exe is looked for beside this program (or
//!    `PEERPARTY_WINDOWS_EXE`); without it the game runs as it is, without PeerParty.
//! 4. Hosts the overlay while the game runs (controllers from evdev), answers
//!    `--invite` and Close all (control.rs), and returns the game's exit code.

use std::ffi::{OsStr, OsString};
use std::path::Path;

/// Where Windows' peerparty.exe is, when it isn't beside this program.
pub const WINDOWS_EXE_VAR: &str = peerparty_protocol::env::WINDOWS_EXE;
/// The program a plain Windows program runs under, when the command isn't Proton's.
pub const WINE_VAR: &str = peerparty_protocol::env::WINE;

/// A path as Windows programs under Wine name it: an absolute Unix path is on drive Z:
/// (`/run/user/1000/f` is `Z:\run\user\1000\f`), which Wine maps to `/`. A relative path
/// keeps its place, with Windows' separators.
pub fn linux_to_wine_path(p: &Path) -> String {
    let s = p.to_string_lossy();
    if s.starts_with('/') && !s.starts_with("//") {
        format!("Z:{}", s.replace('/', "\\"))
    } else {
        s.replace('/', "\\")
    }
}

/// Whether `name` is a Windows program's (by its name: `.exe`, any case).
fn is_exe_name(name: &OsStr) -> bool {
    Path::new(name)
        .extension()
        .is_some_and(|x| x.eq_ignore_ascii_case("exe"))
}

/// The bytes a Windows program starts with (`MZ`).
pub fn is_windows_program(head: &[u8]) -> bool {
    head.starts_with(b"MZ")
}

/// Which argument of Steam's `command` is the game: the first `.exe` that is a file
/// (`exists`). Proton's tools come before it; the game's own arguments after.
pub fn game_exe_in(command: &[OsString], exists: impl Fn(&Path) -> bool) -> Option<usize> {
    command
        .iter()
        .position(|a| is_exe_name(a) && exists(Path::new(a)))
}

/// The command with Windows' peerparty.exe starting the game at `game`: the game's
/// program becomes `peerparty.exe --hosted <game, as Wine names it>`. A plain Windows
/// program (not inside Proton's command) runs under `wine` (the runner) as well.
pub fn inject_via(
    command: &[OsString],
    game: usize,
    windows_exe: &Path,
    wine: Option<&OsStr>,
) -> Vec<OsString> {
    let mut out: Vec<OsString> = Vec::with_capacity(command.len() + 3);
    if game == 0 {
        out.push(
            wine.filter(|w| !w.is_empty())
                .unwrap_or(OsStr::new("wine"))
                .to_os_string(),
        );
    }
    out.extend(command[..game].iter().cloned());
    out.push(windows_exe.as_os_str().to_os_string());
    out.push("--hosted".into());
    out.push(linux_to_wine_path(Path::new(&command[game])).into());
    out.extend(command[game + 1..].iter().cloned());
    out
}

/// The environment's paths the hook reads, as Wine names them: (variable, value) for
/// each of `vars` that is set to an absolute Unix path.
pub fn wine_paths(vars: &[&str], get: impl Fn(&str) -> Option<OsString>) -> Vec<(String, String)> {
    vars.iter()
        .filter_map(|k| {
            let v = get(k)?;
            let p = Path::new(&v);
            p.is_absolute()
                .then(|| (k.to_string(), linux_to_wine_path(p)))
        })
        .filter(|(_, v)| v.starts_with("Z:"))
        .collect()
}

/// Translates semicolon-separated path lists (`PEERPARTY_SAVE_PATHS`,
/// `PEERPARTY_SHARED_SAVE_PATHS`) from absolute Unix paths to Wine `Z:\...` paths,
/// preserving already-Windows/Wine entries and omitting variables that need no change.
pub fn wine_path_lists(
    vars: &[&str],
    get: impl Fn(&str) -> Option<OsString>,
) -> Vec<(String, String)> {
    vars.iter()
        .filter_map(|k| {
            let raw = get(k)?;
            let raw_str = raw.to_string_lossy();
            let mut changed = false;
            let mut out = Vec::new();
            for part in raw_str.split(';') {
                let trimmed = part.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let p = Path::new(trimmed);
                if p.is_absolute() {
                    let wine = linux_to_wine_path(p);
                    if wine.starts_with("Z:") {
                        changed = true;
                        out.push(wine);
                        continue;
                    }
                }
                out.push(trimmed.to_string());
            }
            changed.then(|| (k.to_string(), out.join(";")))
        })
        .collect()
}

/// Parses the parent PID (`ppid`, field 4) from a Linux `/proc/<pid>/stat` line, handling
/// process names that contain spaces or nested parentheses.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_proc_ppid(stat: &str) -> Option<u32> {
    let after_comm = stat.rsplit_once(')')?.1;
    after_comm
        .split_whitespace()
        .nth(1)?
        .parse::<u32>()
        .ok()
        .filter(|&p| p > 0)
}

/// Collects all descendant PIDs of `root_pid` from a `ppid -> children` map, skipping
/// PIDs `<= 1`, `self_pid`, and cycles.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn collect_descendants(
    root_pid: u32,
    self_pid: u32,
    children: &std::collections::HashMap<u32, Vec<u32>>,
) -> Vec<u32> {
    let mut stack = vec![root_pid];
    let mut seen = std::collections::HashSet::from([root_pid]);
    let mut out = Vec::new();
    while let Some(p) = stack.pop() {
        if let Some(kids) = children.get(&p) {
            for &k in kids {
                if k > 1 && k != self_pid && seen.insert(k) {
                    out.push(k);
                    stack.push(k);
                }
            }
        }
    }
    out
}

/// Logical core count reported to each copy (`PEERPARTY_CPU_CORES`) so engines under
/// Proton/Wine don't spawn `instances * total_logical` worker threads. Matches the
/// Windows launcher: keeps at least 4 logical cores per copy up to 4 copies (2 for 5+
/// copies), returning `None` when the machine is already at or below that floor.
#[cfg_attr(not(unix), allow(dead_code))]
fn recommended_worker_cores(total_logical: u32, instances: u32) -> Option<u32> {
    let floor = if instances > 4 { 2 } else { 4 };
    if instances < 2 || total_logical <= floor {
        return None;
    }
    let per = (total_logical / instances).max(floor);
    (per < total_logical).then_some(per)
}

/// Whether to set `WINE_DISABLE_FULLSCREEN_HACK=1` for a Linux/Wine split-screen slot:
/// Proton's fullscreen hack rescales and centers windows against the native monitor
/// resolution, which fights PeerParty's compositor capture whenever the pane's virtual
/// size differs from the native monitor size.
#[cfg_attr(not(unix), allow(dead_code))]
fn should_disable_wine_fullscreen_hack(
    compositor_capture: bool,
    virtual_size: Option<(u32, u32)>,
    monitor_size: Option<(u32, u32)>,
) -> bool {
    compositor_capture
        && matches!(
            (virtual_size, monitor_size),
            (Some((vw, vh)), Some((mw, mh))) if vw > 0 && vh > 0 && (vw != mw || vh != mh)
        )
}

/// Ensures `HKCU\Software\Wine\X11 Driver` in a Wine `user.reg` file sets
/// `"GrabFullscreen"="N"` and `"GrabPointer"="N"` so Wine's `clip_fullscreen_window()`
/// inside `set_active_window` cannot bypass `user32!ClipCursor` and grab the host
/// X11/Wayland pointer across split-screen panes.
#[cfg_attr(not(unix), allow(dead_code))]
fn patch_wine_user_reg_x11_grab(contents: &str) -> String {
    const SECTION: &str = r"Software\\Wine\\X11 Driver";
    const GRAB_FS: &str = r#""GrabFullscreen"="N""#;
    const GRAB_PTR: &str = r#""GrabPointer"="N""#;

    let mut out: Vec<String> = Vec::new();
    let mut in_section = false;
    let mut found_section = false;
    let mut saw_grab_fs = false;
    let mut saw_grab_ptr = false;

    let flush_missing = |out: &mut Vec<String>, saw_fs: bool, saw_ptr: bool| {
        if saw_fs && saw_ptr {
            return;
        }
        let mut trailing_blanks = 0usize;
        while trailing_blanks < out.len() && out[out.len() - 1 - trailing_blanks].trim().is_empty()
        {
            trailing_blanks += 1;
        }
        let insert_at = out.len() - trailing_blanks;
        let mut extra = Vec::new();
        if !saw_fs {
            extra.push(GRAB_FS.to_string());
        }
        if !saw_ptr {
            extra.push(GRAB_PTR.to_string());
        }
        out.splice(insert_at..insert_at, extra);
    };

    for line in contents.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix('[')
            && let Some((sec, _)) = rest.split_once(']')
        {
            if in_section {
                flush_missing(&mut out, saw_grab_fs, saw_grab_ptr);
            }
            in_section = sec.eq_ignore_ascii_case(SECTION);
            if in_section {
                found_section = true;
            }
            out.push(line.to_string());
            continue;
        }
        if in_section && let Some((k, _)) = trimmed.split_once('=') {
            let k_trim = k.trim();
            if k_trim.eq_ignore_ascii_case(r#""GrabFullscreen""#) {
                saw_grab_fs = true;
                out.push(GRAB_FS.to_string());
                continue;
            }
            if k_trim.eq_ignore_ascii_case(r#""GrabPointer""#) {
                saw_grab_ptr = true;
                out.push(GRAB_PTR.to_string());
                continue;
            }
        }
        out.push(line.to_string());
    }

    if in_section {
        flush_missing(&mut out, saw_grab_fs, saw_grab_ptr);
    } else if !found_section {
        if !out.is_empty() && !out.last().is_some_and(|l| l.trim().is_empty()) {
            out.push(String::new());
        }
        out.push(format!("[{SECTION}]"));
        out.push(GRAB_FS.to_string());
        out.push(GRAB_PTR.to_string());
    }

    let mut result = out.join("\n");
    if !result.is_empty() {
        result.push('\n');
    }
    result
}

/// Returns `Some(runtime_dir)` when `PEERPARTY_RUNTIME_DIR` / `shared_frame_dir()` sits
/// outside `/tmp` so it can be bind-mounted into `pressure-vessel` via `STEAM_COMPAT_MOUNTS`
/// (which filters `$HOME` and reserved container prefixes like `/run/user/`).
#[cfg_attr(not(unix), allow(dead_code))]
fn container_runtime_mount(runtime_dir: &Path) -> Option<&Path> {
    let s = runtime_dir.to_string_lossy();
    if s == "/tmp" || s.starts_with("/tmp/") {
        None
    } else {
        Some(runtime_dir)
    }
}

/// When `VK_IMPLICIT_LAYER_PATH` is already set and non-empty (overriding the Vulkan
/// loader's default implicit layer search paths), appends `layer_dir` to it so PeerParty's
/// implicit layer remains discoverable alongside `VK_ADD_IMPLICIT_LAYER_PATH`.
#[cfg_attr(not(unix), allow(dead_code))]
fn merge_vk_implicit_layer_path(existing: Option<&str>, layer_dir: &Path) -> Option<String> {
    let prev = existing.map(str::trim).filter(|s| !s.is_empty())?;
    Some(peerparty_launcher_sys::linux_vk_layer::append_vk_layer_path(Some(prev), layer_dir))
}

/// Resolves a slot's initial PipeWire sink from `routes` by matching the slot's display
/// connector name (`monitor_names[mon_idx]`), avoiding swapped sinks when `split.monitor`
/// rotates the session monitor order relative to DRM connector order.
#[cfg_attr(not(unix), allow(dead_code))]
fn resolve_initial_display_sink(
    routes: &[peerparty_launcher_sys::linux_audio_map::DisplayAudioRoute],
    monitor_names: &[Option<String>],
    mon_idx: usize,
) -> Option<String> {
    if let Some(mon_name) = monitor_names
        .get(mon_idx)
        .and_then(Option::as_deref)
        .filter(|n| !n.is_empty())
    {
        return routes
            .iter()
            .find(|r| r.connector.eq_ignore_ascii_case(mon_name))
            .and_then(|r| r.sink_name.clone());
    }
    routes.get(mon_idx).and_then(|r| r.sink_name.clone())
}

/// Whether `command` launches through `umu-run` (by basename of the executable or any
/// wrapper argument before the Windows `.exe`).
#[cfg_attr(not(unix), allow(dead_code))]
fn is_umu_command(command: &[OsString]) -> bool {
    for arg in command {
        if is_exe_name(arg) {
            break;
        }
        if Path::new(arg)
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case("umu-run"))
        {
            return true;
        }
    }
    false
}

/// Whether `command` invokes a Proton launcher (`proton`) before the Windows `.exe`.
#[cfg_attr(not(unix), allow(dead_code))]
fn is_proton_command(command: &[OsString]) -> bool {
    for arg in command {
        if is_exe_name(arg) {
            break;
        }
        if Path::new(arg)
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case("proton"))
        {
            return true;
        }
    }
    false
}

/// Ensures `STEAM_COMPAT_CLIENT_INSTALL_PATH` is non-empty on Proton launches when
/// `SteamGameId` is set. Recent Proton calls `sync_appcache()` unconditionally on every
/// verb (including `proton run`) and reads `os.environ["STEAM_COMPAT_CLIENT_INSTALL_PATH"]`
/// without `.get()` whenever `SteamGameId` is non-empty, raising `KeyError` if unset.
/// Because `sync_appcache()` checks `os.path.exists()` before copying, any non-empty
/// fallback path safely no-ops when `appcache/librarycache/<id>` does not exist.
#[cfg_attr(not(unix), allow(dead_code))]
fn ensure_proton_client_install_path(
    env: &mut crate::launch::ChildEnv,
    command: &[OsString],
    steam_root: Option<&Path>,
    home: Option<&Path>,
    data_dir: &Path,
) {
    if !env.get("SteamGameId").is_some_and(|v| !v.is_empty()) {
        return;
    }
    let is_proton = is_proton_command(command)
        || env
            .get("STEAM_COMPAT_DATA_PATH")
            .is_some_and(|v| !v.is_empty());
    if !is_proton {
        return;
    }
    if env
        .get("STEAM_COMPAT_CLIENT_INSTALL_PATH")
        .is_some_and(|v| !v.is_empty())
    {
        return;
    }
    let fallback = steam_root
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .or_else(|| {
            env.get("STEAM_COMPAT_DATA_PATH")
                .filter(|v| !v.is_empty())
                .and_then(|v| std::path::PathBuf::from(v).parent().map(Path::to_path_buf))
                .filter(|p| !p.as_os_str().is_empty())
        })
        .or_else(|| {
            home.filter(|p| !p.as_os_str().is_empty())
                .map(|h| h.join(".local/share/Steam"))
        })
        .unwrap_or_else(|| data_dir.to_path_buf());
    env.set(
        "STEAM_COMPAT_CLIENT_INSTALL_PATH",
        fallback.to_string_lossy().into_owned(),
    );
}

/// Appends `:`-separated mount paths from `extra` to an optional `existing`
/// `PRESSURE_VESSEL_FILESYSTEMS_RW` value, preserving order and deduplicating entries.
#[cfg_attr(not(unix), allow(dead_code))]
fn merge_pressure_vessel_rw(existing: Option<&str>, extra: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    for raw in existing.into_iter().chain(std::iter::once(extra)) {
        for entry in raw.split(':') {
            let trimmed = entry.trim();
            if !trimmed.is_empty() && !out.contains(&trimmed) {
                out.push(trimmed);
            }
        }
    }
    out.join(":")
}

/// Whether the current desktop/session environment is Gamescope (`XDG_CURRENT_DESKTOP` or
/// `XDG_SESSION_DESKTOP` contains `"gamescope"`, case-insensitive).
#[cfg_attr(not(unix), allow(dead_code))]
fn is_gamescope_desktop(current_desktop: Option<&str>, session_desktop: Option<&str>) -> bool {
    [current_desktop, session_desktop]
        .into_iter()
        .flatten()
        .any(|v| {
            v.split(':')
                .any(|part| part.trim().eq_ignore_ascii_case("gamescope"))
        })
}

/// Appends `;`-separated Wine DLL override entries to an optional existing
/// `WINEDLLOVERRIDES` value without clobbering existing overrides or duplicating entries.
#[cfg_attr(not(unix), allow(dead_code))]
fn append_wine_dll_overrides(existing: Option<&str>, extra: &[&str]) -> String {
    let mut entries: Vec<String> = existing
        .unwrap_or("")
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    for &item in extra {
        let trimmed = item.trim();
        if !trimmed.is_empty() && !entries.iter().any(|e| e.eq_ignore_ascii_case(trimmed)) {
            entries.push(trimmed.to_string());
        }
    }
    entries.join(";")
}

/// Applies `umu-run`-specific environment adjustments for a launch slot:
/// - Sets `PROTON_VERB=run` for secondary or simultaneous split slots (`umu_run.py` reads
///   `PROTON_VERB` from the environment and ignores CLI `waitforexitandrun` -> `run` rewrites).
/// - Sets `UMU_RUNTIME_UPDATE=0` on split-screen launches (`count >= 2`) to prevent
///   concurrent `umu.lock` contention and network checks across slots.
/// - Preserves `STEAM_COMPAT_INSTALL_PATH` pointing to the game's directory so `umu-run`
///   does not infer it from `peerparty.exe`'s parent directory.
#[cfg_attr(not(unix), allow(dead_code))]
fn apply_umu_env(
    env: &mut crate::launch::ChildEnv,
    game_exe: &Path,
    slot: u32,
    count: u32,
    simultaneous: bool,
) {
    if count >= 2 {
        env.set_default("UMU_RUNTIME_UPDATE", "0");
        if slot > 0 || simultaneous {
            env.set("PROTON_VERB", "run");
        }
    }
    if env
        .get("STEAM_COMPAT_INSTALL_PATH")
        .is_none_or(|v| v.is_empty())
        && let Some(game_dir) = game_exe.parent().filter(|p| !p.as_os_str().is_empty())
    {
        env.set("STEAM_COMPAT_INSTALL_PATH", game_dir);
    }
}

/// Returns the `WINEPREFIX` path for an isolated split-screen slot: `<slot_compat>` under
/// `umu-run` (preventing `umu_run.py` from creating a nested `<slot_compat>/pfx/pfx -> .`),
/// and `<slot_compat>/pfx` under direct Proton.
#[cfg_attr(not(unix), allow(dead_code))]
fn slot_wineprefix_path<'a>(slot_compat: &'a Path, slot_pfx: &'a Path, is_umu: bool) -> &'a Path {
    if is_umu { slot_compat } else { slot_pfx }
}

#[cfg(unix)]
pub use run::{attach, resolve, start, start_session};

#[cfg(unix)]
mod run {
    use std::env;
    use std::ffi::OsString;
    use std::io::Read;
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use peerparty_protocol::env as penv;
    use peerparty_protocol::ipc::HostMsg;
    use peerparty_protocol::session::{InstanceId, InstanceSpec};

    use super::{
        WINDOWS_EXE_VAR, WINE_VAR, game_exe_in, inject_via, is_windows_program, linux_to_wine_path,
        wine_path_lists, wine_paths,
    };
    use crate::backend::linux::control;
    use crate::host::{self, SessionLaunch};
    use crate::launch::{self, ChildEnv, Exited, LaunchError, SplitScreen};
    use crate::ui::store::Prefs;

    /// The game in Steam's command.
    pub struct Target {
        /// The game's program (its settings, Recent and the overlay go by it).
        pub listed: PathBuf,
        pub exe: PathBuf,
        /// Steam's whole command.
        command: Vec<OsString>,
        /// Which of its arguments is the game (None: it runs as it is).
        game: Option<usize>,
    }

    impl Target {
        /// Packaged (Microsoft Store) games are Windows'.
        pub fn packaged(&self) -> bool {
            false
        }
    }

    fn windows_program(p: &Path) -> bool {
        let mut head = [0u8; 2];
        std::fs::File::open(p)
            .and_then(|mut f| f.read_exact(&mut head))
            .is_ok()
            && is_windows_program(&head)
    }

    /// `first` and `args`: Steam's command, or a Windows program and its arguments.
    pub fn resolve(
        first: PathBuf,
        args: Vec<OsString>,
        _env: &mut ChildEnv,
    ) -> Result<Target, LaunchError> {
        let command: Vec<OsString> = std::iter::once(first.into_os_string())
            .chain(args)
            .collect();
        let game = game_exe_in(&command, |p| p.is_file() && windows_program(p));
        let named = PathBuf::from(&command[game.unwrap_or(0)]);
        let exe = std::fs::canonicalize(&named).map_err(|e| LaunchError::missing(&named, &e))?;
        Ok(Target {
            listed: exe.clone(),
            exe,
            command,
            game,
        })
    }

    /// `--attach` is Windows' (packaged games).
    pub fn attach(_rest: &[String]) -> Result<u32, LaunchError> {
        Err(LaunchError::Other(
            "--attach is for Windows' packaged games".into(),
        ))
    }

    /// Windows' peerparty.exe, which starts the game with the hook inside Proton.
    fn windows_exe() -> Option<PathBuf> {
        crate::backend::linux::proton::find_windows_exe(
            env::var_os(WINDOWS_EXE_VAR).map(PathBuf::from),
            env::current_exe().ok(),
            &crate::platform::data_dir(),
        )
    }

    /// Translates paths in `env` for Wine and chooses the command to spawn. When the user
    /// launched a plain Windows `.exe` directly (not wrapped in Steam's `%command%`),
    /// resolves the game's Proton + Steam Linux Runtime + compatdata (or Heroic/Lutris)
    /// automatically before falling back to `PEERPARTY_WINE` / `wine`.
    fn prepare_command(t: &Target, env: &mut ChildEnv) -> Vec<OsString> {
        let data_dir = crate::platform::data_dir();
        let unix_data_dir = env
            .get(penv::DATA_DIR)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| data_dir.clone());
        let unix_log_dir = env
            .get(penv::LOG_DIR)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(crate::platform::logs_dir);
        let runtime_dir = crate::backend::linux::shared_frame_dir();

        // PeerParty's folder too when it was named (portable.rs: `peerparty-data` beside
        // this program, so the hook keeps its saves there as well).
        for (k, v) in wine_paths(&[penv::LOG_DIR, penv::GAME_ROOT, penv::DATA_DIR], |k| {
            env.get(k)
        }) {
            env.set(&k, v);
        }
        for (k, v) in wine_path_lists(&[penv::SAVE_PATHS, penv::SHARED_SAVE_PATHS], |k| env.get(k))
        {
            env.set(&k, v);
        }
        // This program's path means nothing inside Wine; peerparty.exe's does (the hook
        // starts it for the game's own programs of the other bitness).
        env.remove(penv::EXE);
        match (t.game, windows_exe()) {
            (Some(game), Some(pp)) => {
                let pp =
                    crate::backend::linux::proton::stage_windows_exe_for_container(&pp, &data_dir);
                env.set(penv::EXE, linux_to_wine_path(&pp));
                let home = env::var_os("HOME")
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from);
                let mut host_mounts: Vec<&Path> =
                    vec![unix_data_dir.as_path(), unix_log_dir.as_path()];
                if let Some(pp_parent) = pp.parent() {
                    host_mounts.push(pp_parent);
                }
                if let Some(rt) = super::container_runtime_mount(&runtime_dir) {
                    host_mounts.push(rt);
                }
                let merge_host_mounts = |env: &mut ChildEnv| {
                    if let Some(mounts) = crate::backend::linux::proton::compat_mounts_for_paths(
                        home.as_deref().unwrap_or_else(|| Path::new("")),
                        &host_mounts,
                    ) {
                        let existing = env
                            .get("STEAM_COMPAT_MOUNTS")
                            .map(|s| s.to_string_lossy().into_owned());
                        let merged = crate::backend::linux::proton::merge_compat_mounts(
                            existing.as_deref(),
                            &mounts,
                        );
                        if !merged.is_empty() {
                            env.set("STEAM_COMPAT_MOUNTS", merged);
                        }
                    }
                };
                // Plain `.exe` launch (`game == 0`) with no explicit `PEERPARTY_WINE`: auto-resolve
                // Proton + Steam Linux Runtime + compatdata (or Heroic/Lutris) so SteamOS/Linux
                // GUI launches work out of the box without bare `wine`.
                let custom_wine = env.get(WINE_VAR).filter(|v| !v.is_empty());
                let out = if game == 0 && custom_wine.is_none() {
                    let home_dir = home.clone().unwrap_or_default();
                    let steam_roots = crate::backend::linux::proton::default_steam_roots(&home_dir);
                    if let Some(runner) = crate::backend::linux::proton::resolve_for_exe(
                        &t.exe,
                        &home_dir,
                        &data_dir,
                        &steam_roots,
                    ) {
                        eprintln!("peerparty: auto-resolved runner: {}", runner.label);
                        for (k, v) in runner.env {
                            if k == "STEAM_COMPAT_MOUNTS" {
                                let existing = env
                                    .get("STEAM_COMPAT_MOUNTS")
                                    .map(|s| s.to_string_lossy().into_owned());
                                let merged = crate::backend::linux::proton::merge_compat_mounts(
                                    existing.as_deref(),
                                    &v,
                                );
                                if !merged.is_empty() {
                                    env.set("STEAM_COMPAT_MOUNTS", merged);
                                }
                            } else {
                                // Override inherited Steam Gaming Mode shortcut vars while
                                // still respecting explicit `--set` overrides on `ChildEnv`.
                                env.set_if_not_explicit(&k, v);
                            }
                        }
                        for k in runner.env_remove {
                            env.remove_if_not_explicit(&k);
                        }
                        merge_host_mounts(env);
                        let mut out = runner.prefix_args;
                        out.push(pp.as_os_str().to_os_string());
                        out.push("--hosted".into());
                        out.push(linux_to_wine_path(&t.exe).into());
                        out.extend(t.command[1..].iter().cloned());
                        out
                    } else {
                        merge_host_mounts(env);
                        inject_via(&t.command, game, &pp, custom_wine.as_deref())
                    }
                } else {
                    merge_host_mounts(env);
                    inject_via(&t.command, game, &pp, custom_wine.as_deref())
                };
                if super::is_umu_command(&out) {
                    // `umu_run.py` unconditionally overwrites `STEAM_COMPAT_MOUNTS`; mirror
                    // PeerParty's bind mounts via `PRESSURE_VESSEL_FILESYSTEMS_RW` so they
                    // survive into the container.
                    if let Some(mounts) = env
                        .get("STEAM_COMPAT_MOUNTS")
                        .map(|s| s.to_string_lossy().into_owned())
                        .filter(|s| !s.is_empty())
                    {
                        let existing_rw = env
                            .get("PRESSURE_VESSEL_FILESYSTEMS_RW")
                            .map(|s| s.to_string_lossy().into_owned());
                        let merged_rw =
                            super::merge_pressure_vessel_rw(existing_rw.as_deref(), &mounts);
                        if !merged_rw.is_empty() {
                            env.set("PRESSURE_VESSEL_FILESYSTEMS_RW", merged_rw);
                        }
                    }
                    // Preserve `STEAM_COMPAT_INSTALL_PATH` as the game's directory so
                    // `umu-run` does not infer it from `peerparty.exe`'s parent folder.
                    if env
                        .get("STEAM_COMPAT_INSTALL_PATH")
                        .is_none_or(|v| v.is_empty())
                        && let Some(game_dir) = t.exe.parent().filter(|p| !p.as_os_str().is_empty())
                    {
                        env.set("STEAM_COMPAT_INSTALL_PATH", game_dir);
                    }
                    let current_desktop = env
                        .get("XDG_CURRENT_DESKTOP")
                        .map(|s| s.to_string_lossy().into_owned());
                    let session_desktop = env
                        .get("XDG_SESSION_DESKTOP")
                        .map(|s| s.to_string_lossy().into_owned());
                    if super::is_gamescope_desktop(
                        current_desktop.as_deref(),
                        session_desktop.as_deref(),
                    ) {
                        eprintln!(
                            "peerparty: umu-run clears LD_PRELOAD under Gamescope (OpenGL DMA-BUF capture falls back to SHM; launching directly from PeerParty avoids this)"
                        );
                    }
                }
                let steam_root = if env.get("SteamGameId").is_some_and(|v| !v.is_empty())
                    && env
                        .get("STEAM_COMPAT_CLIENT_INSTALL_PATH")
                        .is_none_or(|v| v.is_empty())
                {
                    home.as_deref().and_then(|h| {
                        crate::backend::linux::proton::default_steam_roots(h)
                            .into_iter()
                            .next()
                    })
                } else {
                    None
                };
                super::ensure_proton_client_install_path(
                    env,
                    &out,
                    steam_root.as_deref(),
                    home.as_deref(),
                    &data_dir,
                );
                out
            }
            (game, _) => {
                let what = if game.is_some() {
                    "no Windows peerparty.exe beside this program (or in PEERPARTY_WINDOWS_EXE)"
                } else {
                    "no Windows program in the command"
                };
                eprintln!("peerparty: {what}: the game runs without PeerParty's hook");
                t.command.clone()
            }
        }
    }

    /// Runs the game (`env` is its environment), hosts the overlay on `pipe`, and
    /// returns how it ended.
    pub fn start(
        t: Target,
        mut env: ChildEnv,
        pipe: Option<host::pipe::Pipe>,
        prefs: Prefs,
        log_dir: &Path,
        _root: Option<&Path>,
    ) -> Result<Exited, LaunchError> {
        let command = prepare_command(&t, &mut env);
        let mut cmd = std::process::Command::new(&command[0]);
        cmd.args(&command[1..]);
        env.apply(&mut cmd);
        // Its own process group: Close all ends the game and everything it started.
        cmd.process_group(0);
        let mut child = cmd.spawn().map_err(|e| {
            LaunchError::os(format!("{}: {e}", Path::new(&command[0]).display()), &e)
        })?;
        let pid = child.id();
        let started = Instant::now();
        launch::remember(&t.listed);
        eprintln!(
            "peerparty: started {} (pid {pid}), logs in {}",
            t.exe.display(),
            log_dir.display()
        );

        let ended = Arc::new(AtomicBool::new(false));
        let commands = pipe.as_ref().map(|p| p.commands());
        let closing = ended.clone();
        let _control = control::listen(
            move || {
                commands
                    .as_ref()
                    .is_some_and(|c| c.send(&HostMsg::Invite { to: None }))
            },
            move || close_group(pid, closing.clone()),
        );
        let done = ended.clone();
        let waiter = std::thread::spawn(move || {
            let status = child.wait();
            done.store(true, Ordering::SeqCst);
            host::notify_ended();
            status
        });
        match pipe {
            Some(pipe) if prefs.overlay => host::run(
                ended.clone(),
                pid,
                pipe,
                &t.exe,
                prefs,
                false,
                crate::ui::backend(),
            ),
            // The overlay is off: the hook's messages are only read (and the connection
            // kept for `--invite`).
            Some(pipe) => {
                while !ended.load(Ordering::SeqCst) {
                    while pipe.rx.try_recv().is_ok() {}
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
            None => {}
        }
        let status = waiter
            .join()
            .map_err(|_| LaunchError::Other("waiting for the game failed".into()))?
            .map_err(|e| LaunchError::Other(format!("waiting for the game: {e}")))?;
        // A game ended by a signal reports it as a shell does (128 + the signal).
        let code = status
            .code()
            .map(|c| c as u32)
            .or_else(|| status.signal().map(|s| 128 + s as u32));
        Ok(launch::report_exit(
            log_dir,
            &t.exe,
            pid,
            code,
            Some(started.elapsed()),
        ))
    }

    /// Applies topology-aware physical-core CPU affinity (`sched_setaffinity`) for copy
    /// `slot` of `count` copies so SMT siblings of each physical core stay grouped within
    /// a single player's process tree, plus best-effort `nice -5` on SteamOS handhelds.
    fn apply_cpu_affinity(pid: u32, slot: u32, count: u32) {
        let aff = crate::host::perf::apply_cpu_affinity_pid(pid, slot as usize, count as usize);
        let nice_ok = if crate::steamos::is_steamos() && count >= 2 {
            Some(unsafe { libc::setpriority(libc::PRIO_PROCESS, pid as libc::id_t, -5) } == 0)
        } else {
            None
        };
        if let Some((cpus, phys_cores)) = aff {
            let nice_tag = nice_ok.map_or_else(String::new, |ok| format!(" nice=-5(ok={ok})"));
            crate::launch::shell_note(&format!(
                "cpu: P{} affinity={cpus:?} ({phys_cores} physical cores){nice_tag}",
                slot + 1
            ));
        }
    }

    /// Updates `HKCU\Software\Wine\X11 Driver` in an existing Wine prefix's `user.reg`
    /// to disable fullscreen/pointer grabs atomically. Skips missing `user.reg` files so
    /// Proton's initial `default_pfx` seeding is never preempted by a stub registry file.
    fn disable_wine_x11_pointer_grab(prefix: &Path) {
        let user_reg = prefix.join("user.reg");
        if !user_reg.is_file() {
            return;
        }
        let Ok(orig) = std::fs::read_to_string(&user_reg) else {
            return;
        };
        let patched = super::patch_wine_user_reg_x11_grab(&orig);
        if patched == orig {
            return;
        }
        let tmp = prefix.join(format!("user.reg.peerparty.{}.tmp", std::process::id()));
        if std::fs::write(&tmp, patched).is_ok() {
            if std::fs::rename(&tmp, &user_reg).is_err() {
                let _ = std::fs::remove_file(&tmp);
            }
        } else {
            let _ = std::fs::remove_file(&tmp);
        }
    }

    /// Runs `split.instances` copies in one `SessionHost` (`run_session`), with prewarmed
    /// controller seating, smart ready-gate launch staggering, multi-monitor pane sizing,
    /// and fair-share CPU affinity matching the Windows launcher.
    struct SlotAudioEnv {
        chosen_sink: Option<String>,
        target: crate::host::audio::SlotAudioTarget,
        merged_pulse_prop: String,
        pw_props: String,
    }

    struct SlotSpawnContext {
        command: Vec<OsString>,
        base_env: ChildEnv,
        game_exe: PathBuf,
        split: SplitScreen,
        compositor: Option<String>,
        monitors: Vec<host::MonitorBounds>,
        monitor_names: Vec<Option<String>>,
        slots: Vec<peerparty_protocol::session::PaneSlot>,
        count: u32,
        simultaneous: bool,
        host_pid: u32,
        audio_routing_any: bool,
        initial_audio_snap: Option<crate::backend::linux::audio_map::LiveAudioSnapshot>,
        vk_layer_dir: Option<PathBuf>,
        host_dmabuf_caps: Option<peerparty_launcher_gfx::dmabuf::DmabufHostCaps>,
        cpu_cores: Option<u32>,
        shared_waiters: Arc<peerparty_core::sync::Mutex<Vec<(u32, Waiter)>>>,
        shared_pids: Arc<peerparty_core::sync::Mutex<Vec<(u32, Arc<AtomicBool>)>>>,
    }

    impl SlotSpawnContext {
        fn build_slot_spec(
            &self,
            slot: u32,
            pane: Option<peerparty_protocol::session::PaneRect>,
            virt: Option<(u32, u32)>,
            env: &mut ChildEnv,
        ) -> InstanceSpec {
            let mut spec = InstanceSpec::solo(InstanceId(slot), slot);
            // The session's window draws the copy's frames itself (host/x11.rs), read back
            // into a file by its hook, unless told to leave the copies' windows be.
            let (compositor_capture, focus_spoof) =
                super::slot_capture_and_focus_spoof(self.count, self.compositor.as_deref());
            spec.compositor_capture = compositor_capture;
            // Compositor capture puts the session window in front of the game's real window,
            // so engines checking foreground/focus need focus_spoof even for 1 player.
            spec.focus_spoof = focus_spoof;
            spec.input_assignment = self.split.input(slot).assignment(slot);
            spec.identity_override = self.split.name(slot);
            env.set(penv::PLAYER_SLOT, slot.to_string());
            if !self.split.no_vram_budget && self.count >= 2 {
                env.set_default(penv::VRAM_SHARE, self.count.to_string());
            }
            if self.count >= 2 {
                // Keep SDL2/SDL3 split-screen instances polling gamepads, staying unminimized
                // when another pane holds OS focus, accepting focus clicks without swallowing
                // them, routing controllers through DirectInput/XInput instead of RawInput,
                // and avoiding OS activation steals when windows are shown.
                env.set_default("SDL_JOYSTICK_ALLOW_BACKGROUND_EVENTS", "1");
                env.set_default("SDL_VIDEO_MINIMIZE_ON_FOCUS_LOSS", "0");
                env.set_default("SDL_MOUSE_FOCUS_CLICKTHROUGH", "1");
                env.set_default("SDL_JOYSTICK_RAWINPUT", "0");
                env.set_default("SDL_WINDOW_NO_ACTIVATION_WHEN_SHOWN", "1");
                // Keep FNA instances using window-local mouse coordinates instead of global
                // desktop polling and suppress synchronous WM_PAINT redraws during pane moves.
                env.set_default("FNA_MOUSE_DISABLE_GLOBAL_ACCESS", "1");
                env.set_default("FNA_WIN32_IGNORE_WM_PAINT", "1");
            }
            if let Some(cores) = self.cpu_cores {
                env.set_default(penv::CPU_CORES, cores.to_string());
            }
            if let Some(pane) = pane {
                let players = self.count as usize;
                let (vw, vh) = virt.unwrap_or_else(|| {
                    peerparty_protocol::session::scale_dimensions_for(
                        pane.width,
                        pane.height,
                        self.split.render_scale,
                        players,
                    )
                });
                let eff = peerparty_protocol::session::resolve_render_scale_for(
                    pane.width,
                    pane.height,
                    self.split.render_scale,
                    players,
                );
                let cfg =
                    if self.split.render_scale == peerparty_protocol::session::RENDER_SCALE_AUTO {
                        format!(
                            "auto(budget={}px)",
                            peerparty_protocol::session::auto_low_power_pixel_budget(players)
                        )
                    } else {
                        format!("{}%", self.split.render_scale)
                    };
                let mon = self
                    .slots
                    .get(slot as usize)
                    .map_or(0, |s| usize::from(s.monitor))
                    .min(self.monitors.len().saturating_sub(1));
                let dpi = self.monitors.get(mon).map_or(96, |b| b.dpi);
                crate::launch::shell_note(&format!(
                    "scale: launch P{} mon={mon} pane={}x{} players={players} cfg={cfg} -> {eff}% virtual={vw}x{vh} cas={}",
                    slot + 1,
                    pane.width,
                    pane.height,
                    !self.split.no_upscale && (vw < pane.width || vh < pane.height),
                ));
                spec.pane = Some(peerparty_protocol::session::PaneRect {
                    x: pane.x,
                    y: pane.y,
                    width: vw,
                    height: vh,
                });
                spec.virtual_width = Some(vw);
                spec.virtual_height = Some(vh);
                spec.dpi = Some(dpi);
                let mon_size = self.monitors.get(mon).map(|b| (b.width, b.height));
                if super::should_disable_wine_fullscreen_hack(
                    spec.compositor_capture,
                    Some((vw, vh)),
                    mon_size,
                ) {
                    env.set_default("WINE_DISABLE_FULLSCREEN_HACK", "1");
                }
            }
            env.set(penv::INSTANCE, spec.to_json().to_string());
            spec
        }

        fn setup_slot_dmabuf(
            &self,
            slot: u32,
            env: &mut ChildEnv,
        ) -> Option<Arc<host::dmabuf::DmabufReceiver>> {
            let Some(layer_dir) = &self.vk_layer_dir else {
                env.remove(penv::VK_LAYER);
                env.remove(penv::DMABUF_SOCK);
                return None;
            };
            let Some(rx) = host::dmabuf::DmabufReceiver::create(
                &crate::backend::linux::shared_frame_dir(),
                self.host_pid,
                slot,
            ) else {
                env.remove(penv::VK_LAYER);
                env.remove(penv::DMABUF_SOCK);
                eprintln!(
                    "peerparty: dmabuf: couldn't create socket for slot {slot}; using CPU SHM frame path"
                );
                return None;
            };
            if let Some(caps) = &self.host_dmabuf_caps {
                rx.set_host_caps(Some(caps.clone()));
            }
            env.set(penv::DMABUF_SOCK, rx.sock_path());
            env.set(penv::VK_LAYER, "1");
            let existing = env
                .get("VK_ADD_IMPLICIT_LAYER_PATH")
                .map(|v| v.to_string_lossy().into_owned());
            let merged = crate::backend::linux::vk_layer::append_vk_layer_path(
                existing.as_deref(),
                layer_dir,
            );
            env.set("VK_ADD_IMPLICIT_LAYER_PATH", merged);
            let existing_implicit = env
                .get("VK_IMPLICIT_LAYER_PATH")
                .map(|v| v.to_string_lossy().into_owned());
            if let Some(merged_implicit) =
                super::merge_vk_implicit_layer_path(existing_implicit.as_deref(), layer_dir)
            {
                env.set("VK_IMPLICIT_LAYER_PATH", merged_implicit);
            }
            let gl_layer_env = env
                .get(penv::GL_LAYER)
                .map(|v| v.to_string_lossy().into_owned());
            if crate::backend::linux::vk_layer::should_preload_gl_layer(gl_layer_env.as_deref()) {
                let preload_so = crate::backend::linux::vk_layer::ld_preload_path(layer_dir);
                let existing_preload = env
                    .get("LD_PRELOAD")
                    .map(|v| v.to_string_lossy().into_owned());
                let merged_preload = crate::backend::linux::vk_layer::prepend_ld_preload(
                    existing_preload.as_deref(),
                    &preload_so,
                );
                env.set("LD_PRELOAD", merged_preload);
            }
            Some(rx)
        }

        fn configure_slot_proton(&self, slot: u32, env: &mut ChildEnv) {
            let home = env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from);
            let is_umu = super::is_umu_command(&self.command);
            if is_umu {
                super::apply_umu_env(env, &self.game_exe, slot, self.count, self.simultaneous);
            }
            let mut extra_mounts: Vec<PathBuf> = Vec::new();
            let has_compat = env
                .get("STEAM_COMPAT_DATA_PATH")
                .is_some_and(|v| !v.is_empty())
                || (is_umu && env.get("WINEPREFIX").is_some_and(|v| !v.is_empty()));
            if let Some((slot_compat, slot_pfx)) =
                crate::backend::linux::proton::compat_data_for_split_slot(
                    &self.game_exe,
                    &crate::platform::data_dir(),
                    slot,
                    self.count,
                    has_compat,
                )
            {
                let _ = std::fs::create_dir_all(&slot_compat);
                extra_mounts.push(slot_compat.clone());
                env.set(
                    "STEAM_COMPAT_DATA_PATH",
                    slot_compat.to_string_lossy().into_owned(),
                );
                let wineprefix = super::slot_wineprefix_path(&slot_compat, &slot_pfx, is_umu);
                env.set("WINEPREFIX", wineprefix.to_string_lossy().into_owned());
            }
            if slot > 0 {
                // Under Flatpak Steam, secondary split-screen slots launching concurrently
                // should not trigger pressure-vessel's runtime GC while slot 0 is running.
                env.set_default("PRESSURE_VESSEL_GC_RUNTIMES", "0");
            }
            if self.count >= 2 {
                // Keep Wine's `clip_fullscreen_window()` from grabbing the host X11/Wayland
                // pointer when a split-screen pane activates. Only patch an existing `user.reg`
                // so a fresh Proton prefix still copies its full `default_pfx/user.reg`.
                let pfx = env
                    .get("WINEPREFIX")
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
                    .or_else(|| {
                        env.get("STEAM_COMPAT_DATA_PATH")
                            .filter(|v| !v.is_empty())
                            .map(|v| PathBuf::from(v).join("pfx"))
                    })
                    .or_else(|| home.as_ref().map(|h| h.join(".wine")));
                if let Some(pfx) = pfx {
                    disable_wine_x11_pointer_grab(&pfx);
                }

                // Force XWayland/X11 over native Wine Wayland (overriding any
                // `PROTON_ENABLE_WAYLAND=1` inherited from Heroic) so split-screen window
                // positioning and capture continue to work.
                env.set("PROTON_ENABLE_WAYLAND", "0");
                if slot == 0 && env.get("DISPLAY").is_none_or(|v| v.is_empty()) {
                    eprintln!(
                        "peerparty: DISPLAY is empty while forcing PROTON_ENABLE_WAYLAND=0 for split-screen; XWayland/X11 is required for split-screen positioning and capture"
                    );
                }

                // Keep Steam's Vulkan overlay layer, preloaded `gameoverlayrenderer.so`,
                // MangoHud/vkBasalt/obs-vkcapture/Proton FSR scaling, Heroic's EOS Overlay,
                // and host steamclient overlay callbacks from conflicting with split-screen
                // slots, and disable Proton's Xalia gamepad-to-UI shim so launchers don't
                // react across slots.
                env.set_default("DISABLE_VK_LAYER_VALVE_steam_overlay_1", "1");
                env.set_default("PRESSURE_VESSEL_REMOVE_GAME_OVERLAY", "1");
                env.set_default("DISABLE_MANGOHUD", "1");
                env.set_default("DISABLE_VKBASALT", "1");
                env.set_default("DISABLE_OBS_VKCAPTURE", "1");
                // Override ambient `WINE_FULLSCREEN_FSR=1` inherited from launchers
                // (FSR is off when unset, so `set_default` would be a no-op).
                env.set_if_not_explicit("WINE_FULLSCREEN_FSR", "0");
                env.set_if_not_explicit("SteamOverlayGameId", "");
                env.set_default("PROTON_USE_XALIA", "0");
                let existing_overrides = env
                    .get("WINEDLLOVERRIDES")
                    .map(|v| v.to_string_lossy().into_owned());
                let merged_overrides = super::append_wine_dll_overrides(
                    existing_overrides.as_deref(),
                    &["EOSOVH-Win64-Shipping=d", "EOSOVH-Win32-Shipping=d"],
                );
                env.set("WINEDLLOVERRIDES", merged_overrides);
                if let Some(existing_preload) = env
                    .get("LD_PRELOAD")
                    .map(|v| v.to_string_lossy().into_owned())
                {
                    let filtered = crate::backend::linux::vk_layer::strip_mangohud_ld_preload(
                        Some(&existing_preload),
                    );
                    match crate::backend::linux::vk_layer::strip_obs_glcapture_ld_preload(
                        filtered.as_deref(),
                    ) {
                        Some(kept) => env.set("LD_PRELOAD", kept),
                        None => env.remove("LD_PRELOAD"),
                    }
                }
                if slot == 0 && !self.split.no_cpu_balance {
                    let has_gamemode_cmd = self.command.iter().any(|arg| {
                        Path::new(arg)
                            .file_name()
                            .is_some_and(|n| n == "gamemoderun")
                    });
                    let preload_str = env
                        .get("LD_PRELOAD")
                        .map(|v| v.to_string_lossy().into_owned());
                    if has_gamemode_cmd
                        || crate::backend::linux::vk_layer::has_gamemode_preload(
                            preload_str.as_deref(),
                        )
                    {
                        eprintln!(
                            "peerparty: GameMode detected with split-screen CPU balancing; set pin_cores=no in gamemode.ini if gamemoded overrides per-slot core pinning"
                        );
                    }
                }

                let data_dir = crate::platform::data_dir();
                // Isolate PROTON_LOG output per slot so later slots don't unlink earlier
                // slots' `steam-$SteamGameId.log` files.
                if env
                    .get("PROTON_LOG")
                    .is_some_and(|v| !v.is_empty() && v != "0")
                {
                    let base = env
                        .get("PROTON_LOG_DIR")
                        .filter(|v| !v.is_empty())
                        .map(PathBuf::from);
                    let slot_log_dir = crate::backend::linux::proton::proton_log_dir_for_slot(
                        base.as_deref(),
                        home.as_deref(),
                        &data_dir,
                        slot,
                    );
                    if std::fs::create_dir_all(&slot_log_dir).is_ok() {
                        extra_mounts.push(slot_log_dir.clone());
                        env.set("PROTON_LOG_DIR", slot_log_dir);
                    }
                }
                if !self.split.no_cpu_balance
                    && !env.is_set("WINE_CPU_TOPOLOGY")
                    && let Some((cpus, _)) =
                        crate::host::perf::slot_cpu_partition(slot as usize, self.count as usize)
                    && let Some(topo) = crate::host::perf::format_proton_cpu_topology(&cpus)
                {
                    env.set_default("PROTON_CPU_TOPOLOGY", topo);
                }
                for (var, dir) in crate::backend::linux::proton::shared_shader_cache_env(
                    &self.game_exe,
                    &data_dir,
                    slot,
                ) {
                    if !env.is_set(var) && std::fs::create_dir_all(&dir).is_ok() {
                        if var == "VKD3D_SHADER_CACHE_PATH" && slot > 0 {
                            crate::backend::linux::proton::seed_vkd3d_slot_cache(
                                &self.game_exe,
                                &data_dir,
                                slot,
                            );
                        }
                        extra_mounts.push(dir.clone());
                        env.set_default(var, dir.to_string_lossy().into_owned());
                    }
                }
            }
            if !extra_mounts.is_empty() {
                let refs: Vec<&Path> = extra_mounts.iter().map(PathBuf::as_path).collect();
                if let Some(mounts) = crate::backend::linux::proton::compat_mounts_for_paths(
                    home.as_deref().unwrap_or_else(|| Path::new("")),
                    &refs,
                ) {
                    let existing = env
                        .get("STEAM_COMPAT_MOUNTS")
                        .map(|s| s.to_string_lossy().into_owned());
                    let merged = crate::backend::linux::proton::merge_compat_mounts(
                        existing.as_deref(),
                        &mounts,
                    );
                    if !merged.is_empty() {
                        env.set("STEAM_COMPAT_MOUNTS", merged);
                    }
                    if is_umu {
                        let existing_rw = env
                            .get("PRESSURE_VESSEL_FILESYSTEMS_RW")
                            .map(|s| s.to_string_lossy().into_owned());
                        let merged_rw =
                            super::merge_pressure_vessel_rw(existing_rw.as_deref(), &mounts);
                        if !merged_rw.is_empty() {
                            env.set("PRESSURE_VESSEL_FILESYSTEMS_RW", merged_rw);
                        }
                    }
                }
            }
        }

        fn configure_slot_audio(&self, slot: u32, env: &mut ChildEnv) -> SlotAudioEnv {
            // Stamp each split-screen copy with session+slot PipeWire/PulseAudio metadata
            // so streams survive `pressure-vessel` PID namespaces and never pollute
            // WirePlumber's solo-launch `restore-stream` profile.
            let pulse_tag = format!(
                "peerparty.session={} peerparty.slot={slot} application.id=peerparty.slot.{slot}",
                self.host_pid
            );
            let merged_pulse_prop = match env.get("PULSE_PROP") {
                Some(prev) if !prev.is_empty() => {
                    format!("{} {pulse_tag}", prev.to_string_lossy())
                }
                _ => pulse_tag,
            };
            env.set("PULSE_PROP", merged_pulse_prop.clone());
            let pw_props = format!(
                "{{ peerparty.session = {} peerparty.slot = {slot} }}",
                self.host_pid
            );
            env.set_default("PIPEWIRE_PROPS", pw_props.clone());

            let mut chosen_sink: Option<String> = None;
            let slot_tok = self
                .split
                .audio_outputs
                .get(slot as usize)
                .map(String::as_str)
                .unwrap_or("");
            let target = crate::host::audio::SlotAudioTarget::from_token(
                slot_tok,
                self.split.audio_per_display,
            );
            match &target {
                crate::host::audio::SlotAudioTarget::Sink(s) => {
                    chosen_sink = Some(s.clone());
                }
                crate::host::audio::SlotAudioTarget::FollowDisplay => {
                    if let Some(snap) = &self.initial_audio_snap {
                        let mon_idx = self
                            .slots
                            .get(slot as usize)
                            .map_or(0, |s| usize::from(s.monitor))
                            .min(self.monitors.len().saturating_sub(1));
                        chosen_sink = super::resolve_initial_display_sink(
                            &snap.routes,
                            &self.monitor_names,
                            mon_idx,
                        );
                    }
                }
                crate::host::audio::SlotAudioTarget::SystemDefault => {}
            }
            if let Some(sink) = &chosen_sink {
                env.set_default("PULSE_SINK", sink.clone());
                env.set_default("PIPEWIRE_NODE", sink.clone());
            }
            SlotAudioEnv {
                chosen_sink,
                target,
                merged_pulse_prop,
                pw_props,
            }
        }

        fn spawn_slot(
            &self,
            slot: u32,
            pane: Option<peerparty_protocol::session::PaneRect>,
            virt: Option<(u32, u32)>,
            initial_snap: Option<peerparty_protocol::input_shm::InputSnapshot>,
        ) -> Result<SessionLaunch, LaunchError> {
            let mut env = self.base_env.clone();
            if slot == 0 {
                env.remove(penv::COPY_SAVES);
            }
            let pipe =
                host::pipe::Pipe::for_game(env.get(penv::IPC).as_deref()).ok_or_else(|| {
                    LaunchError::Other(format!(
                        "couldn't create IPC socket for player {}",
                        slot + 1
                    ))
                })?;
            launch::connect(&mut env, &pipe);
            let spec = self.build_slot_spec(slot, pane, virt, &mut env);

            let mut input_block = (self.count > 1)
                .then(|| host::create_input_block_for_slot(slot, &pipe))
                .flatten();
            if let Some(b) = &mut input_block {
                if let Some(snap) = &initial_snap {
                    b.publish(snap);
                }
                env.set(penv::INPUT_SHM, b.name.clone());
            }
            let dmabuf = self.setup_slot_dmabuf(slot, &mut env);

            let slot_cmd = crate::backend::linux::proton::command_for_split_slot(
                &self.command,
                slot,
                self.count,
                self.simultaneous,
            );
            self.configure_slot_proton(slot, &mut env);
            let audio_env = self.configure_slot_audio(slot, &mut env);

            let mut cmd = std::process::Command::new(&slot_cmd[0]);
            cmd.args(&slot_cmd[1..]);
            env.apply(&mut cmd);
            cmd.process_group(0);
            let mut child = cmd.spawn().map_err(|e| {
                LaunchError::os(format!("{}: {e}", Path::new(&slot_cmd[0]).display()), &e)
            })?;
            let pid = child.id();
            if self.audio_routing_any {
                crate::launch::shell_note(&format!(
                    "[audio-route] spawn P{} launch_pid={pid} target={:?} initial_sink={:?} PULSE_PROP={:?} PIPEWIRE_PROPS={:?}",
                    slot + 1,
                    audio_env.target,
                    audio_env.chosen_sink.as_deref().unwrap_or("<default>"),
                    audio_env.merged_pulse_prop,
                    audio_env.pw_props
                ));
            }
            eprintln!(
                "peerparty: session: started player {}/{} (pid {pid}, bin={}{})",
                slot + 1,
                self.count,
                Path::new(&slot_cmd[0])
                    .file_name()
                    .map(|n| n.to_string_lossy())
                    .unwrap_or_default(),
                if slot_cmd != self.command {
                    ", proton verb=run"
                } else {
                    ""
                },
            );
            if !self.split.no_cpu_balance && self.count >= 2 {
                apply_cpu_affinity(pid, slot, self.count);
            }
            let started = Instant::now();
            let ended = Arc::new(AtomicBool::new(false));
            let done = ended.clone();
            // How long this copy ran, its own clock.
            let waiter = std::thread::spawn(move || {
                let status = child.wait();
                done.store(true, Ordering::SeqCst);
                host::notify_ended();
                (status, started.elapsed())
            });
            self.shared_pids.lock().push((pid, ended.clone()));
            self.shared_waiters.lock().push((pid, waiter));
            let stop = GroupStop {
                pid,
                ended: ended.clone(),
            };
            Ok(SessionLaunch {
                process: ended,
                pid,
                pipe,
                spec,
                input: self.split.input(slot),
                input_block,
                dmabuf,
                stop: Some(Box::new(stop)),
            })
        }
    }

    fn initial_slot_geometry(
        panes: &[(host::MonitorBounds, peerparty_protocol::session::PaneRect)],
        slots: &[peerparty_protocol::session::PaneSlot],
        slot: u32,
        render_scale: u8,
        count: u32,
    ) -> (
        Option<peerparty_protocol::session::PaneRect>,
        Option<(u32, u32)>,
    ) {
        let pane = panes
            .get(slot as usize)
            .map(|&(b, p)| peerparty_protocol::session::PaneRect {
                x: b.x.saturating_add(p.x),
                y: b.y.saturating_add(p.y),
                width: p.width,
                height: p.height,
            });
        let virt = pane.and_then(|p| {
            let b = panes.get(slot as usize)?.0;
            let (w, h) = slots.get(slot as usize)?.aspect.size_for(
                p,
                slots[slot as usize].fit,
                b.width,
                b.height,
            );
            Some(peerparty_protocol::session::scale_dimensions_for(
                w,
                h,
                render_scale,
                count as usize,
            ))
        });
        (pane, virt)
    }

    fn collect_session_exits(
        waiters: Vec<(u32, Waiter)>,
        log_dir: &Path,
        exe: &Path,
    ) -> Result<Exited, LaunchError> {
        // The first player's exit, unless another player's game ended with an error.
        // Share a single bounded deadline across all waiters so a wedged child never
        // delays teardown linearly with player count.
        const WAITER_JOIN_TIMEOUT: Duration = Duration::from_secs(3);
        let until = Instant::now() + WAITER_JOIN_TIMEOUT;
        let mut exits = Vec::with_capacity(waiters.len());
        for (i, (pid, waiter)) in waiters.into_iter().enumerate() {
            while !waiter.is_finished() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(20));
            }
            if !waiter.is_finished() {
                // Collect and signal `/proc` descendants before killing `bwrap` so
                // `pv-adverb` is not reparented away before the PPID walk completes.
                kill_descendants(pid, libc::SIGKILL);
                unsafe { libc::kill(-(pid as libc::pid_t), libc::SIGKILL) };
                launch::shell_note(&format!(
                    "session: player {} (pid {pid}) waiter did not exit within {}s; detaching",
                    i + 1,
                    WAITER_JOIN_TIMEOUT.as_secs()
                ));
                exits.push(launch::report_exit(log_dir, exe, pid, Some(137), None));
                continue;
            }
            let (status, ran) = waiter
                .join()
                .map_err(|_| LaunchError::Other("waiting for the game failed".into()))?;
            let status =
                status.map_err(|e| LaunchError::Other(format!("waiting for the game: {e}")))?;
            let code = status
                .code()
                .map(|c| c as u32)
                .or_else(|| status.signal().map(|s| 128 + s as u32));
            if code != Some(0) {
                eprintln!(
                    "peerparty: player {}'s game ended with {}",
                    i + 1,
                    code.map_or("no exit code".into(), |c| format!("exit code {c}"))
                );
            }
            exits.push(launch::report_exit(log_dir, exe, pid, code, Some(ran)));
        }
        let first = exits.first().map_or(Exited(Some(0)), |e| Exited(e.0));
        Ok(if first.0 == Some(0) {
            exits.into_iter().find(|e| e.0 != Some(0)).unwrap_or(first)
        } else {
            first
        })
    }

    pub fn start_session(
        t: Target,
        mut base_env: ChildEnv,
        split: &SplitScreen,
        prefs: Prefs,
        log_dir: &Path,
        _root: Option<&Path>,
    ) -> Result<Exited, LaunchError> {
        launch::set_log_dir(log_dir);
        let count = split.instances.clamp(1, SplitScreen::MAX_INSTANCES);
        let command = prepare_command(&t, &mut base_env);

        let monitors = host::initial_session_monitors(split.monitor);
        let monitor_info = host::MonitorBounds::all_info();
        let monitor_names: Vec<Option<String>> = monitors
            .iter()
            .map(|b| {
                monitor_info
                    .iter()
                    .find(|m| m.bounds == *b)
                    .or_else(|| {
                        monitor_info
                            .iter()
                            .find(|m| m.bounds.x == b.x && m.bounds.y == b.y)
                    })
                    .filter(|m| !m.name.is_empty())
                    .map(|m| m.name.clone())
            })
            .collect();
        let bounds = monitors[0];
        let compositor = base_env
            .get(penv::COMPOSITOR)
            .map(|v| v.to_string_lossy().into_owned());
        let slots = split.layout.to_slots_for(count as usize, monitors.len());
        let panes: Vec<(host::MonitorBounds, peerparty_protocol::session::PaneRect)> = slots
            .iter()
            .map(|sl| {
                let b = monitors[usize::from(sl.monitor).min(monitors.len().saturating_sub(1))];
                (b, sl.rect.to_pane_rect(b.width, b.height))
            })
            .collect();

        let all_inputs: Vec<launch::SlotInput> = (0..count).map(|s| split.input(s)).collect();
        if is_unified_launch_canceled() {
            return Ok(Exited(Some(0)));
        }
        let mut prewarmed_input = (count > 1).then(|| host::PrewarmedInput::prepare(&all_inputs));
        let simultaneous = count <= 1 || split.stagger == launch::StaggerMode::Fixed(0);
        let initial_count = if simultaneous { count } else { 1 };

        let shared_waiters: Arc<peerparty_core::sync::Mutex<Vec<(u32, Waiter)>>> = Arc::new(
            peerparty_core::sync::Mutex::new(Vec::with_capacity(count as usize)),
        );
        let shared_pids: Arc<peerparty_core::sync::Mutex<Vec<(u32, Arc<AtomicBool>)>>> = Arc::new(
            peerparty_core::sync::Mutex::new(Vec::with_capacity(count as usize)),
        );

        let audio_routing_any = split.audio_per_display
            || split
                .audio_outputs
                .iter()
                .take(count as usize)
                .any(|s| !s.trim().is_empty());
        let initial_audio_snap = (audio_routing_any || monitors.len() >= 2)
            .then(crate::backend::linux::audio_map::resolve_live_snapshot);
        let use_dmabuf = !compositor.as_deref().is_some_and(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "pixels" | "dwm" | "off" | "none"
            )
        });
        let vk_layer_dir = use_dmabuf
            .then(|| {
                crate::backend::linux::vk_layer::stage_layer(
                    env::current_exe().ok().as_deref(),
                    &crate::platform::data_dir(),
                )
            })
            .flatten();
        let cpu_cores = if !split.no_cpu_balance && count >= 2 {
            let total = std::thread::available_parallelism()
                .map(|n| n.get() as u32)
                .unwrap_or(0);
            super::recommended_worker_cores(total, count)
        } else {
            None
        };

        let host_dmabuf_caps = vk_layer_dir
            .is_some()
            .then(peerparty_launcher_gfx::vkblit::probe_host_dmabuf_caps)
            .flatten();

        let ctx = Arc::new(SlotSpawnContext {
            command,
            base_env,
            game_exe: t.exe.clone(),
            split: split.clone(),
            compositor: compositor.clone(),
            monitors: monitors.clone(),
            monitor_names,
            slots: slots.clone(),
            count,
            simultaneous,
            host_pid: std::process::id(),
            audio_routing_any,
            initial_audio_snap,
            vk_layer_dir,
            host_dmabuf_caps,
            cpu_cores,
            shared_waiters: shared_waiters.clone(),
            shared_pids: shared_pids.clone(),
        });

        let mut launches = Vec::with_capacity(initial_count as usize);
        for slot in 0..initial_count {
            if is_unified_launch_canceled() {
                let pids = std::mem::take(&mut *shared_pids.lock());
                let waiters = std::mem::take(&mut *shared_waiters.lock());
                stop_and_wait_copies(&pids, waiters);
                return Ok(Exited(Some(0)));
            }
            let (pane, virt) =
                initial_slot_geometry(&panes, &slots, slot, split.render_scale, count);
            let initial_snap = prewarmed_input
                .as_mut()
                .map(|p| p.initial_snapshot(slot as usize));
            match ctx.spawn_slot(slot, pane, virt, initial_snap) {
                Ok(l) => launches.push(l),
                Err(e) => {
                    let pids = std::mem::take(&mut *shared_pids.lock());
                    let waiters = std::mem::take(&mut *shared_waiters.lock());
                    return Err(abandon(&pids, waiters, e));
                }
            }
        }

        let spawner: Option<host::PendingSpawner> = (!simultaneous).then(|| {
            let ctx = ctx.clone();
            Box::new(move |slot, pane, virt, initial_snap| {
                ctx.spawn_slot(slot, pane, virt, initial_snap)
                    .map_err(|e| e.to_string())
            }) as host::PendingSpawner
        });

        launch::remember(&t.listed);
        let _control = control::listen(|| false, host::close_session);
        let look = host::SessionLook {
            layout: split.layout.clone(),
            bounds,
            monitors,
            dwm: compositor
                .as_deref()
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("dwm")),
            pixels: host::pixel_frames(compositor.as_deref()),
            no_kbm: split.no_kbm,
            stagger: split.stagger,
            sync: !split.no_sync,
            render_scale: split.render_scale,
            upscale: !split.no_upscale,
            fps: split.fps,
            vram_budget: !split.no_vram_budget,
            cpu_balance: !split.no_cpu_balance,
            total_count: count as usize,
            all_inputs,
            prewarmed_input,
            audio_per_display: split.audio_per_display,
            audio_outputs: split.audio_outputs.clone(),
            backend: crate::ui::backend(),
        };
        host::run_session(launches, look, spawner, &t.exe, prefs, false);

        let waiters = std::mem::take(&mut *shared_waiters.lock());
        collect_session_exits(waiters, log_dir, &t.exe)
    }

    type Waiter = std::thread::JoinHandle<(std::io::Result<std::process::ExitStatus>, Duration)>;

    /// Sends `sig` to any live Linux descendant processes of `root_pid` discovered via `/proc`,
    /// catching children (such as `pressure-vessel` / `setsid` Wine helpers) that moved into a
    /// separate process group outside `-root_pid`.
    #[cfg(target_os = "linux")]
    fn kill_descendants(root_pid: u32, sig: libc::c_int) {
        let self_pid = std::process::id();
        let Ok(rd) = std::fs::read_dir("/proc") else {
            return;
        };
        let mut children: std::collections::HashMap<u32, Vec<u32>> =
            std::collections::HashMap::new();
        for entry in rd.flatten() {
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|s| s.parse::<u32>().ok())
            else {
                continue;
            };
            if pid <= 1 || pid == self_pid {
                continue;
            }
            if let Ok(stat) = std::fs::read_to_string(entry.path().join("stat"))
                && let Some(ppid) = super::parse_proc_ppid(&stat)
            {
                children.entry(ppid).or_default().push(pid);
            }
        }
        for k in super::collect_descendants(root_pid, self_pid, &children) {
            unsafe { libc::kill(k as libc::pid_t, sig) };
        }
    }

    #[cfg(not(target_os = "linux"))]
    fn kill_descendants(_root_pid: u32, _sig: libc::c_int) {}

    fn is_unified_launch_canceled() -> bool {
        peerparty_launcher_rt::shell_state::is_unified_shell_mode()
            && peerparty_launcher_rt::shell_state::take_close_asked()
    }

    fn stop_and_wait_copies(pids: &[(u32, Arc<AtomicBool>)], waiters: Vec<(u32, Waiter)>) {
        for (pid, ended) in pids {
            if !ended.load(Ordering::SeqCst) {
                kill_descendants(*pid, libc::SIGKILL);
                unsafe { libc::kill(-(*pid as libc::pid_t), libc::SIGKILL) };
            }
        }
        let until = Instant::now() + Duration::from_secs(3);
        for (_, w) in waiters {
            while !w.is_finished() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(20));
            }
            if w.is_finished() {
                let _ = w.join();
            }
        }
    }

    /// A session that couldn't start every copy: the ones started go (their whole process
    /// groups), and are waited for up to a bounded deadline.
    fn abandon(
        pids: &[(u32, Arc<AtomicBool>)],
        waiters: Vec<(u32, Waiter)>,
        e: LaunchError,
    ) -> LaunchError {
        stop_and_wait_copies(pids, waiters);
        e
    }

    /// Closes one copy of a session: its process group (the game and what it started).
    struct GroupStop {
        pid: u32,
        ended: Arc<AtomicBool>,
    }

    impl host::StopCopy for GroupStop {
        fn ask(&self, _known: u64) -> usize {
            if self.ended.load(Ordering::SeqCst) {
                return 0;
            }
            // Signal descendants (`pv-adverb` / Proton / Wine inside `bwrap --new-session`)
            // alongside the process group so `pv-adverb` performs graceful subreaper teardown.
            kill_descendants(self.pid, libc::SIGTERM);
            unsafe { libc::kill(-(self.pid as libc::pid_t), libc::SIGTERM) };
            1
        }

        fn force(&self) {
            if !self.ended.load(Ordering::SeqCst) {
                // Collect and signal `/proc` descendants before killing `bwrap` so
                // `pv-adverb` is not reparented away before the PPID walk completes.
                kill_descendants(self.pid, libc::SIGKILL);
                unsafe { libc::kill(-(self.pid as libc::pid_t), libc::SIGKILL) };
            }
        }
    }

    fn close_group(pid: u32, ended: Arc<AtomicBool>) {
        if ended.load(Ordering::SeqCst) {
            return;
        }
        let group = -(pid as libc::pid_t);
        kill_descendants(pid, libc::SIGTERM);
        unsafe { libc::kill(group, libc::SIGTERM) };
        std::thread::spawn(move || {
            for _ in 0..50 {
                std::thread::sleep(Duration::from_millis(100));
                if ended.load(Ordering::SeqCst) {
                    return;
                }
            }
            if !ended.load(Ordering::SeqCst) {
                kill_descendants(pid, libc::SIGKILL);
                unsafe { libc::kill(group, libc::SIGKILL) };
            }
        });
    }
}

/// Resolves `(compositor_capture, focus_spoof)` for a Linux session slot from the
/// player count and `PEERPARTY_COMPOSITOR` setting. Compositor capture places the
/// session window in front of the game's real window, so `focus_spoof` must be
/// enabled even for 1 player.
fn slot_capture_and_focus_spoof(count: u32, compositor: Option<&str>) -> (bool, bool) {
    let compositor_capture = !compositor.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "dwm" | "off" | "none"
        )
    });
    let focus_spoof = count > 1 || compositor_capture;
    (compositor_capture, focus_spoof)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// Where Windows' peerparty.exe is in these tests.
    fn test_exe() -> PathBuf {
        PathBuf::from("/opt/peerparty/peerparty.exe")
    }

    fn os(v: &[&str]) -> Vec<OsString> {
        v.iter().map(OsString::from).collect()
    }

    #[test]
    fn unix_paths_are_on_wines_drive_z() {
        assert_eq!(
            linux_to_wine_path(Path::new("/run/user/1000/peerparty/frame-1.bin")),
            r"Z:\run\user\1000\peerparty\frame-1.bin"
        );
        assert_eq!(
            linux_to_wine_path(Path::new("/home/player/Games/Lantern Keep/Lantern.exe")),
            r"Z:\home\player\Games\Lantern Keep\Lantern.exe"
        );
        assert_eq!(linux_to_wine_path(Path::new("logs/today")), r"logs\today");
        assert_eq!(
            linux_to_wine_path(Path::new("//server/share")),
            r"\\server\share"
        );
    }

    /// In Steam's Proton chain the game is the first Windows program; its own arguments
    /// stay after it, and peerparty.exe starts it.
    #[test]
    fn the_game_in_steams_command_is_started_by_peerparty_exe() {
        let command = os(&[
            "/home/player/.local/share/Steam/ubuntu12_32/reaper",
            "SteamLaunch",
            "AppId=1234570",
            "--",
            "/home/player/.local/share/Steam/steamapps/common/Proton 9.0/proton",
            "waitforexitandrun",
            "/home/player/Games/Lantern Keep/Lantern.exe",
            "-windowed",
            "save.exe",
        ]);
        let exists = |p: &Path| p.to_string_lossy().contains("Lantern");
        assert_eq!(game_exe_in(&command, exists), Some(6));
        let empty_wine = inject_via(
            &os(&["/home/player/Games/Lantern.exe"]),
            0,
            &test_exe(),
            Some(OsStr::new("")),
        );
        assert_eq!(empty_wine[0], OsString::from("wine"));
        let wrapped = inject_via(&command, 6, &test_exe(), None);
        assert_eq!(&wrapped[..6], &command[..6], "Proton's part is as it was");
        assert_eq!(
            &wrapped[6..],
            &os(&[
                "/opt/peerparty/peerparty.exe",
                "--hosted",
                r"Z:\home\player\Games\Lantern Keep\Lantern.exe",
                "-windowed",
                "save.exe"
            ])[..]
        );
        assert_eq!(
            game_exe_in(&os(&["/usr/bin/native-game", "--fast"]), |_| true),
            None
        );
    }

    /// A Windows program on its own runs under Wine (or the runner named).
    #[test]
    fn a_plain_windows_program_runs_under_wine() {
        let command = os(&["/games/Tidewatch/Tidewatch.EXE", "-x"]);
        assert_eq!(game_exe_in(&command, |_| true), Some(0));
        assert_eq!(
            inject_via(&command, 0, &test_exe(), None),
            os(&[
                "wine",
                "/opt/peerparty/peerparty.exe",
                "--hosted",
                r"Z:\games\Tidewatch\Tidewatch.EXE",
                "-x"
            ])
        );
        assert_eq!(
            inject_via(
                &command,
                0,
                &test_exe(),
                Some(OsStr::new("/opt/wine/bin/wine"))
            )[0],
            "/opt/wine/bin/wine"
        );
        assert!(is_windows_program(b"MZ\x90\0") && !is_windows_program(b"\x7fELF"));
    }

    /// The hook's paths go into the environment as Wine names them; unset or relative
    /// ones are left alone.
    #[test]
    fn the_hooks_paths_are_wines() {
        let get = |k: &str| match k {
            "PEERPARTY_LOG_DIR" => Some(OsString::from("/tmp/peerparty/logs")),
            "PEERPARTY_GAME_ROOT" => Some(OsString::from("relative/root")),
            _ => None,
        };
        assert_eq!(
            wine_paths(
                &[
                    "PEERPARTY_LOG_DIR",
                    "PEERPARTY_GAME_ROOT",
                    "PEERPARTY_OTHER"
                ],
                get
            ),
            // On Windows a path starting with `/` isn't absolute: nothing to change there.
            if cfg!(unix) {
                vec![(
                    "PEERPARTY_LOG_DIR".to_string(),
                    r"Z:\tmp\peerparty\logs".to_string(),
                )]
            } else {
                vec![]
            }
        );
    }

    #[test]
    fn the_hooks_path_lists_are_wines() {
        let get = |k: &str| match k {
            "PEERPARTY_SAVE_PATHS" => Some(OsString::from(r"/home/deck/Saves; C:\Games\Save;")),
            "PEERPARTY_SHARED_SAVE_PATHS" => Some(OsString::from(r"C:\Shared;relative/dir")),
            _ => None,
        };
        assert_eq!(
            wine_path_lists(
                &[
                    "PEERPARTY_SAVE_PATHS",
                    "PEERPARTY_SHARED_SAVE_PATHS",
                    "PEERPARTY_OTHER"
                ],
                get
            ),
            if cfg!(unix) {
                vec![(
                    "PEERPARTY_SAVE_PATHS".to_string(),
                    r"Z:\home\deck\Saves;C:\Games\Save".to_string(),
                )]
            } else {
                vec![]
            }
        );
    }

    #[test]
    fn proc_ppid_and_descendants_handle_parens_cycles_and_self() {
        assert_eq!(
            parse_proc_ppid("4200 (foo (bar)) S 3100 3100 3100"),
            Some(3100)
        );
        assert_eq!(parse_proc_ppid("1 (init) S 0 0 0"), None);
        assert_eq!(parse_proc_ppid("malformed"), None);

        let mut tree = std::collections::HashMap::new();
        tree.insert(100, vec![200, 300, 999]);
        tree.insert(200, vec![400, 1, 100]); // includes pid 1 and cycle back to root
        tree.insert(400, vec![500]);
        let mut got = collect_descendants(100, 999, &tree);
        got.sort_unstable();
        assert_eq!(got, vec![200, 300, 400, 500]);
    }

    #[test]
    fn recommended_worker_cores_matches_fair_share_rules() {
        assert_eq!(recommended_worker_cores(4, 2), None);
        assert_eq!(recommended_worker_cores(8, 2), Some(4));
        assert_eq!(recommended_worker_cores(16, 2), Some(8));
        assert_eq!(recommended_worker_cores(16, 4), Some(4));
        assert_eq!(recommended_worker_cores(12, 4), Some(4));
        assert_eq!(recommended_worker_cores(16, 1), None);
        assert_eq!(recommended_worker_cores(0, 2), None);
        assert_eq!(recommended_worker_cores(16, 8), Some(2));
    }

    #[test]
    fn wine_fullscreen_hack_disabled_only_when_compositor_capture_resizes_pane() {
        assert!(should_disable_wine_fullscreen_hack(
            true,
            Some((960, 1080)),
            Some((1920, 1080))
        ));
        assert!(should_disable_wine_fullscreen_hack(
            true,
            Some((1280, 720)),
            Some((1920, 1080))
        ));
        // Native monitor size matches virtual size: no resize conflict.
        assert!(!should_disable_wine_fullscreen_hack(
            true,
            Some((1920, 1080)),
            Some((1920, 1080))
        ));
        // Compositor capture disabled: leave Proton fullscreen hack untouched.
        assert!(!should_disable_wine_fullscreen_hack(
            false,
            Some((960, 1080)),
            Some((1920, 1080))
        ));
        assert!(!should_disable_wine_fullscreen_hack(
            true,
            None,
            Some((1920, 1080))
        ));
        assert!(!should_disable_wine_fullscreen_hack(
            true,
            Some((0, 1080)),
            Some((1920, 1080))
        ));
    }

    #[test]
    fn patch_wine_user_reg_x11_grab_updates_appends_and_is_idempotent() {
        // Missing section: appends cleanly with both keys.
        let base = concat!(
            "WINE REGISTRY Version 2\n\n",
            "[Software\\\\Wine\\\\Direct3D] 1700000000\n",
            "\"csmt\"=dword:00000001\n",
        );
        let added = patch_wine_user_reg_x11_grab(base);
        assert!(added.contains(
            "[Software\\\\Wine\\\\X11 Driver]\n\"GrabFullscreen\"=\"N\"\n\"GrabPointer\"=\"N\"\n"
        ));
        assert_eq!(patch_wine_user_reg_x11_grab(&added), added);

        // Existing section with Y values + other keys + timestamp: updates in place and preserves rest.
        let existing = concat!(
            "WINE REGISTRY Version 2\n\n",
            "[Software\\\\Wine\\\\X11 Driver] 1700000000\n",
            "\"Managed\"=\"Y\"\n",
            "\"GrabPointer\"=\"Y\"\n",
            "\"GrabFullscreen\"=\"Y\"\n\n",
            "[Software\\\\Wine\\\\DirectSound] 1700000000\n",
            "\"MaxShadowSize\"=\"2\"\n",
        );
        let updated = patch_wine_user_reg_x11_grab(existing);
        assert!(updated.contains("[Software\\\\Wine\\\\X11 Driver] 1700000000\n"));
        assert!(updated.contains("\"Managed\"=\"Y\"\n"));
        assert!(updated.contains("\"GrabPointer\"=\"N\"\n"));
        assert!(updated.contains("\"GrabFullscreen\"=\"N\"\n"));
        assert!(!updated.contains("\"GrabPointer\"=\"Y\""));
        assert!(!updated.contains("\"GrabFullscreen\"=\"Y\""));
        assert!(updated.contains("[Software\\\\Wine\\\\DirectSound] 1700000000\n"));
        assert_eq!(patch_wine_user_reg_x11_grab(&updated), updated);

        // Existing section with only one key: inserts the missing key before the next section.
        let partial = concat!(
            "WINE REGISTRY Version 2\n\n",
            "[Software\\\\Wine\\\\X11 Driver] 1700000000\n",
            "\"GrabPointer\"=\"Y\"\n\n",
            "[Software\\\\Wine\\\\Other]\n",
        );
        let completed = patch_wine_user_reg_x11_grab(partial);
        assert!(completed.contains(
            "\"GrabPointer\"=\"N\"\n\"GrabFullscreen\"=\"N\"\n\n[Software\\\\Wine\\\\Other]\n"
        ));
        assert_eq!(patch_wine_user_reg_x11_grab(&completed), completed);
    }

    #[test]
    fn container_runtime_mount_skips_tmp_only() {
        assert_eq!(container_runtime_mount(Path::new("/tmp")), None);
        assert_eq!(
            container_runtime_mount(Path::new("/tmp/peerparty-1000")),
            None
        );
        assert_eq!(
            container_runtime_mount(Path::new("/mnt/fast/peerparty-rt")),
            Some(Path::new("/mnt/fast/peerparty-rt"))
        );
        assert_eq!(
            container_runtime_mount(Path::new("/tmpfs-custom/peerparty")),
            Some(Path::new("/tmpfs-custom/peerparty"))
        );
    }

    #[test]
    fn merge_vk_implicit_layer_path_only_sets_when_already_non_empty() {
        let dir = Path::new("/home/player/.local/share/peerparty/vk_layer");
        assert_eq!(merge_vk_implicit_layer_path(None, dir), None);
        assert_eq!(merge_vk_implicit_layer_path(Some(""), dir), None);
        assert_eq!(merge_vk_implicit_layer_path(Some("   "), dir), None);
        assert_eq!(
            merge_vk_implicit_layer_path(Some("/usr/share/vulkan/implicit_layer.d"), dir),
            Some(
                "/usr/share/vulkan/implicit_layer.d:/home/player/.local/share/peerparty/vk_layer"
                    .to_string()
            )
        );
        assert_eq!(
            merge_vk_implicit_layer_path(
                Some(
                    "/usr/share/vulkan/implicit_layer.d:/home/player/.local/share/peerparty/vk_layer"
                ),
                dir
            ),
            Some(
                "/usr/share/vulkan/implicit_layer.d:/home/player/.local/share/peerparty/vk_layer"
                    .to_string()
            )
        );
    }

    #[test]
    fn resolve_initial_display_sink_matches_connector_name_when_monitor_order_is_rotated() {
        use peerparty_launcher_sys::linux_audio_map::DisplayAudioRoute;

        let routes = vec![
            DisplayAudioRoute {
                connector: "eDP-1".into(),
                sink_name: Some("deck-speakers".into()),
                ..DisplayAudioRoute::default()
            },
            DisplayAudioRoute {
                connector: "DP-1".into(),
                sink_name: Some("tv-hdmi".into()),
                ..DisplayAudioRoute::default()
            },
            DisplayAudioRoute {
                connector: "HDMI-A-1".into(),
                sink_name: None,
                ..DisplayAudioRoute::default()
            },
        ];

        // Session rotated monitor 0 to the external TV (DP-1) and monitor 1 to eDP-1.
        let rotated = vec![Some("DP-1".to_string()), Some("eDP-1".to_string())];
        assert_eq!(
            resolve_initial_display_sink(&routes, &rotated, 0).as_deref(),
            Some("tv-hdmi")
        );
        assert_eq!(
            resolve_initial_display_sink(&routes, &rotated, 1).as_deref(),
            Some("deck-speakers")
        );

        // A known connector with no audio sink must return None, not another monitor's sink.
        let speakerless = vec![Some("HDMI-A-1".to_string())];
        assert_eq!(resolve_initial_display_sink(&routes, &speakerless, 0), None);

        // When connector names are unavailable, fall back to positional lookup.
        let unnamed = vec![None, None];
        assert_eq!(
            resolve_initial_display_sink(&routes, &unnamed, 0).as_deref(),
            Some("deck-speakers")
        );
        assert_eq!(
            resolve_initial_display_sink(&routes, &unnamed, 1).as_deref(),
            Some("tv-hdmi")
        );
    }

    #[test]
    fn is_umu_command_detects_umu_run_before_game_exe() {
        assert!(is_umu_command(&os(&[
            "/usr/bin/umu-run",
            "/games/Lantern/Lantern.exe"
        ])));
        assert!(is_umu_command(&os(&[
            "umu-run",
            "/opt/peerparty/peerparty.exe",
            "--hosted",
            r"Z:\games\Lantern\Lantern.exe",
        ])));
        assert!(is_umu_command(&os(&[
            "gamemoderun",
            "/home/player/.local/share/umu/umu-run",
            "/games/Lantern/Lantern.exe",
        ])));
        // `umu-run` appearing after the Windows `.exe` is a game argument, not the runner.
        assert!(!is_umu_command(&os(&[
            "/home/player/.local/share/Steam/steamapps/common/Proton 9.0/proton",
            "waitforexitandrun",
            "/games/Lantern/Lantern.exe",
            "umu-run",
        ])));
        assert!(!is_umu_command(&os(&[
            "wine",
            "/games/Lantern/Lantern.exe"
        ])));
        assert!(!is_umu_command(&[]));
    }

    #[test]
    fn merge_pressure_vessel_rw_preserves_order_and_deduplicates() {
        assert_eq!(
            merge_pressure_vessel_rw(None, "/mnt/data:/mnt/logs"),
            "/mnt/data:/mnt/logs"
        );
        assert_eq!(
            merge_pressure_vessel_rw(Some("/mnt/existing:/mnt/data:"), "/mnt/data:/mnt/logs:"),
            "/mnt/existing:/mnt/data:/mnt/logs"
        );
        assert_eq!(merge_pressure_vessel_rw(Some(""), ""), "");
    }

    #[test]
    fn is_gamescope_desktop_matches_current_or_session_case_insensitively() {
        assert!(is_gamescope_desktop(Some("gamescope"), None));
        assert!(is_gamescope_desktop(Some("Steam:Gamescope"), None));
        assert!(is_gamescope_desktop(Some("KDE"), Some("GAMESCOPE")));
        assert!(!is_gamescope_desktop(Some("KDE"), Some("plasma")));
        assert!(!is_gamescope_desktop(None, None));
    }

    #[test]
    fn append_wine_dll_overrides_preserves_existing_and_deduplicates() {
        let eos = ["EOSOVH-Win64-Shipping=d", "EOSOVH-Win32-Shipping=d"];
        assert_eq!(
            append_wine_dll_overrides(None, &eos),
            "EOSOVH-Win64-Shipping=d;EOSOVH-Win32-Shipping=d"
        );
        assert_eq!(
            append_wine_dll_overrides(Some("d3d11=n,b;winmm=n,b;"), &eos),
            "d3d11=n,b;winmm=n,b;EOSOVH-Win64-Shipping=d;EOSOVH-Win32-Shipping=d"
        );
        assert_eq!(
            append_wine_dll_overrides(Some("d3d11=n,b;eosovh-win64-shipping=d"), &eos),
            "d3d11=n,b;eosovh-win64-shipping=d;EOSOVH-Win32-Shipping=d"
        );
    }

    #[test]
    fn umu_env_and_wineprefix_rules_apply_for_split_slots() {
        let game = Path::new("/games/Lantern Keep/Lantern.exe");

        // Solo launch: preserves STEAM_COMPAT_INSTALL_PATH without setting split vars.
        let mut solo_env = crate::launch::ChildEnv::default();
        apply_umu_env(&mut solo_env, game, 0, 1, false);
        assert_eq!(solo_env.get("UMU_RUNTIME_UPDATE"), None);
        assert_eq!(solo_env.get("PROTON_VERB"), None);
        assert_eq!(
            solo_env.get("STEAM_COMPAT_INSTALL_PATH"),
            Some(OsString::from("/games/Lantern Keep"))
        );

        // Split-screen slot 0 (staggered): sets UMU_RUNTIME_UPDATE=0, leaves PROTON_VERB alone,
        // and preserves an already-set STEAM_COMPAT_INSTALL_PATH.
        let mut p1_env = crate::launch::ChildEnv::default();
        p1_env.set("STEAM_COMPAT_INSTALL_PATH", "/custom/game/root");
        apply_umu_env(&mut p1_env, game, 0, 2, false);
        assert_eq!(p1_env.get("UMU_RUNTIME_UPDATE"), Some(OsString::from("0")));
        assert_eq!(p1_env.get("PROTON_VERB"), None);
        assert_eq!(
            p1_env.get("STEAM_COMPAT_INSTALL_PATH"),
            Some(OsString::from("/custom/game/root"))
        );

        // Split-screen slot 0 (simultaneous): overrides PROTON_VERB=run.
        let mut sim_env = crate::launch::ChildEnv::default();
        sim_env.set("PROTON_VERB", "waitforexitandrun");
        apply_umu_env(&mut sim_env, game, 0, 2, true);
        assert_eq!(sim_env.get("PROTON_VERB"), Some(OsString::from("run")));
        assert_eq!(sim_env.get("UMU_RUNTIME_UPDATE"), Some(OsString::from("0")));

        // Split-screen secondary slot: overrides PROTON_VERB=run and fills empty install path.
        let mut p2_env = crate::launch::ChildEnv::default();
        p2_env.set("PROTON_VERB", "waitforexitandrun");
        p2_env.set("STEAM_COMPAT_INSTALL_PATH", "");
        apply_umu_env(&mut p2_env, game, 1, 2, false);
        assert_eq!(p2_env.get("PROTON_VERB"), Some(OsString::from("run")));
        assert_eq!(p2_env.get("UMU_RUNTIME_UPDATE"), Some(OsString::from("0")));
        assert_eq!(
            p2_env.get("STEAM_COMPAT_INSTALL_PATH"),
            Some(OsString::from("/games/Lantern Keep"))
        );

        // WINEPREFIX uses <slot_compat> under umu-run, and <slot_compat>/pfx under Proton.
        let compat = Path::new("/home/player/.local/share/peerparty/prefixes/game-p2");
        let pfx = compat.join("pfx");
        assert_eq!(slot_wineprefix_path(compat, &pfx, true), compat);
        assert_eq!(slot_wineprefix_path(compat, &pfx, false), pfx.as_path());
    }

    #[test]
    fn proton_client_install_path_fallback_populates_missing_and_preserves_existing() {
        let proton_cmd = os(&[
            "/opt/proton/proton",
            "run",
            "/games/Lantern Keep/Lantern.exe",
        ]);
        let wine_cmd = os(&["wine", "/games/Lantern Keep/Lantern.exe"]);
        let steam_root = Path::new("/home/player/.local/share/Steam");
        let home = Path::new("/home/player");
        let data_dir = Path::new("/var/lib/peerparty");

        assert!(is_proton_command(&proton_cmd));
        assert!(!is_proton_command(&wine_cmd));

        // Missing STEAM_COMPAT_CLIENT_INSTALL_PATH with SteamGameId set -> uses discovered steam_root.
        let mut env = crate::launch::ChildEnv::default();
        env.set("SteamGameId", "48000");
        env.remove("STEAM_COMPAT_CLIENT_INSTALL_PATH");
        env.remove("STEAM_COMPAT_DATA_PATH");
        ensure_proton_client_install_path(
            &mut env,
            &proton_cmd,
            Some(steam_root),
            Some(home),
            data_dir,
        );
        assert_eq!(
            env.get("STEAM_COMPAT_CLIENT_INSTALL_PATH"),
            Some(OsString::from("/home/player/.local/share/Steam"))
        );

        // Empty STEAM_COMPAT_CLIENT_INSTALL_PATH with no steam_root -> falls back to compatdata parent.
        let mut env_compat = crate::launch::ChildEnv::default();
        env_compat.set("SteamGameId", "48000");
        env_compat.set("STEAM_COMPAT_CLIENT_INSTALL_PATH", "");
        env_compat.set("STEAM_COMPAT_DATA_PATH", "/mnt/ssd/compatdata/48000");
        ensure_proton_client_install_path(&mut env_compat, &proton_cmd, None, Some(home), data_dir);
        assert_eq!(
            env_compat.get("STEAM_COMPAT_CLIENT_INSTALL_PATH"),
            Some(OsString::from("/mnt/ssd/compatdata"))
        );

        // No steam_root and no compatdata -> falls back to $HOME/.local/share/Steam, then data_dir.
        let mut env_home = crate::launch::ChildEnv::default();
        env_home.set("SteamGameId", "48000");
        env_home.remove("STEAM_COMPAT_CLIENT_INSTALL_PATH");
        env_home.remove("STEAM_COMPAT_DATA_PATH");
        ensure_proton_client_install_path(&mut env_home, &proton_cmd, None, Some(home), data_dir);
        assert_eq!(
            env_home.get("STEAM_COMPAT_CLIENT_INSTALL_PATH"),
            Some(OsString::from(
                home.join(".local/share/Steam").to_string_lossy().as_ref()
            ))
        );

        let mut env_data = crate::launch::ChildEnv::default();
        env_data.set("SteamGameId", "48000");
        env_data.remove("STEAM_COMPAT_CLIENT_INSTALL_PATH");
        env_data.remove("STEAM_COMPAT_DATA_PATH");
        ensure_proton_client_install_path(&mut env_data, &proton_cmd, None, None, data_dir);
        assert_eq!(
            env_data.get("STEAM_COMPAT_CLIENT_INSTALL_PATH"),
            Some(OsString::from("/var/lib/peerparty"))
        );

        // Existing non-empty STEAM_COMPAT_CLIENT_INSTALL_PATH is preserved verbatim.
        let mut env_existing = crate::launch::ChildEnv::default();
        env_existing.set("SteamGameId", "48000");
        env_existing.set("STEAM_COMPAT_CLIENT_INSTALL_PATH", "/custom/steam");
        ensure_proton_client_install_path(
            &mut env_existing,
            &proton_cmd,
            Some(steam_root),
            Some(home),
            data_dir,
        );
        assert_eq!(
            env_existing.get("STEAM_COMPAT_CLIENT_INSTALL_PATH"),
            Some(OsString::from("/custom/steam"))
        );

        // Without SteamGameId (or for plain wine without STEAM_COMPAT_DATA_PATH), stays unset.
        let mut env_no_id = crate::launch::ChildEnv::default();
        env_no_id.remove("SteamGameId");
        env_no_id.remove("STEAM_COMPAT_CLIENT_INSTALL_PATH");
        ensure_proton_client_install_path(
            &mut env_no_id,
            &proton_cmd,
            Some(steam_root),
            Some(home),
            data_dir,
        );
        assert_eq!(env_no_id.get("STEAM_COMPAT_CLIENT_INSTALL_PATH"), None);

        let mut env_wine = crate::launch::ChildEnv::default();
        env_wine.set("SteamGameId", "48000");
        env_wine.remove("STEAM_COMPAT_CLIENT_INSTALL_PATH");
        env_wine.remove("STEAM_COMPAT_DATA_PATH");
        ensure_proton_client_install_path(
            &mut env_wine,
            &wine_cmd,
            Some(steam_root),
            Some(home),
            data_dir,
        );
        assert_eq!(env_wine.get("STEAM_COMPAT_CLIENT_INSTALL_PATH"), None);
    }

    #[test]
    fn slot_capture_and_focus_spoof_enables_spoof_for_1p_compositor_capture() {
        assert_eq!(slot_capture_and_focus_spoof(1, None), (true, true));
        assert_eq!(slot_capture_and_focus_spoof(1, Some("gpu")), (true, true));
        assert_eq!(slot_capture_and_focus_spoof(1, Some("dwm")), (false, false));
        assert_eq!(
            slot_capture_and_focus_spoof(1, Some(" off ")),
            (false, false)
        );
        assert_eq!(
            slot_capture_and_focus_spoof(1, Some("NONE")),
            (false, false)
        );
        assert_eq!(slot_capture_and_focus_spoof(2, Some("dwm")), (false, true));
        assert_eq!(slot_capture_and_focus_spoof(2, None), (true, true));
    }
}
