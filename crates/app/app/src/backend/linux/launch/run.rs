use std::env;
use std::ffi::OsString;
use std::io::Read;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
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

    // PeerParty's folder too when it was named (portable.rs: `peerparty-data` beside
    // this program, so the hook keeps its saves there as well).
    for (k, v) in wine_paths(&[penv::LOG_DIR, penv::GAME_ROOT, penv::DATA_DIR], |k| {
        env.get(k)
    }) {
        env.set(&k, v);
    }
    for (k, v) in wine_path_lists(&[penv::SAVE_PATHS, penv::SHARED_SAVE_PATHS], |k| env.get(k)) {
        env.set(&k, v);
    }
    // This program's path means nothing inside Wine; peerparty.exe's does (the hook
    // starts it for the game's own programs of the other bitness).
    env.remove(penv::EXE);
    match (t.game, windows_exe()) {
        (Some(game), Some(pp)) => {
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
            let merge_host_mounts = |env: &mut ChildEnv| {
                if let Some(mounts) = crate::backend::linux::proton::compat_mounts_for_paths(
                    home.as_deref().unwrap_or_else(|| Path::new("")),
                    &host_mounts,
                ) {
                    let merged = {
                        let existing_os = env.get("STEAM_COMPAT_MOUNTS");
                        let existing = existing_os.as_deref().map(|s| s.to_string_lossy());
                        crate::backend::linux::proton::merge_compat_mounts(
                            existing.as_deref(),
                            &mounts,
                        )
                    };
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
                            let merged = {
                                let existing_os = env.get("STEAM_COMPAT_MOUNTS");
                                let existing = existing_os.as_deref().map(|s| s.to_string_lossy());
                                crate::backend::linux::proton::merge_compat_mounts(
                                    existing.as_deref(),
                                    &v,
                                )
                            };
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
                if env
                    .get("STEAM_COMPAT_INSTALL_PATH")
                    .is_none_or(|v| v.is_empty())
                    && let Some(game_dir) = t.exe.parent().filter(|p| !p.as_os_str().is_empty())
                {
                    env.set("STEAM_COMPAT_INSTALL_PATH", game_dir);
                }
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
    let mut child = cmd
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
    let Ok(orig) = std::fs::read_to_string(&user_reg) else {
        return;
    };
    let patched = super::patch_wine_user_reg_x11_grab(&orig);
    if patched == orig {
        return;
    }
    let _ = peerparty_rt::store::atomic_write(&user_reg, patched.as_bytes());
}

pub(super) type Waiter =
    std::thread::JoinHandle<(std::io::Result<std::process::ExitStatus>, Duration)>;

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
        // SAFETY: `k` is a positive descendant PID (> 1, != `self_pid`) discovered under `/proc`.
        unsafe { libc::kill(k as libc::pid_t, sig) };
    }
}

#[cfg(not(target_os = "linux"))]
fn kill_descendants(_root_pid: u32, _sig: libc::c_int) {}

pub(super) fn is_unified_launch_canceled() -> bool {
    peerparty_rt::shell_state::is_unified_shell_mode()
        && peerparty_rt::shell_state::take_close_asked()
}

pub(super) fn stop_and_wait_copies(pids: &[(u32, Arc<AtomicBool>)], waiters: Vec<(u32, Waiter)>) {
    for (pid, ended) in pids {
        if !ended.load(Ordering::SeqCst) {
            kill_descendants(*pid, libc::SIGKILL);
            // SAFETY: `*pid` is a child spawned in its own process group; negating it signals only that group.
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
pub(super) fn abandon(
    pids: &[(u32, Arc<AtomicBool>)],
    waiters: Vec<(u32, Waiter)>,
    e: LaunchError,
) -> LaunchError {
    stop_and_wait_copies(pids, waiters);
    e
}

/// Closes one copy of a session: its process group (the game and what it started).
pub(super) struct GroupStop {
    pub(super) pid: u32,
    pub(super) ended: Arc<AtomicBool>,
}

impl host::StopCopy for GroupStop {
    fn ask(&self, _known: u64) -> usize {
        if self.ended.load(Ordering::SeqCst) {
            return 0;
        }
        // Signal descendants (`pv-adverb` / Proton / Wine inside `bwrap --new-session`)
        // alongside the process group so `pv-adverb` performs graceful subreaper teardown.
        kill_descendants(self.pid, libc::SIGTERM);
        // SAFETY: `self.pid` is a child spawned in its own process group; negating it signals only that group.
        unsafe { libc::kill(-(self.pid as libc::pid_t), libc::SIGTERM) };
        1
    }

    fn force(&self) {
        if !self.ended.load(Ordering::SeqCst) {
            // Collect and signal `/proc` descendants before killing `bwrap` so
            // `pv-adverb` is not reparented away before the PPID walk completes.
            kill_descendants(self.pid, libc::SIGKILL);
            // SAFETY: `self.pid` is a child spawned in its own process group; negating it signals only that group.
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
    // SAFETY: `group` is the negated PID of a child spawned with `process_group(0)`.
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
            // SAFETY: `group` is the negated PID of a child spawned with `process_group(0)`.
            unsafe { libc::kill(group, libc::SIGKILL) };
        }
    });
}
