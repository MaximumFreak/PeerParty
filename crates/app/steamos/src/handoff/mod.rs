//! SteamOS Gaming Mode -> Multi-Display Express Launch handoff.
//!
//! In SteamOS Gaming Mode, Gamescope holds exclusive DRM Master and exposes a single
//! virtual XWayland output even when 2+ displays are physically connected. Rather than
//! forcing players to exit PeerParty, manually switch to Desktop Mode, configure KDE
//! Display Settings with a trackpad, relaunch, and manually return afterward, this module
//! performs an atomic, passwordless, zero-root session handoff on stock SteamOS:
//!
//! 1. Writes a crash-safe, short-TTL one-shot ticket (`multidisplay-handoff.json`) in
//!    PeerParty's user data directory (`~/.local/share/peerparty`).
//! 2. Installs a hidden user-space autostart entry (`~/.config/autostart/peerparty-handoff.desktop`)
//!    running `peerparty --resume-handoff`.
//! 3. Invokes `steamos-session-select plasma` (one-shot by design on SteamOS: even a hard
//!    power-off boots back into Gaming Mode).
//! 4. On Plasma startup, `--resume-handoff` immediately deletes the autostart entry and
//!    consumes the ticket (preventing any boot loop), calls `kscreen-doctor` to enable and
//!    extend every connected physical connector in DRM order, launches the split-screen
//!    session in couch mode (`PEERPARTY_COUCH=1`), and calls `steamos-session-select gamescope`
//!    when the session finishes.
//!
//! All ticket serialization, TTL validation, `kscreen-doctor` command building, autostart
//! entry generation, and launch-trigger predicates compile and run unit tests on both
//! Windows and Linux.

#![cfg_attr(not(unix), expect(dead_code, reason = "used only on Unix targets"))]

mod error;
#[cfg(unix)]
mod initiate;
mod kscreen;
mod resume;
mod steam;
mod systemd;
#[cfg(test)]
mod tests;
mod ticket;

pub use error::HandoffError;
#[cfg(unix)]
pub use initiate::initiate_handoff;
#[cfg(test)]
pub use kscreen::{KscreenModeOverride, is_safe_connector_name};
pub use kscreen::{build_kscreen_doctor_args_with_modes, select_preferred_60hz_modes};
#[cfg(unix)]
pub use resume::run_resume_handoff_with;
#[cfg(test)]
use resume::{
    DuplicateSentinelState, wait_for_handoff_sentinel_state, write_running_sentinel_atomic,
};
#[cfg(test)]
use steam::*;
pub use systemd::{
    appliance_dropin_content, appliance_service_content, remove_appliance_service,
    remove_legacy_kscreen_osd_mask, session_switch_commands, systemd_exec_start,
};
pub use systemd::{
    can_handoff_to_plasma, cleanup_appliance_runtime, handoff_exec_path, install_appliance_runtime,
};
pub(crate) use ticket::desktop_exec_arg;
pub use ticket::{
    APPLIANCE_DROPIN_NAME, APPLIANCE_SENTINEL_FILENAME, APPLIANCE_SERVICE_NAME,
    APPLIANCE_SUPPRESSED_UNITS, APPLIANCE_TARGET_WANTS, CURTAIN_DISMISS_FILENAME, ConnectorTarget,
    HANDOFF_EXEC_FILENAME, HandoffExec, HandoffTicket, STEAM_AUTOSTART_UNIT,
    STEAM_SESSION_PID_FILENAME, autostart_desktop_content, autostart_path,
    companion_suppresses_handoff, consume_handoff_files, game_requires_steam_client,
    layout_targets_multiple_monitors, needs_gamescope_handoff, parse_running_sentinel_pid,
    signal_curtain_dismiss, ticket_path, write_handoff_exec, write_handoff_files,
};
#[cfg(test)]
pub use ticket::{
    AUTOSTART_FILENAME, DEFAULT_TTL_SECS, TICKET_FILENAME, TICKET_VERSION, consume_handoff_exec,
};
#[cfg(unix)]
pub use ticket::{appliance_handoff_active, consume_pending_handoff_exec, runtime_dir};
