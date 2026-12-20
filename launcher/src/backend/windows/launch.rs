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
use std::ffi::{OsStr, OsString, c_void};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use std::{fs, mem, ptr};

use peerparty_protocol::env as penv;
use peerparty_protocol::session::{InstanceId, InstanceSpec};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_FAILED, WAIT_TIMEOUT};
use windows_sys::Win32::System::Diagnostics::Debug::WriteProcessMemory;
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAllocEx, VirtualFreeEx,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW,
    GetExitCodeProcess, INFINITE, PROCESS_INFORMATION, QueueUserAPC, ResumeThread, STARTUPINFOW,
    TerminateProcess, WaitForSingleObject,
};

use super::{cpu, os_error, packaged, tree, wide, wide_bytes, wow64, wrapper};
use crate::host::{self, SessionLaunch};
use crate::launch::{self, ChildEnv, Exited, LaunchError, SplitScreen};
use crate::ui::store::Prefs;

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
        let w = wrapper::read(&exe, &args).map_err(LaunchError::Other)?;
        let real = fs::canonicalize(&w.exe).map_err(|e| LaunchError::missing(&w.exe, &e))?;
        eprintln!(
            "peerparty: {} runs {}: starting that",
            exe.display(),
            w.exe.display()
        );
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
    packaged::attach(rest).map_err(LaunchError::Other)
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
    let dll = crate::hooks::extract(x86).map_err(LaunchError::Other)?;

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
        eprintln!("peerparty: working folder is {} ({why})", cwd.display());
    }

    let tree = tree::Tree::new(root, follow_all_env(&env));

    let (pi, loaded) = unsafe {
        start_injected(
            &exe,
            &cmdline,
            &cwd,
            &env,
            &dll,
            x86,
            false,
            tree.as_ref(),
            None,
            false,
        )?
    };
    launch::remember(&t.listed);
    eprintln!(
        "peerparty: started {} (pid {}, {}), logs in {}",
        exe.display(),
        pi.dwProcessId,
        if x86 { "x86" } else { "x64" },
        log_dir.display()
    );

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
) -> Option<PathBuf> {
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
    let exe = t.exe;
    let (machine, console) = pe_machine(&exe)?;
    let x86 = match machine {
        0x8664 => false,
        0x014c => true,
        m => return Err(LaunchError::Machine(m)),
    };
    let dll = crate::hooks::extract(x86).map_err(LaunchError::Other)?;
    let inherited = env::current_dir().ok().map(|p| strip_verbatim(&p));
    let (cwd, cwd_why) = working_dir(&exe, t.cwd.as_deref(), root, inherited.as_deref());
    if let Some(why) = cwd_why
        && !same_path(&cwd, exe.parent().unwrap_or(Path::new(".")))
    {
        eprintln!("peerparty: working folder is {} ({why})", cwd.display());
    }
    let stamp = {
        let [y, mo, d, h, mi, s] = crate::platform::local_time();
        format!("{y:04}{mo:02}{d:02}-{h:02}{mi:02}{s:02}")
    };

    // Enable DPI awareness before measuring the monitors so every game starts with the
    // exact physical pane dimensions and DPI of its hosting monitor in `PEERPARTY_INSTANCE`.
    let monitors = host::initial_session_monitors(split.monitor);
    let bounds = monitors[0];
    // How the session's window shows the copies: the environment's or the game's setting
    // (`settings_env` put the game's in the environment unless one was there).
    let compositor = base_env
        .get(penv::COMPOSITOR)
        .map(|v| v.to_string_lossy().into_owned());
    let dwm = compositor
        .as_deref()
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("dwm"));
    let pixels = host::pixel_frames(compositor.as_deref());
    eprintln!(
        "peerparty: the session's window shows {}",
        if dwm {
            "the copies' windows (PEERPARTY_COMPOSITOR=dwm)"
        } else if pixels {
            "the copies' frames, read back as pixels (PEERPARTY_COMPOSITOR=pixels)"
        } else {
            "the copies' frames, drawn on the GPU"
        }
    );
    let slots = split.layout.to_slots_for(count as usize, monitors.len());
    let slot_bounds = |s: usize| -> host::MonitorBounds {
        let m = slots
            .get(s)
            .map_or(0, |sl| usize::from(sl.monitor))
            .min(monitors.len().saturating_sub(1));
        monitors[m]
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
    let cpu_sets = if !split.no_cpu_balance && count >= 2 {
        let all = cpu::query_cpu_sets();
        let parts = cpu::partition_cpu_sets(&all, count as usize);
        if !parts.is_empty() {
            eprintln!(
                "peerparty: split screen: balancing CPU cores across {count} copies ({} logical processors partitioned)",
                all.len()
            );
        }
        parts
    } else {
        Vec::new()
    };
    let cpu_cores = if !split.no_cpu_balance && count >= 2 {
        let total = std::thread::available_parallelism()
            .map(|n| n.get() as u32)
            .unwrap_or(0);
        cpu::recommended_worker_cores(total, count)
    } else {
        None
    };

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
        monitors: monitors.clone(),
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
    let mut prewarmed_input = (count > 1).then(|| host::PrewarmedInput::prepare(&all_inputs));

    let simultaneous = count <= 1 || split.stagger == launch::StaggerMode::Fixed(0);
    let initial_count = if simultaneous { count } else { 1 };
    let copies = std::rc::Rc::new(std::cell::RefCell::new(Vec::<SessionCopy>::with_capacity(
        count as usize,
    )));
    let mut launches: Vec<SessionLaunch> = Vec::with_capacity(initial_count as usize);

    for slot in 0..initial_count {
        if is_unified_launch_canceled() {
            for l in &launches {
                if let Some(stop) = &l.stop {
                    stop.force();
                }
            }
            let started: Vec<SessionCopy> = std::mem::take(&mut *copies.borrow_mut());
            let deadline = Instant::now() + SESSION_EXIT_WAIT_TIMEOUT;
            for c in started {
                unsafe { c.wait_until(log_dir, &exe, deadline) };
            }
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
            let (w, h) = slots.get(slot as usize)?.aspect.size_for(
                p,
                slots[slot as usize].fit,
                b.width,
                b.height,
            );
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
                launches.push(launch);
                copies.borrow_mut().push(copy);
            }
            Err(e) => {
                // The copies started already go: every program of each (a starter may
                // have started its game by now).
                for l in &launches {
                    if let Some(stop) = &l.stop {
                        stop.force();
                    }
                }
                let started: Vec<SessionCopy> = std::mem::take(&mut *copies.borrow_mut());
                let deadline = Instant::now() + SESSION_EXIT_WAIT_TIMEOUT;
                for c in started {
                    unsafe { c.wait_until(log_dir, &exe, deadline) };
                }
                return Err(e);
            }
        }
    }

    let spawner: Option<host::PendingSpawner> = (!simultaneous).then(|| {
        let copies = copies.clone();
        Box::new(move |slot, pane, virt, initial_snap| {
            let (launch, copy) = ctx
                .spawn_slot(slot, pane, virt, initial_snap)
                .map_err(|e| e.to_string())?;
            copies.borrow_mut().push(copy);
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
            sync: !split.no_sync,
            render_scale: split.render_scale,
            upscale: !split.no_upscale,
            fps: split.fps,
            vram_budget: !split.no_vram_budget,
            cpu_balance: !split.no_cpu_balance,
            total_count: count as usize,
            all_inputs,
            prewarmed_input,
            audio_per_display: false,
            audio_outputs: Vec::new(),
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
    let copies: Vec<SessionCopy> = std::mem::take(&mut *copies.borrow_mut());
    let mut exits = Vec::with_capacity(copies.len());
    let deadline = Instant::now() + SESSION_EXIT_WAIT_TIMEOUT;
    for (i, c) in copies.into_iter().enumerate() {
        let exited = unsafe { c.wait_until(log_dir, &exe, deadline) };
        if exited.0 != Some(0) {
            eprintln!(
                "peerparty: player {}'s game ended with {}",
                i + 1,
                exited
                    .0
                    .map_or("no exit code".into(), |c| format!("exit code {c:#X}"))
            );
        }
        exits.push(exited);
    }
    Ok(session_exit(exits))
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
        if slot == 0 {
            env.remove(penv::COPY_SAVES);
        }
        let pipe = host::pipe::Pipe::for_game(env.get(penv::IPC).as_deref()).ok_or_else(|| {
            LaunchError::Other(format!("couldn't create IPC pipe for player {}", slot + 1))
        })?;
        launch::connect(&mut env, &pipe);
        let mut spec = InstanceSpec::solo(InstanceId(slot), slot);
        // The session's window draws the copy's frames itself (host/gpu.rs), unless told
        // to show the copies' windows.
        spec.compositor_capture = !self.dwm;
        // Compositor capture puts the session window in front of the game's real HWND,
        // so engines checking GetForegroundWindow() need focus_spoof even for 1 player.
        spec.focus_spoof = self.count > 1 || spec.compositor_capture;
        spec.input_assignment = self.split.input(slot).assignment(slot);
        spec.identity_override = self.split.name(slot);
        // Its saves are that player's from the hook's start (hook saves/mod.rs).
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
        let mut input_block = (self.count > 1)
            .then(|| host::create_input_block_for_slot(slot, &pipe))
            .flatten();
        if let Some(b) = &mut input_block {
            if let Some(mut snap) = initial_snap {
                seed_compositor_hwnd(&mut snap, crate::host::persistent_shell_hwnd());
                b.publish(&snap);
            }
            env.set(penv::INPUT_SHM, b.name.clone());
        }

        let player_name = resolve_player_name(&env, Some(&self.split), slot);
        let expanded_args = wrapper::expand_player_args(&self.args, &player_name, slot);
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
        ) {
            eprintln!(
                "peerparty: player {}'s Unity log is {}",
                slot + 1,
                unity_log.display()
            );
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
        let (pi, loaded) = unsafe {
            start_injected(
                &self.exe,
                &line,
                &self.cwd,
                &env,
                &self.dll,
                self.x86,
                self.console,
                tree.as_ref(),
                preferred_cpus,
                true,
            )?
        };
        eprintln!(
            "peerparty: started player {} ({}, pid {}, {})",
            slot + 1,
            self.exe.display(),
            pi.dwProcessId,
            if self.x86 { "x86" } else { "x64" }
        );
        // The copy's own log says so too (hook child.rs `note_own_console`): it isn't
        // there yet for a `launch::note`.
        if self.console {
            eprintln!(
                "peerparty: player {}'s game is a console program: its console has no window",
                slot + 1
            );
        }
        let closer = tree.as_ref().map_or_else(
            || tree::Closer::process(pi.hProcess),
            |tr| tr.closer(pi.hProcess),
        );
        let fallback = loaded.map(|starter_loaded| tree::FallbackAttach {
            starter_loaded,
            dll: self.dll.clone(),
        });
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
        let copy = SessionCopy { pi, watch };
        Ok((launch, copy))
    }
}

/// What a split-screen session ends with: the first player's exit, unless another
/// player's game ended with an error.
fn session_exit(exits: Vec<Exited>) -> Exited {
    let first = exits.first().map_or(Exited(Some(0)), |e| Exited(e.0));
    if first.0 != Some(0) {
        return first;
    }
    exits.into_iter().find(|e| e.0 != Some(0)).unwrap_or(first)
}

/// Shared budget for waiting on game process handles after `host::run_session` returns
/// (or after a mid-launch abort/cancel). Prevents a wedged process from hanging the
/// unified-shell session thread permanently once `SessionHost` has already detached it.
const SESSION_EXIT_WAIT_TIMEOUT: Duration = Duration::from_secs(3);

fn remaining_wait_ms(deadline: Instant, now: Instant) -> u32 {
    let rem = deadline.saturating_duration_since(now);
    rem.as_millis().min(u128::from(u32::MAX - 1)) as u32
}

fn is_unified_launch_canceled() -> bool {
    peerparty_launcher_rt::shell_state::is_unified_shell_mode()
        && peerparty_launcher_rt::shell_state::take_close_asked()
}

/// One copy of a split-screen session: the program started, and the wait for all of its
/// programs (tree.rs; none if it couldn't be put in a job).
struct SessionCopy {
    pi: PROCESS_INFORMATION,
    watch: Option<(
        HANDLE,
        std::sync::Arc<peerparty_core::sync::Mutex<Option<tree::Ended>>>,
    )>,
}

impl SessionCopy {
    /// Waits up to `deadline` for every program of this copy to end, says how it ended in
    /// its log, and releases its handles. If the process is still alive past `deadline`,
    /// issues a final `TerminateProcess` and detaches so the session thread cannot hang.
    unsafe fn wait_until(self, log_dir: &Path, exe: &Path, deadline: Instant) -> Exited {
        let pi = self.pi;
        let done = self.watch.as_ref().map_or(pi.hProcess, |w| w.0);
        unsafe {
            let wait_ms = remaining_wait_ms(deadline, Instant::now());
            let wait_res = WaitForSingleObject(done, wait_ms);
            let timed_out = wait_res == WAIT_TIMEOUT;
            if timed_out {
                let _ = TerminateProcess(pi.hProcess, 1);
                launch::shell_note(&format!(
                    "peerparty: player process {} (pid {}) did not exit within {}s after session close; detaching",
                    exe.display(),
                    pi.dwProcessId,
                    SESSION_EXIT_WAIT_TIMEOUT.as_secs(),
                ));
            }
            let waited = !timed_out && wait_res != WAIT_FAILED;
            let ended = self
                .watch
                .as_ref()
                .and_then(|w| w.1.lock().take())
                .unwrap_or_else(|| {
                    let mut code = 0u32;
                    let known = waited && GetExitCodeProcess(pi.hProcess, &mut code) != 0;
                    tree::Ended {
                        pid: pi.dwProcessId,
                        exe: exe.to_path_buf(),
                        code: known.then_some(code),
                        ran: run_time(pi.hProcess),
                        starter: None,
                    }
                });
            if let Some((pid, starter, code)) = &ended.starter {
                let code = code
                    .map(|c| format!(" with exit code {c}"))
                    .unwrap_or_default();
                let line = format!(
                    "{} ended{code}; the game went on in {} (pid {})",
                    starter.display(),
                    ended.exe.display(),
                    ended.pid
                );
                launch::log_exit(log_dir, starter, *pid, &line);
            }
            CloseHandle(pi.hThread);
            CloseHandle(pi.hProcess);
            if let Some(w) = &self.watch {
                CloseHandle(w.0);
            }
            launch::report_exit(log_dir, &ended.exe, ended.pid, ended.code, ended.ran)
        }
    }
}

/// A Microsoft Store (GDK) game: started through Windows' packaged-app activation with
/// PeerParty attached (packaged.rs), then hosted and waited for like any other.
fn run_packaged(
    pkg: &packaged::Package,
    exe: &Path,
    game_args: &[OsString],
    env: &ChildEnv,
    pipe: Option<host::pipe::Pipe>,
    prefs: Prefs,
    log_dir: &Path,
) -> Result<Exited, LaunchError> {
    let peerparty = env::current_exe().map_err(|e| LaunchError::Other(e.to_string()))?;
    let vars = env.peerparty_vars();
    let args: Vec<String> = game_args
        .iter()
        .map(|a| quote(a).to_string_lossy().into_owned())
        .collect();
    let helper =
        packaged::start(pkg, &peerparty, &args.join(" "), &vars).map_err(LaunchError::Other)?;
    launch::remember(exe);
    eprintln!(
        "peerparty: started {} (package {}, helper pid {helper}), logs in {}",
        pkg.aumid,
        pkg.full_name,
        log_dir.display()
    );
    let (process, pid) = packaged::wait_for_game(pkg, helper)
        .ok_or_else(|| LaunchError::Other("the game's process never appeared".into()))?;
    let close_listener = listen_for_close(tree::Closer::process(process));
    if let Some(pipe) = pipe {
        host::run(
            process,
            pid,
            pipe,
            &pkg.game,
            prefs,
            true,
            crate::ui::backend(),
        );
    }
    unsafe {
        let mut code = 0u32;
        let known = WaitForSingleObject(process, INFINITE) != WAIT_FAILED
            && GetExitCodeProcess(process, &mut code) != 0;
        drop(close_listener);
        let ran = run_time(process);
        CloseHandle(process);
        Ok(launch::report_exit(
            log_dir,
            &pkg.game,
            pid,
            known.then_some(code),
            ran,
        ))
    }
}

/// How long the game process ran, from its creation and exit times.
pub unsafe fn run_time(process: HANDLE) -> Option<std::time::Duration> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::GetProcessTimes;
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    if unsafe { GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user) } == 0 {
        return None;
    }
    let t = |f: FILETIME| (u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime);
    let ticks = t(exited).checked_sub(t(created))?;
    Some(std::time::Duration::from_nanos(ticks * 100))
}

