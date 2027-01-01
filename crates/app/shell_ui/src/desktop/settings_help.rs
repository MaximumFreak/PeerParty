//! Help (log upload + QR code), overlay settings, reset-to-recommended helpers,
//! and unit tests for [`super::settings`].

use eframe::egui::{self, RichText};

use super::{App, first_focus};
use crate::backend::LogUploadStatus as Status;
use peerparty_rt::store::{Hotkeys, Prefs};
use peerparty_rt::t;
use peerparty_ui_kit::icons::Icon;
use peerparty_ui_kit::theme::{self, TEXT, TEXT2, TEXT3};
use peerparty_ui_kit::widgets::{self, Kind};

#[derive(Default)]
struct HelpActions {
    start_upload: bool,
    cancel_upload: bool,
    sign_out: bool,
    open_logs: bool,
    open_url: Option<String>,
    copy_text: Option<(String, &'static str)>,
}

fn help_idle_or_failed(
    ui: &mut egui::Ui,
    why: Option<&str>,
    log_count: usize,
    signed_in: bool,
    in_gamescope: bool,
    focus_first: &mut bool,
    actions: &mut HelpActions,
) {
    if let Some(why) = why {
        widgets::note(ui, Icon::Warning, theme::WARN, why);
        ui.add_space(6.0);
    }
    ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(egui::vec2(12.0, 16.0), egui::Sense::hover());
        peerparty_ui_kit::fx::dot(
            ui.painter(),
            r.center(),
            3.6,
            if log_count > 0 { theme::GOOD } else { TEXT3 },
        );
        let summary = if log_count > 0 {
            t!("help.upload_ready", n = log_count)
        } else {
            t!("help.upload_none").to_string()
        };
        ui.add(
            egui::Label::new(RichText::new(summary).color(if log_count > 0 {
                TEXT
            } else {
                TEXT2
            }))
            .wrap(),
        );
    });
    ui.add_space(8.0);
    ui.horizontal_wrapped(|ui| {
        let r = ui
            .add_enabled_ui(log_count > 0, |ui| {
                widgets::button(
                    ui,
                    Some(Icon::Link),
                    t!("help.upload_button"),
                    Kind::Primary,
                )
            })
            .inner;
        if log_count > 0 {
            first_focus(&r, focus_first);
        }
        if r.clicked() {
            actions.start_upload = true;
        }
        if !in_gamescope {
            let open_r = widgets::button(
                ui,
                Some(Icon::Folder),
                t!("settings.logs_open"),
                Kind::Secondary,
            );
            if log_count == 0 {
                first_focus(&open_r, focus_first);
            }
            if open_r.clicked() {
                actions.open_logs = true;
            }
        }
        if signed_in {
            let out_r = widgets::button(
                ui,
                Some(Icon::Leave),
                t!("help.upload_sign_out"),
                Kind::Ghost,
            );
            if log_count == 0 && in_gamescope {
                first_focus(&out_r, focus_first);
            }
            if out_r.clicked() {
                actions.sign_out = true;
            }
        }
    });
}

fn help_awaiting_auth(
    ui: &mut egui::Ui,
    user_code: &str,
    verification_uri: &str,
    focus_first: &mut bool,
    actions: &mut HelpActions,
) {
    ui.add(egui::Label::new(RichText::new(t!("help.upload_scan_auth")).color(TEXT)).wrap());
    ui.add_space(8.0);
    ui.horizontal_wrapped(|ui| {
        crate::companion_card::paint_qr_code(ui, verification_uri, 164.0);
        ui.add_space(12.0);
        ui.vertical(|ui| {
            egui::Frame::new()
                .fill(theme::FIELD)
                .stroke(egui::Stroke::new(1.0, theme::line()))
                .corner_radius(egui::CornerRadius::same(8))
                .inner_margin(egui::Margin::symmetric(14, 10))
                .show(ui, |ui| {
                    ui.label(
                        RichText::new(user_code)
                            .font(egui::FontId::monospace(24.0))
                            .strong()
                            .color(TEXT),
                    );
                });
            ui.add_space(6.0);
            ui.label(RichText::new(verification_uri).size(12.0).color(TEXT2));
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                widgets::spinner(ui, 14.0, theme::ACCENT_HI);
                ui.add(
                    egui::Label::new(RichText::new(t!("help.upload_waiting")).color(TEXT2)).wrap(),
                );
            });
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                let r = widgets::button(
                    ui,
                    Some(Icon::Open),
                    t!("help.upload_open_github"),
                    Kind::Primary,
                );
                first_focus(&r, focus_first);
                if r.clicked() {
                    actions.copy_text =
                        Some((user_code.to_string(), t!("help.upload_code_copied")));
                    actions.open_url = Some(verification_uri.to_string());
                }
                if widgets::button(
                    ui,
                    Some(Icon::Copy),
                    t!("help.upload_copy_code"),
                    Kind::Secondary,
                )
                .clicked()
                {
                    actions.copy_text =
                        Some((user_code.to_string(), t!("help.upload_code_copied")));
                }
                if widgets::button(ui, Some(Icon::Close), t!("common.cancel"), Kind::Ghost)
                    .clicked()
                {
                    actions.cancel_upload = true;
                }
            });
        });
    });
}

