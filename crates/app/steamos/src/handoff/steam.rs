//! Steam client liveness checks, silent startup, and `steam://rungameid` handoff launch.

#[cfg(unix)]
use std::fs;
#[cfg(unix)]
use std::path::Path;
#[cfg(all(unix, not(target_os = "linux")))]
use std::path::PathBuf;

#[cfg(unix)]
use super::systemd::{find_executable, handoff_log};
#[cfg(unix)]
use super::ticket::{
    HANDOFF_EXEC_FILENAME, HandoffExec, STEAM_SESSION_PID_FILENAME, now_unix_secs,
    write_handoff_exec,
};

/// Reads `/proc/<pid>/stat` and returns the process `starttime` ticks when `pid` is live
/// (rejecting zombie `Z` and dead `X` states so PID-polling cannot hang or match a reused PID).
#[cfg(target_os = "linux")]
pub(super) fn proc_live_start_time(pid: u32) -> Option<u64> {
    let raw = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rparen = raw.rfind(')')?;
    let mut fields = raw.get(rparen + 1..)?.split_whitespace();
    let state = fields.next()?;
    if matches!(state, "Z" | "X" | "x") {
        return None;
    }
    // Field 3 (state) was index 0 above; field 22 (starttime) is index 19.
    fields.nth(18)?.parse::<u64>().ok()
}

#[cfg(all(unix, not(target_os = "linux")))]
pub(super) fn proc_live_start_time(pid: u32) -> Option<u64> {
    PathBuf::from(format!("/proc/{pid}")).exists().then_some(1)
}

#[cfg(target_os = "linux")]
pub(super) fn fifo_has_reader(path: &Path) -> bool {
    use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};
    // Opening a FIFO with O_WRONLY | O_NONBLOCK | O_NOFOLLOW avoids TOCTOU/symlink
    // races, succeeds iff a live reader currently has it open, and fails immediately
    // with ENXIO when the FIFO is stale on disk.
    let Ok(file) = fs::OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)
    else {
        return false;
    };
    file.metadata().is_ok_and(|m| m.file_type().is_fifo())
}

#[cfg(target_os = "linux")]
pub(super) fn steam_ipc_pipe_ready() -> bool {
    let Some(home) = peerparty_rt::os::linux::home() else {
        return false;
    };
    fifo_has_reader(&home.join(".steam/steam.pipe"))
        || fifo_has_reader(&home.join(".local/share/Steam/steam.pipe"))
}

/// Returns true when a NUL-separated `/proc/<pid>/cmdline` belongs to Gaming Mode
/// Steam (`-gamepadui`, `-tenfoot`, or `-steamos3`).
#[cfg(any(target_os = "linux", test))]
pub(super) fn cmdline_is_gamepadui(cmdline: &[u8]) -> bool {
    cmdline
        .split(|&b| b == 0)
        .any(|arg| matches!(arg, b"-gamepadui" | b"-tenfoot" | b"-steamos3"))
}

/// Returns true for short-lived `/usr/bin/steam` CLI wrappers (`-ifrunning`, `-shutdown`)
/// whose `/proc/<pid>/comm` is also `"steam"` but which are not a running Desktop Steam
/// client.
#[cfg(any(target_os = "linux", test))]
pub(super) fn cmdline_is_transient_steam(cmdline: &[u8]) -> bool {
    cmdline
        .split(|&b| b == 0)
        .any(|arg| matches!(arg, b"-ifrunning" | b"-shutdown"))
}

