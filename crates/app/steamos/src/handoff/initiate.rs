//! Initiating a Gaming Mode -> multi-display Plasma handoff.

use std::fs;
use std::path::PathBuf;

use super::HandoffError;
use super::systemd::{
    can_handoff_to_plasma, cleanup_appliance_runtime, handoff_exec_path, handoff_log,
    install_appliance_runtime, reload_systemd_user, switch_session,
};
use super::ticket::{
    ConnectorTarget, HandoffTicket, autostart_path, now_unix_secs, runtime_dir, ticket_path,
    write_handoff_files,
};

/// Initiates a seamless Gaming Mode -> Plasma multi-display handoff: writes the one-shot
/// ticket + autostart hook + tmpfs Bare KWin Appliance drop-ins/unit, reloads `systemd --user`,
/// then switches to Desktop Mode (`steamosctl switch-to-desktop-mode`, falling back to
/// `steamos-session-select plasma`).
pub fn initiate_handoff(
    game_name: &str,
    args: Vec<String>,
    requires_steam_client: bool,
) -> Result<(), HandoffError> {
    if !can_handoff_to_plasma() {
        return Err(HandoffError::NoSessionSwitcher);
    }
    let drm = peerparty_rt::linux_display::connected_drm_displays();
    if drm.len() < 2 {
        return Err(HandoffError::NotEnoughDisplays(drm.len()));
    }
    let connectors: Vec<ConnectorTarget> = drm.iter().map(ConnectorTarget::from).collect();
    let appimage = std::env::var_os("APPIMAGE")
        .map(PathBuf::from)
        .filter(|p| p.is_file());
    let cur_exe = std::env::current_exe().ok();
    let exe = handoff_exec_path(appimage.as_deref(), cur_exe.as_deref())
        .ok_or(HandoffError::NoExecutablePath)?;
    let t_path = ticket_path();
    let a_path = autostart_path().ok_or(HandoffError::NoConfigDir)?;
    let ticket = HandoffTicket::new_with_steam(
        game_name.to_string(),
        args,
        connectors,
        now_unix_secs(),
        requires_steam_client,
    );
    write_handoff_files(&ticket, &t_path, &a_path, &exe)?;
    if requires_steam_client {
        // Ensure PeerParty's Non-Steam shortcut has AllowDesktopConfig=0 on disk BEFORE
        // Desktop Steam loads shortcuts.vdf so steam://rungameid/ engages Gamepad mode.
        let _ = crate::ensure_peerparty_gamepad_shortcut();
    }
    let rt_dir = runtime_dir();
    if let Some(rt) = rt_dir.as_deref() {
        match install_appliance_runtime(rt, &exe, &[]) {
            Ok(paths) => {
                // Remove the XDG autostart `.desktop` entry when `peerparty-handoff.service`
                // is installed so KDE autostart cannot spawn a duplicate `--resume-handoff`
                // process seconds later while the appliance session is already running.
                let _ = fs::remove_file(&a_path);
                let list: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
                handoff_log(&format!(
                    "handoff: installed Bare KWin Appliance tmpfs files (requires_steam={requires_steam_client}, count={}): {}",
                    list.len(),
                    list.join(", ")
                ));
            }
            Err(e) => {
                handoff_log(&format!(
                    "handoff: tmpfs appliance setup failed ({e}); continuing with XDG autostart fallback"
                ));
            }
        }
    } else {
        handoff_log("handoff: XDG_RUNTIME_DIR unavailable; continuing with XDG autostart fallback");
    }
    reload_systemd_user("initiate");

    handoff_log(&format!(
        "handoff: switching to multi-display session for {:?} across {} displays (requires_steam={requires_steam_client}, exe={})",
        ticket.game_name,
        ticket.connectors.len(),
        exe.display()
    ));
    if let Err(e) = switch_session(true) {
        let _ = fs::remove_file(&a_path);
        let _ = fs::remove_file(&t_path);
        if let Some(rt) = rt_dir.as_deref() {
            cleanup_appliance_runtime(rt, &[]);
        }
        reload_systemd_user("initiate-rollback");
        return Err(e);
    }
    Ok(())
}
