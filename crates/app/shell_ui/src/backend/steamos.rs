//! SteamOS Gaming Mode registration and Linux Gamescope/DRM/PipeWire integration.

use std::path::Path;

use super::error::BackendError;
use super::library::GameSource;

/// Result of registering PeerParty for SteamOS Gaming Mode.
#[derive(Clone, Debug)]
pub struct SteamosInstallReport {
    /// Whether PeerParty is now registered in Steam.
    pub registered: bool,
    /// Number of shortcut profiles updated.
    pub profiles_updated: usize,
    /// Human-readable summary message.
    pub summary: String,
}

/// Parameters for [`SteamosBackend::linux_check_and_run_handoff`].
#[derive(Clone, Copy)]
pub struct LinuxHandoffRequest<'a> {
    /// Display name of the game.
    pub game_name: &'a str,
    /// Library discovery source of the game.
    pub source: GameSource,
    /// Whether official-server mode was enabled.
    pub official_servers: bool,
    /// Path to the target executable.
    pub exe: &'a Path,
    /// Launch command-line arguments.
    pub args: &'a [String],
    /// Selected split-screen layout preset name.
    pub split_layout: &'a str,
    /// Custom split-screen layout definition.
    pub split_custom_layout: &'a str,
    /// Target monitor index for split-screen.
    pub split_monitor: u8,
    /// Whether companion mode is enabled.
    pub split_companion: bool,
    /// Number of split-screen players.
    pub players: u8,
}

/// Backend operations for SteamOS Gaming Mode and Linux desktop/display integration.
pub trait SteamosBackend: Send + Sync + 'static {
    /// Returns `true` when running on SteamOS.
    fn steamos_is_steamos(&self) -> bool {
        false
    }
    /// Returns `true` when PeerParty is registered in SteamOS Gaming Mode.
    fn steamos_is_registered(&self) -> bool {
        false
    }
    /// Returns the SteamOS build identifier.
    fn steamos_build_id(&self) -> String {
        format!("v{}", env!("CARGO_PKG_VERSION"))
    }
    /// Returns `true` if the SteamOS registration prompt should be displayed.
    fn steamos_prompt_should_show(
        &self,
        _on_steamos: bool,
        _registered: bool,
        _dismissed: bool,
        _dismissed_ver: Option<&str>,
    ) -> bool {
        false
    }
    /// Installs/registers PeerParty into SteamOS Gaming Mode.
    fn steamos_install_self(&self) -> Result<SteamosInstallReport, BackendError> {
        Err(BackendError::Unsupported(
            "steamos install unsupported".into(),
        ))
    }
    /// Synchronizes SteamOS registration if needed.
    fn steamos_sync_if_needed(&self) -> Option<Result<String, BackendError>> {
        None
    }
    /// Returns `true` when the SteamOS on-screen keyboard should open.
    fn steamos_should_open_osk(&self, _typing: bool, _pad_mode: bool) -> bool {
        false
    }

    /// Returns `true` when running inside Gamescope on Linux.
    fn linux_in_gamescope(&self) -> bool {
        false
    }
    /// Returns seconds elapsed since the last Linux system suspend/resume.
    fn linux_suspend_secs(&self) -> u64 {
        0
    }
    /// Returns the number of connected DRM displays on Linux.
    fn linux_connected_drm_count(&self) -> usize {
        1
    }
    /// Returns metadata for connected DRM displays on Linux.
    fn linux_connected_drm_displays(&self) -> Vec<peerparty_rt::display::MonitorInfo> {
        Vec::new()
    }
    /// Lists selectable PipeWire/PulseAudio output sinks `(id, label)`.
    fn linux_audio_sinks(&self) -> Vec<(String, String)> {
        Vec::new()
    }
    /// Returns `true` if this host can hand off a split-screen launch to Plasma.
    fn linux_can_handoff_to_plasma(&self) -> bool {
        false
    }
    /// Attempts to hand off a split-screen launch to a Plasma desktop session.
    fn linux_check_and_run_handoff(
        &self,
        _req: LinuxHandoffRequest<'_>,
    ) -> Result<bool, BackendError> {
        Ok(false)
    }
    /// Updates the Gamescope application focus hint.
    fn set_gamescope_app_focus(&self, _focused: bool) {}
}
