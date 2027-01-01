//! SteamOS registration, Gamescope focus/OSK, DRM display enumeration,
//! and Plasma desktop handoff helpers for [`super::AppBackendImpl`].

use peerparty_shell_ui::backend::{BackendError, LinuxHandoffRequest, SteamosInstallReport};

pub(super) fn steamos_is_steamos() -> bool {
    #[cfg(unix)]
    {
        peerparty_steamos::is_steamos()
    }
    #[cfg(not(unix))]
    {
        false
    }
}

pub(super) fn steamos_is_registered() -> bool {
    #[cfg(unix)]
    {
        peerparty_steamos::is_registered()
    }
    #[cfg(not(unix))]
    {
        false
    }
}

pub(super) fn steamos_build_id() -> String {
    #[cfg(unix)]
    {
        peerparty_steamos::current_build_id()
    }
    #[cfg(not(unix))]
    {
        String::new()
    }
}

pub(super) fn steamos_prompt_should_show(
    on_steamos: bool,
    registered: bool,
    dismissed: bool,
    dismissed_ver: Option<&str>,
) -> bool {
    #[cfg(unix)]
    {
        let is_dismissed = peerparty_steamos::is_prompt_dismissed(
            dismissed,
            dismissed_ver,
            &peerparty_steamos::current_build_id(),
        );
        peerparty_steamos::prompt_decision(on_steamos, registered, is_dismissed)
            == peerparty_steamos::PromptDecision::Show
    }
    #[cfg(not(unix))]
    {
        let _ = (on_steamos, registered, dismissed, dismissed_ver);
        false
    }
}

pub(super) fn steamos_install_self() -> Result<SteamosInstallReport, BackendError> {
    #[cfg(unix)]
    {
        peerparty_steamos::install_self()
            .map(|r| SteamosInstallReport {
                registered: true,
                profiles_updated: r.profiles_updated,
                summary: r.install_dir.display().to_string(),
            })
            .map_err(|e| BackendError::Steamos(e.to_string()))
    }
    #[cfg(not(unix))]
    {
        Err(BackendError::Steamos(
            "SteamOS integration is only available on Linux.".into(),
        ))
    }
}

pub(super) fn steamos_sync_if_needed() -> Option<Result<String, BackendError>> {
    #[cfg(unix)]
    {
        peerparty_steamos::sync_installed_self_if_needed()
            .map(|r| r.map_err(|e| BackendError::Steamos(e.to_string())))
    }
    #[cfg(not(unix))]
    {
        None
    }
}

pub(super) fn steamos_should_open_osk(typing: bool, pad_mode: bool) -> bool {
    peerparty_rt::steamos::should_open_steam_keyboard(
        pad_mode,
        linux_in_gamescope(),
        steamos_is_steamos(),
        typing,
    )
}

pub(super) fn linux_in_gamescope() -> bool {
    #[cfg(unix)]
    {
        crate::backend::linux::display::in_gamescope()
    }
    #[cfg(not(unix))]
    {
        false
    }
}

pub(super) fn linux_suspend_secs() -> u64 {
    #[cfg(unix)]
    {
        peerparty_input::linux_pads::suspend_secs()
    }
    #[cfg(not(unix))]
    {
        0
    }
}

pub(super) fn linux_connected_drm_count() -> usize {
    #[cfg(unix)]
    {
        crate::backend::linux::display::connected_drm_count()
    }
    #[cfg(not(unix))]
    {
        1
    }
}

pub(super) fn linux_connected_drm_displays() -> Vec<peerparty_rt::display::MonitorInfo> {
    #[cfg(unix)]
    {
        let drm = crate::backend::linux::display::connected_drm_displays();
        let mut x = 0i32;
        drm.into_iter()
            .enumerate()
            .map(|(i, d)| {
                let label = d.display_label();
                let b = peerparty_host::MonitorBounds {
                    x,
                    y: 0,
                    width: d.width,
                    height: d.height,
                    dpi: 96,
                };
                x = x.saturating_add(i32::try_from(d.width).unwrap_or(i32::MAX));
                peerparty_host::MonitorInfo {
                    bounds: b,
                    name: label,
                    refresh_hz: d.refresh_hz,
                    primary: i == 0,
                }
            })
            .collect()
    }
    #[cfg(not(unix))]
    {
        Vec::new()
    }
}

pub(super) fn linux_can_handoff_to_plasma() -> bool {
    #[cfg(unix)]
    {
        crate::backend::linux::handoff::can_handoff_to_plasma()
    }
    #[cfg(not(unix))]
    {
        false
    }
}

pub(super) fn linux_check_and_run_handoff(
    req: LinuxHandoffRequest<'_>,
) -> Result<bool, BackendError> {
    let LinuxHandoffRequest {
        game_name,
        source,
        official_servers,
        exe,
        args,
        split_layout,
        split_custom_layout,
        split_monitor,
        split_companion,
        players,
    } = req;
    #[cfg(unix)]
    {
        let in_gs = crate::backend::linux::display::in_gamescope();
        let can_ho = crate::backend::linux::handoff::can_handoff_to_plasma();
        let drm_n = if in_gs && can_ho {
            crate::backend::linux::display::connected_drm_count()
        } else {
            0
        };
        if crate::backend::linux::handoff::companion_suppresses_handoff(
            split_companion,
            split_layout,
            split_custom_layout,
            split_monitor,
            players,
            drm_n,
        ) {
            return Ok(false);
        }
        let multi_mon = crate::backend::linux::handoff::layout_targets_multiple_monitors(
            split_layout,
            split_custom_layout,
            split_monitor,
            players,
            drm_n,
        );
        if !crate::backend::linux::handoff::needs_gamescope_handoff(
            in_gs, can_ho, players, multi_mon, drm_n,
        ) {
            return Ok(false);
        }
        let matched_steam = crate::backend::linux::scan::steam_dir()
            .map(|root| crate::backend::linux::proton::steam_libraries(&root))
            .is_some_and(|libs| {
                crate::backend::linux::proton::match_steam_app(exe, &libs).is_some()
            });
        let requires_steam = crate::backend::linux::handoff::game_requires_steam_client(
            source == peerparty_shell_ui::backend::GameSource::Steam,
            matched_steam,
            official_servers,
            args,
        );
        crate::launch::shell_note(&format!(
            "handoff: classified {:?} -> requires_steam_client={requires_steam} (source={:?}, matched_steam={matched_steam}, official={})",
            game_name, source, official_servers
        ));
        crate::backend::linux::handoff::initiate_handoff(game_name, args.to_vec(), requires_steam)
            .map_err(|e| BackendError::Handoff(e.to_string()))?;
        Ok(true)
    }
    #[cfg(not(unix))]
    {
        let _ = (
            game_name,
            source,
            official_servers,
            exe,
            args,
            split_layout,
            split_custom_layout,
            split_monitor,
            split_companion,
            players,
        );
        Ok(false)
    }
}

pub(super) fn set_gamescope_app_focus(focused: bool) {
    #[cfg(unix)]
    peerparty_display::x11::set_gamescope_app_focus(focused);
    #[cfg(not(unix))]
    let _ = focused;
}
