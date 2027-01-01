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
    out.extend(command.get(..game).unwrap_or(command).iter().cloned());
    out.push(windows_exe.as_os_str().to_os_string());
    out.push("--hosted".into());
    if let Some(target) = command.get(game) {
        out.push(linux_to_wine_path(Path::new(target)).into());
    }
    out.extend(
        command
            .get(game.saturating_add(1)..)
            .unwrap_or(&[])
            .iter()
            .cloned(),
    );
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

/// Logical core count reported to each copy (`PEERPARTY_CPU_CORES`) so engines under
/// Proton/Wine don't spawn `instances * total_logical` worker threads. Matches the
/// Windows launcher: keeps at least 4 logical cores per copy up to 4 copies (2 for 5+
/// copies), returning `None` when the machine is already at or below that floor.
#[cfg_attr(
    all(not(unix), not(test)),
    expect(dead_code, reason = "used only on Unix targets")
)]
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
#[cfg_attr(
    all(not(unix), not(test)),
    expect(dead_code, reason = "used only on Unix targets")
)]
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
#[cfg_attr(
    all(not(unix), not(test)),
    expect(dead_code, reason = "used only on Unix targets")
)]
fn patch_wine_user_reg_x11_grab(contents: &str) -> std::borrow::Cow<'_, str> {
    use std::borrow::Cow;

    const SECTION: &str = r"Software\\Wine\\X11 Driver";
    const GRAB_FS: &str = r#""GrabFullscreen"="N""#;
    const GRAB_PTR: &str = r#""GrabPointer"="N""#;

    enum RegLine {
        Section { is_target: bool },
        Key { is_fs: bool, is_exact: bool },
        Other,
    }

    let parse_line = |line: &str, in_section: bool| -> RegLine {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix('[')
            && let Some((sec, _)) = rest.split_once(']')
        {
            return RegLine::Section {
                is_target: sec.eq_ignore_ascii_case(SECTION),
            };
        }
        if in_section && let Some((k, _)) = trimmed.split_once('=') {
            let k_trim = k.trim();
            if k_trim.eq_ignore_ascii_case(r#""GrabFullscreen""#) {
                return RegLine::Key {
                    is_fs: true,
                    is_exact: trimmed == GRAB_FS,
                };
            }
            if k_trim.eq_ignore_ascii_case(r#""GrabPointer""#) {
                return RegLine::Key {
                    is_fs: false,
                    is_exact: trimmed == GRAB_PTR,
                };
            }
        }
        RegLine::Other
    };

    // Fast-path pre-scan: avoid allocating a Vec<String> for every line in a 1-5 MB
    // `user.reg` when `[Software\\Wine\\X11 Driver]` already disables both grabs.
    {
        let mut in_section = false;
        let mut saw_fs_n = false;
        let mut saw_ptr_n = false;
        let mut needs_patch = false;
        for line in contents.lines() {
            match parse_line(line, in_section) {
                RegLine::Section { is_target } => {
                    if in_section && !(saw_fs_n && saw_ptr_n) {
                        needs_patch = true;
                        break;
                    }
                    in_section = is_target;
                    if in_section {
                        saw_fs_n = false;
                        saw_ptr_n = false;
                    }
                }
                RegLine::Key { is_fs, is_exact } => {
                    if !is_exact {
                        needs_patch = true;
                        break;
                    }
                    if is_fs {
                        saw_fs_n = true;
                    } else {
                        saw_ptr_n = true;
                    }
                }
                RegLine::Other => {}
            }
        }
        if !needs_patch && saw_fs_n && saw_ptr_n {
            return Cow::Borrowed(contents);
        }
    }

    let mut out: Vec<String> = Vec::new();
    let mut in_section = false;
    let mut found_section = false;
    let mut saw_grab_fs = false;
    let mut saw_grab_ptr = false;

    let flush_missing = |out: &mut Vec<String>, saw_fs: bool, saw_ptr: bool| {
        if saw_fs && saw_ptr {
            return;
        }
        let trailing_blanks = out.iter().rev().take_while(|l| l.trim().is_empty()).count();
        let insert_at = out.len().saturating_sub(trailing_blanks);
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
        match parse_line(line, in_section) {
            RegLine::Section { is_target } => {
                if in_section {
                    flush_missing(&mut out, saw_grab_fs, saw_grab_ptr);
                }
                in_section = is_target;
                if in_section {
                    found_section = true;
                    saw_grab_fs = false;
                    saw_grab_ptr = false;
                }
                out.push(line.to_string());
            }
            RegLine::Key { is_fs, .. } => {
                if is_fs {
                    saw_grab_fs = true;
                    out.push(GRAB_FS.to_string());
                } else {
                    saw_grab_ptr = true;
                    out.push(GRAB_PTR.to_string());
                }
            }
            RegLine::Other => out.push(line.to_string()),
        }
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
    Cow::Owned(result)
}

/// Returns `Some(runtime_dir)` when `PEERPARTY_RUNTIME_DIR` / `shared_frame_dir()` sits
/// outside `/tmp` so it can be bind-mounted into `pressure-vessel` via `STEAM_COMPAT_MOUNTS`
/// (which filters `$HOME` and reserved container prefixes like `/run/user/`).
#[cfg_attr(
    all(not(unix), not(test)),
    expect(dead_code, reason = "used only on Unix targets")
)]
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
#[cfg_attr(
    all(not(unix), not(test)),
    expect(dead_code, reason = "used only on Unix targets")
)]
fn merge_vk_implicit_layer_path(existing: Option<&str>, layer_dir: &Path) -> Option<String> {
    let prev = existing.map(str::trim).filter(|s| !s.is_empty())?;
    Some(peerparty_sys::linux_vk_layer::append_vk_layer_path(
        Some(prev),
        layer_dir,
    ))
}