/// Inspects live (non-zombie) main `steam` processes on Linux and distinguishes a
/// Desktop Steam client from a Gaming Mode (`-gamepadui`) Steam client that may still
/// be shutting down right after `steamosctl switch-to-desktop-mode`. Lingering
/// `steamwebhelper` children and transient `-ifrunning`/`-shutdown` wrappers are ignored
/// because `steam -ifrunning` cannot talk to them.
#[cfg(target_os = "linux")]
pub(super) fn detect_steam_state() -> (bool, bool) {
    let mut desktop_running = false;
    let mut gamepadui_running = false;
    let Ok(rd) = fs::read_dir("/proc") else {
        return (false, false);
    };
    for entry in rd.flatten() {
        let name = entry.file_name();
        let s = name.to_string_lossy();
        if !s.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(pid) = s.parse::<u32>() else { continue };
        let Ok(comm) = fs::read_to_string(entry.path().join("comm")) else {
            continue;
        };
        if comm.trim() != "steam" {
            continue;
        }
        if proc_live_start_time(pid).is_none() {
            continue;
        }
        let cmdline = fs::read(entry.path().join("cmdline")).unwrap_or_default();
        if cmdline_is_transient_steam(&cmdline) {
            continue;
        }
        if cmdline_is_gamepadui(&cmdline) {
            gamepadui_running = true;
        } else {
            desktop_running = true;
        }
    }
    (desktop_running, gamepadui_running)
}