fn xlive_on_disk(exe: &Path, cwd: &Path, env: &ChildEnv) -> bool {
    if exe.parent().is_some_and(|d| d.join("xlive.dll").is_file())
        || cwd.join("xlive.dll").is_file()
    {
        return true;
    }
    let sys_root = env
        .get("SystemRoot")
        .unwrap_or_else(|| OsString::from(r"C:\Windows"));
    let sys_root = Path::new(&sys_root);
    if sys_root.join(r"SysWOW64\xlive.dll").is_file()
        || sys_root.join(r"System32\xlive.dll").is_file()
    {
        return true;
    }
    env.get("PATH")
        .is_some_and(|p| env::split_paths(&p).any(|d| d.join("xlive.dll").is_file()))
}

fn should_hide_xlive(exe: &Path, cwd: &Path, env: &ChildEnv) -> bool {
    let active = env.is_set(penv::ACTIVE);
    let official = env
        .get(penv::NETWORK)
        .is_some_and(|v| v.to_string_lossy().trim().eq_ignore_ascii_case("official"));
    let skipped = env.get(penv::SKIP).is_some_and(|v| {
        v.to_string_lossy()
            .split([',', ';'])
            .any(|s| s.trim().eq_ignore_ascii_case("gfwl"))
    });
    active && !official && !skipped && !xlive_on_disk(exe, cwd, env)
}

