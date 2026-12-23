//! Steam app ID check, who-can-join card, network switch, and official server card
//! for the game details panel.

use std::sync::Arc;
use std::time::Duration;

use eframe::egui::{self, Color32, Rect, Sense, vec2};

use super::widgets::join_row;
use crate::backend::{GameEntry as Game, GameSource as Source, SteamIdLook};
use crate::desktop::{Action, App, SteamIdState, View, together};
use peerparty_rt::store::{self, GameOptions};
use peerparty_rt::t;
use peerparty_ui_kit::icons::Icon;
use peerparty_ui_kit::theme::{self, ACCENT, ACCENT_HI, TEXT, TEXT2, TEXT3};
use peerparty_ui_kit::widgets::{self, Kind};

impl App {
    /// The program, when this is a Steam game (a `steam_api` in its folder) whose app id
    /// can't be found (steamid.rs), so Steam won't know which game it is. Not for Epic's
    /// or GOG's copies, which can carry an unused `steam_api` from the Steam version.
    /// Runs off the UI thread so large game folders never stall opening the panel; the id
    /// is rechecked every few seconds while the panel shows, so adding a steam_appid.txt
    /// clears the note.
    pub(super) fn steam_id_missing(&mut self, g: &Game, key: &str) -> Option<std::path::PathBuf> {
        if matches!(g.source, Source::Xbox | Source::Epic | Source::Gog) {
            return None;
        }
        let exe = self
            .settings
            .options(key)
            .exe
            .unwrap_or_else(|| g.exe.clone());
        let now = std::time::Instant::now();
        let fresh = |at: std::time::Instant| at.elapsed() < Duration::from_secs(5);
        if !self.checks.steam_ids.contains_key(&exe) {
            let (tx, rx) = std::sync::mpsc::channel();
            let exe_bg = exe.clone();
            let dir_bg = g.dir.clone();
            let ctx = self.ctx.clone();
            let backend = Arc::clone(&self.backend);
            std::thread::spawn(move || {
                let res = backend.steam_id_check(&exe_bg, &dir_bg);
                let _ = tx.send(res);
                ctx.request_repaint();
            });
            self.checks
                .steam_ids
                .insert(exe, SteamIdState::Checking(rx));
            return None;
        }
        let mut transition = None;
        let result = match self.checks.steam_ids.get_mut(&exe) {
            Some(SteamIdState::Checking(rx)) => match rx.try_recv() {
                Ok((look, missing)) => {
                    transition = Some((look, missing));
                    missing.then_some(exe.clone())
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
                Err(_) => {
                    transition = Some((SteamIdLook::default(), false));
                    None
                }
            },
            Some(SteamIdState::Ready {
                look,
                missing,
                at,
                recheck,
            }) => {
                if let Some(rx) = recheck {
                    match rx.try_recv() {
                        Ok(m) => {
                            *missing = m;
                            *at = now;
                            *recheck = None;
                        }
                        Err(std::sync::mpsc::TryRecvError::Empty) => {}
                        Err(_) => {
                            *at = now;
                            *recheck = None;
                        }
                    }
                }
                if look.uses_steam && !fresh(*at) && recheck.is_none() {
                    let (tx, rx) = std::sync::mpsc::channel();
                    let look_bg = look.clone();
                    let exe_bg = exe.clone();
                    let ctx = self.ctx.clone();
                    let backend = Arc::clone(&self.backend);
                    std::thread::spawn(move || {
                        let _ = tx.send(backend.steam_id_missing(&look_bg, &exe_bg));
                        ctx.request_repaint();
                    });
                    *recheck = Some(rx);
                }
                (*missing).then_some(exe.clone())
            }
            None => None,
        };
        if let Some((look, missing)) = transition {
            self.checks.steam_ids.insert(
                exe,
                SteamIdState::Ready {
                    look,
                    missing,
                    at: now,
                    recheck: None,
                },
            );
        }
        result
    }

    /// Who can play with you in this game: people on this network (unless the firewall
    /// keeps them out, fixed here), friends with your room code, anyone online. `compact`:
    /// one line saying so, when nothing needs fixing.
    pub(super) fn who_can_join(
        &mut self,
        ui: &mut egui::Ui,
        key: &str,
        compact: bool,
        actions: &mut Vec<Action>,
    ) {
        let fw = self.firewall_for(key);
        let prefs = self.settings.prefs.clone();
        // Not "Windows will ask the first time": that's every game not yet played, and
        // players on one PC don't go through the firewall.
        let trouble = fw.as_ref().is_some_and(|(v, _)| v.blocked());
        if compact && !trouble {
            if who_can_join_compact(ui, &prefs, &*self.backend) {
                self.open_view(View::Players, false);
            }
            return;
        }
        let mut open_together = false;
        widgets::card(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                egui::RichText::new(t!("join.title"))
                    .font(theme::strong(15.0))
                    .color(TEXT),
            );
            ui.add_space(2.0);
            let (home_color, home_status) = match &fw {
                Some((v, _)) if v.blocked() => (theme::WARN, t!("join.blocked").to_string()),
                Some((v, _)) if !v.allowed => (theme::WARN, t!("join.not_allowed_yet").to_string()),
                _ => (theme::GOOD, t!("join.always_on").to_string()),
            };
            join_row(ui, Icon::Home, t!("join.home"), &home_status, home_color);
            if let Some((v, exe)) = &fw
                && (v.blocked() || !v.allowed)
            {
                let text = v.warning().or_else(|| v.note()).unwrap_or_default();
                ui.add(egui::Label::new(egui::RichText::new(text).size(12.0).color(TEXT2)).wrap());
                ui.horizontal_wrapped(|ui| {
                    let label = if v.blocked() {
                        t!("common.fix")
                    } else {
                        t!("join.allow_now")
                    };
                    if ui
                        .add_enabled(self.checks.fixing.is_none(), |ui: &mut egui::Ui| {
                            widgets::button(ui, Some(Icon::Shield), label, Kind::Secondary)
                        })
                        .on_hover_text(t!("join.fix_tip"))
                        .clicked()
                    {
                        actions.push(Action::FixFirewall(exe.clone(), self.checks.fw_public));
                    }
                    widgets::switch(ui, &mut self.checks.fw_public)
                        .on_hover_text(t!("join.public_too_tip"));
                    ui.label(
                        egui::RichText::new(t!("join.public_too"))
                            .size(12.5)
                            .color(TEXT2),
                    );
                });
                if v.public && !self.checks.fw_public {
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(t!("join.public_network"))
                                .size(12.0)
                                .color(TEXT3),
                        )
                        .wrap(),
                    );
                }
            }
            let paused = !prefs.internet;
            let room = self.backend.parse_room_code(prefs.room.trim());
            let (room_text, room_color) = match &room {
                Some(_) if paused => (t!("join.paused").to_string(), TEXT3),
                Some(c) => (t!("join.room", room = c.fingerprint), theme::GOOD),
                None => (t!("join.no_room").to_string(), TEXT3),
            };
            join_row(ui, Icon::People, t!("join.friends"), &room_text, room_color);
            let (pub_text, pub_color) = match (prefs.public, paused) {
                (true, true) => (t!("join.paused"), TEXT3),
                (true, false) => (t!("common.on"), theme::GOOD),
                _ => (t!("common.off"), TEXT3),
            };
            join_row(ui, Icon::Globe, t!("join.anyone"), pub_text, pub_color);
            ui.add_space(4.0);
            if widgets::button(ui, Some(Icon::ChevronRight), t!("join.change"), Kind::Ghost)
                .clicked()
            {
                open_together = true;
            }
        });
        if open_together {
            self.open_view(View::Players, false);
        }
    }
}

