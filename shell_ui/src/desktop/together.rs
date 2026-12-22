//! Play together: who can join you, for every game. People on this network always can;
//! friends with your room code over the internet; anyone online with public sessions.
//! Your name, invites and voice live here too, since they're about other players.

use eframe::egui::{self, Color32, RichText};

use super::App;
use peerparty_rt::store::Prefs;
use peerparty_rt::t;
use peerparty_ui_kit::icons::Icon;
use peerparty_ui_kit::theme::{self, ACCENT, ACCENT_HI, GOOD, TEXT, TEXT2, TEXT3};
use peerparty_ui_kit::widgets::{self, Kind};

/// Room the pages' scroll areas leave beside their cards for the cards' shadows.
pub(super) const CARD_ROOM: f32 = 8.0;

/// Local card control to restore controller/keyboard focus onto after a transient
/// confirmation or inline form closes, avoiding a jarring jump back to the page top.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CardFocus {
    Room,
    PublicSwitch,
    PublicBlocked,
}

/// Active inline form or two-step confirmation on Play Together (at most one at a time).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum InlinePrompt {
    #[default]
    None,
    /// A friend's code being typed, while joining.
    Join { code: String, focus: bool },
    /// "Leave" room was pressed and waits for a yes.
    ConfirmLeave { focus: bool },
    /// "Unblock all" was pressed and waits for a yes.
    ConfirmUnblock { focus: bool },
    /// Public sessions were switched on and wait for a yes.
    ConfirmPublic { focus: bool },
}

#[derive(Default)]
pub struct State {
    pub(super) prompt: InlinePrompt,
    pub(super) show_code: bool,
    /// Blocked public players, counted when the page opens (not every frame).
    pub(super) blocked: Option<usize>,
    /// The room just left, until the window closes: Leave forgets a code that may be
    /// nowhere else on this PC, and its button sits beside "Show code".
    pub(super) left: Option<String>,
    /// The players "Unblock all" let back in, until the window closes: one click, on
    /// people blocked one at a time for a reason, can be taken back.
    pub(super) unblocked: Vec<(String, String)>,
    /// Card control to re-focus on the next frame after dismissing or completing a card action.
    pub(super) focus_target: Option<CardFocus>,
}

impl State {
    pub fn refresh(&mut self, backend: &dyn crate::backend::AppBackend) {
        self.blocked = Some(backend.blocklist_len());
    }

    pub(super) fn confirming_leave(&self) -> bool {
        matches!(self.prompt, InlinePrompt::ConfirmLeave { .. })
    }

    pub(super) fn confirming_unblock(&self) -> bool {
        matches!(self.prompt, InlinePrompt::ConfirmUnblock { .. })
    }

    /// A room left some other way than Leave (the setup run again without friends):
    /// offered back the same way.
    pub(super) fn left_room(&mut self, room: String) {
        self.left = Some(room);
    }

    /// Clears transient two-step confirmations when leaving Play Together.
    pub(super) fn clear_confirmations(&mut self) {
        if !matches!(self.prompt, InlinePrompt::Join { .. }) {
            self.prompt = InlinePrompt::None;
        }
        self.focus_target = None;
    }

    /// Dismisses any open join-room input or two-step confirmation on controller `B`,
    /// targeting the originating card's surviving control and returning `true` so the
    /// caller stays on Play Together.
    pub(super) fn dismiss_transient(&mut self) -> bool {
        let target = match std::mem::take(&mut self.prompt) {
            InlinePrompt::None => return false,
            InlinePrompt::Join { .. } | InlinePrompt::ConfirmLeave { .. } => CardFocus::Room,
            InlinePrompt::ConfirmUnblock { .. } => CardFocus::PublicBlocked,
            InlinePrompt::ConfirmPublic { .. } => CardFocus::PublicSwitch,
        };
        self.focus_target = Some(target);
        true
    }