unsafe fn start_injected(
    exe: &Path,
    cmdline: &OsStr,
    cwd: &Path,
    env: &ChildEnv,
    dll: &Path,
    x86: bool,
    no_console_window: bool,
    tree: Option<&tree::Tree>,
    cpu_sets: Option<&[u32]>,
    opt_out_bg_throttling: bool,
) -> Result<(PROCESS_INFORMATION, Option<HANDLE>), LaunchError> {
    unsafe {
        let app = wide(exe);
        let mut cmd = wide(cmdline);
        let dir = wide(cwd);
        let env_block = env.block();
        let mut si: STARTUPINFOW = mem::zeroed();
        si.cb = mem::size_of::<STARTUPINFOW>() as u32;
        let mut pi: PROCESS_INFORMATION = mem::zeroed();
        if CreateProcessW(
            app.as_ptr(),
            cmd.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            0,
            CREATE_SUSPENDED
                | CREATE_UNICODE_ENVIRONMENT
                | if no_console_window {
                    CREATE_NO_WINDOW
                } else {
                    0
                },
            env_block.as_ptr().cast(),
            dir.as_ptr(),
            &si,
            &mut pi,
        ) == 0
        {
            let e = std::io::Error::last_os_error();
            return Err(LaunchError::os(format!("CreateProcess failed: {e}"), &e));
        }

        let fail = |err: LaunchError| {
            TerminateProcess(pi.hProcess, 1);
            CloseHandle(pi.hThread);
            CloseHandle(pi.hProcess);
            err
        };

        let injected = if x86 {
            wow64::inject(&pi, dll, should_hide_xlive(exe, cwd, env))
        } else {
            inject_x64(&pi, dll)
        };
        if let Err(what) = injected {
            return Err(fail(LaunchError::Inject(what)));
        }
        // Before it runs, so every program it starts is in the job too.
        if tree.is_some_and(|t| !t.add(pi.hProcess)) {
            eprintln!(
                "peerparty: can't watch the programs the game starts ({}); waiting for this one only",
                std::io::Error::last_os_error()
            );
        }
        if let Some(ids) = cpu_sets {
            let _ = cpu::apply_cpu_sets(pi.hProcess, ids);
        }
        if opt_out_bg_throttling {
            let _ = peerparty_launcher_perf::disable_background_throttling(pi.hProcess);
        }
        // An x64 game's hook loads once it runs (the APC): it says so on this event, and
        // a game it never loads in is reported (a 32-bit one's load was waited for).
        let loaded = if !x86 { watch_hook_load(&pi) } else { None };
        if ResumeThread(pi.hThread) == u32::MAX {
            if let Some(ev) = loaded {
                CloseHandle(ev);
            }
            return Err(fail(LaunchError::Other(format!(
                "ResumeThread failed: {}",
                std::io::Error::last_os_error()
            ))));
        }
        Ok((pi, loaded))
    }
}

