//! Linux's side (SteamOS and other Linux systems): the games are Windows programs under
//! Proton or Wine, which run PeerParty's Windows hook DLL as they would on Windows. This
//! side is the native program around them:
//!
//! - launch.rs: `peerparty %command%` in a game's Steam launch options. PeerParty runs
//!   Steam's command for the game with its settings in the environment, the overlay's
//!   connection on loopback TCP (`PEERPARTY_IPC`), and waits for it.
//! - control.rs: a socket per running game, for `peerparty --invite` and the window's
//!   Close all.
//! - overlay.rs: the overlay's frame, in a file under `$XDG_RUNTIME_DIR/peerparty` that
//!   this process `mmap`s and the hook maps through Wine (works inside Gamescope).
//! - pads.rs: controllers from evdev (`/dev/input/event*`), into `host::pad`'s buttons.
//! - scan.rs: the game libraries: Steam (its libraries and SD cards), Heroic, Lutris.
//! - http.rs: the update check, through curl.
//!
//! The parsers here (VDF, manifests, input events, paths) are plain functions with tests
//! that run on any system; what opens devices, sockets or memory is Unix-only.

// The parsers are built on Windows too, for their tests; the rest of this module is
// Linux's alone and unused there.
#![cfg_attr(not(unix), allow(dead_code, unused_imports))]

pub use peerparty_launcher_sys::linux_audio_map as audio_map;
#[cfg(unix)]
pub use peerparty_launcher_sys::linux_console as console;
#[cfg(unix)]
pub use peerparty_launcher_sys::linux_control as control;
pub use peerparty_launcher_rt::linux_display as display;
pub use peerparty_launcher_steamos::handoff;
#[cfg(unix)]
pub use peerparty_launcher_sys::linux_http as http;
pub mod launch;
pub use peerparty_launcher_input::linux_pads as pads;
pub use peerparty_launcher_sys::linux_proton as proton;
pub use peerparty_launcher_scan::linux_scan as scan;
pub use peerparty_launcher_sys::linux_vk_layer as vk_layer;

pub use peerparty_launcher_rt::os::linux::{
    processes, runtime_dir, shared_frame_dir, xdg_dir,
};