fn help_done(
    ui: &mut egui::Ui,
    gist_url: &str,
    issue_url: &str,
    file_count: usize,
    signed_in: bool,
    focus_first: &mut bool,
    actions: &mut HelpActions,
) {
    ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(egui::vec2(12.0, 16.0), egui::Sense::hover());
        peerparty_ui_kit::fx::dot(ui.painter(), r.center(), 3.6, theme::GOOD);
        ui.add(
            egui::Label::new(RichText::new(t!("help.upload_done", n = file_count)).color(TEXT))
                .wrap(),
        );
    });
    ui.add_space(6.0);
    ui.add(
        egui::Label::new(
            RichText::new(t!("help.upload_scan_issue"))
                .size(12.5)
                .color(TEXT2),
        )
        .wrap(),
    );
    ui.add_space(8.0);
    ui.horizontal_wrapped(|ui| {
        crate::companion_card::paint_qr_code(ui, issue_url, 184.0);
        ui.add_space(12.0);
        ui.vertical(|ui| {
            ui.add(egui::Label::new(RichText::new(gist_url).size(12.0).color(TEXT3)).wrap());
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                let r = widgets::button(
                    ui,
                    Some(Icon::Open),
                    t!("help.upload_open_issue"),
                    Kind::Primary,
                );
                first_focus(&r, focus_first);
                if r.clicked() {
                    actions.open_url = Some(issue_url.to_string());
                }
                if widgets::button(
                    ui,
                    Some(Icon::Link),
                    t!("help.upload_open_gist"),
                    Kind::Secondary,
                )
                .clicked()
                {
                    actions.open_url = Some(gist_url.to_string());
                }
                if widgets::button(
                    ui,
                    Some(Icon::Copy),
                    t!("help.upload_copy_link"),
                    Kind::Secondary,
                )
                .clicked()
                {
                    actions.copy_text = Some((gist_url.to_string(), t!("help.upload_link_copied")));
                }
                if widgets::button(
                    ui,
                    Some(Icon::Refresh),
                    t!("help.upload_again"),
                    Kind::Ghost,
                )
                .clicked()
                {
                    actions.start_upload = true;
                }
                if signed_in
                    && widgets::button(
                        ui,
                        Some(Icon::Leave),
                        t!("help.upload_sign_out"),
                        Kind::Ghost,
                    )
                    .clicked()
                {
                    actions.sign_out = true;
                }
            });
        });
    });
}

