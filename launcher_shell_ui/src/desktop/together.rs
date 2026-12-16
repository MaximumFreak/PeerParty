//! Play together: who can join you, for every game. People on this network always can;
//! friends with your room code over the internet; anyone online with public sessions.
//! Your name, invites and voice live here too, since they're about other players.

use eframe::egui::{self, Color32, RichText};

use super::{App, first_focus};
use peerparty_launcher_rt::store::Prefs;
use peerparty_launcher_rt::t;
use peerparty_launcher_ui_kit::icons::Icon;
use peerparty_launcher_ui_kit::theme::{self, ACCENT, ACCENT_HI, GOOD, TEXT, TEXT2, TEXT3, VIOLET};
use peerparty_launcher_ui_kit::widgets::{self, Kind};

/// Room the pages' scroll areas leave beside their cards for the cards' shadows.
pub(super) const CARD_ROOM: f32 = 8.0;

/// Local card control to restore controller/keyboard focus onto after a transient
/// confirmation or inline form closes, avoiding a jarring jump back to the page top.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CardFocus {
    Room,
    PublicSwitch,
    PublicBlocked,
}

/// Active inline form or two-step confirmation on Play Together (at most one at a time).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum InlinePrompt {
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
    prompt: InlinePrompt,
    show_code: bool,
    /// Blocked public players, counted when the page opens (not every frame).
    blocked: Option<usize>,
    /// The room just left, until the window closes: Leave forgets a code that may be
    /// nowhere else on this PC, and its button sits beside "Show code".
    left: Option<String>,
    /// The players "Unblock all" let back in, until the window closes: one click, on
    /// people blocked one at a time for a reason, can be taken back.
    unblocked: Vec<(String, String)>,
    /// Card control to re-focus on the next frame after dismissing or completing a card action.
    focus_target: Option<CardFocus>,
}

