//! Split-screen session spawning and CPU/slot orchestration on Windows.

use std::env;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Instant;

use peerparty_host::{self as host, SessionLaunch};
use peerparty_protocol::env as penv;
use windows_sys::Win32::Foundation::{HANDLE, WAIT_ABANDONED_0, WAIT_OBJECT_0};
use windows_sys::Win32::System::Threading::{PROCESS_INFORMATION, WaitForMultipleObjects};

use super::env_spec::{
    Target, copy_spec, follow_all_env, is_fake_epic_launcher_stub, pane_env_defaults,
    resolve_player_name, solo_inputs, unity_log_for,
};
use super::inject::{
    StartInjectedArgs, listen_for_close_with, pe_machine, quote, same_path, seed_compositor_hwnd,
    should_hide_xlive, start_injected_with, strip_verbatim, working_dir,
};
use super::session::{
    SESSION_EXIT_WAIT_TIMEOUT, SessionCopy, is_unified_launch_canceled, remaining_wait_ms,
    session_exit,
};
use crate::backend::windows::{cpu, tree, wrapper};
use crate::launch::{self, ChildEnv, Exited, LaunchError, SplitScreen};
use crate::ui::store::Prefs;

/// Starts `split.instances` copies of `t` inside one unified `SessionHost` (`run_session`).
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

    let all_inputs: Vec<launch::SlotInput> = (0..count).map(|s| split.input(s)).collect();
    if is_unified_launch_canceled() {
        return Ok(Exited(Some(0)));
    }
    // Overlap independent pre-spawn init (hook DLL extraction, CPU set partitioning,
    // Unity/xlive probes, and the initial controller scan) before launching copy 0 so
    // every pre-created InputBlock carries its real pre-seated pad (with correlated `&IG_`
    // hid_key) or cloaked standby anchor before instruction 0.
    let (dll_res, (cpu_sets, cpu_cores), is_unity_game, hide_xlive, prewarmed) =
        std::thread::scope(|s| {
            let dll_h = s.spawn(|| {
                crate::hooks::extract(x86).map_err(|e| LaunchError::Other(e.to_string()))
            });
            let cpu_h = s.spawn(|| compute_cpu_balance(split.no_cpu_balance, count));
            let unity_h = (count >= 2).then(|| {
                s.spawn(|| {
                    exe.file_stem().is_some_and(|stem| {
                        exe.parent().is_some_and(|parent| {
                            parent
                                .join(format!("{}_Data", stem.to_string_lossy()))
                                .is_dir()
                        })
                    })
                })
            });
            let xlive_h = x86.then(|| s.spawn(|| should_hide_xlive(&exe, &cwd, &base_env)));
            let prewarmed = host::PrewarmedInput::prepare(&all_inputs);
            let dll_res = match dll_h.join() {
                Ok(res) => res,
                Err(_) => Err(LaunchError::Other("hook extraction thread failed".into())),
            };
            let cpu_res = cpu_h.join().unwrap_or_default();
            let is_unity_game = unity_h.is_some_and(|h| h.join().unwrap_or(false));
            let hide_xlive = xlive_h.is_some_and(|h| h.join().unwrap_or(false));
            (dll_res, cpu_res, is_unity_game, hide_xlive, prewarmed)
        });
    let dll = dll_res?;
    let mut prewarmed_input = Some(prewarmed);

    let ctx = SpawnCtx {
        exe: exe.clone(),
        args: t.args,
        cwd: cwd.to_path_buf(),
        base_env,
        split: split.clone(),
        dll,
        x86,
        console,
        is_unity_game,
        hide_xlive,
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

    let simultaneous = count <= 1 || split.stagger == launch::StaggerMode::Fixed(0);
    let initial_count = if simultaneous { count } else { 1 };
    let copies = std::rc::Rc::new(std::cell::RefCell::new(
        Vec::<(u32, SessionCopy)>::with_capacity(count as usize),
    ));
    let Some(launches) = ctx.spawn_initial_copies(InitialSpawnArgs {
        initial_count,
        simultaneous,
        panes: &panes,
        fallback_bounds: bounds,
        prewarmed_input: &mut prewarmed_input,
        copies: &copies,
    })?
    else {
        return Ok(Exited(Some(0)));
    };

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
    let deadline = Instant::now() + SESSION_EXIT_WAIT_TIMEOUT;
    let mut exits = Vec::with_capacity(copies.len());
    for (player, exited) in wait_all_copies(copies, log_dir, &exe, deadline) {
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

/// Waits on all remaining copy `done` handles in parallel up to `deadline` (capped at
/// `MAX_WAIT_OBJECTS = 64` per `WaitForMultipleObjects` call), returning exit results
/// in original player order.
fn wait_all_copies(
    copies: Vec<(u32, SessionCopy)>,
    log_dir: &Path,
    exe: &Path,
    deadline: Instant,
) -> Vec<(u32, Exited)> {
    const MAX_WAIT_OBJECTS: usize = 64;
    let mut pending: Vec<(usize, u32, SessionCopy)> = copies
        .into_iter()
        .enumerate()
        .map(|(i, (player, copy))| (i, player, copy))
        .collect();
    let mut done_results: Vec<(usize, u32, Exited)> = Vec::with_capacity(pending.len());
    while !pending.is_empty() {
        let wait_ms = remaining_wait_ms(deadline, Instant::now());
        if wait_ms == 0 {
            break;
        }
        let batch_len = pending.len().min(MAX_WAIT_OBJECTS);
        let handles: Vec<HANDLE> = pending
            .iter()
            .take(batch_len)
            .map(|(_, _, c)| c.watch.as_ref().map_or(c.pi.hProcess, |w| w.0))
            .collect();
        // SAFETY: Every handle in `handles` is a valid owned process or watch event
        // handle held inside `pending`, and `handles.len() <= MAX_WAIT_OBJECTS`.
        let r =
            unsafe { WaitForMultipleObjects(handles.len() as u32, handles.as_ptr(), 0, wait_ms) };
        let count = handles.len() as u32;
        let signaled = if (WAIT_OBJECT_0..WAIT_OBJECT_0 + count).contains(&r) {
            Some((r - WAIT_OBJECT_0) as usize)
        } else if (WAIT_ABANDONED_0..WAIT_ABANDONED_0 + count).contains(&r) {
            Some((r - WAIT_ABANDONED_0) as usize)
        } else {
            None
        };
        let Some(pos) = signaled else {
            break;
        };
        let (orig_idx, player, copy) = pending.remove(pos);
        // SAFETY: Each `SessionCopy` owns its unique process/thread/watch handles and
        // `wait_until` consumes and closes them exactly once.
        let exited = unsafe { copy.wait_until(log_dir, exe, deadline) };
        done_results.push((orig_idx, player, exited));
    }
    for (orig_idx, player, copy) in pending {
        // SAFETY: Each `SessionCopy` owns its unique process/thread/watch handles and
        // `wait_until` consumes and closes them exactly once.
        let exited = unsafe { copy.wait_until(log_dir, exe, deadline) };
        done_results.push((orig_idx, player, exited));
    }
    done_results.sort_by_key(|(orig_idx, _, _)| *orig_idx);
    done_results
        .into_iter()
        .map(|(_, player, exited)| (player, exited))
        .collect()
}

pub(super) fn compute_cpu_balance(
    no_cpu_balance: bool,
    count: u32,
) -> (Vec<Vec<u32>>, Option<u32>) {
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
    let _ = wait_all_copies(started, log_dir, exe, deadline);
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
    /// Unity `<exe>_Data` folder probed once per session (when `count >= 2`).
    is_unity_game: bool,
    /// Whether `xlive.dll` should be hidden for x86 copies, probed once per session.
    hide_xlive: bool,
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

struct SlotMeta {
    slot: u32,
    pipe: host::pipe::Pipe,
    spec: peerparty_protocol::session::InstanceSpec,
    input_block: Option<host::InputBlock>,
}

struct PreparedInject<'a> {
    player: u32,
    env: ChildEnv,
    line: OsString,
    tree: Option<tree::Tree>,
    preferred_cpus: Option<&'a [u32]>,
}

struct SpawnedRaw {
    h_process: usize,
    h_thread: usize,
    process_id: u32,
    thread_id: u32,
    loaded: Option<usize>,
}

struct InitialSpawnArgs<'a> {
    initial_count: u32,
    simultaneous: bool,
    panes: &'a [peerparty_protocol::session::PaneRect],
    fallback_bounds: host::MonitorBounds,
    prewarmed_input: &'a mut Option<host::PrewarmedInput>,
    copies: &'a std::rc::Rc<std::cell::RefCell<Vec<(u32, SessionCopy)>>>,
}

impl SpawnCtx {
    fn slot_geometry(
        &self,
        slot: u32,
        panes: &[peerparty_protocol::session::PaneRect],
        fallback_bounds: host::MonitorBounds,
    ) -> (
        Option<peerparty_protocol::session::PaneRect>,
        Option<(u32, u32)>,
    ) {
        let mon = self
            .slots
            .get(slot as usize)
            .map_or(0, |sl| usize::from(sl.monitor))
            .min(self.monitors.len().saturating_sub(1));
        let b = self.monitors.get(mon).copied().unwrap_or(fallback_bounds);
        let pane = panes
            .get(slot as usize)
            .map(|p| peerparty_protocol::session::PaneRect {
                x: b.x.saturating_add(p.x),
                y: b.y.saturating_add(p.y),
                width: p.width,
                height: p.height,
            });
        let virt = pane.and_then(|p| {
            let sl = self.slots.get(slot as usize)?;
            let (w, h) = sl.aspect.size_for(p, sl.fit, b.width, b.height);
            Some(peerparty_protocol::session::scale_dimensions_for(
                w,
                h,
                self.split.render_scale,
                self.count as usize,
            ))
        });
        (pane, virt)
    }

    fn spawn_initial_copies(
        &self,
        args: InitialSpawnArgs<'_>,
    ) -> Result<Option<Vec<SessionLaunch>>, LaunchError> {
        let InitialSpawnArgs {
            initial_count,
            simultaneous,
            panes,
            fallback_bounds,
            prewarmed_input,
            copies,
        } = args;
        let mut launches: Vec<SessionLaunch> = Vec::with_capacity(initial_count as usize);

        if simultaneous && initial_count > 1 {
            let mut metas = Vec::with_capacity(initial_count as usize);
            let mut injects = Vec::with_capacity(initial_count as usize);
            for slot in 0..initial_count {
                if is_unified_launch_canceled() {
                    return Ok(None);
                }
                let (pane, virt) = self.slot_geometry(slot, panes, fallback_bounds);
                let initial_snap = prewarmed_input
                    .as_mut()
                    .map(|p| p.initial_snapshot(slot as usize));
                let (meta, inject) = self.prepare_slot(slot, pane, virt, initial_snap)?;
                metas.push(meta);
                injects.push(inject);
            }

            // Run `start_injected` concurrently across all zero-stagger slots so one
            // slot's loader wait (especially WOW64 `park()`) never blocks the next slot
            // from spawning. Handles cross back as plain integers (`SpawnedRaw`) so no
            // new `unsafe impl Send` is needed; deterministic slot order and full error
            // cleanup are preserved on the main thread below.
            let results: Vec<(Option<tree::Tree>, Result<SpawnedRaw, LaunchError>)> =
                std::thread::scope(|scope| {
                    let handles: Vec<_> = injects
                        .into_iter()
                        .map(|inject| scope.spawn(move || self.inject_prepared(inject)))
                        .collect();
                    handles
                        .into_iter()
                        .map(|h| {
                            h.join().unwrap_or_else(|_| {
                                (
                                    None,
                                    Err(LaunchError::Other("spawn thread panicked".into())),
                                )
                            })
                        })
                        .collect()
                });

            let mut first_err: Option<LaunchError> = None;
            for (meta, (tree, res)) in metas.into_iter().zip(results) {
                match res {
                    Ok(raw) => {
                        let (launch, copy) = self.finish_slot(meta, tree, raw);
                        copies.borrow_mut().push((launch.spec.slot, copy));
                        launches.push(launch);
                    }
                    Err(e) => {
                        if first_err.is_none() {
                            first_err = Some(e);
                        }
                    }
                }
            }
            if let Some(e) = first_err {
                abort_started_copies(&launches, copies, &self.log_dir, &self.exe);
                return Err(e);
            }
            if is_unified_launch_canceled() {
                abort_started_copies(&launches, copies, &self.log_dir, &self.exe);
                return Ok(None);
            }
            return Ok(Some(launches));
        }

        for slot in 0..initial_count {
            if is_unified_launch_canceled() {
                abort_started_copies(&launches, copies, &self.log_dir, &self.exe);
                return Ok(None);
            }
            let (pane, virt) = self.slot_geometry(slot, panes, fallback_bounds);
            let initial_snap = prewarmed_input
                .as_mut()
                .map(|p| p.initial_snapshot(slot as usize));
            match self.spawn_slot(slot, pane, virt, initial_snap) {
                Ok((launch, copy)) => {
                    copies.borrow_mut().push((launch.spec.slot, copy));
                    launches.push(launch);
                }
                Err(e) => {
                    // The copies started already go: every program of each (a starter may
                    // have started its game by now).
                    abort_started_copies(&launches, copies, &self.log_dir, &self.exe);
                    return Err(e);
                }
            }
        }
        Ok(Some(launches))
    }

    fn prepare_slot(
        &self,
        slot: u32,
        pane: Option<peerparty_protocol::session::PaneRect>,
        virt: Option<(u32, u32)>,
        initial_snap: Option<peerparty_protocol::input_shm::InputSnapshot>,
    ) -> Result<(SlotMeta, PreparedInject<'_>), LaunchError> {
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
        if self.is_unity_game
            && let Some(unity_log) = unity_log_for(
                &self.exe,
                &expanded_args,
                &self.log_dir,
                &self.stamp,
                player + 1,
                self.count,
            )
        {
            launch::shell_note(&format!(
                "player {}'s Unity log is {}",
                player + 1,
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
        Ok((
            SlotMeta {
                slot,
                pipe,
                spec,
                input_block,
            },
            PreparedInject {
                player,
                env,
                line,
                tree,
                preferred_cpus,
            },
        ))
    }

    fn inject_prepared(
        &self,
        inject: PreparedInject<'_>,
    ) -> (Option<tree::Tree>, Result<SpawnedRaw, LaunchError>) {
        let PreparedInject {
            player,
            env,
            line,
            tree,
            preferred_cpus,
        } = inject;
        // A console program started from a program without a console gets a new console
        // window (in Windows Terminal, on Windows 11) over the session's window, where it
        // only hides the panes, and closing it ends that player's game. Its console stays;
        // only the window goes.
        // SAFETY: `self.exe`, `line`, `self.cwd`, and `self.dll` are valid paths for the
        // target whose machine type matches `self.x86`; `tree` (if any) owns an open job
        // handle. Returned handles are transferred to `SessionCopy` and closed in `wait_until`.
        let res = unsafe {
            start_injected_with(
                StartInjectedArgs {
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
                },
                Some(self.hide_xlive),
            )
        };
        let spawned = res.map(|(pi, loaded)| {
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
            SpawnedRaw {
                h_process: pi.hProcess as usize,
                h_thread: pi.hThread as usize,
                process_id: pi.dwProcessId,
                thread_id: pi.dwThreadId,
                loaded: loaded.map(|h| h as usize),
            }
        });
        (tree, spawned)
    }

    fn finish_slot(
        &self,
        meta: SlotMeta,
        tree: Option<tree::Tree>,
        raw: SpawnedRaw,
    ) -> (SessionLaunch, SessionCopy) {
        let pi = PROCESS_INFORMATION {
            hProcess: raw.h_process as HANDLE,
            hThread: raw.h_thread as HANDLE,
            dwProcessId: raw.process_id,
            dwThreadId: raw.thread_id,
        };
        let loaded = raw.loaded.map(|h| h as HANDLE);
        let (stop, job_closer): (
            Box<dyn peerparty_host::StopCopy + Send>,
            Option<std::sync::Arc<tree::Closer>>,
        ) = match tree.as_ref() {
            Some(tr) => {
                struct SharedCloser(std::sync::Arc<tree::Closer>);
                impl peerparty_host::StopCopy for SharedCloser {
                    fn ask(&self, known: u64) -> usize {
                        self.0.ask(known)
                    }
                    fn force(&self) {
                        self.0.force();
                    }
                }
                let shared = std::sync::Arc::new(tr.closer(pi.hProcess));
                (
                    Box::new(SharedCloser(std::sync::Arc::clone(&shared))),
                    Some(shared),
                )
            }
            None => (Box::new(tree::Closer::process(pi.hProcess)), None),
        };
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
            pipe: meta.pipe,
            spec: meta.spec,
            input: self.split.input(meta.slot),
            input_block: meta.input_block,
            stop: Some(stop),
        };
        let copy = SessionCopy {
            pi,
            watch,
            job_closer,
        };
        (launch, copy)
    }

    fn spawn_slot(
        &self,
        slot: u32,
        pane: Option<peerparty_protocol::session::PaneRect>,
        virt: Option<(u32, u32)>,
        initial_snap: Option<peerparty_protocol::input_shm::InputSnapshot>,
    ) -> Result<(SessionLaunch, SessionCopy), LaunchError> {
        let (meta, inject) = self.prepare_slot(slot, pane, virt, initial_snap)?;
        let (tree, res) = self.inject_prepared(inject);
        let raw = res?;
        Ok(self.finish_slot(meta, tree, raw))
    }
}
