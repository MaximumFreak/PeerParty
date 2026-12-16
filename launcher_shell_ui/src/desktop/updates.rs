//! The update check in the window (crate::update): startup and daily checks, an in-app
//! update modal when a newer PeerParty is out, and the Updates card in Settings > About.

use eframe::egui::{self, Color32, RichText, pos2, vec2};

use super::{App, View, fx, settings};
use crate::backend::{UpdateChannel as Channel, UpdateStatus as Status};
use peerparty_launcher_rt::t;
use peerparty_launcher_ui_kit::icons::Icon;
use peerparty_launcher_ui_kit::theme::{self, ACCENT, ACCENT_HI, TEXT, TEXT2, TEXT3};
use peerparty_launcher_ui_kit::widgets::{self, Kind};

fn format_mb(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
}

fn draw_download_progress(ui: &mut egui::Ui, downloaded: u64, total: Option<u64>) {
    let frac = total
        .filter(|&t| t > 0)
        .map(|t| (downloaded as f32 / t as f32).clamp(0.0, 1.0));
    let label = match (total, frac) {
        (Some(t), Some(f)) => t!(
            "update.downloading_of",
            got = format_mb(downloaded),
            total = format_mb(t),
            pct = (f * 100.0).round() as u32
        ),
        _ => t!("update.downloading", got = format_mb(downloaded)),
    };
    ui.add(egui::Label::new(RichText::new(label).size(12.5).color(TEXT2)).wrap());
    ui.add_space(6.0);
    let w = ui.available_width().max(120.0);
    let (rect, _) = ui.allocate_exact_size(vec2(w, 8.0), egui::Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, 4.0, theme::CARD);
    p.rect_stroke(
        rect,
        4.0,
        egui::Stroke::new(1.0, theme::line()),
        egui::StrokeKind::Inside,
    );
    if let Some(f) = frac {
        let fill_w = (rect.width() * f)
            .max(if downloaded > 0 { 8.0 } else { 0.0 })
            .min(rect.width());
        if fill_w > 0.0 {
            let fill = egui::Rect::from_min_size(rect.min, vec2(fill_w, rect.height()));
            p.rect_filled(fill, 4.0, ACCENT_HI);
        }
    } else {
        let t = ui.input(|i| i.time) as f32;
        let seg_w = (rect.width() * 0.28).clamp(32.0, 96.0);
        let travel = (rect.width() - seg_w).max(0.0);
        let x = rect.left() + travel * (0.5 - 0.5 * (t * 2.6).cos());
        let fill = egui::Rect::from_min_size(pos2(x, rect.top()), vec2(seg_w, rect.height()));
        p.rect_filled(fill, 4.0, ACCENT_HI);
        ui.ctx().request_repaint();
    }
}

impl App {
    /// Whether the startup / in-app update prompt should currently be shown over the window.
    pub(super) fn update_modal_open(&self) -> bool {
        if !self.checks.live
            || self.shell.embedded_live_session
            || !self.sessions.sessions.is_empty()
            || self.modals.welcome.is_some()
            || self.modals.input_stage.is_some()
            || self.backend.update_in_addon()
            || (self.views.current == View::Settings
                && self.views.settings_tab == settings::Tab::About)
        {
            return false;
        }
        match self.backend.update_status() {
            Some(Status::Available(r)) => {
                r.installable()
                    && self.checks.update_modal_dismissed.as_deref() != Some(r.version.as_str())
            }
            Some(Status::Downloading(r, ..) | Status::Ready(r, _)) => {
                self.checks.update_modal_dismissed.as_deref() != Some(r.version.as_str())
            }
            Some(Status::Restarting) => true,
            _ => false,
        }
    }

    /// Dismisses the update modal for this session (cancelling an in-flight download if any).
    pub(super) fn dismiss_update_modal(&mut self) {
        if matches!(self.backend.update_status(), Some(Status::Restarting)) {
            return;
        }
        if matches!(self.backend.update_status(), Some(Status::Downloading(..))) {
            self.checks.update_auto_install = false;
            self.backend.update_cancel();
        }
        if let Some(r) = self.backend.update_available() {
            self.checks.update_modal_dismissed = Some(r.version);
        }
        self.checks.update_modal_focused = false;
    }