    pub(super) fn take_focus(&mut self, want: CardFocus) -> bool {
        if self.focus_target == Some(want) {
            self.focus_target = None;
            true
        } else {
            false
        }
    }
}

/// The sidebar's line under Play together.
pub fn summary(p: &Prefs, backend: &dyn crate::backend::AppBackend) -> String {
    let room = backend.parse_room_code(p.room.trim());
    if !p.internet && (room.is_some() || p.public) {
        return t!("together.sum_paused").to_string();
    }
    match (room, p.public) {
        (Some(c), true) => t!("together.sum_room_public", room = c.fingerprint),
        (Some(c), false) => t!("together.sum_room", room = c.fingerprint),
        (None, true) => t!("together.sum_public").to_string(),
        (None, false) => t!("together.sum_home").to_string(),
    }
}

/// The public-sessions switch and what it means. Off to on waits for a yes underneath,
/// since it shows this PC's address to strangers; on to off is at once.
pub(super) fn public_switch(ui: &mut egui::Ui, p: &mut Prefs, st: &mut State) -> egui::Response {
    let switch_resp = widgets::setting(
        ui,
        t!("together.public_switch"),
        t!("together.public_switch_sub"),
        |ui| {
            let mut on = p.public;
            let r = widgets::switch(ui, &mut on);
            if st.take_focus(CardFocus::PublicSwitch)
                || (!p.public && st.take_focus(CardFocus::PublicBlocked))
            {
                r.request_focus();
            }
            if r.clicked() {
                if on {
                    st.prompt = InlinePrompt::ConfirmPublic { focus: true };
                } else {
                    if matches!(st.prompt, InlinePrompt::ConfirmPublic { .. }) {
                        st.prompt = InlinePrompt::None;
                    }
                    p.public = false;
                }
            }
            #[cfg(test)]
            ui.ctx()
                .data_mut(|d| d.insert_temp(egui::Id::unique("public-switch"), r.rect));
            r
        },
    );
    // What strangers learn: said while it's on, and before the yes that turns it on.
    // Off, the switch's own line says what it is.
    let confirming_public = matches!(st.prompt, InlinePrompt::ConfirmPublic { .. });
    if p.public || confirming_public {
        widgets::note(ui, Icon::Warning, theme::WARN, t!("together.public_text"));
    }
    if !p.public
        && let InlinePrompt::ConfirmPublic { focus } = &mut st.prompt
    {
        let take_focus = std::mem::take(focus);
        ui.add_space(4.0);
        let conf_out = egui::Frame::new()
            .fill(ACCENT.gamma_multiply(0.12))
            .stroke(egui::Stroke::new(1.0, ACCENT.gamma_multiply(0.45)))
            .corner_radius(egui::CornerRadius::same(10))
            .inner_margin(egui::Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(t!("together.public_confirm")).color(TEXT));
                    let yes = widgets::button(
                        ui,
                        Some(Icon::Globe),
                        t!("together.public_confirm_go"),
                        Kind::Primary,
                    );
                    if take_focus {
                        yes.request_focus();
                    }
                    if yes.clicked() {
                        p.public = true;
                        // Public sessions are on the internet: turned on, they turn it on.
                        p.internet = true;
                        st.prompt = InlinePrompt::None;
                    }
                    if widgets::button(ui, None, t!("common.cancel"), Kind::Ghost).clicked() {
                        st.prompt = InlinePrompt::None;
                        if widgets::nav_mode() {
                            st.focus_target = Some(CardFocus::PublicSwitch);
                        }
                    }
                    #[cfg(test)]
                    ui.ctx()
                        .data_mut(|d| d.insert_temp(egui::Id::unique("public-yes"), yes.rect));
                });
            });
        let cr = conf_out.response.rect;
        let top_hi = egui::Rect::from_min_size(
            cr.min + egui::vec2(10.0, 1.0),
            egui::vec2((cr.width() - 20.0).max(0.0), 1.0),
        );
        ui.painter()
            .rect_filled(top_hi, 0.5, Color32::from_white_alpha(20));
    }
    switch_resp
}

