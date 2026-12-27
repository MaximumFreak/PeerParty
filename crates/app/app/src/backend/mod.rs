//! Starting a game with PeerParty and hosting it, per operating system. `main.rs`, the
//! window (`ui`) and the overlay's host (`host`) call the functions re-exported here,
//! which every system has under the same names:
//!
//! - `windows/`: the injected start (early-bird APC, the WOW64 path, packaged games),
//!   the job that follows the game's programs, `.bat` files, the invite and close events,
//!   the console, WinHTTP and the registry's game libraries.
//! - `linux/`: SteamOS and other Linux systems, where the games are Windows programs
//!   under Proton (or Wine): `peerparty %command%` wraps Steam's command, the hook reaches
//!   this process over loopback TCP and draws the overlay from a shared file
//!   (`$XDG_RUNTIME_DIR/peerparty`, `Z:\...` to the game), controllers come from evdev,
//!   and the libraries are Steam's, Heroic's and Lutris's.
//!
//! `platform` is the window's side of the same split (folders, fonts, icons, the single
//! window); it uses these backends where they overlap.

// Linux's parsers (libraries, input events, paths) are built for every system's tests.
#[cfg(any(unix, test))]
pub mod linux;
#[cfg(windows)]
pub mod windows;

#[cfg(unix)]
pub use linux::{
    console::{attach_console, only_system_dlls},
    control::signal_invite,
    http,
    launch::{attach, resolve, start, start_session},
};
#[cfg(windows)]
pub use windows::{
    console::{attach_console, only_system_dlls},
    http,
    invite::signal_invite,
    launch::{attach, resolve, start, start_session},
};

/// Performs early platform-specific initialization before spawning background threads.
pub fn init_platform() {
    #[cfg(unix)]
    {
        linux::display::init_x11_threads();
        peerparty_rt::shell_state::register_gamescope_steam_overlay_hook(
            peerparty_host::x11::gamescope_steam_overlay_active,
        );
    }
}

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
    if pid_file.file_name().and_then(|n| n.to_str())
        != Some(linux::handoff::STEAM_SESSION_PID_FILENAME)
    {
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
    let target = canon_dir.join(linux::handoff::STEAM_SESSION_PID_FILENAME);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&target)?;
    if !f.metadata()?.file_type().is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "handoff pid_file is not a regular file",
        ));
    }
    f.write_all(format!("{pid}\n").as_bytes())
}

/// Consumes any pending platform startup handoff for a no-arg launch.
///
/// Returns `Some(exit_code)` when the handoff handled the process invocation and
/// `main()` should exit immediately; returns `None` to continue normal startup.
///
/// # Safety
/// Must be called while the process is single-threaded (before spawning background
/// threads or child processes) because Unix startup handoff calls `std::env::set_var`.
pub unsafe fn handle_startup_handoff(
    args: &[std::ffi::OsString],
) -> Option<std::process::ExitCode> {
    #[cfg(unix)]
    if args.is_empty() {
        if let Some(exec) = linux::handoff::consume_pending_handoff_exec() {
            if let (Some(pid_file), Some(rt_dir)) = (&exec.pid_file, linux::handoff::runtime_dir())
                && let Err(e) = write_handoff_pid_file(
                    std::path::Path::new(pid_file),
                    &rt_dir,
                    std::process::id(),
                )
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
            attach_console();
            return Some(crate::cli::execute(
                exec.args
                    .into_iter()
                    .map(std::ffi::OsString::from)
                    .collect(),
            ));
        }
        if linux::handoff::appliance_handoff_active() {
            crate::launch::shell_note(
                "handoff: ignoring late no-arg launch while appliance handoff is active",
            );
            return Some(std::process::ExitCode::SUCCESS);
        }
    }
    #[cfg(not(unix))]
    let _ = args;
    None
}

#[cfg(all(test, unix))]
mod tests {
    use super::write_handoff_pid_file;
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

        let valid = rt_dir.join(super::linux::handoff::STEAM_SESSION_PID_FILENAME);
        write_handoff_pid_file(&valid, &rt_dir, 4242).expect("valid pid file");
        assert_eq!(fs::read_to_string(&valid).expect("read pid"), "4242\n");

        // Reject outside directory.
        let outside_pid = outside.join(super::linux::handoff::STEAM_SESSION_PID_FILENAME);
        assert!(write_handoff_pid_file(&outside_pid, &rt_dir, 1111).is_err());
        assert!(!outside_pid.exists());

        // Reject parent traversal (`..`).
        let traversal = rt_dir
            .join("..")
            .join("outside")
            .join(super::linux::handoff::STEAM_SESSION_PID_FILENAME);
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
