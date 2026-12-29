//! SteamOS Gaming Mode -> Multi-Display Express Launch handoff.
//!
//! In SteamOS Gaming Mode, Gamescope holds exclusive DRM Master and exposes a single
//! virtual XWayland output even when 2+ displays are physically connected. Rather than
//! forcing players to exit PeerParty, manually switch to Desktop Mode, configure KDE
//! Display Settings with a trackpad, relaunch, and manually return afterward, this module
//! performs an atomic, passwordless, zero-root session handoff on stock SteamOS:
//!
//! 1. Writes a crash-safe, short-TTL one-shot ticket (`multidisplay-handoff.json`) in
//!    PeerParty's user data directory (`~/.local/share/peerparty`).
//! 2. Installs a hidden user-space autostart entry (`~/.config/autostart/peerparty-handoff.desktop`)
//!    running `peerparty --resume-handoff`.
//! 3. Invokes `steamos-session-select plasma` (one-shot by design on SteamOS: even a hard
//!    power-off boots back into Gaming Mode).
//! 4. On Plasma startup, `--resume-handoff` immediately deletes the autostart entry and
//!    consumes the ticket (preventing any boot loop), calls `kscreen-doctor` to enable and
//!    extend every connected physical connector in DRM order, launches the split-screen
//!    session in couch mode (`PEERPARTY_COUCH=1`), and calls `steamos-session-select gamescope`
//!    when the session finishes.
//!
//! All ticket serialization, TTL validation, `kscreen-doctor` command building, autostart
//! entry generation, and launch-trigger predicates compile and run unit tests on both
//! Windows and Linux.

#![cfg_attr(not(unix), expect(dead_code, reason = "used only on Unix targets"))]

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use peerparty_rt::linux_display::DrmDisplayInfo;

mod kscreen;
mod steam;
mod systemd;
#[cfg(test)]
mod tests;
mod ticket;

#[cfg(test)]
pub use kscreen::{KscreenModeOverride, build_kscreen_doctor_args, is_safe_connector_name};
pub use kscreen::{build_kscreen_doctor_args_with_modes, select_preferred_60hz_modes};
#[cfg(any(unix, test))]
use steam::*;
pub(crate) use systemd::desktop_exec_arg;
#[cfg(unix)]
use systemd::*;
#[cfg(test)]
pub use systemd::{
    appliance_dropin_content, appliance_service_content, remove_appliance_service,
    remove_legacy_kscreen_osd_mask, session_switch_commands, systemd_exec_start,
};
pub use systemd::{
    autostart_desktop_content, can_handoff_to_plasma, cleanup_appliance_runtime, handoff_exec_path,
    install_appliance_runtime,
};
#[cfg(unix)]
use ticket::*;
pub use ticket::{
    APPLIANCE_DROPIN_NAME, APPLIANCE_SENTINEL_FILENAME, APPLIANCE_SERVICE_NAME,
    APPLIANCE_SUPPRESSED_UNITS, APPLIANCE_TARGET_WANTS, CURTAIN_DISMISS_FILENAME, ConnectorTarget,
    HANDOFF_EXEC_FILENAME, HandoffExec, HandoffTicket, STEAM_AUTOSTART_UNIT,
    STEAM_SESSION_PID_FILENAME, autostart_path, companion_suppresses_handoff,
    consume_handoff_files, game_requires_steam_client, layout_targets_multiple_monitors,
    needs_gamescope_handoff, parse_running_sentinel_pid, signal_curtain_dismiss, ticket_path,
    write_handoff_exec, write_handoff_files,
};
#[cfg(test)]
pub use ticket::{
    AUTOSTART_FILENAME, DEFAULT_TTL_SECS, TICKET_FILENAME, TICKET_VERSION, consume_handoff_exec,
};
#[cfg(unix)]
pub use ticket::{appliance_handoff_active, consume_pending_handoff_exec, runtime_dir};