fn who_can_join_compact(
    ui: &mut egui::Ui,
    prefs: &store::Prefs,
    backend: &dyn crate::backend::AppBackend,
) -> bool {
    let mut open_together = false;
    widgets::card(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(28.0, 28.0), Sense::hover());
            let p = ui.painter();
            p.rect_filled(r, 8.0, theme::GOOD.gamma_multiply(0.14));
            let hi = Rect::from_min_size(
                r.min + vec2(7.0, 1.0),
                vec2((r.width() - 14.0).max(0.0), 1.0),
            );
            p.rect_filled(hi, 0.5, Color32::from_white_alpha(24));
            p.rect_stroke(
                r,
                8.0,
                egui::Stroke::new(1.0, theme::GOOD.gamma_multiply(0.28)),
                egui::StrokeKind::Inside,
            );
            Icon::People.paint(
                p,
                r.center(),
                14.0,
                theme::mix(theme::GOOD, Color32::WHITE, 0.25),
            );
            ui.vertical(|ui| {
                ui.set_width((ui.available_width() - 44.0).max(60.0));
                ui.add_space(-1.0);
                ui.label(egui::RichText::new(t!("join.title")).size(13.5).color(TEXT));
                ui.add_space(-7.0);
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(together::summary(prefs, backend))
                            .size(12.0)
                            .color(TEXT2),
                    )
                    .truncate(),
                );
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if widgets::icon_button(ui, Icon::ChevronRight, t!("join.change")).clicked() {
                    open_together = true;
                }
            });
        });
    });
    open_together
}

