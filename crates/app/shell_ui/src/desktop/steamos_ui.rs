//! SteamOS / Linux Gaming Mode self-installation prompt and background sync polling
//! for [`DesktopState`].

use std::sync::Arc;
use std::sync::mpsc::channel;

use super::*;
use peerparty_rt::t;

impl DesktopState {
    pub(super) fn show_steamos_prompt(&self) -> bool {
        if self.shell.embedded_live_session
            || self.modals.welcome.is_some()
            || self.steamos.install.is_deferred()
        {
            return false;
        }
        if self.steamos.install.is_installing() {
            return true;
        }
        self.backend.steamos_prompt_should_show(
            self.steamos.on_steamos,
            self.steamos.install.is_registered(),
            self.settings.steamos_prompt_dismissed,
            self.settings.steamos_prompt_dismissed_version.as_deref(),
        )
    }

    pub(super) fn start_steamos_install(&mut self) {
        if self.steamos.install.is_installing() {
            return;
        }
        let was_registered = self.steamos.install.is_registered();
        let (tx, rx) = channel();
        let ctx = self.ctx.clone();
        let backend = Arc::clone(&self.backend);
        self.steamos.install = SteamOsInstall::Installing { rx, was_registered };
        std::thread::spawn(move || {
            let res = backend.steamos_install_self();
            let _ = tx.send(res);
            ctx.request_repaint();
        });
    }

    pub(super) fn poll_steamos_install(&mut self) {
        if let Some(rx) = &self.steamos.syncing {
            match rx.try_recv() {
                Ok(Some(Ok(version))) => {
                    self.steamos.syncing = None;
                    self.say(t!("steamos.auto_updated", version = version), true);
                }
                Ok(Some(Err(err))) => {
                    self.steamos.syncing = None;
                    peerparty_rt::logging::shell_note(&format!("steamos auto-sync failed: {err}"));
                }
                Ok(None) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.steamos.syncing = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        let SteamOsInstall::Installing { rx, was_registered } = &self.steamos.install else {
            return;
        };
        let was_registered = *was_registered;
        match rx.try_recv() {
            Ok(Ok(report)) => {
                self.steamos.install = SteamOsInstall::Registered;
                if self.settings.steamos_prompt_dismissed
                    || self.settings.steamos_prompt_dismissed_version.is_some()
                {
                    self.settings.steamos_prompt_dismissed = false;
                    self.settings.steamos_prompt_dismissed_version = None;
                    self.save_settings();
                }
                if report.profiles_updated > 0 {
                    self.say(t!("steamos.installed_steam"), true);
                } else {
                    self.say(t!("steamos.installed_desktop"), true);
                }
            }
            Ok(Err(err)) => {
                self.steamos.install = if was_registered {
                    SteamOsInstall::Registered
                } else {
                    SteamOsInstall::Unregistered
                };
                self.say(t!("steamos.install_failed", error = err), false);
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.steamos.install = if was_registered {
                    SteamOsInstall::Registered
                } else {
                    SteamOsInstall::Unregistered
                };
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
        }
    }
}