/// A code with its middle hidden: "PP1-AB12-••••-••••-9F".
pub(super) fn masked(code: &str) -> String {
    let parts: Vec<&str> = code.split('-').collect();
    if parts.len() < 3 {
        return "•".repeat(code.chars().count().min(12));
    }
    let last = parts.len() - 1;
    parts
        .iter()
        .enumerate()
        .map(|(i, p)| {
            if i <= 1 || i == last {
                p.to_string()
            } else {
                "•".repeat(p.chars().count())
            }
        })
        .collect::<Vec<_>>()
        .join("-")
}

/// Interactive click-to-copy monospace room code pill shared by Play Together and Welcome.
pub(super) fn room_code_box(
    ui: &mut egui::Ui,
    id_salt: &str,
    shown: &str,
    font_size: f32,
) -> egui::Response {
    let code_bg = ui.painter().add(egui::Shape::Noop);
    let code_out = egui::Frame::new()
        .corner_radius(10)
        .inner_margin(egui::Margin::symmetric(12, 9))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(
                egui::Label::new(
                    RichText::new(shown)
                        .monospace()
                        .size(font_size)
                        .color(TEXT2),
                )
                .wrap()
                .selectable(false),
            );
        });
    let cr = code_out.response.rect;
    let resp = ui
        .interact(cr, ui.make_persistent_id(id_salt), egui::Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(t!("together.copy_code"));
    let hot = theme::anim(
        ui.ctx(),
        resp.id.with("hot"),
        resp.hovered() || widgets::is_focused(&resp),
    );
    let press = theme::anim(
        ui.ctx(),
        resp.id.with("down"),
        resp.is_pointer_button_down_on(),
    );
    let top_hi = egui::Rect::from_min_size(
        cr.min + egui::vec2(10.0, 1.0),
        egui::vec2((cr.width() - 20.0).max(0.0), 1.0),
    );
    ui.painter().set(
        code_bg,
        egui::Shape::Vec(vec![
            egui::Shape::rect_filled(
                cr,
                10.0,
                theme::mix(
                    theme::FIELD,
                    theme::CARD_HI,
                    (0.35 * hot + 0.15 * press).min(1.0),
                ),
            ),
            egui::Shape::rect_filled(
                top_hi,
                0.5,
                Color32::from_white_alpha((16.0 + 12.0 * hot) as u8),
            ),
            egui::Shape::rect_stroke(
                cr,
                10.0,
                egui::Stroke::new(
                    1.0,
                    theme::mix(
                        theme::line(),
                        ACCENT_HI.gamma_multiply(0.55),
                        hot.max(press),
                    ),
                ),
                egui::StrokeKind::Inside,
            ),
        ]),
    );
    widgets::ring(ui, &resp, 10.0);
    resp
}

