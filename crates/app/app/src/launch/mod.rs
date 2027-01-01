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

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use peerparty_protocol::env as penv;
#[cfg(test)]
use peerparty_protocol::session::{ANY_KEYBOARD, InputAssignment, LayoutPreset};

use crate::ui::store::{self, Prefs};
use crate::{backend, platform};
use peerparty_host as host;
use peerparty_scan::steamid;
use peerparty_sys::{anticheat, gameroot};

mod child_env;
use peerparty_rt::launch_types as types;
use peerparty_rt::logging;
#[cfg(test)]
mod tests;

use child_env::*;
pub use child_env::{apply_set, connect, crt_quote, set_screen_method};
#[cfg(windows)]
pub use logging::log_exit;
#[cfg(all(test, not(windows)))]
use logging::log_exit;
use logging::{MAX_KEPT_LOGS, prune_logs};
#[cfg(test)]
use logging::{exit_line, find_log, note_recent};
pub use logging::{install_crash_handlers, remember, report_exit, set_log_dir, shell_note};
pub use types::{
    ChildEnv, Exited, FpsCap, Launch, LaunchError, SlotInput, SplitScreen, StaggerMode, why_line,
};

/// Human-readable version string passed to the hook (`PEERPARTY_VERSION`) and
/// launch-failure logs: prefers `git describe` (`PEERPARTY_DESCRIBE`), falling back
/// to the embedded build SHA (`PEERPARTY_BUILD_SHA`) so shallow CI/nightly builds
/// still identify their exact commit in logs and peer handshakes.
pub(crate) fn version_label() -> String {
    format_version_label(
        env!("CARGO_PKG_VERSION"),
        option_env!("PEERPARTY_DESCRIBE"),
        option_env!("PEERPARTY_BUILD_CHANNEL").unwrap_or(""),
        option_env!("PEERPARTY_BUILD_SHA").unwrap_or(""),
    )
}

pub(crate) fn format_version_label(
    pkg_ver: &str,
    describe: Option<&str>,
    channel: &str,
    sha: &str,
) -> String {
    let detail = match describe.map(str::trim).filter(|s| !s.is_empty()) {
        Some(d) => d.to_string(),
        None if sha.chars().count() >= 7 => {
            let short: String = sha.chars().take(7).collect();
            if channel == "nightly" {
                format!("nightly {short}")
            } else {
                short
            }
        }
        None if channel == "nightly" => "nightly".to_string(),
        None => "no git".to_string(),
    };
    format!("{pkg_ver} ({detail})")
}

fn non_empty_trimmed(val: Option<std::ffi::OsString>) -> Option<String> {
    val.and_then(|v| v.to_str().map(|s| s.trim().to_string()))
        .filter(|s| !s.is_empty())
}

/// Populates `SteamAppId` and `SteamGameId` on `env` for non-packaged runs.
/// When `SteamAppId` is already set to a non-zero id without `SteamGameId`,
/// mirrors it so older 32-bit `steam_api.dll` builds that require both
/// variables can initialize. Leaves `SteamAppId=0` unmirrored so non-Steam
/// Proton launches keep `SteamGameId` unset.
fn apply_steam_env(env: &mut ChildEnv, packaged: bool, resolved: Option<&str>) {
    if let Some(id) = non_empty_trimmed(env.get("SteamAppId")) {
        if !packaged
            && id.parse::<u64>() != Ok(0)
            && non_empty_trimmed(env.get("SteamGameId")).is_none()
        {
            env.set("SteamGameId", &id);
        }
        return;
    }
    if packaged {
        return;
    }
    if let Some(id) = resolved {
        shell_note(&format!("Steam app id {id}"));
        env.set("SteamAppId", id);
        env.set("SteamGameId", id);
    }
}

