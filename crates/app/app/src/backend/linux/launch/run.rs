use std::env;
use std::ffi::OsString;
use std::io::Read;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use peerparty_host as host;
use peerparty_protocol::env as penv;
use peerparty_protocol::ipc::HostMsg;

use super::{
    WINDOWS_EXE_VAR, WINE_VAR, game_exe_in, inject_via, is_windows_program, linux_to_wine_path,
    wine_path_lists, wine_paths,
};
use crate::backend::linux::control;
use crate::launch::{self, ChildEnv, Exited, LaunchError};
use crate::ui::store::Prefs;

/// The game in Steam's command.
pub struct Target {
    /// The game's program (its settings, Recent and the overlay go by it).
    pub listed: PathBuf,
    pub exe: PathBuf,
    /// Steam's whole command.
    pub(super) command: Vec<OsString>,
    /// Which of its arguments is the game (None: it runs as it is).
    pub(super) game: Option<usize>,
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
    let Some(named_arg) = command.get(game.unwrap_or(0)) else {
        return Err(LaunchError::Other("empty command".into()));
    };
    let named = PathBuf::from(named_arg);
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
pub(super) fn prepare_command(t: &Target, env: &mut ChildEnv) -> Vec<OsString> {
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

    match (t.game, windows_exe()) {
        (Some(game), Some(pp)) => {
            // PeerParty's folder too when it was named (portable.rs: `peerparty-data` beside
            // this program, so the hook keeps its saves there as well).
            for (k, v) in wine_paths(&[penv::LOG_DIR, penv::GAME_ROOT, penv::DATA_DIR], |k| {
                env.get(k)
            }) {
                env.set(&k, v);
            }
            for (k, v) in
                wine_path_lists(&[penv::SAVE_PATHS, penv::SHARED_SAVE_PATHS], |k| env.get(k))
            {
                env.set(&k, v);
            }
            // This program's path means nothing inside Wine; peerparty.exe's does (the hook
            // starts it for the game's own programs of the other bitness).
            env.remove(penv::EXE);
            let pp = crate::backend::linux::proton::stage_windows_exe_for_container(&pp, &data_dir);
            env.set(penv::EXE, linux_to_wine_path(&pp));
            let home = env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from);
            let mut host_mounts: Vec<&Path> = vec![unix_data_dir.as_path(), unix_log_dir.as_path()];
            if let Some(pp_parent) = pp.parent() {
                host_mounts.push(pp_parent);
            }
            if let Some(rt) = super::container_runtime_mount(&runtime_dir) {
                host_mounts.push(rt);
            }
            let merge_compat_mounts_into = |env: &mut ChildEnv, extra: &str| {
                let merged = {
                    let existing_os = env.get("STEAM_COMPAT_MOUNTS");
                    let existing = existing_os.as_deref().map(|s| s.to_string_lossy());
                    crate::backend::linux::proton::merge_compat_mounts(existing.as_deref(), extra)
                };
                if !merged.is_empty() {
                    env.set("STEAM_COMPAT_MOUNTS", merged);
                }
            };
            let merge_host_mounts = |env: &mut ChildEnv| {
                if let Some(mounts) = crate::backend::linux::proton::compat_mounts_for_paths(
                    home.as_deref().unwrap_or_else(|| Path::new("")),
                    &host_mounts,
                ) {
                    merge_compat_mounts_into(env, &mounts);
                }
            };
            // Plain `.exe` launch (`game == 0`) with no explicit `PEERPARTY_WINE`: auto-resolve
            // Proton + Steam Linux Runtime + compatdata (or Heroic/Lutris) so SteamOS/Linux
            // GUI launches work out of the box without bare `wine`.
            let custom_wine = env.get(WINE_VAR).filter(|v| !v.is_empty());
            let out = if game == 0 && custom_wine.is_none() {
                let home_dir = home.as_deref().unwrap_or_else(|| Path::new(""));
                let steam_roots = crate::backend::linux::proton::default_steam_roots(home_dir);
                if let Some(runner) = crate::backend::linux::proton::resolve_for_exe(
                    &t.exe,
                    home_dir,
                    &data_dir,
                    &steam_roots,
                ) {
                    launch::shell_note(&format!("auto-resolved runner: {}", runner.label));
                    for (k, v) in runner.env {
                        if k == "STEAM_COMPAT_MOUNTS" {
                            merge_compat_mounts_into(env, &v);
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
                    out.extend(t.command.get(1..).unwrap_or(&[]).iter().cloned());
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
                let merged_rw = {
                    let mounts_os = env.get("STEAM_COMPAT_MOUNTS");
                    let mounts = mounts_os
                        .as_deref()
                        .map(|s| s.to_string_lossy())
                        .filter(|s| !s.is_empty());
                    mounts.map(|mounts| {
                        let existing_rw_os = env.get("PRESSURE_VESSEL_FILESYSTEMS_RW");
                        let existing_rw = existing_rw_os.as_deref().map(|s| s.to_string_lossy());
                        super::merge_pressure_vessel_rw(existing_rw.as_deref(), &mounts)
                    })
                };
                if let Some(merged_rw) = merged_rw.filter(|s| !s.is_empty()) {
                    env.set("PRESSURE_VESSEL_FILESYSTEMS_RW", merged_rw);
                }
                // Preserve `STEAM_COMPAT_INSTALL_PATH` as the game's directory so
                // `umu-run` does not infer it from `peerparty.exe`'s parent folder.
                super::set_compat_install_path_if_unset(env, &t.exe);
                let current_desktop_os = env.get("XDG_CURRENT_DESKTOP");
                let session_desktop_os = env.get("XDG_SESSION_DESKTOP");
                let current_desktop = current_desktop_os.as_deref().map(|s| s.to_string_lossy());
                let session_desktop = session_desktop_os.as_deref().map(|s| s.to_string_lossy());
                if super::is_gamescope_desktop(
                    current_desktop.as_deref(),
                    session_desktop.as_deref(),
                ) {
                    launch::shell_note(
                        "umu-run clears LD_PRELOAD under Gamescope (OpenGL DMA-BUF capture falls back to SHM; launching directly from PeerParty avoids this)",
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
            launch::shell_note(&format!("{what}: the game runs without PeerParty's hook"));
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
    let Some((program, rest)) = command.split_first() else {
        return Err(LaunchError::Other("empty launch command".into()));
    };
    let mut cmd = std::process::Command::new(program);
    cmd.args(rest);
    env.apply(&mut cmd);
    // Its own process group: Close all ends the game and everything it started.
    cmd.process_group(0);
    let child = cmd
        .spawn()
        .map_err(|e| LaunchError::os(format!("{}: {e}", Path::new(program).display()), &e))?;
    let pid = child.id();
    let started = Instant::now();
    launch::remember(&t.listed);
    launch::shell_note(&format!(
        "started {} (pid {pid}), logs in {}",
        t.exe.display(),
        log_dir.display()
    ));

    let group = ProcessGroup::new(pid);
    let commands = pipe.as_ref().map(|p| p.commands());
    let closing = group.clone();
    let _control = control::listen(
        move || {
            commands
                .as_ref()
                .is_some_and(|c| c.send(&HostMsg::Invite { to: None }))
        },
        move || close_group(closing.clone()),
    );
    let waiter_group = group.clone();
    let waiter = std::thread::spawn(move || waiter_group.wait_and_reap(child));
    match pipe {
        Some(pipe) if prefs.overlay => host::run(
            group.ended.clone(),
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
            const MAX_DRAIN_PER_TICK: usize = 1024;
            const DRAIN_POLL_INTERVAL: Duration = Duration::from_millis(250);
            while !group.ended.load(Ordering::SeqCst) {
                match pipe.rx.recv_timeout(DRAIN_POLL_INTERVAL) {
                    Ok(_) => {
                        for _ in 0..MAX_DRAIN_PER_TICK {
                            if pipe.rx.try_recv().is_err() {
                                break;
                            }
                        }
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                        let _ = group
                            .exit_signal
                            .wait_until(Instant::now() + DRAIN_POLL_INTERVAL);
                    }
                }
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
pub(super) fn apply_cpu_affinity(pid: u32, slot: u32, count: u32) {
    let aff = peerparty_host::perf::apply_cpu_affinity_pid(pid, slot as usize, count as usize);
    let nice_ok = if peerparty_steamos::is_steamos() && count >= 2 {
        // SAFETY: `setpriority` takes plain scalar arguments (`PRIO_PROCESS`, a spawned
        // child PID, and nice value `-5`) with no pointers or aliasing invariants.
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
pub(super) fn disable_wine_x11_pointer_grab(prefix: &Path) {
    let user_reg = prefix.join("user.reg");
    if !user_reg.is_file() {
        return;
    }
    let orig = match std::fs::read_to_string(&user_reg) {
        Ok(s) => s,
        Err(e) => {
            launch::shell_note(&format!(
                "wine x11 grab: failed to read {}: {e}",
                user_reg.display()
            ));
            return;
        }
    };
    let std::borrow::Cow::Owned(patched) = super::patch_wine_user_reg_x11_grab(&orig) else {
        return;
    };
    if patched == orig {
        return;
    }
    if let Err(e) = peerparty_rt::store::atomic_write(&user_reg, patched.as_bytes()) {
        launch::shell_note(&format!(
            "wine x11 grab: failed to write {}: {e}",
            user_reg.display()
        ));
    }
}

/// Condvar-backed one-shot signal woken immediately when a child process group
/// or waiter thread exits.
#[derive(Clone, Default)]
pub(super) struct ExitSignal(Arc<(Mutex<bool>, Condvar)>);

impl ExitSignal {
    pub(super) fn new() -> Self {
        Self::default()
    }

    pub(super) fn notify(&self) {
        let (lock, cvar) = &*self.0;
        let mut done = lock.lock().unwrap_or_else(PoisonError::into_inner);
        *done = true;
        cvar.notify_all();
    }

    /// Waits until signaled or `deadline` passes. Returns `true` if signaled.
    pub(super) fn wait_until(&self, deadline: Instant) -> bool {
        let (lock, cvar) = &*self.0;
        let mut done = lock.lock().unwrap_or_else(PoisonError::into_inner);
        while !*done {
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            if rem.is_zero() {
                return false;
            }
            let (guard, timeout) = cvar
                .wait_timeout_while(done, rem, |signaled| !*signaled)
                .unwrap_or_else(PoisonError::into_inner);
            done = guard;
            if *done {
                return true;
            }
            if timeout.timed_out() {
                return false;
            }
        }
        true
    }
}

/// Drop guard that notifies an [`ExitSignal`] when a waiter thread finishes
/// (including on panic unwinding).
struct ExitSignalGuard(ExitSignal);

impl ExitSignalGuard {
    fn new(signal: ExitSignal) -> Self {
        Self(signal)
    }
}

impl Drop for ExitSignalGuard {
    fn drop(&mut self) {
        self.0.notify();
    }
}

/// Join handle paired with a per-waiter [`ExitSignal`] so callers can wait on
/// exit with bounded deadlines and immediate wakeups without sleep polling.
pub(super) struct Waiter {
    handle: std::thread::JoinHandle<(std::io::Result<std::process::ExitStatus>, Duration)>,
    done: ExitSignal,
}

impl Waiter {
    pub(super) fn spawn<F>(f: F) -> Self
    where
        F: FnOnce() -> (std::io::Result<std::process::ExitStatus>, Duration) + Send + 'static,
    {
        let done = ExitSignal::new();
        let signal = done.clone();
        let handle = std::thread::spawn(move || {
            let _guard = ExitSignalGuard::new(signal);
            f()
        });
        Self { handle, done }
    }

    pub(super) fn wait_until(&self, deadline: Instant) -> bool {
        self.handle.is_finished() || self.done.wait_until(deadline)
    }

    pub(super) fn join(
        self,
    ) -> std::thread::Result<(std::io::Result<std::process::ExitStatus>, Duration)> {
        self.handle.join()
    }
}

/// Parses process `starttime` (field 22 of `/proc/<pid>/stat`, 19th token after `)`).
#[cfg(target_os = "linux")]
fn parse_proc_starttime(stat: &str) -> Option<u64> {
    let after_comm = stat.rsplit_once(')')?.1;
    after_comm.split_whitespace().nth(19)?.parse::<u64>().ok()
}

/// Sends `sig` to any live Linux descendant processes of `root_pid` discovered via `/proc`,
/// catching children (such as `pressure-vessel` / `setsid` Wine helpers) that moved into a
/// separate process group outside `-root_pid`.
#[cfg(target_os = "linux")]
pub(super) fn kill_descendants(root_pid: u32, sig: libc::c_int) {
    let self_pid = std::process::id();
    let Ok(rd) = std::fs::read_dir("/proc") else {
        return;
    };
    let mut children: std::collections::HashMap<u32, Vec<u32>> = std::collections::HashMap::new();
    let mut start_times: std::collections::HashMap<u32, u64> = std::collections::HashMap::new();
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
            && let Some(ppid) = peerparty_rt::os::linux::parse_proc_ppid(&stat)
        {
            children.entry(ppid).or_default().push(pid);
            if let Some(starttime) = parse_proc_starttime(&stat) {
                start_times.insert(pid, starttime);
            }
        }
    }
    for k in peerparty_rt::os::linux::collect_descendants(root_pid, self_pid, &children) {
        let Ok(k_pid) = libc::pid_t::try_from(k) else {
            continue;
        };
        let Some(&expected_start) = start_times.get(&k) else {
            continue;
        };
        let Ok(cur_stat) = std::fs::read_to_string(format!("/proc/{k}/stat")) else {
            continue;
        };
        if parse_proc_starttime(&cur_stat) != Some(expected_start) {
            continue;
        }
        // SAFETY: `k_pid` is a positive descendant PID (> 1, != `self_pid`) fitting in
        // `libc::pid_t` whose `/proc/<pid>/stat` starttime still matches the initial scan.
        unsafe { libc::kill(k_pid, sig) };
    }
}

#[cfg(not(target_os = "linux"))]
fn kill_descendants(_root_pid: u32, _sig: libc::c_int) {}

pub(super) fn is_unified_launch_canceled() -> bool {
    peerparty_rt::shell_state::is_unified_shell_mode()
        && peerparty_rt::shell_state::take_close_asked()
}

/// Tracks a spawned child process group and serializes signaling against reaping so
/// `pid` / `-pid` cannot be reused by the kernel while a signaler targets it.
#[derive(Clone)]
pub(super) struct ProcessGroup {
    pub(super) pid: u32,
    pub(super) ended: Arc<AtomicBool>,
    pub(super) exit_signal: ExitSignal,
    reap: Arc<peerparty_core::sync::Mutex<bool>>,
}

impl ProcessGroup {
    pub(super) fn new(pid: u32) -> Self {
        Self {
            pid,
            ended: Arc::new(AtomicBool::new(false)),
            exit_signal: ExitSignal::new(),
            reap: Arc::new(peerparty_core::sync::Mutex::new(false)),
        }
    }

    /// Sends `sig` to live `/proc` descendants and the process group `-pid` unless
    /// the child has already been marked ended/reaped. Returns `true` if signaled.
    pub(super) fn signal(&self, sig: libc::c_int) -> bool {
        let reaped = self.reap.lock();
        if *reaped || self.ended.load(Ordering::SeqCst) {
            return false;
        }
        let Ok(leader_pid) = libc::pid_t::try_from(self.pid) else {
            return false;
        };
        if leader_pid <= 0 {
            return false;
        }
        // Collect and signal `/proc` descendants before signaling the group leader so
        // `pv-adverb` is not reparented away before the PPID walk completes.
        kill_descendants(self.pid, sig);
        // SAFETY: `leader_pid` is a positive child PID spawned in its own process group
        // (`process_group(0)`) and `self.reap` is held, preventing `child.wait()` from
        // reaping it and letting the kernel reuse the PID / PGID while `kill` runs.
        unsafe { libc::kill(-leader_pid, sig) };
        true
    }

    /// Waits for `child` to exit without reaping (`waitid(..., WEXITED | WNOWAIT)`),
    /// then marks the group ended and reaps it while holding `self.reap`.
    pub(super) fn wait_and_reap(
        &self,
        mut child: std::process::Child,
    ) -> std::io::Result<std::process::ExitStatus> {
        wait_unreaped(self.pid);
        let status = {
            let mut reaped = self.reap.lock();
            *reaped = true;
            self.ended.store(true, Ordering::SeqCst);
            child.wait()
        };
        self.exit_signal.notify();
        host::notify_ended();
        status
    }
}

fn wait_unreaped(pid: u32) {
    loop {
        // SAFETY: `siginfo_t` is a plain C struct; zero-initialization is valid before `waitid` writes it.
        let mut siginfo: libc::siginfo_t = unsafe { std::mem::zeroed() };
        // SAFETY: `waitid` blocks until child `pid` exits without reaping it (`WNOWAIT`),
        // keeping its PID / PGID reserved until the caller acquires `reap` and calls `wait()`.
        let rc = unsafe {
            libc::waitid(
                libc::P_PID,
                pid as libc::id_t,
                &mut siginfo,
                libc::WEXITED | libc::WNOWAIT,
            )
        };
        if rc == 0 {
            break;
        }
        let err = std::io::Error::last_os_error();
        match err.raw_os_error() {
            Some(libc::EINTR) => continue,
            Some(libc::ECHILD) => break,
            _ => {
                launch::shell_note(&format!("waitid({pid}) failed: {err}"));
                break;
            }
        }
    }
}

pub(super) fn stop_and_wait_copies(groups: &[ProcessGroup], waiters: Vec<(u32, Waiter)>) {
    for group in groups {
        group.signal(libc::SIGKILL);
    }
    let until = Instant::now() + Duration::from_secs(3);
    for (_, w) in waiters {
        if w.wait_until(until) {
            let _ = w.join();
        }
    }
}

/// A session that couldn't start every copy: the ones started go (their whole process
/// groups), and are waited for up to a bounded deadline.
pub(super) fn abandon(
    groups: &[ProcessGroup],
    waiters: Vec<(u32, Waiter)>,
    e: LaunchError,
) -> LaunchError {
    stop_and_wait_copies(groups, waiters);
    e
}

/// Closes one copy of a session: its process group (the game and what it started).
pub(super) struct GroupStop {
    pub(super) group: ProcessGroup,
}

impl host::StopCopy for GroupStop {
    fn ask(&self, _known: u64) -> usize {
        // Signal descendants (`pv-adverb` / Proton / Wine inside `bwrap --new-session`)
        // alongside the process group so `pv-adverb` performs graceful subreaper teardown.
        usize::from(self.group.signal(libc::SIGTERM))
    }

    fn force(&self) {
        self.group.signal(libc::SIGKILL);
    }
}

fn close_group(group: ProcessGroup) {
    if !group.signal(libc::SIGTERM) {
        return;
    }
    std::thread::spawn(move || {
        if group
            .exit_signal
            .wait_until(Instant::now() + Duration::from_secs(5))
        {
            return;
        }
        group.signal(libc::SIGKILL);
    });
}

#[cfg(test)]
mod tests {
    use super::{ExitSignal, ExitSignalGuard};
    use std::time::{Duration, Instant};

    #[test]
    fn exit_signal_wait_until_returns_immediately_when_notified() {
        let sig = ExitSignal::new();
        sig.notify();
        assert!(sig.wait_until(Instant::now() + Duration::from_secs(2)));

        let sig2 = ExitSignal::new();
        let notify_sig = sig2.clone();
        let start = Instant::now();
        let t = std::thread::spawn(move || {
            let _guard = ExitSignalGuard::new(notify_sig);
        });
        assert!(sig2.wait_until(start + Duration::from_secs(2)));
        assert!(start.elapsed() < Duration::from_secs(1));
        assert!(t.join().is_ok());
    }

    #[test]
    fn exit_signal_wait_until_times_out_when_unnotified() {
        let sig = ExitSignal::new();
        assert!(!sig.wait_until(Instant::now() + Duration::from_millis(40)));
    }
}