#[cfg(target_os = "linux")]
pub(super) fn spawn_steam_silent(steam_bin: &Path, uri: Option<&str>) -> std::io::Result<()> {
    use std::process::{Command, Stdio};
    let mut cmd = Command::new(steam_bin);
    cmd.args(["-silent", "-nochatui", "-nofriendsui"]);
    if let Some(u) = uri {
        cmd.arg(u);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(())
}

/// Ensures Desktop Steam is running with a live IPC pipe before falling back to direct
/// launch for a game that requires `SteamAPI_Init`.
#[cfg(target_os = "linux")]
pub(super) fn ensure_steam_client_ready_for_direct_launch() {
    use std::time::{Duration, Instant};

    let mut pipe_ready = steam_ipc_pipe_ready();
    if pipe_ready {
        return;
    }
    let mut spawned = false;
    let wait = Instant::now();
    let mut last_minimize = wait;
    while !pipe_ready && wait.elapsed() < Duration::from_secs(15) {
        if !spawned && !detect_steam_state().0 {
            spawned = true;
            if let Some(steam_bin) = find_executable("steam") {
                handoff_log(&format!(
                    "handoff: direct launch requires Steam; starting `{} -silent -nochatui -nofriendsui`",
                    steam_bin.display()
                ));
                if let Err(e) = spawn_steam_silent(&steam_bin, None) {
                    handoff_log(&format!(
                        "handoff: failed starting Steam for direct launch: {e}"
                    ));
                    break;
                }
            } else {
                break;
            }
        }
        if last_minimize.elapsed() >= Duration::from_millis(500) {
            last_minimize = Instant::now();
            peerparty_display::x11::minimize_steam_windows();
        }
        std::thread::sleep(Duration::from_millis(150));
        pipe_ready = steam_ipc_pipe_ready();
    }
    handoff_log(&format!(
        "handoff: direct-launch Steam readiness pipe_ready={pipe_ready} (waited {}ms)",
        wait.elapsed().as_millis()
    ));
}

/// Attempts to launch a Steam-store handoff session through Steam's Non-Steam PeerParty
/// shortcut (`steam -silent steam://rungameid/<id>` on cold start or `steam -ifrunning
/// steam://rungameid/<id>` when already running) so Steam Input automatically switches
/// the Steam Deck controller from Desktop Config into Gamepad Action Set without manual
/// Hold-Menu toggling. Sends the URI strictly once so Steam never queues duplicates that
/// trigger a focus-stealing "Game already running" modal on Monitor 0. Returns `Some(true)`
/// once the Steam-launched session finishes, or `None` if unavailable/timed out so the
/// caller falls back cleanly to direct launch.
#[cfg(unix)]
pub(super) fn try_launch_via_steam_rungameid(
    args: &[String],
    rt_dir: Option<&Path>,
) -> Option<bool> {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let rungameid = crate::ensure_peerparty_gamepad_shortcut()?;
    let steam_bin = find_executable("steam")?;

    let exec_path = peerparty_rt::os::data_dir().join(HANDOFF_EXEC_FILENAME);
    let Some(rt_dir) = rt_dir else {
        handoff_log("handoff: missing user runtime dir; refusing /tmp PID file fallback");
        return None;
    };
    let pid_path = rt_dir.join(STEAM_SESSION_PID_FILENAME);
    let _ = fs::remove_file(&pid_path);
    let payload = HandoffExec {
        created_unix: now_unix_secs(),
        ttl_secs: 60,
        args: args.to_vec(),
        pid_file: Some(pid_path.to_string_lossy().into_owned()),
    };
    if let Err(e) = write_handoff_exec(&payload, &exec_path) {
        handoff_log(&format!(
            "handoff: failed writing {}: {e}",
            exec_path.display()
        ));
        return None;
    }

    let uri = format!("steam://rungameid/{rungameid}");

    // `app-steam@autostart.service` is suppressed in tmpfs so KDE never opens a visible
    // Steam window.
    // - Cold start (Steam not running): launch `steam -silent -nochatui -nofriendsui <uri>`
    //   ONCE immediately so Steam boots minimized to tray and runs the shortcut once login
    //   completes.
    // - Already running: wait up to 6s for Steam's IPC pipe (`steam.pipe`) to exist, then
    //   invoke `steam -ifrunning <uri>` ONCE. Never loop `-ifrunning` while Steam is still
    //   logging in: Steam queues every write to `steam.pipe` and fires "Game already
    //   running" popups that steal focus and raise Steam over Monitor 0.
    #[cfg(target_os = "linux")]
    let spawn_cold_steam = || -> Result<(), std::io::Error> {
        handoff_log(&format!(
            "handoff: Steam not running; starting `{} -silent -nochatui -nofriendsui {uri}`",
            steam_bin.display()
        ));
        spawn_steam_silent(&steam_bin, Some(&uri))
    };

    let mut launched_steam = false;
    #[cfg(target_os = "linux")]
    {
        // Right after `steamosctl switch-to-desktop-mode`, Gaming Mode's `-gamepadui`
        // Steam client can still be shutting down for a few seconds. Wait for it to exit
        // before deciding whether Desktop Steam is already running so we never send
        // `-ifrunning` into a dying Gaming Mode Steam process.
        let (mut desktop_running, mut gamepadui_running) = detect_steam_state();
        if gamepadui_running && !desktop_running {
            let shutdown_wait = Instant::now();
            while gamepadui_running
                && !desktop_running
                && shutdown_wait.elapsed() < Duration::from_secs(8)
            {
                std::thread::sleep(Duration::from_millis(150));
                let state = detect_steam_state();
                desktop_running = state.0;
                gamepadui_running = state.1;
            }
            handoff_log(&format!(
                "handoff: Gaming Mode Steam still shutting down; waited {}ms (exited={}, desktop_running={})",
                shutdown_wait.elapsed().as_millis(),
                !gamepadui_running,
                desktop_running,
            ));
        }

        if desktop_running {
            let pipe_wait = Instant::now();
            let mut pipe_ready = steam_ipc_pipe_ready();
            while !pipe_ready && desktop_running && pipe_wait.elapsed() < Duration::from_secs(6) {
                std::thread::sleep(Duration::from_millis(150));
                desktop_running = detect_steam_state().0;
                if desktop_running {
                    pipe_ready = steam_ipc_pipe_ready();
                }
            }
            if desktop_running && pipe_ready {
                handoff_log(&format!(
                    "handoff: Steam already running (pipe_ready=true, waited {}ms); invoking {} -ifrunning {uri}",
                    pipe_wait.elapsed().as_millis(),
                    steam_bin.display()
                ));
            } else {
                handoff_log(&format!(
                    "handoff: Desktop Steam has no live IPC pipe (desktop_running={desktop_running}, pipe_ready={pipe_ready}, waited {}ms); falling back to cold start",
                    pipe_wait.elapsed().as_millis(),
                ));
                desktop_running = false;
            }
        }

        if !desktop_running {
            match spawn_cold_steam() {
                Ok(()) => launched_steam = true,
                Err(e) => {
                    handoff_log(&format!("handoff: failed spawning steam -silent: {e}"));
                    let _ = fs::remove_file(&exec_path);
                    return None;
                }
            }
        }
    }

    if !launched_steam {
        match Command::new(&steam_bin)
            .args(["-ifrunning", &uri])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(_) => {}
            Err(e) => {
                handoff_log(&format!("handoff: failed spawning steam -ifrunning: {e}"));
                let _ = fs::remove_file(&exec_path);
                return None;
            }
        }
    }

    let read_pid = || -> Option<u32> {
        let raw = fs::read_to_string(&pid_path).ok()?;
        let pid = raw.trim().parse::<u32>().ok()?;
        (pid > 1).then_some(pid)
    };

    // Cold-starting Desktop Steam (`steam -silent <uri>`) typically takes 8-12s to finish
    // login and launch PeerParty; wait up to 20s without re-sending the URI, and iconify
    // any Steam X11 splash/main window that tries to map behind the loading curtain.
    let mut wait_start = Instant::now();
    let mut last_minimize = wait_start;
    #[cfg(target_os = "linux")]
    let mut last_steam_check = wait_start;
    let timeout = Duration::from_secs(20);
    let mut launched_pid: Option<u32> = None;
    while wait_start.elapsed() < timeout {
        if let Some(pid) = read_pid() {
            launched_pid = Some(pid);
            break;
        }
        #[cfg(target_os = "linux")]
        if !launched_steam && last_steam_check.elapsed() >= Duration::from_millis(500) {
            last_steam_check = Instant::now();
            if !detect_steam_state().0 {
                // The Steam process we saw at t=0 was exiting and just vanished, so
                // `-ifrunning` went nowhere. Cold-start Desktop Steam once and give it a
                // fresh 20s boot window.
                handoff_log(
                    "handoff: Steam exited while waiting on -ifrunning; recovering with cold start",
                );
                match spawn_cold_steam() {
                    Ok(()) => {
                        launched_steam = true;
                        wait_start = Instant::now();
                    }
                    Err(e) => {
                        handoff_log(&format!(
                            "handoff: failed recovering with steam -silent: {e}"
                        ));
                        break;
                    }
                }
            }
        }
        if last_minimize.elapsed() >= Duration::from_millis(500) {
            last_minimize = Instant::now();
            peerparty_display::x11::minimize_steam_windows();
        }
        std::thread::sleep(Duration::from_millis(120));
    }

    if launched_pid.is_none() {
        // Atomically reclaim exec_path before deciding to fall back. If rename fails, the
        // Steam-launched PeerParty process already claimed it right around the timeout —
        // grant a 2s grace window for it to write pid_path so we never double-launch.
        let cancel_path = exec_path.with_extension(format!("json.{}.cancel", std::process::id()));
        let reclaimed = fs::rename(&exec_path, &cancel_path).is_ok();
        let _ = fs::remove_file(&cancel_path);
        if !reclaimed {
            handoff_log(
                "handoff: handoff-exec.json already claimed at timeout; waiting 2s grace for session pid",
            );
            let grace = Instant::now();
            while grace.elapsed() < Duration::from_secs(2) {
                if let Some(pid) = read_pid() {
                    launched_pid = Some(pid);
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }

    let Some(child_pid) = launched_pid else {
        let _ = fs::remove_file(&exec_path);
        let _ = fs::remove_file(&pid_path);
        handoff_log(&format!(
            "handoff: {uri} did not launch session within {}ms; falling back to direct launch",
            timeout.as_millis()
        ));
        return None;
    };

    handoff_log(&format!(
        "handoff: {uri} launched session pid={child_pid} in {}ms (automatic Gamepad mode)",
        wait_start.elapsed().as_millis()
    ));
    if let Some(initial_start) = proc_live_start_time(child_pid) {
        while proc_live_start_time(child_pid) == Some(initial_start) {
            std::thread::sleep(Duration::from_millis(250));
        }
    }
    let _ = fs::remove_file(&pid_path);
    handoff_log(&format!(
        "handoff: Steam-launched session pid={child_pid} exited"
    ));
    Some(true)
}