/// Resolves a game's Steam app id while avoiding the directory walk when a quick
/// lookup (Steam manifest or adjacent `steam_appid.txt`) already answers it.
/// Returns `(appid, uses_steam)` so callers can still warn when a fallback walk finds
/// `steam_api*.dll` without an app id.
fn resolve_steam_app_id(
    id_known: bool,
    exe: &Path,
    root: Option<&Path>,
    quick: impl FnOnce(&Path) -> Option<String>,
    slow: impl FnOnce(&Path, Option<&Path>) -> (Option<String>, bool),
) -> (Option<String>, bool) {
    if id_known {
        return (None, false);
    }
    if let Some(id) = quick(exe) {
        return (Some(id), false);
    }
    slow(exe, root)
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
    let outside = l
        .hosted
        .then(|| env.get(penv::LOG_DIR).map(PathBuf::from))
        .flatten();
    let custom_log_dir = l.log_dir.is_some() || outside.is_some();
    let log_dir = l.log_dir.or(outside).unwrap_or_else(platform::logs_dir);
    fs::create_dir_all(&log_dir).map_err(|e| format!("{}: {e}", log_dir.display()))?;
    if !custom_log_dir {
        let log_dir_clone = log_dir.clone();
        let _ = std::thread::Builder::new()
            .name("peerparty-prune-logs".into())
            .spawn(move || {
                let removed = prune_logs(&log_dir_clone, MAX_KEPT_LOGS);
                if removed > 0 {
                    shell_note(&format!(
                        "pruned {removed} old log file(s) in {}",
                        log_dir_clone.display()
                    ));
                }
            });
    }
    // Where the game's saves with PeerParty's stand-ins go, when not the usual place.
    if let Some(line) = peerparty_rt::portable::describe(&platform::data_dir()) {
        shell_note(&line);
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
            set_screen_method(&mut game, id, v).map_err(LaunchError::Other)?;
        } else if k.eq_ignore_ascii_case("solo_compositor") {
            set_solo_compositor(&mut game, v).map_err(LaunchError::Other)?;
        }
    }
    // The game's folder: programs started from it get PeerParty too (the hook's
    // child.rs), and PeerParty runs until the last of them ends (tree.rs). Not for a
    // packaged game, which follows its own package's programs.
    let root = match env.get(penv::GAME_ROOT) {
        _ if packaged => None,
        Some(r) => Some(PathBuf::from(r)),
        None => gameroot::find(&exe, &settings.folders).map(|(r, how)| {
            shell_note(&format!(
                "the game's folder is {} (from {how}); programs started from it get peerparty too",
                r.display()
            ));
            env.set(penv::GAME_ROOT, &r);
            r
        }),
    };
    // Steam sets SteamAppId itself; started outside Steam, the game needs it (steamid.rs).
    let id_known = packaged || non_empty_trimmed(env.get("SteamAppId")).is_some();
    let (appid, uses_steam) = resolve_steam_app_id(
        id_known,
        &exe,
        root.as_deref(),
        steamid::quick_app_id,
        |e, r| {
            let steam = steamid::Game::look(e, r);
            (steam.app_id(e), steam.uses_steam)
        },
    );
    apply_steam_env(&mut env, packaged, appid.as_deref());
    if appid.is_none() && !id_known && uses_steam {
        shell_note(&format!(
            "this game uses Steam, but its Steam app id wasn't found (it isn't in a Steam library, and no steam_appid.txt is in its folder): Steam may refuse to start it, or it plays without Steam multiplayer. Put a steam_appid.txt holding the id (the number in the address of its Steam store page) next to {}",
            exe.display()
        ));
    }
    let mut prefs = settings.prefs.effective_for(&game);
    for (k, v) in l.sets.iter().filter(|(k, _)| {
        !k.eq_ignore_ascii_case("network")
            && !k
                .as_bytes()
                .get(..7)
                .is_some_and(|p| p.eq_ignore_ascii_case(b"screen."))
            && !k.eq_ignore_ascii_case("solo_compositor")
    }) {
        apply_set(&mut prefs, k, v).map_err(LaunchError::Other)?;
    }
    if !l.hosted {
        settings_env(&mut env, &prefs, &game).map_err(|e| log_failure(&log_dir, &exe, e))?;
    }
    sync_auto_accept_from_env(&mut prefs, &env);
    env.set(penv::LOG_DIR, &log_dir);
    // The hook tells its LAN peers which PeerParty it is, commit included (net.rs).
    env.set_default(penv::VERSION, version_label());
    // For the hook's child following, which needs us for a child of the other bitness.
    if let Ok(me) = env::current_exe() {
        env.set(penv::EXE, me);
    }
    if l.multi_instance || l.split.is_some() {
        env.set(penv::MULTI_INSTANCE, "1");
    }
    // Tells the hook it is in a game started by peerparty (the hook's own tests run without it).
    env.set(penv::ACTIVE, "1");
    let mut solo = None;
    let mut lone_slot = None;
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
        let (held, lone) = players_saves(
            Want {
                split: l.split.as_ref(),
                player: l.player,
                multi: l.multi_instance,
                copy_saves: l.copy_saves,
            },
            &listed,
            &exe,
            root.as_deref(),
            &game,
            &prefs,
            &mut env,
        )
        .map_err(|e| log_failure(&log_dir, &exe, e))?;
        if let Some(slot) = lone {
            env.set(penv::PLAYER_SLOT, slot.to_string());
        } else {
            env.remove(penv::PLAYER_SLOT);
        }
        lone_slot = lone;
        solo = solo_session(&game, l.split.is_none(), packaged, lone);
        Some(held)
    };

    let _companions = spawn_companion_servers(&exe, &game, &env, &log_dir, l.hosted);

    if let Some(split) = &l.split {
        // The first player's id is on disk before any copy looks for it (core's
        // `Identity::ensure_first`). Under Proton the copies keep theirs inside Wine.
        #[cfg(windows)]
        peerparty_core::Identity::ensure_first(&peerparty_core::Identity::default_dir());
        let mut split = split.clone();
        split.fill_names(&prefs);
        return backend::start_session(target, env, &split, prefs, &log_dir, root.as_deref())
            .map_err(|e| log_failure(&log_dir, &exe, e));
    }
    if let Some(solo) = solo {
        if let Some(slot) = lone_slot {
            apply_solo_name(&mut env, &prefs, slot);
        }
        return backend::start_session(target, env, &solo, prefs, &log_dir, root.as_deref())
            .map_err(|e| log_failure(&log_dir, &exe, e));
    }
    // The overlay's connection to the hook. On Linux it is also how `--invite` reaches
    // the game (backend/linux/control.rs), so it is made whether the overlay is on or not.
    let pipe = (!l.hosted && (prefs.overlay || cfg!(unix)))
        .then(|| host::pipe::Pipe::for_game(env.get(penv::IPC).as_deref()))
        .flatten();
    if let Some(p) = &pipe {
        connect(&mut env, p);
    }
    backend::start(target, env, pipe, prefs, &log_dir, root.as_deref())
        .map_err(|e| log_failure(&log_dir, &exe, e))
}