impl App {
    pub(super) fn help_settings(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let status = self.backend.log_upload_status();
        let status_tag: u8 = match &status {
            None | Some(Status::Idle) => 0,
            Some(Status::RequestingCode) => 1,
            Some(Status::AwaitingAuth { .. }) => 2,
            Some(Status::Uploading { .. }) => 3,
            Some(Status::Done { .. }) => 4,
            Some(Status::Failed(_)) => 5,
        };
        let tag_id = egui::Id::unique("help_upload_status_tag");
        let prev_tag: Option<u8> = ctx.data(|d| d.get_temp(tag_id));
        if prev_tag.is_some_and(|p| p != status_tag) {
            self.nav.focus_first = true;
        }
        ctx.data_mut(|d| d.insert_temp(tag_id, status_tag));

        let mut actions = HelpActions::default();
        let signed_in = self.backend.log_upload_has_saved_token();

        widgets::card(ui, |ui| {
            ui.set_width(ui.available_width());
            widgets::card_title(
                ui,
                Icon::Help,
                theme::ACCENT,
                t!("help.upload_title"),
                t!("help.upload_sub"),
            );
            ui.add(
                egui::Label::new(
                    RichText::new(t!("help.upload_privacy"))
                        .size(12.0)
                        .color(TEXT3),
                )
                .wrap(),
            );
            ui.add_space(8.0);

            match &status {
                None | Some(Status::Idle | Status::Failed(_)) => {
                    let why = match &status {
                        Some(Status::Failed(w)) => Some(w.as_str()),
                        _ => None,
                    };
                    help_idle_or_failed(
                        ui,
                        why,
                        self.backend.log_upload_recent_count(),
                        signed_in,
                        self.backend.linux_in_gamescope(),
                        &mut self.nav.focus_first,
                        &mut actions,
                    );
                }
                Some(Status::RequestingCode) => {
                    ui.horizontal(|ui| {
                        widgets::spinner(ui, 14.0, theme::ACCENT_HI);
                        ui.add(
                            egui::Label::new(
                                RichText::new(t!("help.upload_connecting")).color(TEXT2),
                            )
                            .wrap(),
                        );
                    });
                    ui.add_space(8.0);
                    let r = widgets::button(
                        ui,
                        Some(Icon::Close),
                        t!("common.cancel"),
                        Kind::Secondary,
                    );
                    first_focus(&r, &mut self.nav.focus_first);
                    if r.clicked() {
                        actions.cancel_upload = true;
                    }
                }
                Some(Status::AwaitingAuth {
                    user_code,
                    verification_uri,
                }) => {
                    help_awaiting_auth(
                        ui,
                        user_code,
                        verification_uri,
                        &mut self.nav.focus_first,
                        &mut actions,
                    );
                }
                Some(Status::Uploading { file_count }) => {
                    ui.horizontal(|ui| {
                        widgets::spinner(ui, 14.0, theme::ACCENT_HI);
                        ui.add(
                            egui::Label::new(
                                RichText::new(t!("help.upload_sending", n = file_count))
                                    .color(TEXT2),
                            )
                            .wrap(),
                        );
                    });
                }
                Some(Status::Done {
                    gist_url,
                    issue_url,
                    file_count,
                }) => {
                    help_done(
                        ui,
                        gist_url,
                        issue_url,
                        *file_count,
                        signed_in,
                        &mut self.nav.focus_first,
                        &mut actions,
                    );
                }
            }
        });

        if actions.start_upload {
            let c = ctx.clone();
            self.backend
                .start_log_upload(Box::new(move || c.request_repaint()));
        }
        if actions.cancel_upload {
            self.backend.cancel_log_upload();
        }
        if actions.sign_out {
            self.backend.sign_out_log_upload();
            self.nav.focus_first = true;
            self.say(t!("help.upload_signed_out"), true);
        }
        if actions.open_logs {
            let dir = self.backend.logs_dir();
            let _ = std::fs::create_dir_all(&dir);
            self.backend.reveal(&dir);
        }
        if let Some(url) = actions.open_url {
            self.backend.open_url(&url);
        }
        if let Some((text, msg)) = actions.copy_text {
            ctx.copy_text(text);
            self.say(msg, true);
        }
    }
}

