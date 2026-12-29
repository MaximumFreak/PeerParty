//! Starting a game with the hook on Windows, and waiting for it.
//!
//! Starts the game suspended, arranges for `LoadLibraryW(<hook dll>)` to run once the
//! loader has mapped the game's static imports and before the game's entry point, and
//! resumes it. Then it waits for the game and returns its exit code, so Steam sees the
//! game running for as long as it runs.
//!
//! - x64 games: an APC queued on the suspended main thread ("early bird").
//! - x86 games (WOW64): an early-bird APC can run before the 32-bit kernel32 is
//!   loaded, so instead the main thread starts on a `jmp $` of the launcher's own (its
//!   start address changed, the game's image untouched). Once it spins there, every
//!   static import is loaded; the 32-bit `LoadLibraryW` is looked up in the game's own
//!   kernel32 and run on a remote thread (wow64.rs). Then the main thread jumps on to the
//!   entry point.

use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::time::Duration;
use std::time::Instant;

use peerparty_protocol::env as penv;
use peerparty_protocol::session::{InstanceId, InstanceSpec};
use peerparty_rt::launch_types::{InstanceInputMode, InstanceInputs, PadPortBinding};
use windows_sys::Win32::Foundation::{CloseHandle, WAIT_FAILED};
use windows_sys::Win32::System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject};

use super::{cpu, packaged, tree, wrapper};
use crate::launch::{self, ChildEnv, Exited, LaunchError, SplitScreen};
use crate::ui::store::Prefs;
use peerparty_host::{self as host, SessionLaunch};

mod inject;
mod session;
#[cfg(test)]
use inject::listen_for_close_named;
#[cfg(test)]
pub use inject::loaded_event;
use inject::{
    StartInjectedArgs, listen_for_close, listen_for_close_with, pe_machine, quote, same_path,
    seed_compositor_hwnd, start_injected, strip_verbatim, working_dir,
};
pub use inject::{inject_running_x64, inject_x64, write_remote};
#[cfg(test)]
use session::remaining_wait_ms;
pub use session::run_time;
use session::{
    SESSION_EXIT_WAIT_TIMEOUT, SessionCopy, is_unified_launch_canceled, run_packaged, session_exit,
};

#[cfg(test)]
mod tests;

/// The game the command line names, worked out before anything starts.
pub struct Target {
    /// What the player chose (a .bat stays the game's name in Settings and Recent).
    pub listed: PathBuf,
    /// The program that is the game: a .bat's own program, a packaged game's exe.
    pub exe: PathBuf,
    args: Vec<OsString>,
    /// Where a .bat starts its program.
    cwd: Option<PathBuf>,
    /// A Microsoft Store (GDK) game's package.
    pkg: Option<packaged::Package>,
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
fn is_fake_epic_launcher_stub(exe: &Path) -> bool {
    exe.file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case("EpicGamesLauncher.exe"))
}

/// Whether `PEERPARTY_FOLLOW` is enabled in the child environment (matching `hook_rt`).
fn follow_all_env(env: &ChildEnv) -> bool {
    env.get(penv::FOLLOW)
        .and_then(|v| penv::parse_bool(&v.to_string_lossy()))
        .unwrap_or(false)
}

/// Parses `PEERPARTY_INSTANCE` from `env`, if present and valid.
fn instance_spec_from_env(env: &ChildEnv) -> Option<InstanceSpec> {
    let raw = env.get(penv::INSTANCE)?;
    let json = peerparty_protocol::json::Json::parse(&raw.to_string_lossy())?;
    InstanceSpec::from_json(&json)
}

/// Resolves the 0-based player slot from `PEERPARTY_PLAYER_SLOT` (falling back to
/// `PEERPARTY_INSTANCE.slot`, else `0`).
fn resolve_player_slot(env: &ChildEnv) -> u32 {
    env.get(penv::PLAYER_SLOT)
        .and_then(|v| v.to_string_lossy().trim().parse::<u32>().ok())
        .or_else(|| instance_spec_from_env(env).map(|s| s.slot))
        .unwrap_or(0)
}