/// Guard for the background `Close all` listener thread. Dropping it signals the thread
/// to stop, joins it, and closes its handles so in-process sessions do not leak threads
/// or leave `Local\peerparty-close-<pid>` open/signaled across consecutive sessions.
struct CloseListener {
    stop: HANDLE,
    join: Option<std::thread::JoinHandle<()>>,
}

impl Drop for CloseListener {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Threading::SetEvent;
        unsafe { SetEvent(self.stop) };
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
        unsafe { CloseHandle(self.stop) };
    }
}

/// Waits on a thread of its own for the window's Close all, then closes the game. The
/// wait for the game to end goes on as usual and reports how it ended.
fn listen_for_close(closer: tree::Closer) -> Option<CloseListener> {
    listen_for_close_with(move || closer.close())
}

/// Waits on a thread of its own for the window's Close all, then runs `close`.
fn listen_for_close_with(close: impl FnOnce() + Send + 'static) -> Option<CloseListener> {
    listen_for_close_named(super::invite::close_event(std::process::id()), close)
}

fn listen_for_close_named(
    name: Vec<u16>,
    close: impl FnOnce() + Send + 'static,
) -> Option<CloseListener> {
    use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{
        CreateEventW, GetCurrentProcess, ResetEvent, WaitForMultipleObjects,
    };
    let event = unsafe { CreateEventW(ptr::null(), 1, 0, name.as_ptr()) };
    if event.is_null() {
        return None;
    }
    // Clear any stale signal left by a previous session or external signaller.
    unsafe { ResetEvent(event) };

    let stop = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };
    if stop.is_null() {
        unsafe { CloseHandle(event) };
        return None;
    }
    let me = unsafe { GetCurrentProcess() };
    let mut stop_dup = ptr::null_mut();
    if unsafe { DuplicateHandle(me, stop, me, &mut stop_dup, 0, 0, DUPLICATE_SAME_ACCESS) } == 0 {
        unsafe {
            CloseHandle(stop);
            CloseHandle(event);
        }
        return None;
    }

    let (event_addr, stop_dup_addr) = (event as usize, stop_dup as usize);
    let spawned = std::thread::Builder::new()
        .name("peerparty-close-listen".into())
        .spawn(move || unsafe {
            let handles = [stop_dup_addr as HANDLE, event_addr as HANDLE];
            let r = WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE);
            // Index 0 (`stop`) wins if both are signaled simultaneously; only invoke
            // `close` when the close event itself fired while the session is still active.
            if r == WAIT_OBJECT_0 + 1 {
                ResetEvent(event_addr as HANDLE);
                close();
            }
            CloseHandle(event_addr as HANDLE);
            CloseHandle(stop_dup_addr as HANDLE);
        });
    match spawned {
        Ok(join) => Some(CloseListener {
            stop,
            join: Some(join),
        }),
        Err(_) => {
            unsafe {
                CloseHandle(stop_dup);
                CloseHandle(stop);
                CloseHandle(event);
            }
            None
        }
    }
}