/// Everything about the overlay: whether it shows, its notifications, what opens it
/// (the controller chord recorded here), and how it looks. A game running picks changes
/// up as they're saved.
pub(super) fn overlay(
    ui: &mut egui::Ui,
    p: &mut Prefs,
    focus: &mut bool,
    recording: &mut Option<(std::time::Instant, u32, std::time::Instant)>,
) -> bool {
    let mut dirty = false;
    widgets::card(ui, |ui| {
        ui.set_width(ui.available_width());
        // Off, invites from the network and the room are accepted by the hook (nothing in
        // the game could answer them): said where it's turned off.
        let sub = if p.overlay {
            t!("settings.overlay_on_sub")
        } else {
            t!("settings.overlay_off_sub")
        };
        widgets::setting(ui, t!("settings.overlay_on"), sub, |ui| {
            let r = widgets::switch(ui, &mut p.overlay);
            first_focus(&r, focus);
            dirty |= r.changed();
        });
        widgets::divider(ui);
        widgets::setting(ui, t!("settings.toasts"), t!("settings.toasts_sub"), |ui| {
            dirty |= widgets::switch(ui, &mut p.ui.toasts).changed();
        });
    });
    ui.add_space(12.0);
    ui.add_enabled_ui(p.overlay, |ui| {
        widgets::card(ui, |ui| {
            ui.set_width(ui.available_width());
            widgets::card_title(
                ui,
                Icon::Keyboard,
                theme::ACCENT,
                t!("settings.open_with"),
                t!("settings.open_with_sub"),
            );
            let hk: &mut Hotkeys = &mut p.hotkeys;
            let keys = [
                &mut hk.shift_tab,
                &mut hk.shift_f3,
                &mut hk.shift_f1,
                &mut hk.shift_f2,
            ];
            for (k, (label, sub_key)) in keys
                .into_iter()
                .zip(peerparty_ui_kit::shared::HOTKEY_LABELS)
            {
                widgets::setting(
                    ui,
                    label,
                    peerparty_rt::i18n::tr_key(sub_key).unwrap_or(""),
                    |ui| {
                        dirty |= widgets::switch(ui, k).changed();
                    },
                );
                widgets::divider(ui);
            }
            widgets::setting(
                ui,
                t!("settings.key_guide"),
                t!("settings.key_guide_sub"),
                |ui| {
                    dirty |= widgets::switch(ui, &mut hk.guide).changed();
                },
            );
            widgets::divider(ui);
            let c = hk.chord;
            let chord_text = match *recording {
                Some((_, held, _)) if held != 0 => {
                    t!(
                        "hint.chord_held",
                        buttons = peerparty_input::pad::names(held)
                    )
                }
                Some(_) => t!("toast.hold_chord").to_string(),
                None if c.count_ones() >= 2 => {
                    t!(
                        "settings.chord_set",
                        buttons = peerparty_input::pad::names(c)
                    )
                }
                None if peerparty_rt::shell_state::is_couch_session() => {
                    t!(
                        "settings.chord_set",
                        buttons = peerparty_input::pad::names(
                            peerparty_input::pad::BACK | peerparty_input::pad::START,
                        )
                    )
                }
                None => t!("settings.chord_none").to_string(),
            };
            widgets::setting(ui, t!("settings.chord"), &chord_text, |ui| {
                if recording.is_some() {
                    if widgets::button(ui, None, t!("common.cancel"), Kind::Secondary).clicked() {
                        *recording = None;
                    }
                    return;
                }
                if c.count_ones() >= 2
                    && widgets::button(ui, None, t!("common.clear"), Kind::Ghost).clicked()
                {
                    hk.chord = 0;
                    dirty = true;
                }
                if widgets::button(
                    ui,
                    Some(Icon::Gamepad),
                    t!("settings.chord_record"),
                    Kind::Secondary,
                )
                .clicked()
                {
                    let now = std::time::Instant::now();
                    *recording = Some((now, 0, now));
                }
            });
        });
        ui.add_space(12.0);
        widgets::card(ui, |ui| {
            ui.set_width(ui.available_width());
            widgets::card_title(ui, Icon::Brush, theme::VIOLET, t!("settings.look"), "");
            widgets::setting(ui, t!("settings.size"), "", |ui| {
                const OVERLAY_SCALE_LABELS: [&str; 7] =
                    ["75%", "88%", "100%", "112%", "125%", "138%", "150%"];
                let sizes = peerparty_ui_kit::shared::OVERLAY_SCALES;
                let mut i = sizes
                    .iter()
                    .position(|s| (s - p.overlay_scale).abs() < 0.01)
                    .unwrap_or(2);
                if widgets::stepper(ui, "size", &OVERLAY_SCALE_LABELS, &mut i, 160.0).changed()
                    && let Some(&sz) = sizes.get(i)
                {
                    p.overlay_scale = sz;
                    dirty = true;
                }
            });
            widgets::divider(ui);
            widgets::setting(ui, t!("settings.glyphs"), t!("settings.glyphs_sub"), |ui| {
                let values = peerparty_ui_kit::shared::GLYPH_VALUES;
                let labels: [&'static str; 4] = [
                    peerparty_ui_kit::shared::glyph_label("auto"),
                    peerparty_ui_kit::shared::glyph_label("xbox"),
                    peerparty_ui_kit::shared::glyph_label("playstation"),
                    peerparty_ui_kit::shared::glyph_label("nintendo"),
                ];
                let mut i = values.iter().position(|v| *v == p.glyphs).unwrap_or(0);
                if widgets::stepper(ui, "glyphs", &labels, &mut i, 220.0).changed()
                    && let Some(&val) = values.get(i)
                {
                    p.glyphs = val.to_string();
                    dirty = true;
                }
            });
            widgets::divider(ui);
            widgets::setting(ui, t!("settings.draw"), t!("settings.draw_sub"), |ui| {
                let values = ["auto", "window", "ingame"];
                let labels = vec![
                    t!("settings.draw_auto").to_string(),
                    t!("settings.draw_window").to_string(),
                    t!("settings.draw_ingame").to_string(),
                ];
                let mut i = values.iter().position(|v| *v == p.draw).unwrap_or(0);
                if widgets::stepper(ui, "draw", &labels, &mut i, 240.0).changed()
                    && let Some(&val) = values.get(i)
                {
                    p.draw = val.to_string();
                    dirty = true;
                }
            });
        });
    });
    dirty
}

