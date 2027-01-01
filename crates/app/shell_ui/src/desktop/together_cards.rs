//! Room, public-sessions, invites, and internet cards plus unit tests for
//! [`super::together`].

use eframe::egui::{self, Color32, RichText};

use super::together::{CardFocus, InlinePrompt, State, masked, public_switch, room_code_box};
use super::{App, first_focus};
use peerparty_rt::store::Prefs;
use peerparty_rt::t;
use peerparty_ui_kit::icons::Icon;
use peerparty_ui_kit::theme::{self, ACCENT, TEXT, TEXT2, TEXT3, VIOLET};
use peerparty_ui_kit::widgets::{self, Kind};

pub(super) fn draw_room_join_form(
    ui: &mut egui::Ui,
    code: &mut String,
    focus: &mut bool,
    backend: &dyn crate::backend::AppBackend,
    field_width: f32,
    warn_color: Color32,
    show_keyboard_note: bool,
) -> Option<Option<String>> {
    ui.add(egui::Label::new(RichText::new(t!("together.join_prompt")).color(TEXT2)).wrap());
    let r = widgets::text_field(ui, code, "PP1-XXXX-XXXX-…", field_width, 64);
    if std::mem::take(focus) {
        r.request_focus();
    }
    let trimmed = code.trim();
    let cache_id = r.id.with("room-code-valid");
    let valid = if trimmed.is_empty() {
        false
    } else if let Some((last, ok)) = ui
        .ctx()
        .data(|d| d.get_temp::<(std::sync::Arc<str>, bool)>(cache_id))
        && last.as_ref() == trimmed
    {
        ok
    } else {
        let ok = backend.parse_room_code(trimmed).is_some();
        ui.ctx().data_mut(|d| {
            d.insert_temp(cache_id, (std::sync::Arc::<str>::from(trimmed), ok));
        });
        ok
    };
    if !trimmed.is_empty() && !valid {
        widgets::note(ui, Icon::Warning, warn_color, t!("together.join_invalid"));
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
                widgets::button(ui, Some(Icon::Check), t!("together.join_go"), Kind::Primary)
            })
            .inner
            .clicked()
        {
            done = Some(Some(code.trim().to_string()));
        }
        if widgets::button(ui, Some(Icon::Paste), t!("together.paste"), Kind::Secondary).clicked() {
            ui.ctx()
                .send_viewport_cmd(egui::ViewportCommand::RequestPaste);
            r.request_focus();
        }
        if widgets::button(ui, None, t!("common.cancel"), Kind::Ghost).clicked() {
            done = Some(None);
        }
    });
    if show_keyboard_note {
        widgets::note(ui, Icon::Keyboard, TEXT3, t!("together.join_keyboard"));
    }
    done
}

fn room_join_form(
    ui: &mut egui::Ui,
    p: &mut Prefs,
    st: &mut State,
    backend: &dyn crate::backend::AppBackend,
    room: &str,
) -> bool {
    let InlinePrompt::Join {
        code,
        focus: join_focus,
    } = &mut st.prompt
    else {
        return false;
    };
    let done = draw_room_join_form(
        ui,
        code,
        join_focus,
        backend,
        ui.available_width(),
        theme::WARN,
        true,
    );
    let mut dirty = false;
    if let Some(d) = done {
        if let Some(c) = d {
            if backend.parse_room_code(room).is_some() && room != c {
                st.left = Some(room.to_string());
            }
            p.room = c;
            p.internet = true;
            st.show_code = false;
            dirty = true;
        }
        st.prompt = InlinePrompt::None;
        if widgets::nav_mode(ui.ctx()) {
            st.focus_target = Some(CardFocus::Room);
        }
    }
    dirty
}

struct RoomLeaveConfirmArgs<'a> {
    p: &'a mut Prefs,
    st: &'a mut State,
    room: &'a str,
    pad_mode: bool,
    hold_prog: f32,
    g_style: peerparty_input::pad::Style,
    leave_btn_id: &'a mut Option<egui::Id>,
}

struct DangerConfirmBannerArgs<'a> {
    space: f32,
    prompt: &'a str,
    icon: Option<Icon>,
    action_label: &'a str,
    take_focus: bool,
    pad_mode: bool,
    hold_prog: f32,
    g_style: peerparty_input::pad::Style,
}

