//! Background system checks (Windows Firewall, Steam app IDs, updates, SteamOS install).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::Instant;

use eframe::egui;

use crate::backend::{AppBackend, BackendError, SteamIdLook, SteamosInstallReport};
use peerparty_sys::firewall;

/// Async Steam app-ID check state so scanning never blocks the UI thread.
pub(crate) enum SteamIdState {
    Checking(Receiver<(SteamIdLook, bool)>),
    Ready {
        look: SteamIdLook,
        missing: bool,
        at: Instant,
        recheck: Option<Receiver<bool>>,
    },
}

/// Background system checks: Windows Firewall, Steam app ids, invites, and update notices.
/// The `update_*` fields are orthogonal UI/prompt latches rather than a single state machine
/// (update lifecycle state lives in `updater::Updater`).
pub(crate) struct SystemChecks {
    /// Reads Windows Firewall's rules for the warnings.
    pub(crate) firewall: firewall::Checker,
    /// "Also on public networks" for the firewall fix.
    pub(crate) fw_public: bool,
    /// A firewall fix under way: what to say when it's done, and whether it worked.
    pub(crate) fixing: Option<Receiver<(String, bool)>>,
    /// The "Invite players at home" button's answer, while it is awaited.
    pub(crate) inviting: Option<Receiver<bool>>,
    /// Per program: async Steam app-id check state (steamid.rs).
    pub(crate) steam_ids: HashMap<PathBuf, SteamIdState>,
    /// The real window, not a test's or a preview's: it may ask GitHub for updates.
    pub(crate) live: bool,
    /// Whether the startup update check has already run during this launch.
    pub(crate) startup_update_checked: bool,
    /// The newer version already announced.
    pub(crate) update_told: Option<String>,
    /// The newer version whose startup update modal was dismissed for this session.
    pub(crate) update_modal_dismissed: Option<String>,
    /// Whether the update modal has already claimed initial focus on open.
    pub(crate) update_modal_focused: bool,
    /// Install and restart automatically as soon as the in-flight download verifies.
    pub(crate) update_auto_install: bool,
    /// Tracks whether an async update check/download was running on the previous embedded step
    /// so the completion frame always triggers a redraw.
    pub(crate) update_was_busy: bool,
}

impl SystemChecks {
    pub(crate) fn new(live: bool) -> SystemChecks {
        SystemChecks {
            firewall: firewall::Checker::default(),
            fw_public: false,
            fixing: None,
            inviting: None,
            steam_ids: HashMap::new(),
            live,
            startup_update_checked: false,
            update_told: None,
            update_modal_dismissed: None,
            update_modal_focused: false,
            update_auto_install: false,
            update_was_busy: false,
        }
    }
}

/// Lifecycle of SteamOS Gaming Mode self-installation.
pub(crate) enum SteamOsInstall {
    Unregistered,
    /// Hidden for the current session ("Not now").
    Deferred,
    /// Background installation worker is running; `was_registered` preserves prior state on error.
    Installing {
        rx: Receiver<Result<SteamosInstallReport, BackendError>>,
        was_registered: bool,
    },
    /// Already registered in Steam's `shortcuts.vdf`.
    Registered,
}

impl SteamOsInstall {
    pub(crate) fn is_registered(&self) -> bool {
        matches!(
            self,
            SteamOsInstall::Registered
                | SteamOsInstall::Installing {
                    was_registered: true,
                    ..
                }
        )
    }

    pub(crate) fn is_installing(&self) -> bool {
        matches!(self, SteamOsInstall::Installing { .. })
    }

    pub(crate) fn is_deferred(&self) -> bool {
        matches!(self, SteamOsInstall::Deferred)
    }
}

/// SteamOS / Linux Gaming Mode self-installation state in the launcher UI.
pub(crate) struct SteamOsState {
    /// True when running on SteamOS (or enabled in UI preview/unit tests).
    pub(crate) on_steamos: bool,
    /// Self-installation lifecycle (`Unregistered`, `Deferred`, `Installing`, `Registered`).
    pub(crate) install: SteamOsInstall,
    /// Background startup sync worker that refreshes an outdated `~/.local/share/peerparty`
    /// copy when a newer AppImage/binary is launched from outside the install directory.
    pub(crate) syncing: Option<Receiver<Option<Result<String, BackendError>>>>,
    /// Whether the Steam Gaming Mode card appears in Settings > General (Linux/SteamOS).
    pub(crate) show_settings_card: bool,
}

impl SteamOsState {
    pub(crate) fn detect(live: bool, ctx: &egui::Context, backend: &Arc<dyn AppBackend>) -> Self {
        if !live {
            return SteamOsState {
                on_steamos: false,
                install: SteamOsInstall::Unregistered,
                syncing: None,
                show_settings_card: false,
            };
        }
        let on_steamos = backend.steamos_is_steamos();
        let registered = if cfg!(unix) {
            backend.steamos_is_registered()
        } else {
            false
        };
        let syncing = if cfg!(unix) {
            let (tx, rx) = channel();
            let ctx = ctx.clone();
            let backend = Arc::clone(backend);
            std::thread::spawn(move || {
                let res = backend.steamos_sync_if_needed();
                let _ = tx.send(res);
                ctx.request_repaint();
            });
            Some(rx)
        } else {
            None
        };
        SteamOsState {
            on_steamos,
            install: if registered {
                SteamOsInstall::Registered
            } else {
                SteamOsInstall::Unregistered
            },
            syncing,
            show_settings_card: cfg!(unix),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steamos_install_predicates_cover_all_states() {
        assert!(!SteamOsInstall::Unregistered.is_registered());
        assert!(!SteamOsInstall::Unregistered.is_installing());
        assert!(!SteamOsInstall::Unregistered.is_deferred());

        assert!(!SteamOsInstall::Deferred.is_registered());
        assert!(!SteamOsInstall::Deferred.is_installing());
        assert!(SteamOsInstall::Deferred.is_deferred());

        assert!(SteamOsInstall::Registered.is_registered());
        assert!(!SteamOsInstall::Registered.is_installing());
        assert!(!SteamOsInstall::Registered.is_deferred());

        let (_tx1, rx1) = channel();
        let fresh = SteamOsInstall::Installing {
            rx: rx1,
            was_registered: false,
        };
        assert!(!fresh.is_registered());
        assert!(fresh.is_installing());
        assert!(!fresh.is_deferred());

        let (_tx2, rx2) = channel();
        let reinstall = SteamOsInstall::Installing {
            rx: rx2,
            was_registered: true,
        };
        assert!(reinstall.is_registered());
        assert!(reinstall.is_installing());
        assert!(!reinstall.is_deferred());
    }

    #[test]
    fn system_checks_non_live_defaults() {
        let checks = SystemChecks::new(false);
        assert!(!checks.live);
        assert!(!checks.fw_public);
        assert!(!checks.startup_update_checked);
        assert!(checks.fixing.is_none());
        assert!(checks.inviting.is_none());
        assert!(checks.steam_ids.is_empty());
    }
}
