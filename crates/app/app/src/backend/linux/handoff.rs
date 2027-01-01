//! Unix startup handoff handling and PID file verification for Steam-launched sessions.

#[cfg(unix)]
pub use peerparty_steamos::handoff::{
    STEAM_SESSION_PID_FILENAME, appliance_handoff_active, can_handoff_to_plasma,
    companion_suppresses_handoff, consume_pending_handoff_exec, game_requires_steam_client,
    initiate_handoff, layout_targets_multiple_monitors, needs_gamescope_handoff, runtime_dir,
};

#[cfg(unix)]
fn write_handoff_pid_file(
    pid_file: &std::path::Path,
    allowed_dir: &std::path::Path,
    pid: u32,
) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    use std::path::Component;

    if !pid_file.is_absolute()
        || pid_file
            .components()
            .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid handoff pid_file path",
        ));
    }
    if pid_file.file_name().and_then(|n| n.to_str()) != Some(STEAM_SESSION_PID_FILENAME) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "unexpected handoff pid_file name",
        ));
    }
    let canon_dir = std::fs::canonicalize(allowed_dir)?;
    let parent = pid_file.parent().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "missing pid_file parent")
    })?;
    let canon_parent = std::fs::canonicalize(parent)?;
    if canon_parent != canon_dir {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "handoff pid_file outside runtime dir",
        ));
    }
    let target = canon_dir.join(STEAM_SESSION_PID_FILENAME);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&target)?;
    if !f.metadata()?.file_type().is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "handoff pid_file is not a regular file",
        ));
    }
    f.write_all(format!("{pid}\n").as_bytes())
}

/// Updates or removes a process environment variable during single-threaded handoff startup.
///
/// # Safety
/// Must only be called before spawning any threads (i.e. inside `run_resume_handoff` startup).
#[cfg(unix)]
unsafe fn set_startup_env(key: &str, value: Option<&str>) {
    // SAFETY: callers execute single-threaded at process startup before spawning threads.
    unsafe {
        match value {
            Some(v) => std::env::set_var(key, v),
            None => std::env::remove_var(key),
        }
    }
}

/// Entrypoint for `peerparty --resume-handoff` invoked by `peerparty-handoff.service`
/// (or Plasma XDG autostart fallback), supplying the single-threaded startup env updater
/// so `peerparty_steamos` remains `#![forbid(unsafe_code)]`.
#[cfg(unix)]
pub fn run_resume_handoff() -> std::process::ExitCode {
    peerparty_steamos::handoff::run_resume_handoff_with(|key, value| {
        // SAFETY: `cli::execute` dispatches `--resume-handoff` at process startup before
        // spawning background threads or child processes.
        unsafe { set_startup_env(key, value) };
    })
}

/// Consumes any pending Unix startup handoff for a no-arg launch.
///
/// # Safety
/// Must be called while the process is single-threaded (before spawning background
/// threads or child processes) because Unix startup handoff calls `std::env::set_var`.
#[cfg(unix)]
pub unsafe fn handle_startup_handoff(
    args: &[std::ffi::OsString],
    run_cli: impl FnOnce(Vec<std::ffi::OsString>) -> std::process::ExitCode,
) -> Option<std::process::ExitCode> {
    if !args.is_empty() {
        return None;
    }
    if let Some(exec) = consume_pending_handoff_exec() {
        if let (Some(pid_file), Some(rt_dir)) = (&exec.pid_file, runtime_dir())
            && let Err(e) =
                write_handoff_pid_file(std::path::Path::new(pid_file), &rt_dir, std::process::id())
        {
            crate::launch::shell_note(&format!("handoff: rejected pid_file {pid_file}: {e}"));
        }
        // Single-threaded at process entry: mark couch mode for the Steam-launched session
        // and keep Steam's implicit Vulkan overlay layer out of PeerParty's own
        // multi-monitor Wayland compositor instances.
        // SAFETY: Caller guarantees this runs single-threaded at process entry before
        // spawning background threads or child processes.
        unsafe {
            std::env::set_var(peerparty_protocol::env::COUCH, "1");
            std::env::set_var("DISABLE_VK_LAYER_VALVE_steam_overlay_1", "1");
        }
        crate::launch::shell_note(&format!(
            "handoff: Steam rungameid launched PeerParty (pid={}, args={})",
            std::process::id(),
            exec.args.len()
        ));
        super::console::attach_console();
        return Some(run_cli(
            exec.args
                .into_iter()
                .map(std::ffi::OsString::from)
                .collect(),
        ));
    }
    if appliance_handoff_active() {
        crate::launch::shell_note(
            "handoff: ignoring late no-arg launch while appliance handoff is active",
        );
        return Some(std::process::ExitCode::SUCCESS);
    }
    None
}

#[cfg(all(test, unix))]
mod tests {
    use super::{STEAM_SESSION_PID_FILENAME, write_handoff_pid_file};
    use std::fs;
    use std::os::unix::fs::symlink;

    #[test]
    fn handoff_pid_file_accepts_regular_file_and_rejects_escape_or_symlink() {
        let base =
            std::env::temp_dir().join(format!("peerparty-handoff-pid-test-{}", std::process::id()));
        let rt_dir = base.join("rt");
        let outside = base.join("outside");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&rt_dir).expect("create rt dir");
        fs::create_dir_all(&outside).expect("create outside dir");

        let valid = rt_dir.join(STEAM_SESSION_PID_FILENAME);
        write_handoff_pid_file(&valid, &rt_dir, 4242).expect("valid pid file");
        assert_eq!(fs::read_to_string(&valid).expect("read pid"), "4242\n");

        // Reject outside directory.
        let outside_pid = outside.join(STEAM_SESSION_PID_FILENAME);
        assert!(write_handoff_pid_file(&outside_pid, &rt_dir, 1111).is_err());
        assert!(!outside_pid.exists());

        // Reject parent traversal (`..`).
        let traversal = rt_dir
            .join("..")
            .join("outside")
            .join(STEAM_SESSION_PID_FILENAME);
        assert!(write_handoff_pid_file(&traversal, &rt_dir, 2222).is_err());

        // Reject symlink at the expected filename.
        let target = outside.join("victim");
        fs::write(&target, "untouched").expect("seed victim");
        let _ = fs::remove_file(&valid);
        symlink(&target, &valid).expect("create symlink");
        assert!(write_handoff_pid_file(&valid, &rt_dir, 3333).is_err());
        assert_eq!(
            fs::read_to_string(&target).expect("read victim"),
            "untouched"
        );

        let _ = fs::remove_dir_all(&base);
    }
}