/// Resolves the effective display name for `slot` (0-based) for per-copy argument
/// placeholders (`%PEERPARTY_NAME%`), matching PeerParty's split-screen and single-player
/// naming order (`--names` / Settings `identity_override`, `PEERPARTY_NAME`,
/// `PEERPARTY_OTHER_NAME`).
fn resolve_player_name(env: &ChildEnv, split: Option<&SplitScreen>, slot: u32) -> String {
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

/// Starts the game with the hook (`env` is its full environment), hosts the overlay on
/// `pipe` while it runs, and returns how it ended once it (and, with a game folder
/// `root`, every program started from it) has ended.
pub fn start(
    t: Target,
    mut env: ChildEnv,
    pipe: Option<host::pipe::Pipe>,
    prefs: Prefs,
    log_dir: &Path,
    root: Option<&Path>,
) -> Result<Exited, LaunchError> {
    let slot = resolve_player_slot(&env);
    let player_name = resolve_player_name(&env, None, slot);
    let expanded_args = wrapper::expand_player_args(&t.args, &player_name, slot);
    if let Some(pkg) = &t.pkg {
        return run_packaged(pkg, &t.exe, &expanded_args, &env, pipe, prefs, log_dir);
    }
    let exe = t.exe;
    if is_fake_epic_launcher_stub(&exe) {
        env.set_default(penv::FOLLOW, "1");
    }
    let x86 = match pe_machine(&exe)?.0 {
        0x8664 => false,
        0x014c => true,
        m => return Err(LaunchError::Machine(m)),
    };
    let dll = crate::hooks::extract(x86).map_err(|e| LaunchError::Other(e.to_string()))?;

    let mut cmdline = quote(exe.as_os_str());
    for a in &expanded_args {
        cmdline.push(" ");
        cmdline.push(quote(a));
    }
    let inherited = env::current_dir().ok().map(|p| strip_verbatim(&p));
    let (cwd, cwd_why) = working_dir(&exe, t.cwd.as_deref(), root, inherited.as_deref());
    if let Some(why) = cwd_why
        && !same_path(&cwd, exe.parent().unwrap_or(Path::new(".")))
    {
        launch::shell_note(&format!("working folder is {} ({why})", cwd.display()));
    }

    let tree = tree::Tree::new(root, follow_all_env(&env));

    // SAFETY: `exe`, `cmdline`, `cwd`, and `dll` are valid paths for the target whose
    // machine type matches `x86`; `tree` (if any) owns an open job handle. Returned
    // handles are closed before `start` returns.
    let (pi, loaded) = unsafe {
        start_injected(StartInjectedArgs {
            exe: &exe,
            cmdline: &cmdline,
            cwd: &cwd,
            env: &env,
            dll: &dll,
            x86,
            no_console_window: false,
            tree: tree.as_ref(),
            cpu_sets: None,
            opt_out_bg_throttling: false,
        })?
    };
    launch::remember(&t.listed);
    launch::shell_note(&format!(
        "started {} (pid {}, {}), logs in {}",
        exe.display(),
        pi.dwProcessId,
        if x86 { "x86" } else { "x64" },
        log_dir.display()
    ));

    let closer = tree.as_ref().map_or_else(
        || tree::Closer::process(pi.hProcess),
        |t| t.closer(pi.hProcess),
    );
    let close_listener = listen_for_close(closer);
    let fallback = loaded.map(|starter_loaded| tree::FallbackAttach {
        starter_loaded,
        dll: dll.clone(),
    });
    let watch = tree.and_then(|t| t.watch(pi.hProcess, pi.dwProcessId, exe.clone(), fallback));
    let done = watch.as_ref().map_or(pi.hProcess, |w| w.0);
    if let Some(pipe) = pipe {
        host::run(
            done,
            pi.dwProcessId,
            pipe,
            &exe,
            prefs,
            false,
            crate::ui::backend(),
        );
    }
    // SAFETY: `done` is either `pi.hProcess` or the watcher event handle from `watch`;
    // all handles (`pi.hThread`, `pi.hProcess`, and `watch.0` if present) are valid and
    // closed once after waiting finishes.
    unsafe {
        let waited = WaitForSingleObject(done, INFINITE) != WAIT_FAILED;
        drop(close_listener);
        let ended = watch
            .as_ref()
            .and_then(|w| w.1.lock().take())
            .unwrap_or_else(|| {
                let mut code = 0u32;
                let known = waited && GetExitCodeProcess(pi.hProcess, &mut code) != 0;
                tree::Ended {
                    pid: pi.dwProcessId,
                    exe: exe.clone(),
                    code: known.then_some(code),
                    ran: run_time(pi.hProcess),
                    starter: None,
                }
            });
        if let Some((pid, starter, code)) = &ended.starter {
            let code = code
                .map(|c| format!(" with exit code {c}"))
                .unwrap_or_default();
            launch::log_exit(
                log_dir,
                starter,
                *pid,
                &format!(
                    "{} ended{code}; the game went on in {} (pid {})",
                    starter.display(),
                    ended.exe.display(),
                    ended.pid
                ),
            );
        }
        CloseHandle(pi.hThread);
        CloseHandle(pi.hProcess);
        if let Some(w) = &watch {
            CloseHandle(w.0);
        }
        Ok(launch::report_exit(
            log_dir, &ended.exe, ended.pid, ended.code, ended.ran,
        ))
    }
}

/// Starts `split.instances` copies of `t` inside one unified `SessionHost` (`run_session`).
/// A split-screen copy's own Unity log, for a Unity game (`<exe>_Data` beside it) whose
/// arguments don't name one: every copy of a game writes the same `Player.log` under
/// LocalLow otherwise, their lines mixed mid-word, and nothing says which copy wrote an
/// error. It goes beside PeerParty's logs: `<game>-<start>-player<N>.unity.log`.
fn unity_log_for(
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
    let stem = exe.file_stem()?.to_string_lossy().into_owned();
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
fn solo_inputs(split: &SplitScreen, count: u32) -> SplitScreen {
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
fn pane_env_defaults(env: &mut ChildEnv, count: u32, no_vram_budget: bool) {
    if !no_vram_budget && count >= 2 {
        env.set_default(penv::VRAM_SHARE, count.to_string());
    }
    // Its window never holds the OS focus, even alone: keep SDL2/SDL3 games polling
    // gamepads, staying unminimized, accepting focus clicks without swallowing them,
    // routing controllers through DirectInput/XInput instead of RawInput, and avoiding
    // OS activation steals when windows are shown.
    env.set_default("SDL_JOYSTICK_ALLOW_BACKGROUND_EVENTS", "1");
    env.set_default("SDL_VIDEO_MINIMIZE_ON_FOCUS_LOSS", "0");
    env.set_default("SDL_MOUSE_FOCUS_CLICKTHROUGH", "1");
    env.set_default("SDL_JOYSTICK_RAWINPUT", "0");
    env.set_default("SDL_WINDOW_NO_ACTIVATION_WHEN_SHOWN", "1");
    // Keep FNA games using window-local mouse coordinates instead of global desktop
    // polling and suppress synchronous WM_PAINT redraws during pane moves.
    env.set_default("FNA_MOUSE_DISABLE_GLOBAL_ACCESS", "1");
    env.set_default("FNA_WIN32_IGNORE_WM_PAINT", "1");
}

pub fn start_session(
    t: Target,
    base_env: ChildEnv,
    split: &SplitScreen,
    prefs: Prefs,
    log_dir: &Path,
    root: Option<&Path>,
) -> Result<Exited, LaunchError> {
    launch::set_log_dir(log_dir);
    if t.packaged() {
        return Err(LaunchError::Other(
            "split-screen sessions aren't supported for packaged Microsoft Store games yet".into(),
        ));
    }
    let count = split.instances.clamp(1, SplitScreen::MAX_INSTANCES);
    let split = &solo_inputs(split, count);
    let exe = t.exe;
    let (machine, console) = pe_machine(&exe)?;
    let x86 = match machine {
        0x8664 => false,
        0x014c => true,
        m => return Err(LaunchError::Machine(m)),
    };
    let dll = crate::hooks::extract(x86).map_err(|e| LaunchError::Other(e.to_string()))?;
    let inherited = env::current_dir().ok().map(|p| strip_verbatim(&p));
    let (cwd, cwd_why) = working_dir(&exe, t.cwd.as_deref(), root, inherited.as_deref());
    if let Some(why) = cwd_why
        && !same_path(&cwd, exe.parent().unwrap_or(Path::new(".")))
    {
        launch::shell_note(&format!("working folder is {} ({why})", cwd.display()));
    }
    let stamp = {
        let [y, mo, d, h, mi, s] = crate::platform::local_time();
        format!("{y:04}{mo:02}{d:02}-{h:02}{mi:02}{s:02}")
    };

    // Enable DPI awareness before measuring the monitors so every game starts with the
    // exact physical pane dimensions and DPI of its hosting monitor in `PEERPARTY_INSTANCE`.
    let monitors = host::initial_session_monitors(split.monitor);
    let bounds = monitors
        .first()
        .copied()
        .ok_or_else(|| LaunchError::Other("no monitors found".into()))?;
    // How the session's window shows the copies: the environment's or the game's setting
    // (`settings_env` put the game's in the environment unless one was there).
    let compositor = base_env
        .get(penv::COMPOSITOR)
        .map(|v| v.to_string_lossy().into_owned());
    let dwm = compositor
        .as_deref()
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("dwm"));
    let pixels = host::pixel_frames(compositor.as_deref());
    launch::shell_note(&format!(
        "the session's window shows {}",
        if dwm {
            "the copies' windows (PEERPARTY_COMPOSITOR=dwm)"
        } else if pixels {
            "the copies' frames, read back as pixels (PEERPARTY_COMPOSITOR=pixels)"
        } else {
            "the copies' frames, drawn on the GPU"
        }
    ));
    let want_companion = split.companion || penv::env_bool(penv::COMPANION).unwrap_or(false);
    let (spawn_monitors, slots) = host::resolve_initial_launch_layout(
        &split.layout,
        &monitors,
        count as usize,
        want_companion,
    );
    let slot_bounds = |s: usize| -> host::MonitorBounds {
        let m = slots
            .get(s)
            .map_or(0, |sl| usize::from(sl.monitor))
            .min(spawn_monitors.len().saturating_sub(1));
        spawn_monitors.get(m).copied().unwrap_or(bounds)
    };
    let panes: Vec<peerparty_protocol::session::PaneRect> = slots
        .iter()
        .enumerate()
        .map(|(i, sl)| {
            let b = slot_bounds(i);
            sl.rect.to_pane_rect(b.width, b.height)
        })
        .collect();

    // Fair-share CPU core partitioning (soft Windows CPU Sets + reported logical core cap)
    // and GPU VRAM budget sharing, unless turned off in settings.
    let (cpu_sets, cpu_cores) = compute_cpu_balance(split.no_cpu_balance, count);

    let ctx = SpawnCtx {
        exe: exe.clone(),
        args: t.args,
        cwd: cwd.to_path_buf(),
        base_env,
        split: split.clone(),
        dll,
        x86,
        console,
        log_dir: log_dir.to_path_buf(),
        root: root.map(Path::to_path_buf),
        stamp,
        monitors: spawn_monitors.clone(),
        slots: slots.clone(),
        dwm,
        count,
        cpu_sets,
        cpu_cores,
    };

    let all_inputs: Vec<launch::SlotInput> = (0..count).map(|s| split.input(s)).collect();
    if is_unified_launch_canceled() {
        return Ok(Exited(Some(0)));
    }
    // Run the initial controller scan synchronously before launching copy 0 so every
    // pre-created InputBlock carries its real pre-seated pad (with correlated `&IG_`
    // hid_key) or cloaked standby anchor before instruction 0.
    let mut prewarmed_input = Some(host::PrewarmedInput::prepare(&all_inputs));

    let simultaneous = count <= 1 || split.stagger == launch::StaggerMode::Fixed(0);
    let initial_count = if simultaneous { count } else { 1 };
    let copies = std::rc::Rc::new(std::cell::RefCell::new(
        Vec::<(u32, SessionCopy)>::with_capacity(count as usize),
    ));
    let mut launches: Vec<SessionLaunch> = Vec::with_capacity(initial_count as usize);

    for slot in 0..initial_count {
        if is_unified_launch_canceled() {
            abort_started_copies(&launches, &copies, log_dir, &exe);
            return Ok(Exited(Some(0)));
        }
        let b = slot_bounds(slot as usize);
        let pane = panes
            .get(slot as usize)
            .map(|p| peerparty_protocol::session::PaneRect {
                x: b.x.saturating_add(p.x),
                y: b.y.saturating_add(p.y),
                width: p.width,
                height: p.height,
            });
        let virt = pane.and_then(|p| {
            let sl = slots.get(slot as usize)?;
            let (w, h) = sl.aspect.size_for(p, sl.fit, b.width, b.height);
            Some(peerparty_protocol::session::scale_dimensions_for(
                w,
                h,
                split.render_scale,
                count as usize,
            ))
        });
        let initial_snap = prewarmed_input
            .as_mut()
            .map(|p| p.initial_snapshot(slot as usize));
        match ctx.spawn_slot(slot, pane, virt, initial_snap) {
            Ok((launch, copy)) => {
                copies.borrow_mut().push((launch.spec.slot, copy));
                launches.push(launch);
            }
            Err(e) => {
                // The copies started already go: every program of each (a starter may
                // have started its game by now).
                abort_started_copies(&launches, &copies, log_dir, &exe);
                return Err(e);
            }
        }
    }

    let spawner: Option<host::PendingSpawner> = (!simultaneous).then(|| {
        let copies = copies.clone();
        Box::new(move |slot, pane, virt, initial_snap| {
            let (launch, copy) = ctx
                .spawn_slot(slot, pane, virt, initial_snap)
                .map_err(|e| host::SessionSpawnError(e.to_string()))?;
            copies.borrow_mut().push((launch.spec.slot, copy));
            Ok(launch)
        }) as host::PendingSpawner
    });

    launch::remember(&t.listed);
    // Close all in the launcher's window goes through the session, as its own window's
    // Close does: each copy asked, then ended after a while.
    let close_listener = listen_for_close_with(host::close_session);
    host::run_session(
        launches,
        host::SessionLook {
            layout: split.layout.clone(),
            bounds,
            monitors,
            dwm,
            pixels,
            no_kbm: split.no_kbm,
            stagger: split.stagger,
            perf: host::SessionPerf {
                sync: !split.no_sync,
                render_scale: split.render_scale,
                upscale: !split.no_upscale,
                fps: split.fps,
                vram_budget: !split.no_vram_budget,
                cpu_balance: !split.no_cpu_balance,
            },
            total_count: count as usize,
            all_inputs,
            prewarmed_input,
            audio_per_display: false,
            audio_outputs: Vec::new(),
            companion: split.companion,
            backend: crate::ui::backend(),
        },
        spawner,
        &exe,
        prefs,
        false,
    );
    drop(close_listener);

    // PeerParty's exit code is the first player's, unless another player's game crashed:
    // a session is as good as its worst copy.
    let copies: Vec<(u32, SessionCopy)> = std::mem::take(&mut *copies.borrow_mut());
    let mut exits = Vec::with_capacity(copies.len());
    let deadline = Instant::now() + SESSION_EXIT_WAIT_TIMEOUT;
    for (player, c) in copies {
        // SAFETY: Each `SessionCopy` owns its unique process/thread/watch handles and
        // `wait_until` consumes and closes them exactly once.
        let exited = unsafe { c.wait_until(log_dir, &exe, deadline) };
        if exited.0 != Some(0) {
            launch::shell_note(&format!(
                "player {}'s game ended with {}",
                player + 1,
                exited
                    .0
                    .map_or("no exit code".into(), |c| format!("exit code {c:#X}"))
            ));
        }
        exits.push(exited);
    }
    Ok(session_exit(exits))
}

fn compute_cpu_balance(no_cpu_balance: bool, count: u32) -> (Vec<Vec<u32>>, Option<u32>) {
    if no_cpu_balance || count < 2 {
        return (Vec::new(), None);
    }
    let all = cpu::query_cpu_sets();
    let parts = cpu::partition_cpu_sets(&all, count as usize);
    if !parts.is_empty() {
        launch::shell_note(&format!(
            "split screen: balancing CPU cores across {count} copies ({} logical processors partitioned)",
            all.len()
        ));
    }
    let total = std::thread::available_parallelism()
        .map(|n| n.get() as u32)
        .unwrap_or(0);
    (parts, cpu::recommended_worker_cores(total, count))
}

fn abort_started_copies(
    launches: &[SessionLaunch],
    copies: &std::rc::Rc<std::cell::RefCell<Vec<(u32, SessionCopy)>>>,
    log_dir: &Path,
    exe: &Path,
) {
    for l in launches {
        if let Some(stop) = &l.stop {
            stop.force();
        }
    }
    let started: Vec<(u32, SessionCopy)> = std::mem::take(&mut *copies.borrow_mut());
    let deadline = Instant::now() + SESSION_EXIT_WAIT_TIMEOUT;
    for (_, c) in started {
        // SAFETY: Each `SessionCopy` owns its unique process/thread/watch handles and
        // `wait_until` consumes and closes them exactly once.
        unsafe { c.wait_until(log_dir, exe, deadline) };
    }
}

/// Owned launch context so split-screen copies 2..N can be started on demand by
/// `SessionHost`'s smart ready-gate stagger queue.
struct SpawnCtx {
    exe: PathBuf,
    args: Vec<OsString>,
    cwd: PathBuf,
    base_env: ChildEnv,
    split: SplitScreen,
    dll: PathBuf,
    x86: bool,
    /// The game is a console program (`pe_machine`): each copy's console has no window.
    console: bool,
    log_dir: PathBuf,
    root: Option<PathBuf>,
    stamp: String,
    monitors: Vec<host::MonitorBounds>,
    slots: Vec<peerparty_protocol::session::PaneSlot>,
    dwm: bool,
    count: u32,
    cpu_sets: Vec<Vec<u32>>,
    cpu_cores: Option<u32>,
}

impl SpawnCtx {
    fn spawn_slot(
        &self,
        slot: u32,
        pane: Option<peerparty_protocol::session::PaneRect>,
        virt: Option<(u32, u32)>,
        initial_snap: Option<peerparty_protocol::input_shm::InputSnapshot>,
    ) -> Result<(SessionLaunch, SessionCopy), LaunchError> {
        let mut env = self.base_env.clone();
        let mut spec = copy_spec(&env, &self.split, slot, self.count, self.dwm);
        let player = spec.slot;
        if player == 0 {
            env.remove(penv::COPY_SAVES);
        }
        let pipe = host::pipe::Pipe::for_game(env.get(penv::IPC).as_deref()).ok_or_else(|| {
            LaunchError::Other(format!(
                "couldn't create IPC pipe for player {}",
                player + 1
            ))
        })?;
        launch::connect(&mut env, &pipe);
        // Its saves are that player's from the hook's start (hook saves/mod.rs).
        env.set(penv::PLAYER_SLOT, player.to_string());
        pane_env_defaults(&mut env, self.count, self.split.no_vram_budget);
        if let Some(cores) = self.cpu_cores {
            env.set_default(penv::CPU_CORES, cores.to_string());
        }
        if let Some(pane) = pane {
            let (vw, vh) = virt.unwrap_or((pane.width, pane.height));
            let mon = self
                .slots
                .get(slot as usize)
                .map_or(0, |s| usize::from(s.monitor))
                .min(self.monitors.len().saturating_sub(1));
            let dpi = self.monitors.get(mon).map_or(96, |b| b.dpi);
            spec.pane = Some(peerparty_protocol::session::PaneRect {
                x: pane.x,
                y: pane.y,
                width: vw,
                height: vh,
            });
            spec.virtual_width = Some(vw);
            spec.virtual_height = Some(vh);
            spec.dpi = Some(dpi);
        }
        env.set(penv::INSTANCE, spec.to_json().to_string());
        // Create the virtual input block before launch so the hook attaches to it at
        // process start (`PEERPARTY_INPUT_SHM`), closing the startup window before IPC
        // connects and before starter processes hand off.
        let mut input_block = host::create_input_block_for_slot(slot, &pipe);
        if let Some(b) = &mut input_block {
            if let Some(mut snap) = initial_snap {
                seed_compositor_hwnd(&mut snap, peerparty_host::persistent_shell_hwnd());
                b.publish(&snap);
            }
            env.set(penv::INPUT_SHM, b.name.clone());
        }

        let player_name = resolve_player_name(&env, Some(&self.split), player);
        let expanded_args = wrapper::expand_player_args(&self.args, &player_name, player);
        let mut line = quote(self.exe.as_os_str());
        for a in &expanded_args {
            line.push(" ");
            line.push(quote(a));
        }
        if let Some(unity_log) = unity_log_for(
            &self.exe,
            &expanded_args,
            &self.log_dir,
            &self.stamp,
            slot + 1,
            self.count,
        ) {
            launch::shell_note(&format!(
                "player {}'s Unity log is {}",
                slot + 1,
                unity_log.display()
            ));
            line.push(" -logFile ");
            line.push(quote(unity_log.as_os_str()));
        }
        // Each copy has a job of its own: a starter (Unreal's bootstrap, a launcher beside
        // the game) ends once its game runs, and the copy is the game's programs from the
        // game's folder (or any followed child when PEERPARTY_FOLLOW=1) until the last of
        // them ends, as a game started alone is (tree.rs).
        if is_fake_epic_launcher_stub(&self.exe) {
            env.set_default(penv::FOLLOW, "1");
        }
        let tree = tree::Tree::new(self.root.as_deref(), follow_all_env(&env));
        let preferred_cpus = self.cpu_sets.get(slot as usize).map(Vec::as_slice);
        // A console program started from a program without a console gets a new console
        // window (in Windows Terminal, on Windows 11) over the session's window, where it
        // only hides the panes, and closing it ends that player's game. Its console stays;
        // only the window goes.
        // SAFETY: `self.exe`, `line`, `self.cwd`, and `self.dll` are valid paths for the
        // target whose machine type matches `self.x86`; `tree` (if any) owns an open job
        // handle. Returned handles are transferred to `SessionCopy` and closed in `wait_until`.
        let (pi, loaded) = unsafe {
            start_injected(StartInjectedArgs {
                exe: &self.exe,
                cmdline: &line,
                cwd: &self.cwd,
                env: &env,
                dll: &self.dll,
                x86: self.x86,
                no_console_window: self.console,
                tree: tree.as_ref(),
                cpu_sets: preferred_cpus,
                opt_out_bg_throttling: true,
            })?
        };
        launch::shell_note(&format!(
            "started player {} ({}, pid {}, {})",
            player + 1,
            self.exe.display(),
            pi.dwProcessId,
            if self.x86 { "x86" } else { "x64" }
        ));
        // The copy's own log says so too (hook child.rs `note_own_console`): it isn't
        // there yet for a `launch::note`.
        if self.console {
            launch::shell_note(&format!(
                "player {}'s game is a console program: its console has no window",
                player + 1
            ));
        }
        let closer = tree.as_ref().map_or_else(
            || tree::Closer::process(pi.hProcess),
            |tr| tr.closer(pi.hProcess),
        );
        let fallback = loaded.map(|starter_loaded| tree::FallbackAttach {
            starter_loaded,
            dll: self.dll.clone(),
        });
        let job_closer = tree.as_ref().map(|tr| tr.closer(pi.hProcess));
        let watch =
            tree.and_then(|tr| tr.watch(pi.hProcess, pi.dwProcessId, self.exe.clone(), fallback));
        let done = watch.as_ref().map_or(pi.hProcess, |w| w.0);
        let launch = SessionLaunch {
            process: done,
            pid: pi.dwProcessId,
            pipe,
            spec,
            input: self.split.input(slot),
            input_block,
            stop: Some(Box::new(closer)),
        };
        let copy = SessionCopy {
            pi,
            watch,
            job_closer,
        };
        Ok((launch, copy))
    }
}