fn danger_confirm_banner(
    ui: &mut egui::Ui,
    args: DangerConfirmBannerArgs<'_>,
) -> (egui::Id, bool, bool) {
    let DangerConfirmBannerArgs {
        space,
        prompt,
        icon,
        action_label,
        take_focus,
        pad_mode,
        hold_prog,
        g_style,
    } = args;
    ui.add_space(space);
    let mut btn_id = egui::Id::NULL;
    let mut confirmed = false;
    let mut cancelled = false;
    let conf_out = egui::Frame::new()
        .fill(theme::BAD.gamma_multiply(0.11))
        .stroke(egui::Stroke::new(1.0, theme::BAD.gamma_multiply(0.45)))
        .corner_radius(egui::CornerRadius::same(10))
        .inner_margin(egui::Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(prompt).color(TEXT));
                let btn = widgets::button(ui, icon, action_label, Kind::Danger);
                btn_id = btn.id;
                if pad_mode && widgets::is_focused(&btn) {
                    widgets::paint_hold_confirm_overlay(ui, btn.rect, 8.0, hold_prog, g_style);
                }
                if btn.clicked() {
                    confirmed = true;
                }
                let cancel = widgets::button(ui, None, t!("common.cancel"), Kind::Ghost);
                if take_focus {
                    cancel.request_focus();
                }
                if cancel.clicked() {
                    cancelled = true;
                }
            });
        });
    peerparty_ui_kit::fx::paint_top_hairline(ui.painter(), conf_out.response.rect, 10.0, 20);
    (btn_id, confirmed, cancelled)
}

fn room_leave_confirm(ui: &mut egui::Ui, args: RoomLeaveConfirmArgs<'_>) -> bool {
    let RoomLeaveConfirmArgs {
        p,
        st,
        room,
        pad_mode,
        hold_prog,
        g_style,
        leave_btn_id,
    } = args;
    let InlinePrompt::ConfirmLeave { focus: leave_focus } = &mut st.prompt else {
        return false;
    };
    let take_focus = std::mem::take(leave_focus);
    let (id, confirmed, cancelled) = danger_confirm_banner(
        ui,
        DangerConfirmBannerArgs {
            space: 6.0,
            prompt: t!("together.leave_tip"),
            icon: Some(Icon::Leave),
            action_label: t!("together.leave"),
            take_focus,
            pad_mode,
            hold_prog,
            g_style,
        },
    );
    *leave_btn_id = Some(id);
    if confirmed {
        st.left = Some(room.to_string());
        p.room.clear();
        st.show_code = false;
        st.prompt = InlinePrompt::None;
        if pad_mode || widgets::nav_mode(ui.ctx()) {
            st.focus_target = Some(CardFocus::Room);
        }
        return true;
    } else if cancelled {
        st.prompt = InlinePrompt::None;
        if pad_mode || widgets::nav_mode(ui.ctx()) {
            st.focus_target = Some(CardFocus::Room);
        }
    }
    false
}

struct RoomActiveCardArgs<'a> {
    p: &'a mut Prefs,
    st: &'a mut State,
    focus: &'a mut bool,
    room: &'a str,
    fingerprint: &'a str,
    pad_mode: bool,
    hold_prog: f32,
    g_style: peerparty_input::pad::Style,
    leave_btn_id: &'a mut Option<egui::Id>,
    say: &'a mut Option<String>,
}

