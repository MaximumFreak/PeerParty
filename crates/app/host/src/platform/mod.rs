//! OS-specific host backend boundary for `launcher/src/host`.
//!
//! Isolates Windows and Unix/Linux platform behavior (IPC pipe transport, shared-memory
//! allocation, cursor/DPI/handoff hooks, input capture, PipeWire audio routing, and
//! compositor toast/HUD/overlay presentation) so session orchestration modules remain
//! platform-neutral.

#[cfg(windows)]
mod win;
#[cfg(windows)]
pub(crate) use win::*;

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub(crate) use unix::*;