/// The event the hook sets once it has loaded in process `pid` (hook/src/lib.rs).
pub fn loaded_event(pid: u32) -> Vec<u16> {
    wide(format!("Local\\peerparty-loaded-{pid}"))
}

/// Made before the game runs: a thread waits for the hook's word that it loaded, and
/// says so in PeerParty's output when it hasn't within LOAD_WAIT while the game still
/// runs (security software can stop a DLL from loading without a word to us).
/// Returns a duplicate of the manual-reset loaded event so `tree::Tree` can tell if the
/// starter exited before the hook ever ran (e.g. a static import's `DllMain` or TLS
/// callback relaunched the game before `NtTestAlert` delivered the early-bird APC).
unsafe fn watch_hook_load(pi: &PROCESS_INFORMATION) -> Option<HANDLE> {
    use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{
        CreateEventW, GetCurrentProcess, WaitForMultipleObjects,
    };
    const LOAD_WAIT: u32 = 20_000;
    unsafe {
        let event = CreateEventW(ptr::null(), 1, 0, loaded_event(pi.dwProcessId).as_ptr());
        if event.is_null() {
            return None;
        }
        let me = GetCurrentProcess();
        let mut process = ptr::null_mut();
        if DuplicateHandle(
            me,
            pi.hProcess,
            me,
            &mut process,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        ) == 0
        {
            CloseHandle(event);
            return None;
        }
        let mut caller_event = ptr::null_mut();
        let _ = DuplicateHandle(
            me,
            event,
            me,
            &mut caller_event,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        );
        let (event, process, pid) = (event as usize, process as usize, pi.dwProcessId);
        std::thread::spawn(move || {
            let handles = [event as _, process as _];
            let r = WaitForMultipleObjects(2, handles.as_ptr(), 0, LOAD_WAIT);
            // Loaded (WAIT_OBJECT_0), or the game ended first: nothing to say.
            if r == WAIT_TIMEOUT {
                eprintln!(
                    "peerparty: the game (pid {pid}) runs without peerparty: its hook hasn't loaded after {} s (security software may have stopped it)",
                    LOAD_WAIT / 1000
                );
            }
            CloseHandle(event as _);
            CloseHandle(process as _);
        });
        (!caller_event.is_null()).then_some(caller_event)
    }
}

/// Copies `bytes` into a new read-write region of `process`.
unsafe fn write_remote_process(process: HANDLE, bytes: &[u8]) -> Result<usize, String> {
    unsafe {
        let remote = VirtualAllocEx(
            process,
            ptr::null(),
            bytes.len(),
            MEM_COMMIT | MEM_RESERVE,
            PAGE_READWRITE,
        );
        if remote.is_null() {
            return Err(os_error("VirtualAllocEx"));
        }
        if WriteProcessMemory(
            process,
            remote,
            bytes.as_ptr() as *const c_void,
            bytes.len(),
            ptr::null_mut(),
        ) == 0
        {
            let err = os_error("WriteProcessMemory");
            VirtualFreeEx(process, remote, 0, MEM_RELEASE);
            return Err(err);
        }
        Ok(remote as usize)
    }
}

/// Copies `bytes` into a new read-write region of the game process.
pub unsafe fn write_remote(pi: &PROCESS_INFORMATION, bytes: &[u8]) -> Result<usize, String> {
    unsafe { write_remote_process(pi.hProcess, bytes) }
}

/// Early bird: the APC runs on the main thread after the loader maps static imports.
/// kernel32 sits at the same address in every x64 process for this boot, so our own
/// `LoadLibraryW` is valid in the game.
pub unsafe fn inject_x64(pi: &PROCESS_INFORMATION, dll: &Path) -> Result<(), String> {
    unsafe {
        let k32 = GetModuleHandleW(wide("kernel32.dll").as_ptr());
        let load_library = GetProcAddress(k32, c"LoadLibraryW".as_ptr() as *const u8)
            .ok_or_else(|| os_error("GetProcAddress(LoadLibraryW)"))?;
        let remote = write_remote(pi, &wide_bytes(dll.as_os_str()))?;
        let apc: unsafe extern "system" fn(usize) = mem::transmute(load_library);
        if QueueUserAPC(Some(apc), pi.hThread, remote) == 0 {
            let err = os_error("QueueUserAPC");
            VirtualFreeEx(pi.hProcess, remote as *mut c_void, 0, MEM_RELEASE);
            return Err(err);
        }
        Ok(())
    }
}

