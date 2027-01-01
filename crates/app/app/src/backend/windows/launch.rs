//! Starting a game with the hook on Windows, and waiting for it.
//!
//! Starts the game suspended, arranges for `LoadLibraryW(<hook dll>)` to run once the
//! loader has mapped the game's static imports and before the game's entry point, and
//! resumes it. Then it waits for the game and returns its exit code, so Steam sees the
//! game running for as long as it runs.
//!
//! - x64 games: an APC queued on the suspended main thread ("early bird").
//! - x86 games (WOW64): an early-bird APC can run before the 32-bit kernel32 is
//!   loaded, so instead the main thread starts on a `jmp $` of the launcher's own (its
//!   start address changed, the game's image untouched). Once it spins there, every
//!   static import is loaded; the 32-bit `LoadLibraryW` is looked up in the game's own
//!   kernel32 and run on the parked main thread via a W^X trampoline stub (wow64.rs).
//!   Then the main thread jumps on to the entry point.

#[cfg(test)]
use std::env;
#[cfg(test)]
use std::fs;
#[cfg(test)]
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::time::{Duration, Instant};

#[cfg(test)]
use peerparty_protocol::env as penv;
#[cfg(test)]
use peerparty_protocol::session::{InstanceId, InstanceSpec};
#[cfg(test)]
use windows_sys::Win32::Foundation::CloseHandle;
#[cfg(test)]
use windows_sys::Win32::System::Threading::{INFINITE, WaitForSingleObject};

#[cfg(test)]
use crate::launch::{self, ChildEnv, Exited, SplitScreen};

mod env_spec;
mod inject;
mod session;
mod solo;
mod spawn;

#[cfg(test)]
pub(crate) use env_spec::copy_spec;
pub use env_spec::{attach, resolve};
#[cfg(test)]
use env_spec::{
    follow_all_env, is_fake_epic_launcher_stub, pane_env_defaults, resolve_player_name,
    resolve_player_slot, solo_inputs, unity_log_for,
};
#[cfg(test)]
pub use inject::loaded_event;
pub use inject::{inject_running_x64, inject_x64, write_remote};
#[cfg(test)]
use inject::{listen_for_close_named, pe_machine, seed_compositor_hwnd, working_dir};
pub use session::run_time;
#[cfg(test)]
use session::{is_unified_launch_canceled, remaining_wait_ms, session_exit};
pub use solo::start;
#[cfg(test)]
use spawn::compute_cpu_balance;
pub use spawn::start_session;

#[cfg(test)]
mod tests;