/// Resolves a slot's initial PipeWire sink from `routes` by matching the slot's display
/// connector name (`monitor_names[mon_idx]`), avoiding swapped sinks when `split.monitor`
/// rotates the session monitor order relative to DRM connector order.
#[cfg_attr(
    all(not(unix), not(test)),
    expect(dead_code, reason = "used only on Unix targets")
)]
fn resolve_initial_display_sink(
    routes: &[peerparty_sys::linux_audio_map::DisplayAudioRoute],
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

#[cfg_attr(
    all(not(unix), not(test)),
    expect(dead_code, reason = "used only on Unix targets")
)]
fn command_has_launcher(command: &[OsString], launcher: &str) -> bool {
    command
        .iter()
        .take_while(|arg| !is_exe_name(arg))
        .any(|arg| {
            Path::new(arg)
                .file_name()
                .is_some_and(|n| n.eq_ignore_ascii_case(launcher))
        })
}

/// Whether `command` launches through `umu-run` (by basename of the executable or any
/// wrapper argument before the Windows `.exe`).
#[cfg_attr(
    all(not(unix), not(test)),
    expect(dead_code, reason = "used only on Unix targets")
)]
fn is_umu_command(command: &[OsString]) -> bool {
    command_has_launcher(command, "umu-run")
}

/// Whether `command` invokes a Proton launcher (`proton`) before the Windows `.exe`.
#[cfg_attr(
    all(not(unix), not(test)),
    expect(dead_code, reason = "used only on Unix targets")
)]
fn is_proton_command(command: &[OsString]) -> bool {
    command_has_launcher(command, "proton")
}

/// Ensures `STEAM_COMPAT_CLIENT_INSTALL_PATH` is non-empty on Proton launches when
/// `SteamGameId` is set. Recent Proton calls `sync_appcache()` unconditionally on every
/// verb (including `proton run`) and reads `os.environ["STEAM_COMPAT_CLIENT_INSTALL_PATH"]`
/// without `.get()` whenever `SteamGameId` is non-empty, raising `KeyError` if unset.
/// Because `sync_appcache()` checks `os.path.exists()` before copying, any non-empty
/// fallback path safely no-ops when `appcache/librarycache/<id>` does not exist.
#[cfg_attr(
    all(not(unix), not(test)),
    expect(dead_code, reason = "used only on Unix targets")
)]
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
#[cfg_attr(
    all(not(unix), not(test)),
    expect(dead_code, reason = "used only on Unix targets")
)]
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
#[cfg_attr(
    all(not(unix), not(test)),
    expect(dead_code, reason = "used only on Unix targets")
)]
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
#[cfg_attr(
    all(not(unix), not(test)),
    expect(dead_code, reason = "used only on Unix targets")
)]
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
#[cfg_attr(
    all(not(unix), not(test)),
    expect(dead_code, reason = "used only on Unix targets")
)]
fn set_compat_install_path_if_unset(env: &mut crate::launch::ChildEnv, game_exe: &Path) {
    if env
        .get("STEAM_COMPAT_INSTALL_PATH")
        .is_none_or(|v| v.is_empty())
        && let Some(game_dir) = game_exe.parent().filter(|p| !p.as_os_str().is_empty())
    {
        env.set("STEAM_COMPAT_INSTALL_PATH", game_dir);
    }
}

#[cfg_attr(
    all(not(unix), not(test)),
    expect(dead_code, reason = "used only on Unix targets")
)]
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
    set_compat_install_path_if_unset(env, game_exe);
}

/// Returns the `WINEPREFIX` path for an isolated split-screen slot: `<slot_compat>` under
/// `umu-run` (preventing `umu_run.py` from creating a nested `<slot_compat>/pfx/pfx -> .`),
/// and `<slot_compat>/pfx` under direct Proton.
#[cfg_attr(
    all(not(unix), not(test)),
    expect(dead_code, reason = "used only on Unix targets")
)]
fn slot_wineprefix_path<'a>(slot_compat: &'a Path, slot_pfx: &'a Path, is_umu: bool) -> &'a Path {
    if is_umu { slot_compat } else { slot_pfx }
}

/// Resolves `(compositor_capture, focus_spoof)` for a Linux session slot from the
/// player count and `PEERPARTY_COMPOSITOR` setting. Compositor capture places the
/// session window in front of the game's real window, so `focus_spoof` must be
/// enabled even for 1 player.
fn slot_capture_and_focus_spoof(count: u32, compositor: Option<&str>) -> (bool, bool) {
    let compositor_capture = !compositor.is_some_and(|v| {
        let t = v.trim();
        t.eq_ignore_ascii_case("dwm")
            || t.eq_ignore_ascii_case("off")
            || t.eq_ignore_ascii_case("none")
    });
    let focus_spoof = count > 1 || compositor_capture;
    (compositor_capture, focus_spoof)
}

#[cfg(unix)]
mod run;
#[cfg(unix)]
mod session;
#[cfg(unix)]
pub use run::{attach, resolve, start};
#[cfg(unix)]
pub use session::start_session;
#[cfg(test)]
mod tests;