/// Fallback injection into an already-running x64 child process when its starter exited
/// before early-bird APC injection could run (so `hook`'s `CreateProcess` child-following
/// hooks never installed in the starter). Returns `Ok(true)` if a remote `LoadLibraryW`
/// thread was started, `Ok(false)` if the hook had already signaled its loaded event.
pub unsafe fn inject_running_x64(pid: u32, dll: &Path) -> Result<bool, String> {
    use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
    use windows_sys::Win32::System::Threading::{
        CreateRemoteThread, IsWow64Process2, OpenEventW, OpenProcess, PROCESS_CREATE_THREAD,
        PROCESS_QUERY_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_VM_OPERATION, PROCESS_VM_READ,
        PROCESS_VM_WRITE,
    };
    unsafe {
        let ev = OpenEventW(PROCESS_SYNCHRONIZE, 0, loaded_event(pid).as_ptr());
        if !ev.is_null() {
            let already = WaitForSingleObject(ev, 0) == WAIT_OBJECT_0;
            CloseHandle(ev);
            if already {
                return Ok(false);
            }
        }
        let h = OpenProcess(
            PROCESS_CREATE_THREAD
                | PROCESS_QUERY_INFORMATION
                | PROCESS_VM_OPERATION
                | PROCESS_VM_WRITE
                | PROCESS_VM_READ,
            0,
            pid,
        );
        if h.is_null() {
            return Err(os_error("OpenProcess"));
        }
        let res = (|| -> Result<bool, String> {
            let (mut machine, mut native) = (0u16, 0u16);
            if IsWow64Process2(h, &mut machine, &mut native) == 0 {
                return Err(os_error("IsWow64Process2"));
            }
            if machine != 0 {
                return Err(format!("child process is 32-bit (machine {machine:#x})"));
            }
            let k32 = GetModuleHandleW(wide("kernel32.dll").as_ptr());
            let load_library = GetProcAddress(k32, c"LoadLibraryW".as_ptr() as *const u8)
                .ok_or_else(|| os_error("GetProcAddress(LoadLibraryW)"))?;
            let remote = write_remote_process(h, &wide_bytes(dll.as_os_str()))?;
            let start: unsafe extern "system" fn(*mut c_void) -> u32 = mem::transmute(load_library);
            let thread = CreateRemoteThread(
                h,
                ptr::null(),
                0,
                Some(start),
                remote as *const c_void,
                0,
                ptr::null_mut(),
            );
            if thread.is_null() {
                let err = os_error("CreateRemoteThread");
                VirtualFreeEx(h, remote as *mut c_void, 0, MEM_RELEASE);
                return Err(err);
            }
            CloseHandle(thread);
            Ok(true)
        })();
        CloseHandle(h);
        res
    }
}

/// IMAGE_FILE_HEADER.Machine of a PE file, and whether it's a console program (its
/// optional header's Subsystem is IMAGE_SUBSYSTEM_WINDOWS_CUI).
fn pe_machine(exe: &Path) -> Result<(u16, bool), LaunchError> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = fs::File::open(exe).map_err(|e| LaunchError::missing(exe, &e))?;
    let mut dos = [0u8; 64];
    let not_pe = || LaunchError::NotProgram(exe.to_path_buf());
    if f.read_exact(&mut dos).is_err() || u16::from_le_bytes([dos[0], dos[1]]) != 0x5a4d {
        return Err(not_pe());
    }
    let nt = u32::from_le_bytes([dos[0x3c], dos[0x3d], dos[0x3e], dos[0x3f]]) as u64;
    if f.seek(SeekFrom::Start(nt)).is_err() {
        return Err(not_pe());
    }
    let mut hdr = [0u8; 94];
    let mut read = 0usize;
    while read < hdr.len() {
        match f.read(&mut hdr[read..]) {
            Ok(0) => break,
            Ok(n) => read += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(LaunchError::missing(exe, &e)),
        }
    }
    let rd16 = |o: usize| {
        hdr.get(..read)
            .and_then(|b| b.get(o..o + 2))
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
    };
    let rd32 = |o: usize| {
        hdr.get(..read)
            .and_then(|b| b.get(o..o + 4))
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    if rd32(0) != Some(0x4550) {
        return Err(not_pe());
    }
    let machine = rd16(4).ok_or_else(|| LaunchError::Other("truncated PE header".into()))?;
    // Subsystem sits at the same offset in PE32 and PE32+ optional headers.
    Ok((machine, rd16(24 + 68) == Some(3)))
}

/// `fs::canonicalize` returns `\\?\C:\…`; games don't expect that in argv[0].
fn strip_verbatim(p: &Path) -> PathBuf {
    let s = p.as_os_str().to_string_lossy();
    match s.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC\\") => PathBuf::from(rest),
        _ => p.to_path_buf(),
    }
}