    /// Each frame: the startup and daily check when due, auto-install handoff after a
    /// user-initiated update download completes, and a snackbar fallback when the modal
    /// cannot be shown (e.g. add-on install or while a game is running).
    pub(super) fn updates_tick(&mut self, ctx: &egui::Context) {
        if !self.checks.live {
            return;
        }
        let now = self.backend.update_now_secs();
        let due = !self.checks.startup_update_checked
            || now.saturating_sub(self.settings.update_checked) >= self.backend.update_every_secs();
        if self.settings.check_updates && due && !self.backend.update_busy() {
            self.checks.startup_update_checked = true;
            self.settings.update_checked = now;
            self.save_settings();
            let c = ctx.clone();
            self.backend.update_check(
                self.settings.update_channel,
                Box::new(move || c.request_repaint()),
            );
        }
        if self.checks.update_auto_install {
            if !self.sessions.sessions.is_empty() || self.shell.embedded_live_session {
                self.checks.update_auto_install = false;
            } else {
                match self.backend.update_status() {
                    Some(Status::Ready(r, file)) => {
                        self.checks.update_auto_install = false;
                        if self.backend.update_install(&r, &file) {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                            return;
                        } else if let Some(Status::Failed(why)) = self.backend.update_status() {
                            self.say(why, false);
                        }
                    }
                    Some(Status::Downloading(..)) => {}
                    Some(Status::Failed(why)) => {
                        self.checks.update_auto_install = false;
                        self.say(why, false);
                    }
                    _ => {
                        self.checks.update_auto_install = false;
                    }
                }
            }
        }
        if let Some(r) = self.backend.update_available()
            && self.checks.update_told.as_deref() != Some(r.version.as_str())
        {
            self.checks.update_told = Some(r.version.clone());
            self.checks.update_modal_focused = false;
            if self.backend.update_in_addon()
                || !r.installable()
                || self.shell.embedded_live_session
                || !self.sessions.sessions.is_empty()
            {
                self.say(t!("update.snack", version = r.version), true);
            }
        }
    }

    /// Centered update prompt shown over the launcher when a newer version is available.
    pub(super) fn update_modal(&mut self, ctx: &egui::Context) {
        let Some(status) = self.backend.update_status() else {
            return;
        };
        let restarting = matches!(status, Status::Restarting);
        let screen = ctx.content_rect();
        let card_margin: i8 = if screen.width() < 560.0 { 18 } else { 26 };
        let width = (screen.width() - 48.0 - f32::from(card_margin) * 2.0).clamp(240.0, 440.0);

        let mut start_download = None;
        let mut start_install = None;
        let mut do_cancel = false;
        let mut do_dismiss = false;

        if !restarting && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            do_dismiss = true;
        }

        let modal_frame = egui::Frame::new()
            .fill(theme::SURFACE)
            .corner_radius(18)
            .inner_margin(egui::Margin::same(card_margin))
            .stroke(egui::Stroke::new(1.0, theme::line_strong()));

        let needs_focus = !self.checks.update_modal_focused
            || (self.nav.pad_mode && ctx.memory(|m| m.focused()).is_none());

