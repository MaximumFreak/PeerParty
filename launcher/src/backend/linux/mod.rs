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
#![cfg_attr(not(unix), allow(dead_code))]

pub mod audio_map;
#[cfg(unix)]
pub mod console;
#[cfg(unix)]
pub mod control;
pub use peerparty_launcher_rt::linux_display as display;
pub mod handoff;
#[cfg(unix)]
pub mod http;
pub mod launch;
#[cfg(unix)]
pub use peerparty_launcher_rt::mmap as overlay;
pub use peerparty_launcher_input::linux_pads as pads;
pub mod proton;
pub mod scan;
pub mod vk_layer;

pub use peerparty_launcher_rt::os::linux::{
    home, processes, runtime_dir, shared_frame_dir, xdg_dir,
};