impl App {
    pub(super) fn together_page(&mut self, ui: &mut egui::Ui) {
        if self.together.blocked.is_none() {
            self.together.refresh(&*self.backend);
        }
        let before = self.settings.prefs.clone();
        let incoming_focus = self.together.focus_target;
        // Room at the sides for the cards' shadows.
        widgets::bleed(ui, CARD_ROOM, |ui| {
            widgets::vscroll()
                .id_salt("together")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    if self.nav.pad_scroll_y.abs() > 1.0 {
                        let dy =
                            self.nav.pad_scroll_y * ui.input(|i| i.stable_dt).clamp(0.004, 0.05);
                        ui.scroll_with_delta_animation(
                            egui::vec2(0.0, dy),
                            egui::style::ScrollAnimation::none(),
                        );
                    }
                    egui::Frame::new()
                        .inner_margin(egui::Margin::symmetric(CARD_ROOM as i8, 0))
                        .show(ui, |ui| {
                            ui.add_space(24.0);
                            // Never wider than the window (set_max_width can widen a Ui), with a gutter for the scroll bar.
                            ui.set_max_width((ui.available_width() - 26.0).min(1040.0));
                            widgets::page_title(ui, t!("together.title"), t!("together.sub"));
                            let has_online = self
                                .backend
                                .parse_room_code(self.settings.prefs.room.trim())
                                .is_some()
                                || self.settings.prefs.public;
                            ui.push_id("together-inet-warn", |ui| {
                                if has_online && !self.settings.prefs.internet {
                                    let warn_out = egui::Frame::new()
                                        .fill(theme::WARN.gamma_multiply(0.14))
                                        .stroke(egui::Stroke::new(
                                            1.0,
                                            theme::WARN.gamma_multiply(0.55),
                                        ))
                                        .corner_radius(egui::CornerRadius::same(12))
                                        .inner_margin(egui::Margin::symmetric(14, 10))
                                        .show(ui, |ui| {
                                            widgets::action_row(
                                                ui,
                                                |ui| {
                                                    if widgets::button(
                                                        ui,
                                                        Some(Icon::Wifi),
                                                        t!("common.on"),
                                                        Kind::Primary,
                                                    )
                                                    .clicked()
                                                    {
                                                        self.settings.prefs.internet = true;
                                                    }
                                                },
                                                |ui| {
                                                    widgets::note(
                                                        ui,
                                                        Icon::Warning,
                                                        theme::WARN,
                                                        t!("together.internet_sub"),
                                                    );
                                                },
                                            );
                                        });
                                    let wr = warn_out.response.rect;
                                    let top_hi = egui::Rect::from_min_size(
                                        wr.min + egui::vec2(12.0, 1.0),
                                        egui::vec2((wr.width() - 24.0).max(0.0), 1.0),
                                    );
                                    ui.painter().rect_filled(
                                        top_hi,
                                        0.5,
                                        Color32::from_white_alpha(20),
                                    );
                                    ui.add_space(12.0);
                                }
                            });
                            ui.push_id("together-name", |ui| self.name_card(ui));
                            ui.add_space(14.0);
                            let two = ui.available_width() > 880.0;
                            if two {
                                ui.columns(2, |cols| {
                                    peerparty_ui_kit::nav::scope(
                                        &mut cols[0],
                                        "together-col-0",
                                        |ui| {
                                            ui.push_id("together-home", |ui| self.home_card(ui));
                                            ui.add_space(14.0);
                                            ui.push_id("together-public", |ui| {
                                                self.public_card(ui)
                                            });
                                        },
                                    );
                                    peerparty_ui_kit::nav::scope(
                                        &mut cols[1],
                                        "together-col-1",
                                        |ui| {
                                            ui.push_id("together-room", |ui| self.room_card(ui));
                                            ui.add_space(14.0);
                                            ui.push_id("together-invites", |ui| {
                                                self.invites_card(ui)
                                            });
                                        },
                                    );
                                });
                                peerparty_ui_kit::nav::bridge_horizontal(
                                    ui.ctx(),
                                    "together-col-0",
                                    "together-col-1",
                                );
                                peerparty_ui_kit::nav::bridge_vertical(
                                    ui.ctx(),
                                    "app-together",
                                    "together-col-0",
                                );
                                peerparty_ui_kit::nav::bridge_vertical(
                                    ui.ctx(),
                                    "app-together",
                                    "together-col-1",
                                );
                            } else {
                                ui.push_id("together-home", |ui| self.home_card(ui));
                                ui.add_space(14.0);
                                ui.push_id("together-room", |ui| self.room_card(ui));
                                ui.add_space(14.0);
                                ui.push_id("together-public", |ui| self.public_card(ui));
                                ui.add_space(14.0);
                                ui.push_id("together-invites", |ui| self.invites_card(ui));
                            }
                            ui.push_id("together-internet", |ui| self.internet_card(ui));
                            ui.add_space(30.0);
                        });
                });
        });
        if incoming_focus.is_some() && self.together.focus_target == incoming_focus {
            self.together.focus_target = None;
        }
        if self.settings.prefs != before {
            self.save_settings();
        }
    }

    /// Renders the Players configuration cards (rooms, public sessions, invites/voice,
    /// internet toggle, player names, and same PC & network info) inline inside the
    /// in-game Unified Shell `Players` panel without a nested scroll area or page title.
    pub(super) fn together_embedded_sections(&mut self, ui: &mut egui::Ui) {
        if self.together.blocked.is_none() {
            self.together.refresh(&*self.backend);
        }
        let before = self.settings.prefs.clone();
        let incoming_focus = self.together.focus_target;
        let has_online = self
            .backend
            .parse_room_code(self.settings.prefs.room.trim())
            .is_some()
            || self.settings.prefs.public;
        ui.push_id("together-inet-warn", |ui| {
            if has_online && !self.settings.prefs.internet {
                let warn_out = egui::Frame::new()
                    .fill(theme::WARN.gamma_multiply(0.14))
                    .stroke(egui::Stroke::new(1.0, theme::WARN.gamma_multiply(0.55)))
                    .corner_radius(egui::CornerRadius::same(12))
                    .inner_margin(egui::Margin::symmetric(14, 10))
                    .show(ui, |ui| {
                        widgets::action_row(
                            ui,
                            |ui| {
                                if widgets::button(
                                    ui,
                                    Some(Icon::Wifi),
                                    t!("common.on"),
                                    Kind::Primary,
                                )
                                .clicked()
                                {
                                    self.settings.prefs.internet = true;
                                }
                            },
                            |ui| {
                                widgets::note(
                                    ui,
                                    Icon::Warning,
                                    theme::WARN,
                                    t!("together.internet_sub"),
                                );
                            },
                        );
                    });
                let wr = warn_out.response.rect;
                let top_hi = egui::Rect::from_min_size(
                    wr.min + egui::vec2(12.0, 1.0),
                    egui::vec2((wr.width() - 24.0).max(0.0), 1.0),
                );
                ui.painter()
                    .rect_filled(top_hi, 0.5, Color32::from_white_alpha(20));
                ui.add_space(10.0);
            }
        });
        ui.push_id("together-room", |ui| self.room_card(ui));
        ui.add_space(10.0);
        ui.push_id("together-public", |ui| self.public_card(ui));
        ui.add_space(10.0);
        ui.push_id("together-invites", |ui| self.invites_card(ui));
        ui.push_id("together-internet", |ui| self.internet_card(ui));
        ui.add_space(10.0);
        ui.push_id("together-name", |ui| self.name_card(ui));
        ui.add_space(10.0);
        ui.push_id("together-home", |ui| self.home_card(ui));
        if incoming_focus.is_some() && self.together.focus_target == incoming_focus {
            self.together.focus_target = None;
        }
        if self.settings.prefs != before {
            self.save_settings();
        }
    }

    fn name_card(&mut self, ui: &mut egui::Ui) {
        widgets::card(ui, |ui| {
            ui.set_width(ui.available_width());
            widgets::card_title(ui, Icon::Person, ACCENT, t!("together.names_title"), "");
            let user = self.backend.user_name();
            let p = &mut self.settings.prefs;
            // A controller lands on the room's buttons, not in a text field.
            widgets::setting(ui, t!("together.name"), t!("together.name_sub"), |ui| {
                widgets::text_field(ui, &mut p.name, &user, 240.0, 32);
            });
            widgets::divider(ui);
            let main = match p.name.trim() {
                "" => user,
                n => n.to_string(),
            };
            ui.label(
                RichText::new(t!("together.local_players"))
                    .size(14.0)
                    .color(TEXT),
            );
            ui.add_space(-2.0);
            ui.add(
                egui::Label::new(
                    RichText::new(t!("together.local_players_sub"))
                        .size(12.0)
                        .color(TEXT3),
                )
                .wrap(),
            );
            ui.add_space(6.0);
            let max_p = peerparty_protocol::saves::MAX_PLAYERS as usize;
            let configured = 4usize.max(4 + p.extra_names.len()).min(max_p);
            let field_w = 180.0f32;
            let cell_w = field_w + 8.0;
            let gap = 10.0f32;
            let cols = (((ui.available_width() + gap) / (cell_w + gap)).floor() as usize).max(1);
            let total_items = (configured - 1) + usize::from(configured < max_p);
            let mut add_player = false;
            for row_start in (0..total_items).step_by(cols) {
                if row_start > 0 {
                    ui.add_space(6.0);
                }
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    for idx in row_start..(row_start + cols).min(total_items) {
                        let n = idx + 2;
                        if n <= configured {
                            let slot = (n - 1) as u32;
                            let saved = p.local_name(slot).to_string();
                            let mut val = saved.clone();
                            ui.allocate_ui_with_layout(
                                egui::vec2(cell_w, 52.0),
                                egui::Layout::top_down(egui::Align::Min),
                                |ui| {
                                    ui.set_width(cell_w);
                                    ui.label(
                                        RichText::new(t!("game.input_player", n = n))
                                            .size(12.0)
                                            .color(TEXT2),
                                    );
                                    ui.push_id(("local-player", n), |ui| {
                                        widgets::text_field(
                                            ui,
                                            &mut val,
                                            &format!("{main} ({n})"),
                                            field_w,
                                            32,
                                        );
                                    });
                                },
                            );
                            if val != saved {
                                p.set_local_name(slot, val);
                            }
                        } else {
                            ui.allocate_ui_with_layout(
                                egui::vec2(cell_w, 52.0),
                                egui::Layout::top_down(egui::Align::Min),
                                |ui| {
                                    ui.add_space(18.0);
                                    if widgets::button(
                                        ui,
                                        None,
                                        &format!("+ P{}", configured + 1),
                                        Kind::Ghost,
                                    )
                                    .clicked()
                                    {
                                        add_player = true;
                                    }
                                },
                            );
                        }
                    }
                });
            }
            if add_player {
                p.extra_names.resize(configured - 3, String::new());
            }
        });
    }

    fn home_card(&mut self, ui: &mut egui::Ui) {
        widgets::card_with(ui, Some(GOOD), |ui| {
            ui.set_width(ui.available_width());
            widgets::card_title(
                ui,
                Icon::Home,
                GOOD,
                t!("together.home"),
                t!("together.home_sub"),
            );
            ui.add(egui::Label::new(RichText::new(t!("together.home_text")).color(TEXT2)).wrap());
            ui.add_space(6.0);
            widgets::note(ui, Icon::Shield, TEXT3, t!("together.home_firewall"));
        });
    }

    pub(super) fn complete_leave_room(&mut self) {
        let room = self.settings.prefs.room.trim().to_string();
        if !room.is_empty() {
            self.together.left = Some(room);
        }
        self.settings.prefs.room.clear();
        self.together.show_code = false;
        if matches!(self.together.prompt, InlinePrompt::ConfirmLeave { .. }) {
            self.together.prompt = InlinePrompt::None;
        }
        self.save_settings();
        if self.nav.pad_mode || widgets::nav_mode() {
            self.together.focus_target = Some(CardFocus::Room);
        }
    }

    pub(super) fn complete_unblock_all(&mut self) {
        if matches!(self.together.prompt, InlinePrompt::ConfirmUnblock { .. }) {
            self.together.prompt = InlinePrompt::None;
        }
        let ok = match self.backend.blocklist_clear() {
            Ok(gone) => {
                self.together.unblocked = gone;
                true
            }
            Err(_) => false,
        };
        self.together.refresh(&*self.backend);
        if self.nav.pad_mode || widgets::nav_mode() {
            self.together.focus_target = Some(CardFocus::PublicBlocked);
        }
        // The list is a file; if it couldn't be written, they are still blocked.
        if ok {
            self.say(t!("together.unblocked"), true);
        } else {
            self.say(t!("together.unblock_failed"), false);
        }
    }
}
