//! PeerParty launcher. One x64 exe for every game: both hook DLLs are embedded (see
//! build.rs and hooks.rs). Started with no arguments (double-clicked) it opens the
//! launcher window (src/ui); with a game on its command line it starts that game
//! (`cli.rs` + `launch.rs`).
//!
//! It's a GUI-subsystem program, so double-clicking it opens no console. From a
//! console it attaches to that console for its messages; a .bat file and Steam still
//! wait for it and get the game's exit code.
//!
//! Starting the game with the hook and waiting for it is the system's part (`backend`):
//! on Windows the game starts suspended with the hook queued to load before its entry
//! point (backend/windows/launch.rs); on Linux `peerparty` wraps the command Steam runs
//! a Proton game with (backend/linux/launch.rs). Either way PeerParty waits for the game
//! and returns its exit code, so Steam sees the game running for as long as it runs.
//!
//! As a Steam launch option: `"…\peerparty.exe" %command%`.

#![windows_subsystem = "windows"]

// The Windows exe injects 32-bit games from its own 64-bit process (wow64.rs).
#[cfg(all(windows, not(target_arch = "x86_64")))]
compile_error!("peerparty.exe is x64 only; it injects 32-bit games itself");
#[cfg(not(any(windows, unix)))]
compile_error!("peerparty builds for Windows and for Linux (and other Unix systems)");

pub use peerparty_launcher_sys::anticheat;
mod backend;
mod cli;
pub use peerparty_launcher_sys::diagnostics;
pub use peerparty_launcher_sys::firewall;
pub use peerparty_launcher_sys::gameroot;
mod hooks;
pub(crate) use peerparty_launcher_host as host;
pub use peerparty_launcher_rt::i18n;
pub use peerparty_launcher_rt::t;
mod icon_art;
mod launch;
mod log_upload;
mod platform;
pub use peerparty_launcher_rt::portable;
pub use peerparty_launcher_scan::saves;
pub use peerparty_launcher_scan::steamid;
pub use peerparty_launcher_steamos as steamos;
pub use peerparty_launcher_sys::qr;
pub use peerparty_launcher_sys::release;
mod ui;
mod update;

use std::env;
use std::ffi::OsString;
use std::process::ExitCode;

pub use backend::signal_invite;
pub use launch::crt_quote;

fn main() -> ExitCode {
    backend::only_system_dlls();
    // Before any thread: a `peerparty-data` folder beside the exe is PeerParty's folder.
    portable::init();
    steamos::set_current_build_id(update::current_version_tag());
    host::register_embedded_app::<ui::App>();
    #[cfg(unix)]
    {
        backend::linux::display::init_x11_threads();
        peerparty_launcher_rt::shell_state::register_gamescope_steam_overlay_hook(
            host::x11::gamescope_steam_overlay_active,
        );
    }
    launch::install_crash_handlers();
    // No arguments: the window. `--updated`: the window, started by the update that
    // put this exe in place (update.rs); `--moved`: by the window that moved
    // PeerParty's files (portable.rs).
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    #[cfg(unix)]
    if args.is_empty() {
        if let Some(exec) = backend::linux::handoff::consume_pending_handoff_exec() {
            if let Some(pid_file) = &exec.pid_file {
                let _ = std::fs::write(pid_file, format!("{}\n", std::process::id()));
            }
            // Single-threaded at process entry: mark couch mode for the Steam-launched session
            // and keep Steam's implicit Vulkan overlay layer out of PeerParty's own
            // multi-monitor Wayland compositor instances.
            unsafe {
                env::set_var(peerparty_protocol::env::COUCH, "1");
                env::set_var("DISABLE_VK_LAYER_VALVE_steam_overlay_1", "1");
            }
            launch::shell_note(&format!(
                "handoff: Steam rungameid launched PeerParty (pid={}, args={})",
                std::process::id(),
                exec.args.len()
            ));
            backend::attach_console();
            return cli::execute(exec.args.into_iter().map(OsString::from).collect());
        }
        if backend::linux::handoff::appliance_handoff_active() {
            launch::shell_note(
                "handoff: ignoring late no-arg launch while appliance handoff is active",
            );
            return ExitCode::SUCCESS;
        }
    }
    let restarted = |flag: &str| args.len() == 1 && args[0] == flag;
    if args.is_empty() || restarted("--updated") || restarted("--moved") {
        update::clean_up();
        hooks::clean_up();
        return match ui::run(!args.is_empty(), restarted("--moved")) {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::from(1),
        };
    }
    backend::attach_console();
    cli::execute(args)
}