        let modal_resp = egui::Modal::new(egui::Id::unique("update-modal"))
            .backdrop_color(Color32::from_black_alpha(185))
            .frame(egui::Frame::NONE)
            .show(ctx, |ui| {
                peerparty_launcher_ui_kit::nav::scope_trapped(ui, "modal-update", |ui| {
                    let shell = ui.painter().add(egui::Shape::Noop);
                    let out = modal_frame.show(ui, |ui| {
                        ui.set_width(width);
                        ui.set_max_width(width);
                        match &status {
                            Status::Available(r) => {
                                ui.horizontal(|ui| {
                                    let (ir, _) = ui.allocate_exact_size(
                                        vec2(22.0, 22.0),
                                        egui::Sense::hover(),
                                    );
                                    Icon::Refresh.paint(ui.painter(), ir.center(), 18.0, ACCENT_HI);
                                    ui.add_space(4.0);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(t!(
                                                "update.available",
                                                version = r.version
                                            ))
                                            .font(theme::strong(17.0))
                                            .color(TEXT),
                                        )
                                        .wrap(),
                                    );
                                });
                                ui.add_space(4.0);
                                ui.label(
                                    RichText::new(format!(
                                        "{} -> {}",
                                        self.backend.version_tag(),
                                        r.version
                                    ))
                                    .size(12.5)
                                    .color(TEXT3),
                                );
                                ui.add_space(10.0);
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(t!("update.available_sub"))
                                            .size(13.0)
                                            .color(TEXT2),
                                    )
                                    .wrap(),
                                );
                                ui.add_space(18.0);
                                ui.horizontal(|ui| {
                                    if widgets::button(ui, None, t!("update.later"), Kind::Ghost)
                                        .clicked()
                                    {
                                        do_dismiss = true;
                                    }
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            let btn = widgets::button(
                                                ui,
                                                Some(Icon::Refresh),
                                                t!("update.update_now"),
                                                Kind::Primary,
                                            );
                                            if needs_focus {
                                                btn.request_focus();
                                                self.checks.update_modal_focused = true;
                                            }
                                            if btn.clicked() {
                                                start_download = Some(r.clone());
                                            }
                                        },
                                    );
                                });
                            }
                            Status::Downloading(r, got, total) => {
                                ui.horizontal(|ui| {
                                    widgets::spinner(ui, 16.0, ACCENT_HI);
                                    ui.add_space(4.0);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(t!(
                                                "update.available",
                                                version = r.version
                                            ))
                                            .font(theme::strong(17.0))
                                            .color(TEXT),
                                        )
                                        .wrap(),
                                    );
                                });
                                ui.add_space(12.0);
                                draw_download_progress(ui, *got, *total);
                                ui.add_space(18.0);
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        let btn = widgets::button(
                                            ui,
                                            Some(Icon::Close),
                                            t!("update.cancel"),
                                            Kind::Secondary,
                                        );
                                        if needs_focus {
                                            btn.request_focus();
                                            self.checks.update_modal_focused = true;
                                        }
                                        if btn.clicked() {
                                            do_cancel = true;
                                        }
                                    },
                                );
                            }
                            Status::Ready(r, file) => {
                                ui.horizontal(|ui| {
                                    let (ir, _) = ui.allocate_exact_size(
                                        vec2(22.0, 22.0),
                                        egui::Sense::hover(),
                                    );
                                    Icon::Check.paint(ui.painter(), ir.center(), 18.0, theme::GOOD);
                                    ui.add_space(4.0);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(t!("update.ready", version = r.version))
                                                .font(theme::strong(17.0))
                                                .color(TEXT),
                                        )
                                        .wrap(),
                                    );
                                });
                                ui.add_space(18.0);
                                ui.horizontal(|ui| {
                                    if widgets::button(ui, None, t!("update.later"), Kind::Ghost)
                                        .clicked()
                                    {
                                        do_dismiss = true;
                                    }
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            let btn = widgets::button(
                                                ui,
                                                Some(Icon::Check),
                                                t!("update.install"),
                                                Kind::Primary,
                                            );
                                            if needs_focus {
                                                btn.request_focus();
                                                self.checks.update_modal_focused = true;
                                            }
                                            if btn.clicked() {
                                                start_install = Some((r.clone(), file.clone()));
                                            }
                                        },
                                    );
                                });
                            }
                            Status::Restarting => {
                                ui.horizontal(|ui| {
                                    widgets::spinner(ui, 16.0, ACCENT_HI);
                                    ui.add_space(6.0);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(t!("update.restarting"))
                                                .font(theme::strong(16.0))
                                                .color(TEXT),
                                        )
                                        .wrap(),
                                    );
                                });
                            }
                            _ => {}
                        }
                    });
                    let r = out.response.rect;
                    ui.painter().set(
                        shell,
                        egui::Shape::Vec(vec![
                            fx::glow_shape(r, 18.0, ACCENT.gamma_multiply(0.16), 42.0),
                            egui::Shadow {
                                offset: [0, 16],
                                blur: 44,
                                spread: 0,
                                color: Color32::from_black_alpha(160),
                            }
                            .as_shape(r, 18.0)
                            .into(),
                        ]),
                    );
                    let p = ui.painter();
                    fx::spotlight(
                        p,
                        r,
                        18.0,
                        pos2(r.center().x, r.top() + 2.0),
                        r.width() * 0.6,
                        ACCENT.gamma_multiply(0.12),
                    );
                    let top_hi = egui::Rect::from_min_size(
                        r.min + vec2(18.0, 1.0),
                        vec2((r.width() - 36.0).max(0.0), 1.0),
                    );
                    p.rect_filled(top_hi, 0.5, Color32::from_white_alpha(28));
                });
            });

        if !restarting && modal_resp.should_close() {
            do_dismiss = true;
        }

        if let Some(r) = start_download {
            self.checks.update_auto_install = true;
            self.checks.update_modal_focused = false;
            let c = ctx.clone();
            self.backend
                .update_download(&r, Box::new(move || c.request_repaint()));
        } else if let Some((r, file)) = start_install {
            self.checks.update_auto_install = false;
            if self.backend.update_install(&r, &file) {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        } else if do_cancel {
            self.checks.update_auto_install = false;
            self.checks.update_modal_focused = false;
            self.backend.update_cancel();
        } else if do_dismiss {
            self.dismiss_update_modal();
        }
    }

    pub(super) fn updates_card(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let status = self.backend.update_status();
        let addon = self.backend.update_in_addon();
        let games = !self.sessions.sessions.is_empty();
        let mut check = false;
        let mut download = None;
        let mut notes = None;
        let mut cancel = false;
        let mut install = None;
        let mut toggled = false;
        let mut channel_changed = false;
        widgets::card(ui, |ui| {
            ui.set_width(ui.available_width());
            widgets::card_title(
                ui,
                Icon::Refresh,
                theme::ACCENT,
                t!("update.title"),
                t!("update.sub"),
            );
            let on = &mut self.settings.check_updates;
            let focus = &mut self.nav.focus_first;
            widgets::setting(ui, t!("update.auto"), t!("update.auto_sub"), |ui| {
                let r = widgets::switch(ui, on);
                super::first_focus(&r, focus);
                toggled = r.changed();
            });
            let restarting = matches!(status, Some(Status::Restarting));
            let channels = [
                (Channel::Stable, t!("update.channel_stable")),
                (Channel::Beta, t!("update.channel_beta")),
                (Channel::Nightly, t!("update.channel_nightly")),
            ];
            if ui.available_width() < 520.0 {
                // Stack on narrow side panels (e.g. ShellUi Settings at 1280x800 handheld zoom)
                // so verbose locales don't crowd the 3-segment channel selector against the label.
                ui.add_space(4.0);
                ui.label(RichText::new(t!("update.channel")).size(13.5).color(TEXT));
                ui.add(
                    egui::Label::new(
                        RichText::new(t!("update.channel_sub"))
                            .size(12.0)
                            .color(TEXT3),
                    )
                    .wrap(),
                );
                ui.add_space(6.0);
                channel_changed = ui
                    .add_enabled_ui(!restarting, |ui| {
                        widgets::segmented(ui, &mut self.settings.update_channel, &channels)
                    })
                    .inner;
                ui.add_space(4.0);
            } else {
                widgets::setting(ui, t!("update.channel"), t!("update.channel_sub"), |ui| {
                    channel_changed = ui
                        .add_enabled_ui(!restarting, |ui| {
                            widgets::segmented(ui, &mut self.settings.update_channel, &channels)
                        })
                        .inner;
                });
            }
            widgets::divider(ui);
            let status_row = |ui: &mut egui::Ui, dot: Option<egui::Color32>, text: &str, color| {
                ui.horizontal(|ui| {
                    if let Some(c) = dot {
                        let (r, _) =
                            ui.allocate_exact_size(egui::vec2(12.0, 16.0), egui::Sense::hover());
                        peerparty_launcher_ui_kit::fx::dot(ui.painter(), r.center(), 3.6, c);
                    }
                    ui.add(egui::Label::new(RichText::new(text).color(color)).wrap());
                });
            };
            let note = |ui: &mut egui::Ui, text: &str| {
                ui.add(egui::Label::new(RichText::new(text).size(12.0).color(TEXT3)).wrap());
            };
            match &status {
                None | Some(Status::UpToDate) | Some(Status::Failed(_)) => {
                    match &status {
                        Some(Status::UpToDate) => status_row(
                            ui,
                            Some(theme::GOOD),
                            &t!(
                                "update.up_to_date",
                                version = self.backend.current_version()
                            ),
                            TEXT,
                        ),
                        Some(Status::Failed(why)) => {
                            widgets::note(ui, Icon::Warning, theme::WARN, why.as_str())
                        }
                        _ => status_row(ui, None, t!("update.never"), TEXT2),
                    }
                    ui.add_space(6.0);
                    check = widgets::button(
                        ui,
                        Some(Icon::Refresh),
                        t!("update.check"),
                        Kind::Secondary,
                    )
                    .clicked();
                }
                Some(Status::Checking) => {
                    ui.horizontal(|ui| {
                        widgets::spinner(ui, 14.0, theme::ACCENT_HI);
                        ui.add(
                            egui::Label::new(RichText::new(t!("update.checking")).color(TEXT2))
                                .wrap(),
                        );
                    });
                }
                Some(Status::Available(r)) => {
                    status_row(
                        ui,
                        Some(theme::ACCENT_HI),
                        &t!("update.available", version = r.version),
                        TEXT,
                    );
                    if addon {
                        note(ui, t!("update.addon"));
                    } else if !r.installable() {
                        note(
                            ui,
                            (!r.notes.is_empty())
                                .then_some(r.notes.as_str())
                                .unwrap_or(t!("update.cant_check")),
                        );
                    } else {
                        note(ui, t!("update.available_sub"));
                    }
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        if !addon
                            && r.installable()
                            && widgets::button(
                                ui,
                                Some(Icon::Refresh),
                                t!("update.update_now"),
                                Kind::Primary,
                            )
                            .clicked()
                        {
                            download = Some(r.clone());
                        }
                        if widgets::button(
                            ui,
                            Some(Icon::Link),
                            t!("update.notes"),
                            Kind::Secondary,
                        )
                        .clicked()
                        {
                            notes = Some(r.url.clone());
                        }
                    });
                }
                Some(Status::Downloading(r, got, total)) => {
                    status_row(
                        ui,
                        Some(theme::ACCENT_HI),
                        &t!("update.available", version = r.version),
                        TEXT,
                    );
                    ui.add_space(4.0);
                    draw_download_progress(ui, *got, *total);
                    ui.add_space(8.0);
                    cancel = widgets::button(
                        ui,
                        Some(Icon::Close),
                        t!("update.cancel"),
                        Kind::Secondary,
                    )
                    .clicked();
                }
                Some(Status::Ready(r, file)) => {
                    status_row(
                        ui,
                        Some(theme::GOOD),
                        &t!("update.ready", version = r.version),
                        TEXT,
                    );
                    if games {
                        note(ui, t!("update.games_running"));
                    }
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.add_enabled_ui(!games, |ui| {
                            if widgets::button(
                                ui,
                                Some(Icon::Check),
                                t!("update.install"),
                                Kind::Primary,
                            )
                            .clicked()
                            {
                                install = Some((r.clone(), file.clone()));
                            }
                        });
                        cancel = widgets::button(
                            ui,
                            Some(Icon::Close),
                            t!("update.cancel"),
                            Kind::Secondary,
                        )
                        .clicked();
                    });
                }
                Some(Status::Restarting) => {
                    ui.horizontal(|ui| {
                        widgets::spinner(ui, 14.0, theme::ACCENT_HI);
                        ui.add(
                            egui::Label::new(RichText::new(t!("update.restarting")).color(TEXT2))
                                .wrap(),
                        );
                    });
                }
            }
        });
        if toggled {
            self.save_settings();
        }
        if channel_changed {
            self.settings.update_checked = self.backend.update_now_secs();
            self.checks.startup_update_checked = true;
            self.checks.update_told = None;
            self.checks.update_modal_dismissed = None;
            self.checks.update_auto_install = false;
            self.save_settings();
            self.backend.update_reset();
            let c = ctx.clone();
            self.backend.update_check(
                self.settings.update_channel,
                Box::new(move || c.request_repaint()),
            );
        } else if check {
            self.settings.update_checked = self.backend.update_now_secs();
            self.checks.startup_update_checked = true;
            self.checks.update_modal_dismissed = None;
            self.save_settings();
            let c = ctx.clone();
            self.backend.update_check(
                self.settings.update_channel,
                Box::new(move || c.request_repaint()),
            );
        }
        if let Some(url) = notes {
            self.backend.open_url(&url);
        }
        if let Some(r) = download {
            self.checks.update_auto_install = !games && !self.shell.embedded_live_session;
            let c = ctx.clone();
            self.backend
                .update_download(&r, Box::new(move || c.request_repaint()));
        }
        if cancel {
            self.checks.update_auto_install = false;
            self.backend.update_cancel();
        }
        if let Some((r, file)) = install {
            self.checks.update_auto_install = false;
            if self.backend.update_install(&r, &file) {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }
}