fn norm_path(p: &Path) -> String {
    let s = strip_verbatim(p).to_string_lossy().replace('/', "\\");
    let trimmed = s.trim_end_matches('\\');
    if trimmed.len() == 2 && trimmed.ends_with(':') {
        format!("{trimmed}\\").to_ascii_lowercase()
    } else {
        trimmed.to_ascii_lowercase()
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    norm_path(a) == norm_path(b)
}

fn under_or_eq(dir: &Path, root: &Path) -> bool {
    let (d, r) = (norm_path(dir), norm_path(root));
    d == r
        || d.starts_with(&if r.ends_with('\\') {
            r
        } else {
            format!("{r}\\")
        })
}

/// The working folder the game starts in, and why when it isn't the program's own folder:
/// 1. A wrapper script's explicit `cd` / `start /d`.
/// 2. The caller's working folder when it is already inside the game's install folder
///    (Steam launch options and store launchers set it to the game's root or configured
///    working directory), unless it is just the program's own folder.
/// 3. An ancestor folder (up to `root`) that holds an executable with the same filename:
///    games that ship an x64 or compatibility build in a subfolder beside a root binary
///    resolve their relative data folders from that ancestor.
/// 4. Otherwise, the program's own folder.
fn working_dir(
    exe: &Path,
    explicit: Option<&Path>,
    root: Option<&Path>,
    inherited: Option<&Path>,
) -> (PathBuf, Option<&'static str>) {
    if let Some(d) = explicit {
        return (d.to_path_buf(), Some("from the wrapper script"));
    }
    let exe_dir = exe.parent().unwrap_or(Path::new("."));
    if let Some(root) = root {
        if let Some(cur) = inherited
            && under_or_eq(cur, root)
            && !same_path(cur, exe_dir)
            && cur.is_dir()
        {
            return (
                cur.to_path_buf(),
                Some("kept from the caller, inside the game's folder"),
            );
        }
        if let Some(name) = exe.file_name()
            && under_or_eq(exe_dir, root)
            && !same_path(exe_dir, root)
        {
            let mut cur = exe_dir.parent();
            while let Some(anc) = cur {
                if !under_or_eq(anc, root) {
                    break;
                }
                if anc.join(name).is_file() {
                    return (
                        anc.to_path_buf(),
                        Some("same-named program sits in that folder; this build shares its data"),
                    );
                }
                if same_path(anc, root) {
                    break;
                }
                cur = anc.parent();
            }
        }
    }
    (exe_dir.to_path_buf(), None)
}

/// Quotes one argument by the MSVC CRT rules (CommandLineToArgvW).
fn quote(arg: &OsStr) -> OsString {
    let s = arg.to_string_lossy();
    if !s.is_empty() && !s.contains([' ', '\t', '"']) {
        return arg.to_os_string();
    }
    launch::crt_quote(&s).into()
}

/// Seeds `pane.compositor_hwnd` from the persistent shell window when not already
/// populated, so Copy 0 knows the compositor HWND from process start before
/// `host::run_session` publishes session profiles.
fn seed_compositor_hwnd(
    snap: &mut peerparty_protocol::input_shm::InputSnapshot,
    shell_hwnd: usize,
) {
    if snap.pane.compositor_hwnd == 0 && shell_hwnd != 0 {
        snap.pane.compositor_hwnd = shell_hwnd as u64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A console program's copies are started without a console window: it's told from
    /// a windowed one by its header.
    #[test]
    fn a_console_game_is_told_from_a_windowed_one() {
        let windir = env::var_os("WINDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        assert_eq!(
            pe_machine(&windir.join(r"System32\cmd.exe")).unwrap(),
            (0x8664, true)
        );
        assert!(
            !pe_machine(&windir.join("explorer.exe")).unwrap().1,
            "a windowed program"
        );
        // PeerParty itself is a windowed one (main.rs), as this test binary is.
        assert!(!pe_machine(&env::current_exe().unwrap()).unwrap().1);
    }

    /// A session ends with its first player's exit code, unless another player's game
    /// crashed.
    #[test]
    fn a_session_ends_with_its_worst_copy() {
        let ex = |v: &[Option<u32>]| session_exit(v.iter().map(|&c| Exited(c)).collect()).0;
        assert_eq!(ex(&[Some(0), Some(0)]), Some(0));
        assert_eq!(ex(&[Some(0), Some(0xC000_0005)]), Some(0xC000_0005));
        assert_eq!(ex(&[Some(3), Some(0xC000_0005)]), Some(3));
        assert_eq!(ex(&[Some(0), None]), None);
        assert_eq!(ex(&[]), Some(0));
    }

    #[test]
    fn a_unity_copy_gets_its_own_log() {
        let dir = env::temp_dir().join(format!("peerparty-unitylog-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("Game_Data")).unwrap();
        let exe = dir.join("Game.exe");
        let logs = Path::new(r"C:\logs");
        let got = unity_log_for(&exe, &[], logs, "20261123-204051", 2);
        assert_eq!(
            got,
            Some(logs.join("Game-20261123-204051-player2.unity.log"))
        );
        // The game's own arguments win; a game that isn't Unity gets none.
        assert_eq!(
            unity_log_for(&exe, &["-logFile".into(), "x.log".into()], logs, "s", 1),
            None
        );
        assert_eq!(
            unity_log_for(&dir.join("Other.exe"), &[], logs, "s", 1),
            None
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn working_dir_handles_wrapper_caller_and_subdir_builds() {
        let base = env::temp_dir().join(format!("peerparty-cwd-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("Some Game");
        let sub = root.join("compat");
        let x64 = root.join("x64");
        let bin = root.join("bin");
        let outside = base.join("Launcher");
        for d in [&sub, &x64, &bin, &outside] {
            fs::create_dir_all(d).unwrap();
        }
        let root_exe = root.join("SomeGame.exe");
        let sub_exe = sub.join("SomeGame.exe");
        let x64_exe = x64.join("SomeGame.exe");
        let bin_exe = bin.join("DifferentName.exe");
        for f in [&root_exe, &sub_exe, &x64_exe, &bin_exe] {
            fs::write(f, b"MZ").unwrap();
        }

        // Subdir build with same-named exe in root -> uses root even from an unrelated cwd or subdir cwd.
        assert_eq!(
            working_dir(&sub_exe, None, Some(&root), Some(&outside)).0,
            root
        );
        assert_eq!(working_dir(&sub_exe, None, Some(&root), Some(&sub)).0, root);
        assert_eq!(working_dir(&x64_exe, None, Some(&root), None).0, root);

        // Subdir exe without a same-named ancestor stays in its own folder unless caller set cwd inside root.
        assert_eq!(
            working_dir(&bin_exe, None, Some(&root), Some(&outside)).0,
            bin
        );
        assert_eq!(
            working_dir(&bin_exe, None, Some(&root), Some(&root)).0,
            root
        );

        // Wrapper script's explicit cwd always wins.
        assert_eq!(
            working_dir(&sub_exe, Some(&sub), Some(&root), Some(&root)).0,
            sub
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn seed_compositor_hwnd_populates_only_when_unset_and_nonzero() {
        let mut snap = peerparty_protocol::input_shm::InputSnapshot::default();
        seed_compositor_hwnd(&mut snap, 0);
        assert_eq!(snap.pane.compositor_hwnd, 0);
        seed_compositor_hwnd(&mut snap, 0x1234);
        assert_eq!(snap.pane.compositor_hwnd, 0x1234);
        // Existing non-zero compositor HWND is preserved.
        seed_compositor_hwnd(&mut snap, 0x5678);
        assert_eq!(snap.pane.compositor_hwnd, 0x1234);
    }

    #[test]
    fn follow_all_env_parses_boolean_values() {
        let mut env = ChildEnv::default();
        env.set(penv::FOLLOW, "1");
        assert!(follow_all_env(&env));
        env.set(penv::FOLLOW, "true");
        assert!(follow_all_env(&env));
        env.set(penv::FOLLOW, "0");
        assert!(!follow_all_env(&env));
        env.set(penv::FOLLOW, "off");
        assert!(!follow_all_env(&env));
    }

    #[test]
    fn is_fake_epic_launcher_stub_matches_case_insensitively() {
        assert!(is_fake_epic_launcher_stub(Path::new(
            r"C:\Users\player\AppData\Roaming\heroic\tools\EpicGamesLauncher.exe"
        )));
        assert!(is_fake_epic_launcher_stub(Path::new(
            r"D:\Stubs\epicgameslauncher.EXE"
        )));
        assert!(!is_fake_epic_launcher_stub(Path::new(
            r"C:\Games\Lantern\Lantern.exe"
        )));
        assert!(!is_fake_epic_launcher_stub(Path::new(
            r"C:\Games\EpicGamesLauncher.exe\Game.exe"
        )));
    }

    #[test]
    fn resolve_player_name_follows_split_and_env_precedence() {
        let mut env = ChildEnv::default();
        env.set(penv::NAME, "Alex");
        env.set(penv::OTHER_NAME, "Sam");

        assert_eq!(resolve_player_name(&env, None, 0), "Alex");
        assert_eq!(resolve_player_name(&env, None, 1), "Sam");
        assert_eq!(resolve_player_name(&env, None, 2), "Alex (3)");

        let split = SplitScreen {
            names: vec!["P1".into(), "".into(), "P3".into()],
            ..SplitScreen::default()
        };
        assert_eq!(resolve_player_name(&env, Some(&split), 0), "P1");
        assert_eq!(resolve_player_name(&env, Some(&split), 1), "Sam");
        assert_eq!(resolve_player_name(&env, Some(&split), 2), "P3");

        // Single-player `--player N` and `--hosted` split-screen pass per-player names
        // via `PEERPARTY_INSTANCE.identity_override` with `split = None`.
        let mut spec = InstanceSpec::solo(InstanceId(0), 2);
        spec.identity_override = Some(" Robin ".into());
        env.set(penv::INSTANCE, spec.to_json().to_string());
        assert_eq!(resolve_player_name(&env, None, 2), "Robin");
        assert_eq!(resolve_player_slot(&env), 2);

        // Explicit `PEERPARTY_PLAYER_SLOT` still takes precedence over `PEERPARTY_INSTANCE.slot`.
        env.set(penv::PLAYER_SLOT, "3");
        assert_eq!(resolve_player_slot(&env), 3);
    }

    #[test]
    fn close_listener_stops_on_drop_and_resets_across_sessions() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::mpsc;
        use std::time::Duration;
        use windows_sys::Win32::Foundation::WAIT_TIMEOUT;
        use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent};

        let name = wide(format!(
            "Local\\peerparty.test.close_listener.{}",
            std::process::id()
        ));
        let ev = unsafe { CreateEventW(ptr::null(), 1, 0, name.as_ptr()) };
        assert!(!ev.is_null());

        // Pre-signal the event to simulate a stale signal before a session starts.
        unsafe { SetEvent(ev) };
        let calls = Arc::new(AtomicUsize::new(0));
        {
            let calls = Arc::clone(&calls);
            let listener = listen_for_close_named(name.clone(), move || {
                calls.fetch_add(1, Ordering::SeqCst);
            });
            assert!(listener.is_some());
            assert_eq!(
                unsafe { WaitForSingleObject(ev, 0) },
                WAIT_TIMEOUT,
                "listener should clear stale close signal on startup"
            );
            // Dropping without signaling should stop the thread without invoking `close`.
        }
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        // Signaling while a listener is active invokes `close` once and resets the event.
        let (tx, rx) = mpsc::channel();
        {
            let calls = Arc::clone(&calls);
            let listener = listen_for_close_named(name.clone(), move || {
                calls.fetch_add(1, Ordering::SeqCst);
                let _ = tx.send(());
            });
            assert!(listener.is_some());
            unsafe { SetEvent(ev) };
            rx.recv_timeout(Duration::from_secs(5))
                .expect("close callback should run when event is signaled");
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            unsafe { WaitForSingleObject(ev, 0) },
            WAIT_TIMEOUT,
            "close event should be reset after firing"
        );

        // A subsequent session on the same event name must not spuriously trigger.
        {
            let calls = Arc::clone(&calls);
            let listener = listen_for_close_named(name, move || {
                calls.fetch_add(1, Ordering::SeqCst);
            });
            assert!(listener.is_some());
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        unsafe { CloseHandle(ev) };
    }

    #[test]
    fn remaining_wait_ms_bounds_and_saturates() {
        let now = Instant::now();
        assert_eq!(remaining_wait_ms(now, now), 0);
        assert_eq!(
            remaining_wait_ms(now + Duration::from_millis(1250), now),
            1250
        );
        assert_eq!(remaining_wait_ms(now, now + Duration::from_millis(50)), 0);
        // Never collapses to `INFINITE` (`u32::MAX`).
        let far = now + Duration::from_secs(u64::from(u32::MAX));
        assert_eq!(remaining_wait_ms(far, now), u32::MAX - 1);
        assert_ne!(remaining_wait_ms(far, now), INFINITE);
    }

    #[test]
    fn unified_launch_cancel_consumes_close_asked() {
        use peerparty_launcher_rt::shell_state;
        shell_state::set_unified_shell_mode(true);
        shell_state::reset_close_asked();
        assert!(!is_unified_launch_canceled());

        shell_state::close_session();
        assert!(is_unified_launch_canceled());
        // Subsequent launch must not see a stale cancel from the prior session.
        assert!(!is_unified_launch_canceled());
        assert!(!shell_state::is_close_asked());

        shell_state::set_unified_shell_mode(false);
        shell_state::reset_close_asked();
    }
}