macro_rules! for_resettable_fields {
    ($cb:ident, $($arg:expr),+ $(,)?) => {
        $cb!(
            $($arg,)+
            modes => clone,
            hotkeys => clone,
            overlay => copy,
            overlay_scale => copy,
            glyphs => clone,
            draw => clone,
            steam_saves => copy,
            ui.toasts => copy,
            ui.effects => copy,
            ui.haptics => copy,
            perf_hud => clone,
            ui.perf_hud_graph => copy,
        )
    };
}

/// Anything "Reset to recommended" would change.
pub(super) fn differs_from_recommended(p: &Prefs) -> bool {
    macro_rules! any_ne {
        ($a:expr, $b:expr, $($($f:ident).+ => $k:ident,)+) => {
            false $(|| $a.$($f).+ != $b.$($f).+)+
        };
    }
    let d = Prefs::default();
    for_resettable_fields!(any_ne, p, d)
}

/// The recommended answer to everything but who you are and who can join you.
pub(super) fn reset_to_recommended(p: &mut Prefs) {
    take_resettable(p, &Prefs::default());
}

/// Puts back what "Reset to recommended" changed, from the settings before it.
pub(super) fn undo_reset(p: &mut Prefs, before: &Prefs) {
    take_resettable(p, before);
}

/// Copies the settings "Reset to recommended" covers from `from` into `p`.
/// Effects are applied by the buttons that change them.
fn take_resettable(p: &mut Prefs, from: &Prefs) {
    macro_rules! assign {
        ($dst:expr, $src:expr, $f:ident => clone) => {
            $dst.$f = $src.$f.clone();
        };
        ($dst:expr, $src:expr, $f:ident => copy) => {
            $dst.$f = $src.$f;
        };
        ($dst:expr, $src:expr, $($f:ident).+ => copy) => {
            $dst.$($f).+ = $src.$($f).+;
        };
    }
    macro_rules! copy_all {
        ($dst:expr, $src:expr, $($($f:ident).+ => $k:ident,)+) => {
            $(assign!($dst, $src, $($f).+ => $k);)+
        };
    }
    for_resettable_fields!(copy_all, p, from);
}