impl State {
    pub fn refresh(&mut self, backend: &dyn crate::backend::LauncherBackend) {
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

    fn take_focus(&mut self, want: CardFocus) -> bool {
        if self.focus_target == Some(want) {
            self.focus_target = None;
            true
        } else {
            false
        }
    }
}

/// The sidebar's line under Play together.
pub fn summary(p: &Prefs, backend: &dyn crate::backend::LauncherBackend) -> String {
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
fn public_switch(ui: &mut egui::Ui, p: &mut Prefs, st: &mut State) -> egui::Response {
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
                                    peerparty_launcher_ui_kit::nav::scope(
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
                                    peerparty_launcher_ui_kit::nav::scope(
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
                                peerparty_launcher_ui_kit::nav::bridge_horizontal(
                                    ui.ctx(),
                                    "together-col-0",
                                    "together-col-1",
                                );
                                peerparty_launcher_ui_kit::nav::bridge_vertical(
                                    ui.ctx(),
                                    "app-together",
                                    "together-col-0",
                                );
                                peerparty_launcher_ui_kit::nav::bridge_vertical(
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

    fn room_card(&mut self, ui: &mut egui::Ui) {
        let mut say = None;
        let mut leave_btn_id = None;
        let pad_mode = self.nav.pad_mode && !self.shell.embedded_live_session;
        let hold_prog = self.nav.close_hold.progress(std::time::Instant::now());
        let g_style = self.glyph_style();
        self.nav.danger_confirm_btns[super::DangerConfirm::LeaveRoom as usize] = None;
        widgets::card_with(ui, Some(ACCENT), |ui| {
            ui.set_width(ui.available_width());
            widgets::card_title(
                ui,
                Icon::People,
                ACCENT,
                t!("together.room"),
                t!("together.room_sub"),
            );
            let p = &mut self.settings.prefs;
            let st = &mut self.together;
            let focus = &mut self.nav.focus_first;
            let room = p.room.trim().to_string();
            if let InlinePrompt::Join {
                code,
                focus: join_focus,
            } = &mut st.prompt
            {
                ui.label(RichText::new(t!("together.join_prompt")).color(TEXT2));
                let r = widgets::text_field(ui, code, "PP1-XXXX-XXXX-…", ui.available_width(), 64);
                if std::mem::take(join_focus) {
                    r.request_focus();
                }
                let valid = self.backend.parse_room_code(code.trim()).is_some();
                if !code.trim().is_empty() && !valid {
                    widgets::note(ui, Icon::Warning, theme::WARN, t!("together.join_invalid"));
                }
                let mut done = None;
                // Enter in the field joins, Esc cancels.
                if r.lost_focus() {
                    let (enter, esc) = ui.input(|i| {
                        (
                            i.key_pressed(egui::Key::Enter),
                            i.key_pressed(egui::Key::Escape),
                        )
                    });
                    if enter && valid {
                        done = Some(Some(code.trim().to_string()));
                    } else if esc {
                        done = Some(None);
                    }
                }
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled_ui(valid, |ui| {
                            widgets::button(
                                ui,
                                Some(Icon::Check),
                                t!("together.join_go"),
                                Kind::Primary,
                            )
                        })
                        .inner
                        .clicked()
                    {
                        done = Some(Some(code.trim().to_string()));
                    }
                    if widgets::button(ui, Some(Icon::Paste), t!("together.paste"), Kind::Secondary)
                        .clicked()
                    {
                        ui.ctx()
                            .send_viewport_cmd(egui::ViewportCommand::RequestPaste);
                        r.request_focus();
                    }
                    if widgets::button(ui, None, t!("common.cancel"), Kind::Ghost).clicked() {
                        done = Some(None);
                    }
                });
                widgets::note(ui, Icon::Keyboard, TEXT3, t!("together.join_keyboard"));
                if let Some(d) = done {
                    if let Some(c) = d {
                        if self.backend.parse_room_code(&room).is_some() && room != c {
                            st.left = Some(room);
                        }
                        p.room = c;
                        p.internet = true;
                        st.show_code = false;
                    }
                    st.prompt = InlinePrompt::None;
                    if widgets::nav_mode() {
                        st.focus_target = Some(CardFocus::Room);
                    }
                }
            } else {
                match self.backend.parse_room_code(&room) {
                    Some(code) => {
                        // The room's name, big, and the code itself hidden until asked.
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(t!("together.room_name", room = code.fingerprint))
                                    .font(theme::strong(22.0))
                                    .color(TEXT),
                            );
                        });
                        let shown = if st.show_code {
                            room.clone()
                        } else {
                            masked(&room)
                        };
                        if room_code_box(ui, "together-room-code", &shown, 13.5).clicked() {
                            ui.ctx().copy_text(room.clone());
                            say = Some(t!("together.copied").to_string());
                        }
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            let r = widgets::button(
                                ui,
                                Some(Icon::Copy),
                                t!("together.copy_code"),
                                Kind::Primary,
                            );
                            first_focus(&r, focus);
                            if st.take_focus(CardFocus::Room) {
                                r.request_focus();
                            }
                            if r.clicked() {
                                ui.ctx().copy_text(room.clone());
                                say = Some(t!("together.copied").to_string());
                            }
                            let label = if st.show_code {
                                t!("together.hide_code")
                            } else {
                                t!("together.show_code")
                            };
                            if widgets::button(ui, Some(Icon::Hidden), label, Kind::Secondary)
                                .clicked()
                            {
                                st.show_code = !st.show_code;
                            }
                            if widgets::button(
                                ui,
                                Some(Icon::Link),
                                t!("together.join"),
                                Kind::Secondary,
                            )
                            .clicked()
                            {
                                st.prompt = InlinePrompt::Join {
                                    code: String::new(),
                                    focus: true,
                                };
                            }
                            if !matches!(st.prompt, InlinePrompt::ConfirmLeave { .. })
                                && widgets::button(
                                    ui,
                                    Some(Icon::Leave),
                                    t!("together.leave"),
                                    Kind::Danger,
                                )
                                .on_hover_text(t!("together.leave_tip"))
                                .clicked()
                            {
                                st.prompt = InlinePrompt::ConfirmLeave { focus: true };
                            }
                        });
                        if let InlinePrompt::ConfirmLeave { focus: leave_focus } = &mut st.prompt {
                            let take_focus = std::mem::take(leave_focus);
                            ui.add_space(6.0);
                            let conf_out = egui::Frame::new()
                                .fill(theme::BAD.gamma_multiply(0.11))
                                .stroke(egui::Stroke::new(1.0, theme::BAD.gamma_multiply(0.45)))
                                .corner_radius(egui::CornerRadius::same(10))
                                .inner_margin(egui::Margin::symmetric(12, 8))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.horizontal_wrapped(|ui| {
                                        ui.label(
                                            RichText::new(t!("together.leave_tip")).color(TEXT),
                                        );
                                        let lr_btn = widgets::button(
                                            ui,
                                            Some(Icon::Leave),
                                            t!("together.leave"),
                                            Kind::Danger,
                                        );
                                        leave_btn_id = Some(lr_btn.id);
                                        if pad_mode && widgets::is_focused(&lr_btn) {
                                            widgets::paint_hold_confirm_overlay(
                                                ui,
                                                lr_btn.rect,
                                                8.0,
                                                hold_prog,
                                                g_style,
                                            );
                                        }
                                        if lr_btn.clicked() {
                                            st.left = Some(room.clone());
                                            p.room.clear();
                                            st.show_code = false;
                                            st.prompt = InlinePrompt::None;
                                            if pad_mode || widgets::nav_mode() {
                                                st.focus_target = Some(CardFocus::Room);
                                            }
                                        }
                                        let cancel = widgets::button(
                                            ui,
                                            None,
                                            t!("common.cancel"),
                                            Kind::Ghost,
                                        );
                                        if take_focus {
                                            cancel.request_focus();
                                        }
                                        if cancel.clicked() {
                                            st.prompt = InlinePrompt::None;
                                            if pad_mode || widgets::nav_mode() {
                                                st.focus_target = Some(CardFocus::Room);
                                            }
                                        }
                                    });
                                });
                            let lr = conf_out.response.rect;
                            let lhi = egui::Rect::from_min_size(
                                lr.min + egui::vec2(10.0, 1.0),
                                egui::vec2((lr.width() - 20.0).max(0.0), 1.0),
                            );
                            ui.painter()
                                .rect_filled(lhi, 0.5, Color32::from_white_alpha(20));
                        }
                        ui.add_space(4.0);
                        widgets::note(ui, Icon::Lock, TEXT3, t!("together.room_private"));
                    }
                    None if !room.is_empty() => {
                        widgets::note(ui, Icon::Warning, theme::BAD, t!("together.bad_code"));
                        let r = widgets::button(ui, None, t!("common.clear"), Kind::Secondary);
                        first_focus(&r, focus);
                        if st.take_focus(CardFocus::Room) {
                            r.request_focus();
                        }
                        if r.clicked() {
                            p.room.clear();
                        }
                    }
                    None => {
                        ui.add(
                            egui::Label::new(RichText::new(t!("together.room_text")).color(TEXT2))
                                .wrap(),
                        );
                        ui.add_space(6.0);
                        ui.horizontal_wrapped(|ui| {
                            let r = widgets::button(
                                ui,
                                Some(Icon::Add),
                                t!("together.create"),
                                Kind::Primary,
                            );
                            first_focus(&r, focus);
                            if st.take_focus(CardFocus::Room) {
                                r.request_focus();
                            }
                            if r.clicked() {
                                p.room = self.backend.generate_room_code();
                                // A room is for the internet: one made while internet
                                // play was paused would otherwise do nothing.
                                p.internet = true;
                                st.show_code = true;
                            }
                            if widgets::button(
                                ui,
                                Some(Icon::Link),
                                t!("together.join"),
                                Kind::Secondary,
                            )
                            .clicked()
                            {
                                st.prompt = InlinePrompt::Join {
                                    code: String::new(),
                                    focus: true,
                                };
                            }
                            // The room just left: one press takes it back.
                            if let Some(code) = st
                                .left
                                .as_deref()
                                .and_then(|s| self.backend.parse_room_code(s))
                                && widgets::button(
                                    ui,
                                    Some(Icon::Leave),
                                    &t!("together.rejoin", room = code.fingerprint),
                                    Kind::Ghost,
                                )
                                .clicked()
                            {
                                p.room = st.left.take().unwrap_or_default();
                                p.internet = true;
                            }
                        });
                    }
                }
            }
        });
        self.nav.danger_confirm_btns[super::DangerConfirm::LeaveRoom as usize] = leave_btn_id;
        if let Some(s) = say {
            self.say(s, true);
        }
    }

    fn public_card(&mut self, ui: &mut egui::Ui) {
        let mut unblock = false;
        let mut reblock = false;
        let mut unblock_btn_id = None;
        let pad_mode = self.nav.pad_mode && !self.shell.embedded_live_session;
        let hold_prog = self.nav.close_hold.progress(std::time::Instant::now());
        let g_style = self.glyph_style();
        self.nav.danger_confirm_btns[super::DangerConfirm::UnblockAll as usize] = None;
        widgets::card_with(ui, Some(VIOLET), |ui| {
            ui.set_width(ui.available_width());
            widgets::card_title(
                ui,
                Icon::Globe,
                VIOLET,
                t!("together.public"),
                t!("together.public_sub"),
            );
            let p = &mut self.settings.prefs;
            let switch_resp = public_switch(ui, p, &mut self.together);
            if p.public {
                widgets::divider(ui);
                let fallback = if p.name.trim().is_empty() {
                    t!("together.public_name_hint").to_string()
                } else {
                    p.name.clone()
                };
                widgets::setting(
                    ui,
                    t!("together.public_name"),
                    t!("together.public_name_sub"),
                    |ui| {
                        widgets::text_field(ui, &mut p.public_name, &fallback, 200.0, 32);
                    },
                );
                widgets::divider(ui);
                widgets::setting(
                    ui,
                    t!("together.public_voice"),
                    t!("together.public_voice_sub"),
                    |ui| {
                        widgets::switch(ui, &mut p.public_voice);
                    },
                );
                widgets::divider(ui);
                let n = self.together.blocked.unwrap_or(0);
                widgets::setting(
                    ui,
                    &t!("together.blocked", n = n),
                    t!("together.blocked_sub"),
                    |ui| {
                        if n > 0
                            && !matches!(self.together.prompt, InlinePrompt::ConfirmUnblock { .. })
                        {
                            let r = widgets::button(
                                ui,
                                None,
                                t!("together.unblock_all"),
                                Kind::Secondary,
                            );
                            if self.together.take_focus(CardFocus::PublicBlocked) {
                                r.request_focus();
                            }
                            if r.clicked() {
                                self.together.prompt = InlinePrompt::ConfirmUnblock { focus: true };
                            }
                        }
                        if n == 0 && !self.together.unblocked.is_empty() {
                            let r =
                                widgets::button(ui, None, t!("together.block_again"), Kind::Ghost);
                            if self.together.take_focus(CardFocus::PublicBlocked) {
                                r.request_focus();
                            }
                            if r.clicked() {
                                reblock = true;
                            }
                        }
                    },
                );
                // Fall back to the Public switch if neither blocked-players button rendered.
                if self.together.take_focus(CardFocus::PublicBlocked) {
                    switch_resp.request_focus();
                }
                // Each was blocked one at a time, for a reason: a yes first.
                if n > 0
                    && let InlinePrompt::ConfirmUnblock {
                        focus: unblock_focus,
                    } = &mut self.together.prompt
                {
                    let take_focus = std::mem::take(unblock_focus);
                    ui.add_space(4.0);
                    let conf_out = egui::Frame::new()
                        .fill(theme::BAD.gamma_multiply(0.11))
                        .stroke(egui::Stroke::new(1.0, theme::BAD.gamma_multiply(0.45)))
                        .corner_radius(egui::CornerRadius::same(10))
                        .inner_margin(egui::Margin::symmetric(12, 8))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal_wrapped(|ui| {
                                ui.label(RichText::new(t!("together.unblock_confirm")).color(TEXT));
                                let ub_btn = widgets::button(
                                    ui,
                                    None,
                                    t!("together.unblock_all"),
                                    Kind::Danger,
                                );
                                unblock_btn_id = Some(ub_btn.id);
                                if pad_mode && widgets::is_focused(&ub_btn) {
                                    widgets::paint_hold_confirm_overlay(
                                        ui,
                                        ub_btn.rect,
                                        8.0,
                                        hold_prog,
                                        g_style,
                                    );
                                }
                                if ub_btn.clicked() {
                                    unblock = true;
                                    self.together.prompt = InlinePrompt::None;
                                }
                                let cancel =
                                    widgets::button(ui, None, t!("common.cancel"), Kind::Ghost);
                                if take_focus {
                                    cancel.request_focus();
                                }
                                if cancel.clicked() {
                                    self.together.prompt = InlinePrompt::None;
                                    if pad_mode || widgets::nav_mode() {
                                        self.together.focus_target = Some(CardFocus::PublicBlocked);
                                    }
                                }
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
            }
        });
        self.nav.danger_confirm_btns[super::DangerConfirm::UnblockAll as usize] = unblock_btn_id;
        if unblock {
            self.complete_unblock_all();
        }
        if reblock {
            let back = std::mem::take(&mut self.together.unblocked);
            let ok = match self.backend.blocklist_add_many(&back) {
                Ok(skipped) => {
                    let ok = skipped.is_empty();
                    self.together.unblocked = skipped;
                    ok
                }
                Err(_) => {
                    self.together.unblocked = back;
                    false
                }
            };
            self.together.refresh(&*self.backend);
            if self.nav.pad_mode || widgets::nav_mode() {
                self.together.focus_target = Some(CardFocus::PublicBlocked);
            }
            self.say(
                if ok {
                    t!("together.blocked_again")
                } else {
                    t!("together.unblock_failed")
                },
                ok,
            );
        }
    }

    fn invites_card(&mut self, ui: &mut egui::Ui) {
        widgets::card(ui, |ui| {
            ui.set_width(ui.available_width());
            widgets::card_title(ui, Icon::Bell, theme::WARN, t!("together.invites"), "");
            let p = &mut self.settings.prefs;
            widgets::setting(
                ui,
                t!("together.auto_accept"),
                t!("together.auto_accept_sub"),
                |ui| {
                    widgets::switch(ui, &mut p.auto_accept);
                },
            );
            widgets::divider(ui);
            widgets::setting(ui, t!("together.voice"), t!("together.voice_sub"), |ui| {
                widgets::switch(ui, &mut p.voice);
            });
        });
    }

    /// The switch that pauses internet play: only once there's a room or public sessions
    /// to pause.
    fn internet_card(&mut self, ui: &mut egui::Ui) {
        let p = &mut self.settings.prefs;
        if self.backend.parse_room_code(p.room.trim()).is_none() && !p.public {
            return;
        }
        ui.add_space(14.0);
        widgets::card(ui, |ui| {
            ui.set_width(ui.available_width());
            widgets::setting(
                ui,
                t!("together.internet"),
                t!("together.internet_sub"),
                |ui| {
                    widgets::switch(ui, &mut p.internet);
                },
            );
            ui.add_space(2.0);
            widgets::note(ui, Icon::Info, TEXT3, t!("together.internet_how"));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{Pos2, Rect, vec2};

    /// Turning public sessions on waits for a yes; turning them off doesn't.
    #[test]
    fn public_sessions_ask_before_they_turn_on() {
        peerparty_launcher_rt::i18n::set("en");
        let ctx = egui::Context::default();
        let (mut p, mut st) = (Prefs::default(), State::default());
        p.public = false;
        let mut t = 0.0;
        let mut run = |p: &mut Prefs, st: &mut State, click: Option<&str>| {
            let mut events = Vec::new();
            if let Some(name) = click {
                let r: Rect = ctx
                    .data(|d| d.get_temp(egui::Id::unique(name)))
                    .expect(name);
                let at = r.center();
                events.push(egui::Event::PointerMoved(at));
                for pressed in [true, false] {
                    events.push(egui::Event::PointerButton {
                        pos: at,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    });
                }
            }
            t += 0.5;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900.0, 700.0))),
                time: Some(t),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                public_switch(ui, p, st);
            });
            out.textures_delta.clear();
        };
        run(&mut p, &mut st, None);
        run(&mut p, &mut st, Some("public-switch"));
        run(&mut p, &mut st, None);
        assert!(
            !p.public && matches!(st.prompt, InlinePrompt::ConfirmPublic { .. }),
            "switching on asks first"
        );
        run(&mut p, &mut st, Some("public-yes"));
        assert!(
            p.public && st.prompt == InlinePrompt::None,
            "yes turns them on"
        );
        run(&mut p, &mut st, Some("public-switch"));
        assert!(
            !p.public && st.prompt == InlinePrompt::None,
            "off is at once"
        );
    }

    /// Joining a friend's room works directly when you already have a room, and remembers
    /// the old one so nothing is lost.
    #[test]
    fn joining_replaces_an_existing_room_without_leaving_first() {
        peerparty_launcher_rt::i18n::set("en");
        let ctx = egui::Context::default();
        let mut app = super::super::DesktopState::with(
            ctx.clone(),
            peerparty_launcher_rt::store::Settings::default(),
            false,
            std::sync::Arc::new(crate::backend::NoopLauncherBackend),
        );
        let first = app.backend.generate_room_code();
        let friend = app.backend.generate_room_code();
        app.settings.prefs.room = first.clone();
        app.settings.prefs.internet = false;
        app.together.prompt = InlinePrompt::Join {
            code: friend.clone(),
            focus: false,
        };
        let run = |app: &mut super::super::DesktopState, events: Vec<egui::Event>, t: f64| {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 700.0))),
                time: Some(t),
                events,
                ..Default::default()
            };
            ctx.run_ui(input, |ui| app.room_card(ui))
                .textures_delta
                .clear();
        };
        run(&mut app, Vec::new(), 0.5);
        // Verify the Join form shows even when already in a room, and Enter switches rooms.
        assert_eq!(
            app.together.prompt,
            InlinePrompt::Join {
                code: friend.clone(),
                focus: false
            }
        );
        let mut events = Vec::new();
        for pressed in [true, false] {
            events.push(egui::Event::Key {
                key: egui::Key::Enter,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            });
        }
        if let InlinePrompt::Join { focus, .. } = &mut app.together.prompt {
            *focus = true;
        }
        run(&mut app, Vec::new(), 1.0);
        run(&mut app, events, 1.5);
        assert_eq!(app.settings.prefs.room, friend);
        assert!(app.settings.prefs.internet);
        assert_eq!(app.together.left.as_deref(), Some(first.as_str()));
        assert_eq!(app.together.prompt, InlinePrompt::None);
    }

    #[test]
    fn dismiss_transient_cancels_join_and_confirmations_before_leaving() {
        let mut st = State::default();
        assert!(!st.dismiss_transient());

        st.prompt = InlinePrompt::Join {
            code: "PP1-TEST".into(),
            focus: true,
        };
        assert!(st.dismiss_transient());
        assert_eq!(st.prompt, InlinePrompt::None);
        assert_eq!(st.focus_target, Some(CardFocus::Room));

        st.prompt = InlinePrompt::ConfirmLeave { focus: false };
        assert!(st.dismiss_transient());
        assert_eq!(st.prompt, InlinePrompt::None);
        assert_eq!(st.focus_target, Some(CardFocus::Room));

        st.prompt = InlinePrompt::ConfirmPublic { focus: false };
        assert!(st.dismiss_transient());
        assert_eq!(st.prompt, InlinePrompt::None);
        assert_eq!(st.focus_target, Some(CardFocus::PublicSwitch));

        st.prompt = InlinePrompt::ConfirmUnblock { focus: false };
        assert!(st.dismiss_transient());
        assert_eq!(st.prompt, InlinePrompt::None);
        assert_eq!(st.focus_target, Some(CardFocus::PublicBlocked));
        assert!(!st.dismiss_transient());
    }
}