fn room_active_card(ui: &mut egui::Ui, args: RoomActiveCardArgs<'_>) -> bool {
    let RoomActiveCardArgs {
        p,
        st,
        focus,
        room,
        fingerprint,
        pad_mode,
        hold_prog,
        g_style,
        leave_btn_id,
        say,
    } = args;
    // The room's name, big, and the code itself hidden until asked.
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(t!("together.room_name", room = fingerprint))
                .font(theme::strong(22.0))
                .color(TEXT),
        );
    });
    let shown = if st.show_code {
        room.to_string()
    } else {
        masked(room)
    };
    if room_code_box(ui, "together-room-code", &shown, 13.5).clicked() {
        ui.ctx().copy_text(room.to_string());
        *say = Some(t!("together.copied").to_string());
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
            ui.ctx().copy_text(room.to_string());
            *say = Some(t!("together.copied").to_string());
        }
        let label = if st.show_code {
            t!("together.hide_code")
        } else {
            t!("together.show_code")
        };
        if widgets::button(ui, Some(Icon::Hidden), label, Kind::Secondary).clicked() {
            st.show_code = !st.show_code;
        }
        if widgets::button(ui, Some(Icon::Link), t!("together.join"), Kind::Secondary).clicked() {
            st.prompt = InlinePrompt::Join {
                code: String::new(),
                focus: true,
            };
        }
        if !matches!(st.prompt, InlinePrompt::ConfirmLeave { .. })
            && widgets::button(ui, Some(Icon::Leave), t!("together.leave"), Kind::Danger)
                .on_hover_text(t!("together.leave_tip"))
                .clicked()
        {
            st.prompt = InlinePrompt::ConfirmLeave { focus: true };
        }
    });
    let dirty = room_leave_confirm(
        ui,
        RoomLeaveConfirmArgs {
            p,
            st,
            room,
            pad_mode,
            hold_prog,
            g_style,
            leave_btn_id,
        },
    );
    ui.add_space(4.0);
    widgets::note(ui, Icon::Lock, TEXT3, t!("together.room_private"));
    dirty
}

fn room_empty_card(
    ui: &mut egui::Ui,
    p: &mut Prefs,
    st: &mut State,
    focus: &mut bool,
    backend: &dyn crate::backend::AppBackend,
) -> bool {
    let mut dirty = false;
    ui.add(egui::Label::new(RichText::new(t!("together.room_text")).color(TEXT2)).wrap());
    ui.add_space(6.0);
    ui.horizontal_wrapped(|ui| {
        let r = widgets::button(ui, Some(Icon::Add), t!("together.create"), Kind::Primary);
        first_focus(&r, focus);
        if st.take_focus(CardFocus::Room) {
            r.request_focus();
        }
        if r.clicked() {
            p.room = backend.generate_room_code();
            // A room is for the internet: one made while internet
            // play was paused would otherwise do nothing.
            p.internet = true;
            st.show_code = true;
            dirty = true;
        }
        if widgets::button(ui, Some(Icon::Link), t!("together.join"), Kind::Secondary).clicked() {
            st.prompt = InlinePrompt::Join {
                code: String::new(),
                focus: true,
            };
        }
        // The room just left: one press takes it back.
        if let Some(code) = st.left.as_deref().and_then(|s| backend.parse_room_code(s))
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
            dirty = true;
        }
    });
    dirty
}