/// Keeps a companion dedicated server wrapper and its spawned process tree alive for the
/// duration of the game session and terminates the entire tree when `start()` returns.
struct CompanionGuard {
    child: std::process::Child,
    #[cfg(windows)]
    job: windows_sys::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
fn attach_kill_on_close_job(child: &std::process::Child) -> windows_sys::Win32::Foundation::HANDLE {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };
    // SAFETY: Creating an anonymous job object with no name or security attributes.
    let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    if job.is_null() {
        shell_note(&format!(
            "companion job object CreateJobObjectW failed: {}",
            std::io::Error::last_os_error()
        ));
        return std::ptr::null_mut();
    }
    // SAFETY: `JOBOBJECT_EXTENDED_LIMIT_INFORMATION` is a plain Win32 C struct where all-zeros is valid.
    let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: `job` is a valid job handle and `info` matches `JobObjectExtendedLimitInformation`.
    let set_ok = unsafe {
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&raw const info).cast(),
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    };
    if set_ok == 0 {
        let err = std::io::Error::last_os_error();
        // SAFETY: `job` is owned here and unused.
        unsafe { CloseHandle(job) };
        shell_note(&format!(
            "companion job object SetInformationJobObject failed: {err}"
        ));
        return std::ptr::null_mut();
    }
    // SAFETY: `child` is still owned by the caller and its raw handle is valid.
    let assigned = unsafe { AssignProcessToJobObject(job, child.as_raw_handle()) };
    if assigned == 0 {
        let err = std::io::Error::last_os_error();
        // SAFETY: `job` is owned here and failed to assign.
        unsafe { CloseHandle(job) };
        shell_note(&format!(
            "companion job object AssignProcessToJobObject failed: {err}"
        ));
        return std::ptr::null_mut();
    }
    job
}

#[cfg(target_os = "linux")]
fn signal_proc_descendants(root_pid: u32, sig: libc::c_int) {
    peerparty_rt::os::linux::signal_descendants(root_pid, sig);
}

/// Sets SDL2/SDL3 and FNA environment defaults needed for split-screen panes that
/// share the desktop without holding OS focus.
pub(crate) fn set_pane_input_env_defaults(env: &mut ChildEnv) {
    env.set_default("SDL_JOYSTICK_ALLOW_BACKGROUND_EVENTS", "1");
    env.set_default("SDL_VIDEO_MINIMIZE_ON_FOCUS_LOSS", "0");
    env.set_default("SDL_MOUSE_FOCUS_CLICKTHROUGH", "1");
    env.set_default("SDL_JOYSTICK_RAWINPUT", "0");
    env.set_default("SDL_WINDOW_NO_ACTIVATION_WHEN_SHOWN", "1");
    env.set_default("FNA_MOUSE_DISABLE_GLOBAL_ACCESS", "1");
    env.set_default("FNA_WIN32_IGNORE_WM_PAINT", "1");
}

