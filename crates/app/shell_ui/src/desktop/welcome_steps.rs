//! Onboarding step views, choice card, and unit tests for [`super::welcome`].

use eframe::egui::{self, Color32, RichText, Sense, Vec2, pos2, vec2};

use super::welcome::{JoinPrompt, Welcome};
use super::{App, first_focus};
use peerparty_rt::t;
use peerparty_ui_kit::fx;
use peerparty_ui_kit::icons::Icon;
use peerparty_ui_kit::theme::{self, ACCENT, GOOD, TEXT, TEXT2, TEXT3, VIOLET, WARN};
use peerparty_ui_kit::widgets::{self, Kind};

#[derive(Clone)]
struct ChoiceGalleyKey {
    width_bits: u32,
    title: String,
    sub: String,
    fixed: Option<String>,
}

trait ChoiceKeyRef {
    fn key(&self) -> (u32, &str, &str, Option<&str>);
}

impl ChoiceKeyRef for ChoiceGalleyKey {
    fn key(&self) -> (u32, &str, &str, Option<&str>) {
        (
            self.width_bits,
            &self.title,
            &self.sub,
            self.fixed.as_deref(),
        )
    }
}

impl ChoiceKeyRef for (u32, &str, &str, Option<&str>) {
    fn key(&self) -> (u32, &str, &str, Option<&str>) {
        *self
    }
}

impl PartialEq for dyn ChoiceKeyRef + '_ {
    fn eq(&self, other: &Self) -> bool {
        self.key() == other.key()
    }
}

impl Eq for dyn ChoiceKeyRef + '_ {}

impl std::hash::Hash for dyn ChoiceKeyRef + '_ {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.key().hash(state);
    }
}

impl PartialEq for ChoiceGalleyKey {
    fn eq(&self, other: &Self) -> bool {
        self.key() == other.key()
    }
}

impl Eq for ChoiceGalleyKey {}

impl std::hash::Hash for ChoiceGalleyKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.key().hash(state);
    }
}

impl<'a> std::borrow::Borrow<dyn ChoiceKeyRef + 'a> for ChoiceGalleyKey {
    fn borrow(&self) -> &(dyn ChoiceKeyRef + 'a) {
        self
    }
}

fn cached_choice_galleys(
    ctx: &egui::Context,
    painter: &egui::Painter,
    width: f32,
    title: &str,
    sub: &str,
    fixed: Option<&str>,
) -> (
    Option<f32>,
    std::sync::Arc<egui::Galley>,
    std::sync::Arc<egui::Galley>,
) {
    let width_bits = width.to_bits();
    let probe: (u32, &str, &str, Option<&str>) = (width_bits, title, sub, fixed);
    peerparty_ui_kit::galley_cache::cached_map_entry_borrowed(
        ctx,
        egui::Id::unique("welcome-choice-galleys"),
        peerparty_ui_kit::galley_cache::DEFAULT_CACHE_CAP,
        &probe as &dyn ChoiceKeyRef,
        || ChoiceGalleyKey {
            width_bits,
            title: title.to_owned(),
            sub: sub.to_owned(),
            fixed: fixed.map(str::to_owned),
        },
        || {
            let badge_text_w = fixed.map(|badge| {
                painter
                    .layout_no_wrap(badge.to_owned(), theme::strong(11.0), Color32::PLACEHOLDER)
                    .size()
                    .x
            });
            let right_pad = badge_text_w.map_or(56.0, |bw| bw + 42.0);
            let text_w = (width - 72.0 - right_pad).max(80.0);
            let title_galley = painter.layout(
                title.to_owned(),
                theme::strong(15.5),
                Color32::PLACEHOLDER,
                text_w,
            );
            let sub_galley = painter.layout(
                sub.to_owned(),
                theme::font(12.5),
                Color32::PLACEHOLDER,
                text_w,
            );
            (badge_text_w, title_galley, sub_galley)
        },
    )
}