/// Error returned while preparing or executing a SteamOS multi-display handoff.
#[derive(Debug, thiserror::Error)]
pub enum HandoffError {
    /// Neither `steamosctl` nor `steamos-session-select` was found.
    #[error("neither steamosctl nor steamos-session-select found")]
    NoSessionSwitcher,
    /// Fewer than two physically connected DRM displays were detected.
    #[error("expected >= 2 physically connected displays, found {0}")]
    NotEnoughDisplays(usize),
    /// Could not resolve the executable path to launch after switching sessions.
    #[error("could not resolve PeerParty executable path")]
    NoExecutablePath,
    /// Neither `HOME` nor `XDG_CONFIG_HOME` is set.
    #[error("HOME / XDG_CONFIG_HOME is not set")]
    NoConfigDir,
    /// Failed serializing the one-shot `handoff-exec.json` payload.
    #[error("serialize handoff exec: {0}")]
    SerializeExec(#[source] serde_json::Error),
    /// Failed serializing the `multidisplay-handoff.json` ticket.
    #[error("serialize handoff ticket: {0}")]
    SerializeTicket(#[source] serde_json::Error),
    /// Filesystem I/O failure at `path`.
    #[error("{path}: {source}")]
    Io {
        /// Path involved in the failed I/O operation.
        path: String,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Session-switch command failed with the formatted diagnostic message.
    #[error("{0}")]
    SwitchFailed(String),
}

impl HandoffError {
    pub(super) fn io(path: &Path, source: std::io::Error) -> Self {
        Self::Io {
            path: path.display().to_string(),
            source,
        }
    }
}

/// Initiates a seamless Gaming Mode -> Plasma multi-display handoff: writes the one-shot
/// ticket + autostart hook + tmpfs Bare KWin Appliance drop-ins/unit, reloads `systemd --user`,
/// then switches to Desktop Mode (`steamosctl switch-to-desktop-mode`, falling back to
/// `steamos-session-select plasma`).
#[cfg(unix)]
pub fn initiate_handoff(
    game_name: &str,
    args: Vec<String>,
    requires_steam_client: bool,
) -> Result<(), HandoffError> {
    if !can_handoff_to_plasma() {
        return Err(HandoffError::NoSessionSwitcher);
    }
    let drm = peerparty_rt::linux_display::connected_drm_displays();
    if drm.len() < 2 {
        return Err(HandoffError::NotEnoughDisplays(drm.len()));
    }
    let connectors: Vec<ConnectorTarget> = drm.iter().map(ConnectorTarget::from).collect();
    let appimage = std::env::var_os("APPIMAGE")
        .map(PathBuf::from)
        .filter(|p| p.is_file());
    let cur_exe = std::env::current_exe().ok();
    let exe = handoff_exec_path(appimage.as_deref(), cur_exe.as_deref())
        .ok_or(HandoffError::NoExecutablePath)?;
    let t_path = ticket_path();
    let a_path = autostart_path().ok_or(HandoffError::NoConfigDir)?;
    let ticket = HandoffTicket::new_with_steam(
        game_name.to_string(),
        args,
        connectors,
        now_unix_secs(),
        requires_steam_client,
    );
    write_handoff_files(&ticket, &t_path, &a_path, &exe)?;
    if requires_steam_client {
        // Ensure PeerParty's Non-Steam shortcut has AllowDesktopConfig=0 on disk BEFORE
        // Desktop Steam loads shortcuts.vdf so steam://rungameid/ engages Gamepad mode.
        let _ = crate::ensure_peerparty_gamepad_shortcut();
    }
    let rt_dir = runtime_dir();
    if let Some(rt) = rt_dir.as_deref() {
        match install_appliance_runtime(rt, &exe, &[]) {
            Ok(paths) => {
                // Remove the XDG autostart `.desktop` entry when `peerparty-handoff.service`
                // is installed so KDE autostart cannot spawn a duplicate `--resume-handoff`
                // process seconds later while the appliance session is already running.
                let _ = fs::remove_file(&a_path);
                let list: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
                handoff_log(&format!(
                    "handoff: installed Bare KWin Appliance tmpfs files (requires_steam={requires_steam_client}, count={}): {}",
                    list.len(),
                    list.join(", ")
                ));
            }
            Err(e) => {
                handoff_log(&format!(
                    "handoff: tmpfs appliance setup failed ({e}); continuing with XDG autostart fallback"
                ));
            }
        }
    } else {
        handoff_log("handoff: XDG_RUNTIME_DIR unavailable; continuing with XDG autostart fallback");
    }
    reload_systemd_user("initiate");

    handoff_log(&format!(
        "handoff: switching to multi-display session for {:?} across {} displays (requires_steam={requires_steam_client}, exe={})",
        ticket.game_name,
        ticket.connectors.len(),
        exe.display()
    ));
    if let Err(e) = switch_session(true) {
        let _ = fs::remove_file(&a_path);
        let _ = fs::remove_file(&t_path);
        if let Some(rt) = rt_dir.as_deref() {
            cleanup_appliance_runtime(rt, &[]);
        }
        reload_systemd_user("initiate-rollback");
        return Err(e);
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DuplicateSentinelState {
    ActiveOwner(u32),
    Cleared,
    Stale,
}

/// Atomically replaces the appliance sentinel with `phase=running` and the owning PID so
/// concurrent `--resume-handoff` invocations never observe a truncated or empty file.
pub(crate) fn write_running_sentinel_atomic(rt: &Path, pid: u32) -> Result<(), HandoffError> {
    let dst = rt.join(APPLIANCE_SENTINEL_FILENAME);
    let tmp = crate::unique_tmp_path(&dst);
    let body = format!("phase=running\npid={pid}\n");
    if let Err(e) = fs::write(&tmp, body) {
        let _ = fs::remove_file(&tmp);
        return Err(HandoffError::io(&tmp, e));
    }
    fs::rename(&tmp, &dst).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        HandoffError::io(&dst, e)
    })
}

/// Waits briefly when a duplicate `--resume-handoff` loses the ticket race while the
/// sentinel still exists (`phase=pending`), giving the winning process time to commit
/// `phase=running` before treating the sentinel as stale and restoring plasmashell.
pub(crate) fn wait_for_handoff_sentinel_state<F>(
    sentinel: &Path,
    self_pid: u32,
    max_wait: std::time::Duration,
    poll_interval: std::time::Duration,
    mut is_pid_live: F,
) -> DuplicateSentinelState
where
    F: FnMut(u32) -> bool,
{
    let start = std::time::Instant::now();
    loop {
        match fs::read_to_string(sentinel) {
            Ok(content) => {
                if let Some(owner_pid) = parse_running_sentinel_pid(&content)
                    && owner_pid != self_pid
                    && is_pid_live(owner_pid)
                {
                    return DuplicateSentinelState::ActiveOwner(owner_pid);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return DuplicateSentinelState::Cleared;
            }
            Err(_) => return DuplicateSentinelState::Stale,
        }
        if start.elapsed() >= max_wait {
            return DuplicateSentinelState::Stale;
        }
        std::thread::sleep(poll_interval);
    }
}

#[cfg(unix)]
fn handle_missing_ticket(rt_dir: Option<&Path>) -> std::process::ExitCode {
    use std::process::ExitCode;
    use std::time::Duration;

    if let Some(rt) = rt_dir {
        let sentinel = rt.join(APPLIANCE_SENTINEL_FILENAME);
        if sentinel.exists() {
            match wait_for_handoff_sentinel_state(
                &sentinel,
                std::process::id(),
                Duration::from_millis(500),
                Duration::from_millis(25),
                |pid| proc_live_start_time(pid).is_some(),
            ) {
                DuplicateSentinelState::ActiveOwner(owner_pid) => {
                    handoff_log(&format!(
                        "handoff: duplicate --resume-handoff detected while owner pid={owner_pid} is active; exiting without touching appliance"
                    ));
                    return ExitCode::SUCCESS;
                }
                DuplicateSentinelState::Cleared => {
                    handoff_log(
                        "handoff: duplicate --resume-handoff saw sentinel cleared by active owner; exiting",
                    );
                    return ExitCode::SUCCESS;
                }
                DuplicateSentinelState::Stale => {
                    handoff_log(
                        "handoff: no valid pending multi-display handoff ticket with stale sentinel; restoring desktop",
                    );
                    cleanup_appliance_runtime(rt, &[STEAM_AUTOSTART_UNIT]);
                    restore_plasmashell_fallback();
                    return ExitCode::SUCCESS;
                }
            }
        }
    }
    handoff_log("handoff: no valid pending multi-display handoff ticket; exiting");
    ExitCode::SUCCESS
}

/// Updates or removes a process environment variable during single-threaded handoff startup.
///
/// # Safety
/// Must only be called before spawning any threads (i.e. inside `run_resume_handoff` startup).
#[cfg(unix)]
#[expect(
    unsafe_code,
    reason = "single-threaded startup env update before spawning threads"
)]
fn set_startup_env(key: &str, value: Option<&str>) {
    // SAFETY: callers execute single-threaded at process startup before spawning threads.
    unsafe {
        match value {
            Some(v) => std::env::set_var(key, v),
            None => std::env::remove_var(key),
        }
    }
}

#[cfg(unix)]
fn discover_display_sockets(rt_dir: Option<&Path>, have_wl_init: bool, have_x11_init: bool) {
    use std::time::{Duration, Instant};

    let mut have_wl = have_wl_init;
    let mut have_x11 = have_x11_init;
    if have_wl && have_x11 {
        return;
    }
    let wait_start = Instant::now();
    let mut wl_found_at: Option<Instant> = have_wl.then(Instant::now);
    while wait_start.elapsed() < Duration::from_secs(6) && (!have_wl || !have_x11) {
        if !have_wl {
            let found_wl = rt_dir.and_then(|dir| {
                fs::read_dir(dir).ok()?.flatten().find_map(|e| {
                    let name = e.file_name().to_string_lossy().into_owned();
                    (name.starts_with("wayland-")
                        && !name.ends_with(".lock")
                        && std::os::unix::net::UnixStream::connect(e.path()).is_ok())
                    .then_some(name)
                })
            });
            if let Some(wl) = found_wl {
                handoff_log(&format!(
                    "handoff: discovered live Wayland socket {wl:?} in {}ms",
                    wait_start.elapsed().as_millis()
                ));
                set_startup_env("WAYLAND_DISPLAY", Some(&wl));
                have_wl = true;
                wl_found_at = Some(Instant::now());
            }
        }
        if !have_x11 {
            let found_x11 = fs::read_dir("/tmp/.X11-unix").ok().and_then(|rd| {
                rd.flatten().find_map(|e| {
                    let name = e.file_name().to_string_lossy().into_owned();
                    let num = name.strip_prefix('X')?;
                    (!num.is_empty()
                        && num.bytes().all(|b| b.is_ascii_digit())
                        && std::os::unix::net::UnixStream::connect(e.path()).is_ok())
                    .then(|| format!(":{num}"))
                })
            });
            if let Some(x11) = found_x11 {
                handoff_log(&format!(
                    "handoff: discovered live X11 display {x11:?} in {}ms",
                    wait_start.elapsed().as_millis()
                ));
                set_startup_env("DISPLAY", Some(&x11));
                have_x11 = true;
            }
        }
        if have_wl && have_x11 {
            break;
        }
        if let Some(t_wl) = wl_found_at
            && t_wl.elapsed() >= Duration::from_secs(2)
        {
            handoff_log("handoff: Wayland ready without X11 socket after 2s; proceeding");
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(unix)]
fn apply_kscreen_layout(connectors: &[ConnectorTarget]) {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let Some(kscreen) = find_executable("kscreen-doctor") else {
        return;
    };
    let mode_overrides = Command::new(&kscreen)
        .arg("-o")
        .stdin(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| {
            let text = String::from_utf8_lossy(&o.stdout);
            select_preferred_60hz_modes(&text, connectors)
        })
        .unwrap_or_default();
    for ov in &mode_overrides {
        handoff_log(&format!(
            "handoff: upgrading 30Hz external display {} to {} (mode id {}) for lower scanout latency",
            ov.connector, ov.label, ov.mode_id
        ));
    }
    let kscreen_args = build_kscreen_doctor_args_with_modes(connectors, &mode_overrides);
    if kscreen_args.is_empty() {
        return;
    }
    handoff_log(&format!(
        "handoff: applying display layout via kscreen-doctor: {}",
        kscreen_args.join(" ")
    ));
    let run_kscreen = |attempt: u8| {
        let t0 = Instant::now();
        let res = Command::new(&kscreen)
            .args(&kscreen_args)
            .stdin(Stdio::null())
            .output();
        match &res {
            Ok(out) => {
                let stdout = String::from_utf8_lossy(&out.stdout);
                let stderr = String::from_utf8_lossy(&out.stderr);
                handoff_log(&format!(
                    "handoff: kscreen-doctor attempt {attempt} -> {} in {}ms (stdout={:?}, stderr={:?})",
                    out.status,
                    t0.elapsed().as_millis(),
                    stdout.trim(),
                    stderr.trim(),
                ));
            }
            Err(e) => {
                handoff_log(&format!(
                    "handoff: kscreen-doctor attempt {attempt} spawn error after {}ms: {e}",
                    t0.elapsed().as_millis()
                ));
            }
        }
        res.map(|o| o.status)
    };
    let mut ks_status = run_kscreen(1);
    if !ks_status.as_ref().is_ok_and(|s| s.success()) {
        std::thread::sleep(Duration::from_millis(400));
        ks_status = run_kscreen(2);
    }
    let _ = ks_status;
    // Wait up to 4s for KWin/KScreen to publish >= 2 active outputs.
    let settle = Instant::now();
    while settle.elapsed() < Duration::from_secs(4) {
        if peerparty_rt::linux_display::enumerate_monitors().len() >= 2 {
            break;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    handoff_log(&format!(
        "handoff: active monitors after kscreen-doctor: {} (settled in {}ms)",
        peerparty_rt::linux_display::enumerate_monitors().len(),
        settle.elapsed().as_millis(),
    ));
}

#[cfg(unix)]
fn run_handoff_session(ticket: &HandoffTicket, exe: &Path, rt_dir: Option<&Path>) -> bool {
    use std::process::Command;

    let steam_result = if ticket.requires_steam_client {
        try_launch_via_steam_rungameid(&ticket.args, rt_dir)
    } else {
        None
    };
    match steam_result {
        Some(ok) => ok,
        None => {
            #[cfg(target_os = "linux")]
            if ticket.requires_steam_client && !steam_ipc_pipe_ready() {
                ensure_steam_client_ready_for_direct_launch();
            }
            let mut cmd = Command::new(exe);
            cmd.args(&ticket.args)
                .env(peerparty_protocol::env::COUCH, "1");
            match cmd.status() {
                Ok(s) => {
                    handoff_log(&format!("handoff: session process exited with {s}"));
                    s.success()
                }
                Err(e) => {
                    handoff_log(&format!("handoff: failed to spawn session: {e}"));
                    false
                }
            }
        }
    }
}

#[cfg(any(unix, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReturnOutcome {
    Exited,
    RestoredPlasmashell,
}

#[cfg(any(unix, test))]
fn finish_return_with(
    wait_curtain: Option<impl FnOnce() -> bool>,
    wait_no_curtain: impl FnOnce(),
    logout_fallback: impl FnOnce(),
    wait_after_logout: impl FnOnce() -> bool,
    restore_plasmashell: impl FnOnce(),
    log: impl Fn(&str),
) -> ReturnOutcome {
    let mut compositor_exited = match wait_curtain {
        Some(wait) => {
            let exited = wait();
            log(&format!(
                "handoff: post-switch return curtain wait done (compositor_exited={exited})"
            ));
            exited
        }
        None => {
            log("handoff: return curtain unavailable; waiting briefly before fallback check");
            wait_no_curtain();
            false
        }
    };
    if !compositor_exited {
        log(
            "handoff: compositor still alive after switch_session(false); trying KDE logout fallback",
        );
        logout_fallback();
        compositor_exited = wait_after_logout();
    }
    if !compositor_exited {
        log(
            "handoff: compositor still alive after logout fallback; restoring plasmashell so desktop is not empty",
        );
        restore_plasmashell();
        return ReturnOutcome::RestoredPlasmashell;
    }
    ReturnOutcome::Exited
}

#[cfg(unix)]
fn finish_return_to_gaming_mode(
    return_curtain: &mut Option<peerparty_display::wayland_curtain::WaylandCurtain>,
) {
    use std::time::Duration;

    // Keep the return curtain alive until KWin tears down the Wayland connection (or the
    // 5s safety cap elapses) so the desktop stays dark through the switch to Gaming Mode.
    // When no curtain could be started, sleep briefly before running fallback teardown.
    let wait_curtain = return_curtain.as_mut().map(|c| move || c.wait());
    let _ = finish_return_with(
        wait_curtain,
        || std::thread::sleep(Duration::from_secs(2)),
        kde_logout_fallback,
        || {
            peerparty_display::wayland_curtain::WaylandCurtain::start(
                None,
                Duration::from_secs(3),
                "return-fallback",
            )
            .is_none_or(|mut c| c.wait())
        },
        restore_plasmashell_fallback,
        handoff_log,
    );
}

/// Entrypoint for `peerparty --resume-handoff` invoked by `peerparty-handoff.service`
/// (or Plasma XDG autostart fallback):
/// 1. Immediately deletes the autostart entry, transient service, and consumes the ticket.
/// 2. Immediately raises the native Wayland Launching Curtain over every output.
/// 3. Extends all requested physical displays via `kscreen-doctor` behind the curtain.
/// 4. Runs the split-screen session with `PEERPARTY_COUCH=1` (curtain dismisses once Frame 0 paints).
/// 5. Cleans up tmpfs Bare KWin Appliance drop-ins and returns seamlessly to Gaming Mode.
#[cfg(unix)]
pub fn run_resume_handoff() -> std::process::ExitCode {
    use std::process::ExitCode;
    use std::time::Duration;

    let rt_dir = runtime_dir();
    let t_path = ticket_path();
    let a_path =
        autostart_path().unwrap_or_else(|| PathBuf::from("/tmp/peerparty-handoff.desktop"));
    let Some(ticket) = consume_handoff_files(&t_path, &a_path, now_unix_secs()) else {
        return handle_missing_ticket(rt_dir.as_deref());
    };
    if let Some(rt) = rt_dir.as_deref() {
        let _ = write_running_sentinel_atomic(rt, std::process::id());
        let _ = fs::remove_file(rt.join(CURTAIN_DISMISS_FILENAME));
    }

    // Re-apply AllowDesktopConfig=0 early on Plasma startup (before Desktop Steam finishes
    // loading shortcuts.vdf) in case Gaming Mode Steam flushed stale state on shutdown.
    if ticket.requires_steam_client {
        let _ = crate::ensure_peerparty_gamepad_shortcut();
    }

    // RAII guard: removes tmpfs Bare KWin Appliance sentinel/drop-ins/unit files on every
    // exit path WITHOUT running `systemctl --user daemon-reload` or `unmask` (which would
    // cause systemd to abort this unit's cgroup before `switch_session(false)` can execute).
    // Removing `peerparty-handoff.active` immediately unblocks `ConditionPathExists=!` units.
    struct ApplianceGuard(Option<PathBuf>);
    impl Drop for ApplianceGuard {
        fn drop(&mut self) {
            if let Some(rt) = self.0.as_deref() {
                cleanup_appliance_runtime(rt, &[STEAM_AUTOSTART_UNIT]);
                let _ = fs::remove_file(rt.join(STEAM_SESSION_PID_FILENAME));
            }
            let _ = fs::remove_file(peerparty_rt::os::data_dir().join(HANDOFF_EXEC_FILENAME));
            handoff_log(
                "handoff: cleaned up tmpfs appliance files (sentinel/drop-ins/service removed)",
            );
        }
    }
    let appliance_guard = ApplianceGuard(rt_dir.clone());

    let xdg_desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    let session_type = std::env::var("XDG_SESSION_TYPE").unwrap_or_default();
    let wl_disp = std::env::var("WAYLAND_DISPLAY").unwrap_or_default();
    let x_disp = std::env::var("DISPLAY").unwrap_or_default();
    let gs_disp = std::env::var("GAMESCOPE_WAYLAND_DISPLAY").unwrap_or_default();
    let in_gs = peerparty_rt::linux_display::in_gamescope();
    handoff_log(&format!(
        "handoff: resuming {:?} (desktop={xdg_desktop:?} session={session_type:?} wl={wl_disp:?} x11={x_disp:?} gs_env={gs_disp:?} in_gs={in_gs})",
        ticket.game_name
    ));
    log_systemd_unit_states(
        "resume",
        &[
            "plasma-kwin_wayland.service",
            "plasma-plasmashell.service",
            "plasma-ksplash.service",
            "plasma-kscreen-osd.service",
            "app-steam@autostart.service",
        ],
    );

    if in_gs {
        handoff_log("handoff: still inside Gamescope; aborting handoff to avoid loop");
        return ExitCode::SUCCESS;
    }

    // Remove any stale Gamescope env var inherited from systemd --user before running
    // display probes, kscreen-doctor, or the child session (single-threaded here).
    set_startup_env("GAMESCOPE_WAYLAND_DISPLAY", None);

    // If launched right after KWin before WAYLAND_DISPLAY / DISPLAY was exported into our
    // unit environment, probe live Wayland and X11 sockets independently and export both so
    // the curtain, kscreen-doctor, enumerate_monitors(), XWayland focus checks, and Proton/Wine
    // games all inherit valid display sockets.
    discover_display_sockets(rt_dir.as_deref(), !wl_disp.is_empty(), !x_disp.is_empty());

    // Raise the native Wayland Launching Curtain IMMEDIATELY before kscreen-doctor touches
    // outputs so the screen stays dark and branded from frame 0 through mode-setting.
    let dismiss_path = rt_dir
        .as_deref()
        .map(|rt| rt.join(CURTAIN_DISMISS_FILENAME));
    let mut launch_curtain = peerparty_display::wayland_curtain::WaylandCurtain::start(
        dismiss_path,
        Duration::from_secs(35),
        "launch",
    );
    handoff_log(&format!(
        "handoff: launch curtain active={}",
        launch_curtain.is_some()
    ));

    // Automatically enable and extend the physical connectors behind the curtain so the
    // user never has to open KDE Display Configuration. When an external 4K+ TV defaults
    // to <=30 Hz (common on USB-C HDMI 1.4 docks), switch it to 1920x1080@60Hz to halve
    // display scanout latency (33 ms -> 16.6 ms).
    apply_kscreen_layout(&ticket.connectors);

    let appimage = std::env::var_os("APPIMAGE")
        .map(PathBuf::from)
        .filter(|p| p.is_file());
    let cur_exe = std::env::current_exe().ok();
    let Some(exe) = handoff_exec_path(appimage.as_deref(), cur_exe.as_deref()) else {
        handoff_log("handoff: could not resolve PeerParty executable path");
        drop(launch_curtain);
        drop(appliance_guard);
        restore_plasmashell_fallback();
        return ExitCode::from(1);
    };
    handoff_log(&format!(
        "handoff: launching {:?} ({} args, requires_steam={})",
        ticket.game_name,
        ticket.args.len(),
        ticket.requires_steam_client
    ));
    let exit_ok = run_handoff_session(&ticket, &exe, rt_dir.as_deref());
    if let Some(c) = launch_curtain.as_mut() {
        c.dismiss();
    }
    drop(launch_curtain);

    let mut return_curtain = if ticket.return_to_gaming_mode && can_handoff_to_plasma() {
        peerparty_display::wayland_curtain::WaylandCurtain::start(
            None,
            Duration::from_secs(5),
            "return",
        )
    } else {
        None
    };

    drop(appliance_guard);
    let mut returned_to_gaming_mode = false;
    if ticket.return_to_gaming_mode && can_handoff_to_plasma() {
        handoff_log(&format!(
            "handoff: session finished (ok={exit_ok}); returning to Gaming Mode"
        ));
        match switch_session(false) {
            Ok(()) => returned_to_gaming_mode = true,
            Err(e) => handoff_log(&format!("handoff: failed to return to Gaming Mode: {e}")),
        }
    }
    if returned_to_gaming_mode {
        finish_return_to_gaming_mode(&mut return_curtain);
    } else {
        if let Some(c) = return_curtain.as_mut() {
            c.dismiss();
        }
        restore_plasmashell_fallback();
    }
    if exit_ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

#[cfg(test)]
mod return_tests {
    use std::cell::{Cell, RefCell};

    use super::{ReturnOutcome, finish_return_with};

    #[test]
    fn finish_return_skips_fallbacks_when_curtain_reports_exit() {
        let waited_none = Cell::new(false);
        let logged_out = Cell::new(false);
        let restored = Cell::new(false);
        let outcome = finish_return_with(
            Some(|| true),
            || waited_none.set(true),
            || logged_out.set(true),
            || true,
            || restored.set(true),
            |_| {},
        );
        assert_eq!(outcome, ReturnOutcome::Exited);
        assert!(!waited_none.get());
        assert!(!logged_out.get());
        assert!(!restored.get());
    }

    #[test]
    fn finish_return_waits_and_logs_distinctly_without_curtain() {
        let waited_none = Cell::new(false);
        let logged_out = Cell::new(false);
        let restored = Cell::new(false);
        let logs = RefCell::new(Vec::<String>::new());
        let outcome = finish_return_with(
            None::<fn() -> bool>,
            || waited_none.set(true),
            || logged_out.set(true),
            || false,
            || restored.set(true),
            |msg| logs.borrow_mut().push(msg.to_string()),
        );
        assert_eq!(outcome, ReturnOutcome::RestoredPlasmashell);
        assert!(waited_none.get());
        assert!(logged_out.get());
        assert!(restored.get());
        let logs = logs.into_inner();
        assert!(
            logs.iter()
                .any(|line| line.contains("return curtain unavailable")),
            "expected distinct log message for missing curtain: {logs:?}"
        );
        assert!(
            logs.iter().all(|line| !line.contains("5s")),
            "should not claim a 5s curtain timeout when no curtain existed: {logs:?}"
        );
    }

    #[test]
    fn finish_return_stops_after_logout_when_compositor_exits() {
        let waited_none = Cell::new(false);
        let logged_out = Cell::new(false);
        let restored = Cell::new(false);
        let outcome = finish_return_with(
            Some(|| false),
            || waited_none.set(true),
            || logged_out.set(true),
            || true,
            || restored.set(true),
            |_| {},
        );
        assert_eq!(outcome, ReturnOutcome::Exited);
        assert!(!waited_none.get());
        assert!(logged_out.get());
        assert!(!restored.get());
    }
}
