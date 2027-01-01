//! Following a launcher into the game it starts. Microsoft Store (GDK) games start
//! `GameLaunchHelper.exe`, which starts the real game; PeerParty is injected into the
//! helper (`crates/app/app/src/backend/windows/packaged.rs`) and, from there, into each process the helper
//! creates: `CreateProcessInternalW` (what CreateProcessW, -A and -AsUser all reach) gets
//! CREATE_SUSPENDED added, the hook DLL is queued to load on the child's main thread (an
//! early-bird APC, as the launcher does), and the child resumes unless the caller asked
//! for it suspended.
//!
//! On in packaged processes (the helper and what it starts), following only programs
//! inside the game's own package: the helper also starts Microsoft's GamingServicesUI
//! for sign-in, which is left alone. In a game started from a folder, the launcher names
//! the game's install folder (`PEERPARTY_GAME_ROOT`, `crates/app/sys/src/gameroot.rs`), and a
//! program started from inside it is followed, as long as the process starting it hasn't
//! become the game itself (loaded a game SDK): a starter (Unreal's `<Game>.exe`
//! bootstrap, a Unity or .NET launcher, any `Launcher.exe` beside the game) passes the
//! hook on, a game starting a helper of its own doesn't. Before a game SDK loads, a
//! program unpacked into the user's temp folder (self-extracting wrappers such as
//! IExpress, 7-Zip/WinRAR SFX, or single-file bundles) is also followed. Never followed:
//! anything else outside that folder, crash reporters, Epic's helper, anti-cheat starters
//! (the game refuses anti-cheat anyway) and installers of redistributables (`never_followed`).
//! Without a folder from the launcher, Unreal's layout still marks its starter (`unreal_root`).
//! With `PEERPARTY_FOLLOW=1` (any game) every child is followed. In the helper the hook
//! does nothing else: no pipe to the launcher, no LAN.
//!
//! The pipe to the launcher (the overlay) goes to the process that turns out to be the
//! game. A followed child doesn't connect at once: the parent makes an event named for
//! the child's pid (`Local\peerparty-follow-<pid>`), and the child signals it once it
//! loads a game SDK, shows a window of a game's size, or its parent has gone. Then the
//! parent lets the launcher go (ipc.rs `hand_over`) and the child connects. A starter
//! that starts nothing that turns into the game keeps the pipe.

mod console;
mod env;
mod filter;
mod handover;
mod hook;
mod inject;
mod path;
#[cfg(test)]
mod share_tests;
mod state;
#[cfg(test)]
mod tests;
mod types;

pub(crate) use console::note_own_console;
pub(crate) use handover::claim_later;
pub(crate) use hook::attach_kernelbase;
pub(crate) use state::{enabled, is_helper, sdk_loaded, sdk_seen, starter_pending, was_followed};
