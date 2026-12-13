use std::time::{Duration, Instant};

use peerparty_protocol::ipc::HostMsg;

use super::*;

mod input;
mod lifecycle;
mod render;
mod toasts;
#[cfg(any(unix, test))]
pub(crate) mod unix_toast_hud;

#[cfg(test)]
mod tests;

#[cfg(unix)]
pub(crate) use unix_toast_hud::UnixToastHudRenderer;

impl SessionHost {
    /// Where copy `i`'s overlay opens by itself (`Overlay::landing`), with its session's
    /// players known first.
    pub(super) fn landing(&mut self, i: usize) -> Page {
        let seats = self.seats(i);
        self.overlay.panes[i].overlay.seats = seats;
        self.overlay.panes[i].overlay.landing()
    }

    /// Settings changed in the launcher window while the game runs (ui.json, looked at
    /// about once a second): the overlay showing, its size and button pictures, what
    /// opens it, notifications and accepting invites apply at once. Only what changed in
    /// the file is taken, so a `--set` or environment answer for this run stays until
    /// that very setting is changed.
    pub(super) fn reload_prefs(&mut self) {
        if self.prefs.file_checked.elapsed() < Duration::from_secs(1) {
            return;
        }
        self.prefs.file_checked = Instant::now();
        let m = peerparty_launcher_rt::store::Settings::modified();
        if m.is_none() || m == self.prefs.file_seen {
            return;
        }
        let loaded = peerparty_launcher_rt::store::Settings::load();
        if loaded.unread {
            return;
        }
        self.prefs.file_seen = m;
        let now = loaded.prefs.effective_for(&loaded.options(&self.prefs.key));
        let was = std::mem::replace(&mut self.prefs.file_prefs, now.clone());
        let mut p = self.prefs.clone();
        let mut what = Vec::new();
        macro_rules! take {
            ($($f:ident),*) => {$(
                if now.$f != was.$f && p.$f != now.$f {
                    p.$f = now.$f.clone();
                    what.push(stringify!($f));
                }
            )*};
        }
        take!(
            overlay,
            overlay_scale,
            glyphs,
            hotkeys,
            toasts,
            auto_accept,
            perf_hud,
            perf_hud_graph
        );
        if what.is_empty() {
            return;
        }
        self.cur().send(&HostMsg::Note {
            text: format!(
                "overlay: settings changed in the PeerParty window, applied now: {}",
                what.join(", ")
            ),
        });
        let accept = p.auto_accept != self.prefs.auto_accept;
        self.prefs.set(p);
        if accept {
            for k in 0..self.instances.len() {
                self.send_settings(k);
            }
        }
        // The footers name the hotkeys; the size and pictures show at once.
        self.shell.ui.sync_prefs(&self.prefs);
        self.refresh_hints();
        self.redraw_all();
    }

    pub(super) fn save_prefs(&mut self) {
        self.prefs.save();
        self.shell.ui.sync_prefs(&self.prefs);
    }

    /// The overlay's settings the hook in copy `i` acts on.
    pub(super) fn send_settings(&self, i: usize) {
        let inst = &self.instances[i];
        inst.send(&HostMsg::Set {
            key: "auto_accept".into(),
            value: if self.prefs.auto_accept {
                "auto"
            } else {
                "ask"
            }
            .into(),
        });
    }

    /// Checks Windows Firewall for the game now and then (only while PeerParty's engine
    /// runs in it), and picks up a fix's result.
    pub(super) fn firewall_tick(&mut self) {
        let f = *self.focus;
        match self.firewall.watcher.tick(
            self.overlay.panes[f]
                .overlay
                .state
                .lan_unreachable
                .is_some(),
        ) {
            Some(FirewallEvent::Fixed { message, ok }) => {
                if self.shell.ui.is_visible() {
                    let col = if ok {
                        peerparty_launcher_ui_kit::theme::GOOD
                    } else {
                        peerparty_launcher_ui_kit::theme::WARN
                    };
                    self.shell.ui.show_toast(message.clone(), col);
                }
                let p = &mut self.overlay.panes[f];
                if p.visible {
                    p.overlay.notice = Some((message, Instant::now() + Duration::from_secs(10)));
                } else {
                    p.overlay.toast(
                        if ok {
                            peerparty_launcher_rt::t!("toast.firewall_fixed")
                        } else {
                            peerparty_launcher_rt::t!("toast.firewall")
                        },
                        message,
                    );
                }
                p.render.dirty = true;
            }
            Some(FirewallEvent::Checked {
                verdict,
                newly_blocked,
            }) => {
                let fw = firewall_row(&verdict);
                if newly_blocked && !self.overlay.panes[f].visible {
                    let hint = self.open_hint();
                    let title = fw.as_ref().map(|f| f.title.clone()).unwrap_or_default();
                    self.overlay.panes[f].overlay.toast(
                        title,
                        peerparty_launcher_rt::t!("toast.firewall_blocks", keys = hint),
                    );
                }
                self.firewall.status.set(fw.clone());
                for p in &mut self.overlay.panes {
                    if p.overlay.firewall != fw {
                        p.overlay.firewall = fw.clone();
                        p.render.dirty = true;
                    }
                }
            }
            None => {}
        }
    }

    /// Whether to draw inside copy `i`'s frames (`draws_inside`).
    pub(super) fn use_ingame_for(&self, i: usize) -> bool {
        let c = &self.instances[i];
        draws_inside(
            desktop::DRAWS_OVER_GAMES,
            c.prefer_ingame,
            &self.prefs.draw,
            c.ingame,
            desktop::exclusive_fullscreen,
        )
    }

    /// Whether copy `i`'s Compact Overlay composites directly onto its compositor window
    /// rather than depending on in-game frame injection (true on Unix/SteamOS when the
    /// pane's monitor is not owned by `ShellUi`, false on Windows).
    pub(crate) fn uses_compositor_overlay(&self, i: usize) -> bool {
        platform::uses_compositor_overlay(self.compositor.as_ref(), self.shell.monitor, i)
    }

    /// Whether to draw inside the focused copy's frames (`draws_inside`).
    #[cfg_attr(not(all(windows, test)), allow(dead_code))]
    pub(super) fn use_ingame(&self) -> bool {
        self.use_ingame_for(*self.focus)
    }
}