/// A big choice the setup offers: an icon, what it is, and whether it's picked. One
/// that's always on (`fixed`) says so in a badge rather than a tick that can't be
/// unticked.
fn choice(
    ui: &mut egui::Ui,
    icon: Icon,
    color: Color32,
    title: &str,
    sub: &str,
    on: bool,
    fixed: Option<&str>,
) -> egui::Response {
    let w = ui.available_width();
    let (badge_text_w, title_galley, galley) =
        cached_choice_galleys(ui.ctx(), ui.painter(), w, title, sub, fixed);
    let h = (title_galley.size().y + galley.size().y + 32.0).max(70.0);
    let (rect, resp) = ui.allocate_exact_size(
        vec2(w, h),
        if fixed.is_some() {
            Sense::hover()
        } else {
            Sense::click()
        },
    );
    let resp = if fixed.is_none() {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    };
    let t = theme::anim(ui.ctx(), resp.id.with("on"), on);
    let hot = theme::anim(
        ui.ctx(),
        resp.id.with("hot"),
        resp.hovered() && fixed.is_none(),
    );
    let press = if fixed.is_none() && resp.is_pointer_button_down_on() {
        0.8
    } else {
        0.0
    };
    let rect = rect.translate(vec2(0.0, press));
    let p = ui.painter();
    if fixed.is_some() {
        p.rect_filled(rect, 14.0, theme::SURFACE);
        peerparty_ui_kit::fx::paint_top_hairline(p, rect, 14.0, 14);
        p.rect_stroke(
            rect,
            14.0,
            egui::Stroke::new(1.0, theme::line()),
            egui::StrokeKind::Inside,
        );
    } else {
        if t > 0.0 {
            fx::glow(p, rect, 14.0, color.gamma_multiply(0.28 * t), 16.0);
        }
        fx::gradient(
            p,
            rect,
            14.0,
            false,
            &[
                (
                    0.0,
                    theme::mix(theme::CARD_HI, color, 0.16 * t + 0.04 * hot),
                ),
                (1.0, theme::CARD),
            ],
        );
        if let Some(at) = super::hover_in(ui, rect) {
            fx::spotlight(
                p,
                rect,
                14.0,
                at,
                260.0,
                Color32::from_white_alpha((14.0 * hot) as u8),
            );
        }
        peerparty_ui_kit::fx::paint_top_hairline(p, rect, 14.0, (16.0 + 16.0 * t.max(hot)) as u8);
        p.rect_stroke(
            rect,
            14.0,
            egui::Stroke::new(
                1.0 + t,
                theme::mix(
                    theme::mix(Color32::from_white_alpha(18), theme::line_strong(), hot),
                    color,
                    t * 0.8,
                ),
            ),
            egui::StrokeKind::Inside,
        );
    }
    let tile =
        egui::Rect::from_center_size(pos2(rect.left() + 38.0, rect.center().y), Vec2::splat(40.0));
    fx::gradient(
        p,
        tile,
        11.0,
        true,
        &[
            (0.0, color.gamma_multiply(0.45)),
            (1.0, color.gamma_multiply(0.2)),
        ],
    );
    let tile_hi = egui::Rect::from_min_size(
        tile.min + vec2(10.0, 1.0),
        vec2((tile.width() - 20.0).max(0.0), 1.0),
    );
    p.rect_filled(tile_hi, 0.5, Color32::from_white_alpha(40));
    p.rect_stroke(
        tile,
        11.0,
        egui::Stroke::new(1.0, color.gamma_multiply(0.45)),
        egui::StrokeKind::Inside,
    );
    icon.paint(p, tile.center(), 19.0, Color32::WHITE);
    let title_top = rect.top() + 14.0;
    let sub_top = title_top + title_galley.size().y + 4.0;
    p.galley(pos2(rect.left() + 72.0, title_top), title_galley, TEXT);
    p.galley(pos2(rect.left() + 72.0, sub_top), galley, TEXT2);
    // The tick on the right, or the badge.
    let c = pos2(rect.right() - 30.0, rect.center().y);
    if let (Some(badge), Some(badge_w)) = (fixed, badge_text_w) {
        let bw = badge_w + 14.0;
        widgets::badge(
            p,
            pos2(rect.right() - 18.0 - bw, rect.center().y - 10.0),
            badge,
            color,
            false,
        );
    } else {
        if t < 0.99 {
            p.circle_stroke(
                c,
                11.0,
                egui::Stroke::new(
                    1.5,
                    Color32::from_white_alpha(((60.0 + 30.0 * hot) * (1.0 - t)) as u8),
                ),
            );
        }
        if t > 0.01 {
            fx::light(p, c, Vec2::splat(20.0), color.gamma_multiply(0.32 * t));
            p.circle_filled(c, 9.0 + 3.0 * t, color.gamma_multiply(t));
            Icon::Check.paint(p, c, 12.0, Color32::WHITE.gamma_multiply(t));
        }
    }
    widgets::ring(ui, &resp, 14.0);
    resp
}