/// The game page's network switch, where the source label was: PeerParty Network (the
/// default) or Official Servers, the game's own online services with PeerParty's
/// networking off. A line under it says what the choice means.
pub(super) fn network_switch(ui: &mut egui::Ui, o: &mut GameOptions) -> egui::Id {
    let options = [
        (
            false,
            Icon::People,
            t!("game.net_peerparty"),
            t!("game.net_peerparty_sub"),
        ),
        (
            true,
            Icon::Globe,
            t!("game.net_official"),
            t!("game.net_official_sub"),
        ),
    ];
    let focus_id = ui
        .make_persistent_id("game-network")
        .with(usize::from(o.official_servers));
    widgets::segmented_wide(ui, "game-network", &mut o.official_servers, &options);
    ui.add_space(5.0);
    let sub = if o.official_servers {
        t!("game.net_official_sub")
    } else {
        t!("game.net_peerparty_sub")
    };
    ui.vertical_centered(|ui| {
        ui.add(egui::Label::new(egui::RichText::new(sub).size(12.0).color(TEXT3)).wrap());
    });
    focus_id
}

/// In place of who can join, with Official Servers: online play is the game's own.
pub(super) fn official_card(ui: &mut egui::Ui) {
    widgets::card(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(28.0, 28.0), Sense::hover());
            let p = ui.painter();
            p.rect_filled(r, 8.0, ACCENT.gamma_multiply(0.16));
            let hi = Rect::from_min_size(
                r.min + vec2(7.0, 1.0),
                vec2((r.width() - 14.0).max(0.0), 1.0),
            );
            p.rect_filled(hi, 0.5, Color32::from_white_alpha(28));
            p.rect_stroke(
                r,
                8.0,
                egui::Stroke::new(1.0, ACCENT.gamma_multiply(0.32)),
                egui::StrokeKind::Inside,
            );
            Icon::Globe.paint(p, r.center(), 14.0, ACCENT_HI);
            ui.vertical(|ui| {
                ui.add_space(-1.0);
                ui.label(
                    egui::RichText::new(t!("game.net_official"))
                        .size(13.5)
                        .color(TEXT),
                );
                ui.add_space(-7.0);
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(t!("game.net_official_note"))
                            .size(12.0)
                            .color(TEXT2),
                    )
                    .wrap(),
                );
            });
        });
    });
}
