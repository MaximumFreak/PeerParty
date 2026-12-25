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
            if let Some(pid_file) = &exec.pid_file {
                let _ = std::fs::write(pid_file, format!("{}\n", std::process::id()));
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