impl App {
    pub(super) fn welcome_hello(&mut self, ui: &mut egui::Ui, w: &mut Welcome) {
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(54.0, 54.0), Sense::hover());
            peerparty_ui_kit::shared::brand_mark(ui.painter(), r);
            ui.add_space(8.0);
            ui.vertical(|ui| {
                ui.set_max_width(ui.available_width().max(0.0));
                ui.add(
                    egui::Label::new(
                        RichText::new(t!("welcome.title"))
                            .font(theme::strong(26.0))
                            .color(TEXT),
                    )
                    .wrap(),
                );
                ui.add_space(-6.0);
                ui.add(egui::Label::new(RichText::new(t!("welcome.sub")).color(TEXT2)).wrap());
            });
        });
        ui.add_space(18.0);
        ui.add(egui::Label::new(RichText::new(t!("welcome.intro")).color(TEXT2)).wrap());
        ui.add_space(16.0);
        ui.add(
            egui::Label::new(
                RichText::new(t!("settings.language"))
                    .font(theme::strong(14.0))
                    .color(TEXT),
            )
            .wrap(),
        );
        let mut labels = vec![t!("settings.language_auto").to_string()];
        labels.extend(peerparty_rt::i18n::LANGS.iter().map(|l| l.1.to_string()));
        let mut i = peerparty_rt::i18n::LANGS
            .iter()
            .position(|l| l.0 == w.language)
            .map_or(0, |i| i + 1);
        let r = widgets::stepper(ui, "welcome-lang", &labels, &mut i, ui.available_width());
        first_focus(&r, &mut self.nav.focus_first);
        if r.changed() {
            w.language = if i == 0 {
                String::new()
            } else {
                i.checked_sub(1)
                    .and_then(|idx| peerparty_rt::i18n::LANGS.get(idx))
                    .map(|l| l.0.to_string())
                    .unwrap_or_default()
            };
            // Shown in the new language straight away (saved only on Start).
            peerparty_rt::i18n::set(&w.language);
            theme::install_fonts(ui.ctx());
        }
        ui.add_space(12.0);
        ui.add(
            egui::Label::new(
                RichText::new(t!("together.name"))
                    .font(theme::strong(14.0))
                    .color(TEXT),
            )
            .wrap(),
        );
        widgets::text_field(
            ui,
            &mut w.name,
            &self.backend.user_name(),
            (ui.available_width() - 24.0).max(80.0),
            32,
        );
        ui.add(
            egui::Label::new(
                RichText::new(t!("welcome.name_sub"))
                    .size(12.5)
                    .color(TEXT3),
            )
            .wrap(),
        );
    }

    pub(super) fn welcome_who(&mut self, ui: &mut egui::Ui, w: &mut Welcome) {
        ui.add(
            egui::Label::new(
                RichText::new(t!("welcome.who"))
                    .font(theme::strong(24.0))
                    .color(TEXT),
            )
            .wrap(),
        );
        ui.add(egui::Label::new(RichText::new(t!("welcome.who_sub")).color(TEXT2)).wrap());
        ui.add_space(14.0);
        if choice(
            ui,
            Icon::Gamepad,
            WARN,
            t!("welcome.split_title"),
            t!("welcome.split"),
            w.split,
            None,
        )
        .clicked()
        {
            w.split = !w.split;
        }
        ui.add_space(8.0);
        choice(
            ui,
            Icon::Home,
            GOOD,
            t!("welcome.home_title"),
            t!("welcome.home"),
            true,
            Some(t!("together.home_sub")),
        );
        ui.add_space(8.0);
        if choice(
            ui,
            Icon::People,
            ACCENT,
            t!("together.room"),
            t!("welcome.friends"),
            w.friends,
            None,
        )
        .clicked()
        {
            w.friends = !w.friends;
        }
        ui.add_space(8.0);
        if choice(
            ui,
            Icon::Globe,
            VIOLET,
            t!("together.public"),
            t!("welcome.public_short"),
            w.public,
            None,
        )
        .clicked()
        {
            w.public = !w.public;
        }
        // What strangers learn, once they're chosen.
        if w.public {
            ui.add_space(6.0);
            widgets::note(ui, Icon::Warning, theme::WARN, t!("welcome.public"));
        }
        ui.add_space(14.0);
        // Only what the choices above need.
        if w.split {
            let main = match w.name.trim() {
                "" => self.backend.user_name(),
                n => n.to_string(),
            };
            widgets::setting(
                ui,
                &t!("game.player_name", n = 2),
                t!("welcome.player2_sub"),
                |ui| {
                    widgets::text_field(
                        ui,
                        &mut w.player2,
                        &format!("{main} (2)"),
                        (ui.available_width() - 24.0).clamp(60.0, 200.0),
                        32,
                    );
                },
            );
        }
        if !w.split_only() {
            widgets::setting(ui, t!("together.voice"), t!("welcome.voice_sub"), |ui| {
                widgets::switch(ui, &mut w.comms.voice);
            });
            if w.public {
                widgets::setting(
                    ui,
                    t!("together.public_voice"),
                    t!("welcome.public_voice_sub"),
                    |ui| {
                        widgets::switch(ui, &mut w.comms.public_voice);
                    },
                );
            }
            widgets::setting(
                ui,
                t!("together.auto_accept"),
                if w.public {
                    t!("welcome.auto_accept_public")
                } else {
                    t!("welcome.auto_accept_home")
                },
                |ui| {
                    widgets::switch(ui, &mut w.comms.auto_accept);
                },
            );
        }
    }

    /// What was chosen, as what to do next: no list of what's off.
    pub(super) fn welcome_done(&mut self, ui: &mut egui::Ui, w: &mut Welcome) {
        ui.add(
            egui::Label::new(
                RichText::new(t!("welcome.done"))
                    .font(theme::strong(24.0))
                    .color(TEXT),
            )
            .wrap(),
        );
        ui.add(egui::Label::new(RichText::new(t!("welcome.done_sub")).color(TEXT2)).wrap());
        ui.add_space(14.0);
        if w.split {
            widgets::note(ui, Icon::Gamepad, WARN, t!("welcome.tip_split"));
            ui.add_space(4.0);
        }
        widgets::note(ui, Icon::Home, GOOD, t!("welcome.sum_home"));
        ui.add_space(4.0);
        if w.friends {
            let code = w.room_code(&self.settings.prefs, &*self.backend);
            let room = self
                .backend
                .parse_room_code(&code)
                .map(|c| t!("together.room_name", room = c.fingerprint))
                .unwrap_or_default();
            widgets::card_with(ui, Some(ACCENT), |ui| {
                ui.set_width(ui.available_width());
                if let Some(join) = &mut w.join {
                    let finish = super::together_cards::draw_room_join_form(
                        ui,
                        &mut join.code,
                        &mut join.focus,
                        &*self.backend,
                        (ui.available_width() - 24.0).max(80.0),
                        WARN,
                        false,
                    );
                    if let Some(d) = finish {
                        if let Some(c) = d {
                            w.new_room = c;
                            w.joined = true;
                        }
                        w.join = None;
                    }
                } else {
                    ui.add(
                        egui::Label::new(RichText::new(room).font(theme::strong(16.0)).color(TEXT))
                            .wrap(),
                    );
                    ui.add_space(2.0);
                    if super::together::room_code_box(
                        ui,
                        "welcome-room-code",
                        &super::together::masked(&code),
                        13.0,
                    )
                    .clicked()
                    {
                        ui.ctx().copy_text(code.clone());
                        self.say(t!("together.copied"), true);
                    }
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        if widgets::button(
                            ui,
                            Some(Icon::Copy),
                            t!("together.copy_code"),
                            Kind::Secondary,
                        )
                        .clicked()
                        {
                            ui.ctx().copy_text(code.clone());
                            self.say(t!("together.copied"), true);
                        }
                        if widgets::button(
                            ui,
                            Some(Icon::Link),
                            t!("together.join"),
                            Kind::Secondary,
                        )
                        .clicked()
                        {
                            w.join = Some(JoinPrompt {
                                code: String::new(),
                                focus: true,
                            });
                        }
                        ui.add(
                            egui::Label::new(
                                RichText::new(t!("welcome.room_send"))
                                    .size(12.5)
                                    .color(TEXT3),
                            )
                            .wrap(),
                        );
                    });
                }
            });
            ui.add_space(4.0);
        }
        if w.public {
            widgets::note(ui, Icon::Globe, VIOLET, t!("welcome.sum_public_on"));
            ui.add_space(4.0);
        }
        ui.add_space(8.0);
        widgets::note(ui, Icon::Gamepad, TEXT3, t!("welcome.tip_overlay"));
        widgets::note(ui, Icon::Settings, TEXT3, t!("welcome.tip_change"));
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::welcome::{WelcomeStep, card_id};
    use super::*;
    use crate::backend::SessionBackend;
    use peerparty_rt::store::{Prefs, Settings};

    /// In the smallest window the launcher allows (900x560), every step of the setup,
    /// at its longest, keeps its card on screen, Back and Next with it: the step scrolls
    /// instead. PEERPARTY_LANG picks the language (de and ru are the longest).
    #[test]
    fn the_setup_fits_the_smallest_window() {
        peerparty_rt::i18n::set(&std::env::var("PEERPARTY_LANG").unwrap_or_else(|_| "en".into()));
        let ctx = egui::Context::default();
        theme::install_fonts(&ctx);
        theme::apply(&ctx);
        let mut app = crate::IdleShellUi::new_desktop_with_scan(
            ctx.clone(),
            Settings::default(),
            false,
            std::sync::Arc::new(crate::backend::NoopAppBackend),
        );
        let mut w = Welcome::new(&app.desktop().settings.prefs, &*app.desktop().backend);
        // Step 1 at its longest: split screen asks for Player 2's name, strangers add
        // their warning and voice switch; the last step has the room's code too.
        (w.split, w.friends, w.public) = (true, true, true);
        app.desktop_mut().modals.welcome = Some(w);
        let mut frame = eframe::Frame::_new_kittest();
        let (width, height) = (900.0, 560.0);
        let mut t = 0.0;
        for step in WelcomeStep::ALL {
            app.desktop_mut()
                .modals
                .welcome
                .as_mut()
                .expect("the setup closed itself")
                .step = step;
            for _ in 0..3 {
                t += 0.4;
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        vec2(width, height),
                    )),
                    time: Some(t),
                    ..Default::default()
                };
                ctx.run_ui(input, |ui| eframe::App::ui(&mut app, ui, &mut frame))
                    .textures_delta
                    .clear();
            }
            let card: egui::Rect = ctx
                .data(|d| d.get_temp(super::super::welcome::card_id()))
                .expect("the setup wasn't drawn");
            assert!(
                card.left() >= 0.0
                    && card.right() <= width
                    && card.top() >= 0.0
                    && card.bottom() <= height,
                "step {step:?}: the card is {card:?} in a {width}x{height} window"
            );
        }
    }

    /// Even if a window manager opens or resizes the launcher narrower than the minimum
    /// size (e.g. ~500px wide), the Welcome card clamps to the viewport without clipping
    /// its left or right edges on any step.
    #[test]
    fn the_setup_fits_a_narrow_viewport() {
        peerparty_rt::i18n::set(&std::env::var("PEERPARTY_LANG").unwrap_or_else(|_| "en".into()));
        let ctx = egui::Context::default();
        theme::install_fonts(&ctx);
        theme::apply(&ctx);
        let mut app = crate::IdleShellUi::new_desktop_with_scan(
            ctx.clone(),
            Settings::default(),
            false,
            std::sync::Arc::new(crate::backend::NoopAppBackend),
        );
        let mut w = Welcome::new(&app.desktop().settings.prefs, &*app.desktop().backend);
        (w.split, w.friends, w.public) = (true, true, true);
        app.desktop_mut().modals.welcome = Some(w);
        let mut frame = eframe::Frame::_new_kittest();
        let mut t = 0.0;
        for (width, height) in [(500.0, 720.0), (380.0, 600.0)] {
            for step in WelcomeStep::ALL {
                app.desktop_mut()
                    .modals
                    .welcome
                    .as_mut()
                    .expect("the setup closed itself")
                    .step = step;
                for _ in 0..3 {
                    t += 0.4;
                    let input = egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            vec2(width, height),
                        )),
                        time: Some(t),
                        ..Default::default()
                    };
                    ctx.run_ui(input, |ui| eframe::App::ui(&mut app, ui, &mut frame))
                        .textures_delta
                        .clear();
                }
                let card: egui::Rect = ctx
                    .data(|d| d.get_temp(card_id()))
                    .expect("the setup wasn't drawn");
                assert!(
                    card.left() >= 0.0
                        && card.right() <= width
                        && card.top() >= 0.0
                        && card.bottom() <= height,
                    "step {step:?} at {width}x{height}: the card {card:?} clipped outside the viewport"
                );
            }
        }
    }

    /// The answers become settings only through `apply`: friends make a room code
    /// (keeping one there is), none clears it, strangers get their own voice answer.
    #[test]
    fn answers_become_settings() {
        let backend = crate::backend::NoopAppBackend;
        let mut p = Prefs::default();
        let mut w = Welcome::new(&p, &backend);
        assert!(
            !w.split && !w.friends && !w.public && w.comms.auto_accept && !w.comms.public_voice
        );
        w.name = " Kim ".into();
        w.friends = true;
        w.public = true;
        w.comms.voice = false;
        // The code the last step showed is the one Start saves.
        let shown = w.room_code(&p, &backend);
        w.apply(&mut p, &backend);
        assert_eq!(p.name, "Kim");
        let code = p.room.clone();
        assert!(backend.parse_room_code(&code).is_some());
        assert_eq!(code, shown);
        assert!(p.public && !p.public_voice && !p.voice);
        w.apply(&mut p, &backend);
        assert_eq!(p.room, code, "an existing room is kept");
        let friend = backend.generate_room_code();
        w.new_room = friend.clone();
        w.joined = true;
        assert_eq!(
            w.room_code(&p, &backend),
            friend,
            "a joined code is shown before Start"
        );
        assert_eq!(
            w.apply(&mut p, &backend).as_deref(),
            Some(code.as_str()),
            "joining a friend's room hands back the replaced room"
        );
        assert_eq!(p.room, friend);
        w.friends = false;
        assert_eq!(
            w.apply(&mut p, &backend).as_deref(),
            Some(friend.as_str()),
            "the room cleared is handed back"
        );
        assert!(p.room.is_empty());
        assert_eq!(w.apply(&mut p, &backend), None);
        // Split screen: Player 2's name; left out, the name stays as it was.
        p.other_name = "Sam".into();
        w.player2 = " Alex ".into();
        w.apply(&mut p, &backend);
        assert_eq!(p.other_name, "Sam");
        w.split = true;
        assert!(!w.split_only());
        w.apply(&mut p, &backend);
        assert_eq!(p.other_name, "Alex");
        assert!(
            Welcome::again(&p, &backend).split,
            "a Player 2 name means split screen was chosen"
        );
    }

    /// Run again from Settings, Start with every answer as it was changes no setting;
    /// only internet play newly chosen turns a paused internet back on.
    #[test]
    fn running_the_setup_again_keeps_the_settings() {
        let backend = crate::backend::NoopAppBackend;
        let mut p = Prefs {
            auto_accept: false,
            public: true,
            public_voice: true,
            internet: false,
            voice: true,
            ..Prefs::default()
        };
        p.room = backend.generate_room_code();
        let before = serde_json::to_value(&p).unwrap();
        let w = Welcome::again(&p, &backend);
        assert_eq!(w.apply(&mut p, &backend), None);
        assert_eq!(
            serde_json::to_value(&p).unwrap(),
            before,
            "Start changed settings"
        );
        // At home only, auto-accept off: still off.
        let mut p = Prefs {
            auto_accept: false,
            internet: false,
            ..Prefs::default()
        };
        let mut w = Welcome::again(&p, &backend);
        assert!(!w.comms.auto_accept);
        w.apply(&mut p, &backend);
        assert!(!p.auto_accept && !p.internet);
        // Friends newly chosen: a room, and the internet on to reach it.
        w.friends = true;
        w.apply(&mut p, &backend);
        assert!(backend.parse_room_code(&p.room).is_some() && p.internet);
        // The first run still recommends: auto-accept at home, and the internet on.
        let mut p = Prefs {
            auto_accept: false,
            internet: false,
            ..Prefs::default()
        };
        Welcome::new(&p, &backend).apply(&mut p, &backend);
        assert!(p.auto_accept && p.internet);
    }

    #[test]
    fn choice_galley_cache_hits_and_invalidates_on_ppp_and_text() {
        let ctx = egui::Context::default();
        let mut t1 = None;
        let mut t2 = None;
        let mut t_diff = None;
        ctx.run_ui(egui::RawInput::default(), |ui| {
            t1 = Some(
                cached_choice_galleys(ui.ctx(), ui.painter(), 420.0, "Online", "Play", None).1,
            );
            t2 = Some(
                cached_choice_galleys(ui.ctx(), ui.painter(), 420.0, "Online", "Play", None).1,
            );
            t_diff = Some(
                cached_choice_galleys(
                    ui.ctx(),
                    ui.painter(),
                    420.0,
                    "Online",
                    "Play",
                    Some("Always on"),
                )
                .1,
            );
        })
        .textures_delta
        .clear();
        if let (Some(a), Some(b), Some(c)) = (t1.as_ref(), t2.as_ref(), t_diff.as_ref()) {
            assert!(std::sync::Arc::ptr_eq(a, b));
            assert!(!std::sync::Arc::ptr_eq(a, c));
        } else {
            panic!("expected cached choice galleys");
        }

        ctx.set_pixels_per_point(2.0);
        let mut t_scaled = None;
        ctx.run_ui(egui::RawInput::default(), |ui| {
            t_scaled = Some(
                cached_choice_galleys(
                    ui.ctx(),
                    ui.painter(),
                    420.0,
                    "Online",
                    "Play",
                    Some("Always on"),
                )
                .1,
            );
        })
        .textures_delta
        .clear();
        if let (Some(c), Some(s)) = (t_diff.as_ref(), t_scaled.as_ref()) {
            assert!(!std::sync::Arc::ptr_eq(c, s));
        } else {
            panic!("expected scaled choice galley");
        }
    }
}