/// A service's name as the list shows it.
pub fn sdk_name(sdk: &str, label: &'static str) -> &'static str {
    match sdk {
        "steam" => t!("sdk.steam_lobbies"),
        "steamid" => t!("sdk.steam_id"),
        _ => label,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use peerparty_rt::game_state::{layer_name, layer_off_effect, layers};
    use peerparty_rt::store::sdk_modes;

    /// Reset leaves who you are and who can join alone.
    #[test]
    fn reset_keeps_identity_and_play_together() {
        let mut p = Prefs {
            name: "Kim".into(),
            room: "PP1-x".into(),
            public: true,
            auto_accept: true,
            voice: false,
            overlay_scale: 1.5,
            ..Prefs::default()
        };
        p.modes.insert("eos".into(), "official".into());
        assert!(differs_from_recommended(&p));
        reset_to_recommended(&mut p);
        assert!(!differs_from_recommended(&p));
        assert_eq!(
            (
                p.name.as_str(),
                p.room.as_str(),
                p.public,
                p.auto_accept,
                p.voice
            ),
            ("Kim", "PP1-x", true, true, false)
        );
        assert!(p.modes.is_empty() && p.overlay_scale == 1.0);
    }

    /// The game page lists the catalog's layers in its order, each with its name and
    /// what turning it off costs; the services' modes include every one the hook reads.
    #[test]
    fn layers_and_modes_come_from_the_catalog() {
        let en = peerparty_rt::i18n::parse(peerparty_rt::i18n::text(0));
        let ids: Vec<&str> = layers().iter().map(|(id, _)| *id).collect();
        assert_eq!(
            ids,
            [
                "steam",
                "eos",
                "party",
                "pfmp",
                "playfab",
                "galaxy",
                "photon",
                "ugs",
                "rallyhere",
                "vivox",
                "xboxlive",
                "xgameui",
                "invite",
                "padblock",
                "present",
                "ipfwd",
                "vlan",
                "swap",
                "dns"
            ]
        );
        for id in ids {
            let (name, effect) = (format!("layer.{id}"), format!("off.{id}"));
            assert!(
                en.contains_key(name.as_str()) && en.contains_key(effect.as_str()),
                "{id} has its texts in en.txt"
            );
            // In the language in use (other tests may change it meanwhile).
            assert_eq!(
                Some(layer_name(id).as_str()),
                peerparty_rt::i18n::tr_key(&name)
            );
            assert_eq!(layer_off_effect(id), peerparty_rt::i18n::tr_key(&effect));
        }
        // A layer only `PEERPARTY_SKIP` reaches is named as written.
        assert_eq!(layer_name("calls"), "calls");
        assert_eq!(layer_off_effect("calls"), None);
        let modes: Vec<(&str, &str)> = sdk_modes().map(|(id, _, default)| (id, default)).collect();
        assert_eq!(
            modes,
            [
                ("photon", "lan"),
                ("eos", "lan"),
                ("ugs", "lan"),
                ("playfab", "lan"),
                ("rallyhere", "lan"),
                ("nakama", "lan"),
                ("accelbyte", "lan"),
                ("pros", "lan"),
                ("coherence", "lan"),
                ("lootlocker", "lan"),
                ("beamable", "lan"),
                ("normcore", "lan"),
                ("colyseus", "lan"),
                ("pragma", "lan"),
                ("braincloud", "lan"),
                ("hydra", "lan"),
                ("bethesda", "lan"),
                ("demonware", "lan"),
                ("shift", "lan"),
                ("blaze", "lan"),
                ("ubisoft", "lan"),
                ("gamespy", "lan"),
                ("steam", "lan"),
                ("galaxy", "lan"),
                ("discord", "lan"),
                ("steamid", "auto")
            ]
        );
        assert_eq!(sdk_name("demonware", "Demonware"), "Demonware");
        assert_eq!(
            Prefs::default().mode(&Default::default(), "steamid"),
            "auto"
        );
    }

    /// Undo puts back exactly what Reset changed, the overlay's buttons too.
    #[test]
    fn reset_can_be_undone() {
        let mut p = Prefs {
            overlay_scale: 1.5,
            ui: peerparty_rt::store::UiPrefs {
                haptics: false,
                ..Default::default()
            },
            ..Prefs::default()
        };
        p.hotkeys.shift_f3 = !p.hotkeys.shift_f3;
        p.modes.insert("eos".into(), "official".into());
        let before = p.clone();
        reset_to_recommended(&mut p);
        assert!(p != before);
        assert!(p.ui.haptics, "reset should restore haptics to default true");
        undo_reset(&mut p, &before);
        assert!(p == before, "undo didn't put everything back");
    }
}
