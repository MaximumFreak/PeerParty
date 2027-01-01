//! Linux's side (SteamOS and other Linux systems): the games are Windows programs under
//! Proton or Wine, which run PeerParty's Windows hook DLL as they would on Windows. This
//! module holds the launcher-side `handoff` and `launch` submodules and re-exports the
//! shared Linux helpers from sibling crates:
//!
//! - `handoff`: hands off a Steam launch from the native launcher into the session host.
//! - `launch`: `peerparty %command%` resolution, environment translation, single-game and
//!   split-screen session spawning, and process-group teardown.
//! - Re-exports from `peerparty_rt` (`display`, `processes`, `runtime_dir`,
//!   `shared_frame_dir`, `xdg_dir`), `peerparty_scan` (`scan`), and `peerparty_sys`
//!   (`audio_map`, `console`, `control`, `http`, `proton`, `vk_layer`).

// The parsers are built on Windows too, for their tests; the rest of this module is
// Linux's alone and unused there.
#![cfg_attr(
    not(unix),
    expect(dead_code, unused_imports, reason = "used only on Unix targets")
)]

pub use peerparty_rt::linux_display as display;
pub mod handoff;
pub use peerparty_sys::linux_audio_map as audio_map;
#[cfg(unix)]
pub use peerparty_sys::linux_console as console;
#[cfg(unix)]
pub use peerparty_sys::linux_control as control;
#[cfg(unix)]
pub use peerparty_sys::linux_http as http;
pub mod launch;
pub use peerparty_scan::linux_scan as scan;
pub use peerparty_sys::linux_proton as proton;
pub use peerparty_sys::linux_vk_layer as vk_layer;

pub use peerparty_rt::os::linux::{processes, runtime_dir, shared_frame_dir, xdg_dir};