#[cfg(all(unix, not(target_os = "linux")))]
fn signal_proc_descendants(_root_pid: u32, _sig: libc::c_int) {}

impl Drop for CompanionGuard {
    fn drop(&mut self) {
        #[cfg(windows)]
        {
            use windows_sys::Win32::Foundation::CloseHandle;
            use windows_sys::Win32::System::JobObjects::TerminateJobObject;
            if !self.job.is_null() {
                // SAFETY: `self.job` is a valid job object owned by this guard.
                unsafe {
                    TerminateJobObject(self.job, 1);
                    CloseHandle(self.job);
                }
            } else {
                let _ = self.child.kill();
            }
            let _ = self.child.wait();
        }
        #[cfg(unix)]
        {
            if matches!(self.child.try_wait(), Ok(Some(_)) | Err(_)) {
                return;
            }
            let pid = self.child.id();
            let group = -(pid as libc::pid_t);
            signal_proc_descendants(pid, libc::SIGTERM);
            // SAFETY: `pid` was spawned with `process_group(0)`, so `-pid` targets only its group.
            unsafe { libc::kill(group, libc::SIGTERM) };
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            let mut backoff_ms: u64 = 5;
            loop {
                if matches!(self.child.try_wait(), Ok(Some(_)) | Err(_)) {
                    break;
                }
                let now = std::time::Instant::now();
                if now >= deadline {
                    signal_proc_descendants(pid, libc::SIGKILL);
                    // SAFETY: `pid` was spawned with `process_group(0)`.
                    unsafe { libc::kill(group, libc::SIGKILL) };
                    let _ = self.child.wait();
                    break;
                }
                let sleep_for = std::time::Duration::from_millis(backoff_ms)
                    .min(deadline.saturating_duration_since(now));
                std::thread::sleep(sleep_for);
                backoff_ms = match backoff_ms {
                    ..=5 => 10,
                    6..=10 => 25,
                    _ => 50,
                };
            }
        }
        #[cfg(not(any(windows, unix)))]
        {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

/// Spawns the game's configured companion executables (if set and present on disk)
/// through PeerParty's own executable so each gets `PEERPARTY_DEDICATED=1`, a unique
/// deterministic `PEERPARTY_COMPANION_SLOT`, and joins the same game key and room.
fn spawn_companion_servers(
    game_exe: &Path,
    game: &store::GameOptions,
    parent_env: &ChildEnv,
    log_dir: &Path,
    hosted: bool,
) -> Vec<CompanionGuard> {
    let entries: Vec<PathBuf> = game
        .effective_companion_servers()
        .into_iter()
        .map(PathBuf::from)
        .collect();
    if entries.is_empty() {
        return Vec::new();
    }
    let Some(me) = env::current_exe().ok() else {
        return Vec::new();
    };
    let mut guards = Vec::new();
    for (index, server_exe) in entries.iter().enumerate() {
        let Some(comp_env) = companion_server_env_at(
            game_exe, game, parent_env, hosted, index, server_exe, &entries,
        ) else {
            continue;
        };
        if !server_exe.is_file() {
            shell_note(&format!(
                "companion program not started (file not found): {}",
                server_exe.display()
            ));
            continue;
        }
        let mut cmd = std::process::Command::new(&me);
        cmd.arg("--set")
            .arg("overlay=off")
            .arg("--set")
            .arg("voice=off")
            .arg("--log-dir")
            .arg(log_dir)
            .arg(server_exe);
        cmd.env_clear();
        for (k, v) in comp_env.vars() {
            cmd.env(k, v);
        }
        if let Some(dir) = server_exe.parent().filter(|p| !p.as_os_str().is_empty()) {
            cmd.current_dir(dir);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        match cmd.spawn() {
            Ok(child) => {
                #[cfg(windows)]
                let job = attach_kill_on_close_job(&child);
                let game_key = comp_env
                    .get(penv::GAME)
                    .map(|v| v.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let slot = comp_env
                    .get(penv::COMPANION_SLOT)
                    .map(|v| v.to_string_lossy().into_owned())
                    .unwrap_or_default();
                shell_note(&format!(
                    "started companion program {} (pid {}, slot={}, game={}, dedicated=1)",
                    server_exe.display(),
                    child.id(),
                    slot,
                    game_key
                ));
                guards.push(CompanionGuard {
                    child,
                    #[cfg(windows)]
                    job,
                });
            }
            Err(e) => {
                shell_note(&format!(
                    "companion program {} failed to start: {e}",
                    server_exe.display()
                ));
            }
        }
    }
    guards
}

/// The one-copy session `GameOptions::solo_compositor` asks of a start outside split screen
/// (`alone`), the first copy or one more (`--multi-instance`): the game in a borderless
/// window on the main monitor, with its own picture settings. `lone` is the player whose
/// saves the run holds. Decided here alone, so it holds however the game is started.
fn solo_session(
    game: &store::GameOptions,
    alone: bool,
    packaged: bool,
    lone: Option<u32>,
) -> Option<SplitScreen> {
    // Under Linux, Gamescope and Proton handle exclusive fullscreen.
    if !cfg!(windows) || !game.solo_compositor || !alone {
        return None;
    }
    let left_out = if packaged {
        Some("it isn't supported for packaged Microsoft Store games")
    } else if lone.is_none() {
        Some("this player is already playing this game")
    } else {
        None
    };
    if let Some(why) = left_out {
        shell_note(&format!("the borderless window is left out: {why}"));
        return None;
    }
    Some(SplitScreen {
        instances: 1,
        stagger: StaggerMode::Fixed(0),
        no_sync: game.split.split_no_sync,
        fps: game.split_fps,
        render_scale: game.effective_split_render_scale(),
        no_upscale: game.split.split_no_upscale,
        ..SplitScreen::default()
    })
}

/// Gives a solo compositor session for player 3+ (`--multi-instance`, where `players_saves`
/// sets only `PEERPARTY_PLAYER_SLOT`) its saved name from Settings via `PEERPARTY_INSTANCE`,
/// leaving players 1–2 and any existing name for `slot` untouched.
fn apply_solo_name(env: &mut ChildEnv, prefs: &Prefs, slot: u32) {
    if slot < 2 {
        return;
    }
    let has_name_for_slot = env
        .get(penv::INSTANCE)
        .and_then(|raw| peerparty_protocol::json::Json::parse(&raw.to_string_lossy()))
        .and_then(|json| peerparty_protocol::session::InstanceSpec::from_json(&json))
        .is_some_and(|s| {
            s.slot == slot
                && s.identity_override
                    .as_deref()
                    .is_some_and(|n| !n.trim().is_empty())
        });
    if has_name_for_slot {
        return;
    }
    let saved = prefs.local_name(slot).trim();
    if saved.is_empty() {
        return;
    }
    let mut spec = peerparty_protocol::session::InstanceSpec::solo(
        peerparty_protocol::session::InstanceId(0),
        slot,
    );
    spec.identity_override = Some(saved.chars().take(32).collect());
    env.set(penv::INSTANCE, spec.to_json().to_string());
}

/// Writes why the game didn't start to a log of its own in the log folder
/// (`<exe>-<date>-<time>-peerparty.log`), and hands the error back. Started from the
/// launcher window or another program, PeerParty's output is seen by no one, and the
/// hook, which writes the game's log, never ran.
fn log_failure(log_dir: &Path, exe: &Path, e: LaunchError) -> LaunchError {
    let stem = exe
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let [year, month, day, hour, minute, second] = platform::local_time();
    let path = log_dir.join(format!(
        "{stem}-{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}-peerparty.log"
    ));
    let why = e
        .why()
        .map(|(r, v)| format!(" [{r}{}{v}]", if v.is_empty() { "" } else { ": " }))
        .unwrap_or_default();
    let text = format!(
        "[peerparty {hour:02}:{minute:02}:{second:02}] PeerParty {}\n[peerparty {hour:02}:{minute:02}:{second:02}] {} didn't start: {e}{why}\n",
        version_label(),
        exe.display()
    );
    let text = peerparty_core::redact::log_line(&text);
    use std::io::Write;
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = f.write_all(text.as_bytes());
        shell_note(&format!("why it didn't start is in {}", path.display()));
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
) -> Result<(Vec<peerparty_scan::saves::PlayerLock>, Option<u32>), LaunchError> {
    use peerparty_protocol::saves::MAX_PLAYERS;
    let listed = std::path::absolute(listed).unwrap_or_else(|_| listed.to_path_buf());
    let saves =
        peerparty_scan::saves::GameSaves::for_game(&store::key_of(&listed), Some(exe), root);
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
    if !shared && (l.copy_saves || seed) {
        let later: Vec<u32> = match (session, l.player) {
            (Some(n), _) => (1..n).collect(),
            (None, Some(p)) if p > 0 => vec![p],
            _ => Vec::new(),
        };
        if !later.is_empty() {
            let discovered_empty = saves.discovered().is_empty();
            let inspected = if !l.copy_saves {
                Some(saves.inspect())
            } else {
                None
            };
            for p in later {
                copy_from_first(
                    &saves,
                    p,
                    l.copy_saves,
                    seed,
                    discovered_empty,
                    inspected.as_deref(),
                );
            }
        }
    }
    if let Some(n) = session {
        let mut held = Vec::new();
        for p in 0..n {
            held.push(
                saves
                    .lock_player(p)
                    .map_err(|e| LaunchError::Other(format!("player {}: {e}", p + 1)))?,
            );
        }
        return Ok((held, None));
    }
    if let Some(p) = l.player {
        let lock = saves.lock_player(p).map_err(|_| {
            LaunchError::Other(format!(
                "player {} is already playing this game; start another player (--player)",
                p + 1
            ))
        })?;
        // Its name: the one set for that player, else the PC's numbering of copies.
        let name = if p == 0 {
            ""
        } else {
            prefs.local_name(p).trim()
        };
        let mut spec = peerparty_protocol::session::InstanceSpec::solo(
            peerparty_protocol::session::InstanceId(0),
            p,
        );
        spec.identity_override = (!name.is_empty()).then(|| name.to_string());
        env.set(penv::INSTANCE, spec.to_json().to_string());
        shell_note(&format!(
            "playing as player {} ({}): that player's saves, registry and Steam Cloud files",
            p + 1,
            if name.is_empty() {
                "its usual name"
            } else {
                name
            }
        ));
        return Ok((vec![lock], Some(p)));
    }
    if l.multi {
        let Some((p, lock)) = saves.lock_first_free(0) else {
            shell_note(&format!(
                "every player ({MAX_PLAYERS}) is playing this game already; this copy's saves are the ones its LAN slot gives"
            ));
            return Ok((Vec::new(), None));
        };
        if p > 0 && !shared && (l.copy_saves || seed) {
            // Keep `lock` held: `saves.copy` calls `not_running()`, which rejects any
            // running player (including player 1 when `p > 0`), so dropping `lock` here
            // only opens a TOCTOU race where another instance can acquire slot `p` or
            // race with an unlocked copy. The hook seeds saves when the game opens them.
            shell_note(&format!(
                "player {} will seed saves from player 1 as the game opens them (another player is already running)",
                p + 1
            ));
        }
        shell_note(&format!(
            "this copy is player {} (the first no other copy of the game is)",
            p + 1
        ));
        return Ok((vec![lock], Some(p)));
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
fn copy_from_first(
    saves: &peerparty_scan::saves::GameSaves,
    slot: u32,
    replace: bool,
    seed: bool,
    discovered_empty: bool,
    inspected: Option<&[peerparty_scan::saves::PlayerSaves]>,
) {
    if !replace && !seed {
        return;
    }
    if !replace
        && inspected
            .and_then(|all| all.get(slot as usize))
            .is_some_and(|p| p.has_saves())
    {
        shell_note(&format!(
            "player {} has saves of its own; player 1's aren't copied over them",
            slot + 1
        ));
        return;
    }
    if discovered_empty {
        shell_note(&format!(
            "where player 1's saves are isn't known yet: player {}'s start as a copy of player 1's as the game opens them",
            slot + 1
        ));
        return;
    }
    match saves.copy(0, slot) {
        Ok(r) => shell_note(&format!(
            "player 1's saves copied to player {} ({} files, {} registry keys{}){}",
            slot + 1,
            r.files,
            r.keys,
            r.backup
                .map(|b| format!("; its own kept as backup {b}"))
                .unwrap_or_default(),
            if r.notes.is_empty() {
                String::new()
            } else {
                format!(": {}", r.notes.join("; "))
            }
        )),
        Err(e) => shell_note(&format!(
            "player 1's saves weren't copied to player {} ({e}); the game copies them as it opens them",
            slot + 1
        )),
    }
}