impl App {
    pub(super) fn room_card(&mut self, ui: &mut egui::Ui) -> bool {
        let mut say = None;
        let mut leave_btn_id = None;
        let mut dirty = false;
        let pad_mode = self.nav.pad_mode && !self.shell.embedded_live_session;
        let hold_prog = self.nav.close_hold.progress(std::time::Instant::now());
        let g_style = self.glyph_style();
        if let Some(slot) = self
            .nav
            .danger_confirm_btns
            .get_mut(super::DangerConfirm::LeaveRoom as usize)
        {
            *slot = None;
        }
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
            if matches!(st.prompt, InlinePrompt::Join { .. }) {
                dirty |= room_join_form(ui, p, st, &*self.backend, &room);
            } else {
                match self.backend.parse_room_code(&room) {
                    Some(code) => {
                        dirty |= room_active_card(
                            ui,
                            RoomActiveCardArgs {
                                p,
                                st,
                                focus,
                                room: &room,
                                fingerprint: &code.fingerprint,
                                pad_mode,
                                hold_prog,
                                g_style,
                                leave_btn_id: &mut leave_btn_id,
                                say: &mut say,
                            },
                        );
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
                            dirty = true;
                        }
                    }
                    None => dirty |= room_empty_card(ui, p, st, focus, &*self.backend),
                }
            }
        });
        if let Some(slot) = self
            .nav
            .danger_confirm_btns
            .get_mut(super::DangerConfirm::LeaveRoom as usize)
        {
            *slot = leave_btn_id;
        }
        if let Some(s) = say {
            self.say(s, true);
        }
        dirty
    }

    pub(super) fn public_card(&mut self, ui: &mut egui::Ui) -> bool {
        let mut unblock = false;
        let mut reblock = false;
        let mut unblock_btn_id = None;
        let mut dirty = false;
        let pad_mode = self.nav.pad_mode && !self.shell.embedded_live_session;
        let hold_prog = self.nav.close_hold.progress(std::time::Instant::now());
        let g_style = self.glyph_style();
        if let Some(slot) = self
            .nav
            .danger_confirm_btns
            .get_mut(super::DangerConfirm::UnblockAll as usize)
        {
            *slot = None;
        }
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
            let (switch_resp, sw_dirty) = public_switch(ui, p, &mut self.together);
            dirty |= sw_dirty;
            if p.public {
                widgets::divider(ui);
                let fallback = if p.name.trim().is_empty() {
                    t!("together.public_name_hint")
                } else {
                    p.name.as_str()
                };
                widgets::setting(
                    ui,
                    t!("together.public_name"),
                    t!("together.public_name_sub"),
                    |ui| {
                        dirty |= widgets::text_field(ui, &mut p.public_name, fallback, 200.0, 32)
                            .changed();
                    },
                );
                widgets::divider(ui);
                widgets::setting(
                    ui,
                    t!("together.public_voice"),
                    t!("together.public_voice_sub"),
                    |ui| {
                        dirty |= widgets::switch(ui, &mut p.public_voice).changed();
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
                    let (id, confirmed, cancelled) = danger_confirm_banner(
                        ui,
                        DangerConfirmBannerArgs {
                            space: 4.0,
                            prompt: t!("together.unblock_confirm"),
                            icon: None,
                            action_label: t!("together.unblock_all"),
                            take_focus,
                            pad_mode,
                            hold_prog,
                            g_style,
                        },
                    );
                    unblock_btn_id = Some(id);
                    if confirmed {
                        unblock = true;
                        self.together.prompt = InlinePrompt::None;
                    } else if cancelled {
                        self.together.prompt = InlinePrompt::None;
                        if pad_mode || widgets::nav_mode(ui.ctx()) {
                            self.together.focus_target = Some(CardFocus::PublicBlocked);
                        }
                    }
                }
            }
        });
        if let Some(slot) = self
            .nav
            .danger_confirm_btns
            .get_mut(super::DangerConfirm::UnblockAll as usize)
        {
            *slot = unblock_btn_id;
        }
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
            if self.nav.pad_mode || widgets::nav_mode(ui.ctx()) {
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
        dirty
    }

    pub(super) fn invites_card(&mut self, ui: &mut egui::Ui) -> bool {
        let mut dirty = false;
        widgets::card(ui, |ui| {
            ui.set_width(ui.available_width());
            widgets::card_title(ui, Icon::Bell, theme::WARN, t!("together.invites"), "");
            let p = &mut self.settings.prefs;
            widgets::setting(
                ui,
                t!("together.auto_accept"),
                t!("together.auto_accept_sub"),
                |ui| {
                    dirty |= widgets::switch(ui, &mut p.auto_accept).changed();
                },
            );
            widgets::divider(ui);
            widgets::setting(ui, t!("together.voice"), t!("together.voice_sub"), |ui| {
                dirty |= widgets::switch(ui, &mut p.voice).changed();
            });
        });
        dirty
    }

    /// The switch that pauses internet play: only once there's a room or public sessions
    /// to pause.
    pub(super) fn internet_card(&mut self, ui: &mut egui::Ui) -> bool {
        let p = &mut self.settings.prefs;
        if self.backend.parse_room_code(p.room.trim()).is_none() && !p.public {
            return false;
        }
        let mut dirty = false;
        ui.add_space(14.0);
        widgets::card(ui, |ui| {
            ui.set_width(ui.available_width());
            widgets::setting(
                ui,
                t!("together.internet"),
                t!("together.internet_sub"),
                |ui| {
                    dirty |= widgets::switch(ui, &mut p.internet).changed();
                },
            );
            ui.add_space(2.0);
            widgets::note(ui, Icon::Info, TEXT3, t!("together.internet_how"));
        });
        dirty
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{Pos2, Rect, vec2};

    /// Turning public sessions on waits for a yes; turning them off doesn't.
    #[test]
    fn public_sessions_ask_before_they_turn_on() {
        peerparty_rt::i18n::set("en");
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
        peerparty_rt::i18n::set("en");
        let ctx = egui::Context::default();
        let mut app = super::super::DesktopState::with(
            ctx.clone(),
            peerparty_rt::store::Settings::default(),
            false,
            std::sync::Arc::new(crate::backend::NoopAppBackend),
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
            ctx.run_ui(input, |ui| {
                let _ = app.room_card(ui);
            })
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
