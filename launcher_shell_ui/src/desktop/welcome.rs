//! The first-run setup, over the library: the language and your name, then how you
//! play (split screen on this PC, your network, friends online, anyone online; voice
//! and invites to match), then what that means, with a new room's code to copy.
//! Nothing is written until Start; Back never writes. Every step works with a
//! controller.

use std::time::Instant;

use eframe::egui::{self, Color32, RichText, Sense, Vec2, pos2, vec2};

use super::{App, first_focus, fx};
use crate::backend::LauncherBackend;
use peerparty_launcher_rt::store::Prefs;
use peerparty_launcher_rt::t;
use peerparty_launcher_ui_kit::icons::Icon;
use peerparty_launcher_ui_kit::theme::{
    self, ACCENT, ACCENT_HI, GOOD, TEXT, TEXT2, TEXT3, VIOLET, WARN,
};
use peerparty_launcher_ui_kit::widgets::{self, Kind};

/// Room right of a step for its scroll bar.
const STEP_GUTTER: i8 = 14;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Hash)]
pub(super) enum WelcomeStep {
    Hello = 0,
    Who = 1,
    Done = 2,
}

impl WelcomeStep {
    pub(super) const ALL: [WelcomeStep; 3] =
        [WelcomeStep::Hello, WelcomeStep::Who, WelcomeStep::Done];

    pub(super) fn index(self) -> usize {
        self as usize
    }

    pub(super) fn next(self) -> Option<WelcomeStep> {
        match self {
            WelcomeStep::Hello => Some(WelcomeStep::Who),
            WelcomeStep::Who => Some(WelcomeStep::Done),
            WelcomeStep::Done => None,
        }
    }

    pub(super) fn prev(self) -> Option<WelcomeStep> {
        match self {
            WelcomeStep::Hello => None,
            WelcomeStep::Who => Some(WelcomeStep::Hello),
            WelcomeStep::Done => Some(WelcomeStep::Who),
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum ModalPhase {
    Open { opened_at: Instant },
    Closing { at: Instant, apply: bool },
}

struct JoinPrompt {
    code: String,
    focus: bool,
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "orthogonal onboarding form checkboxes"
)]
pub struct Welcome {
    pub(super) step: WelcomeStep,
    name: String,
    language: String,
    /// Split screen on this PC: not a setting (that's each game's), but it asks for
    /// Player 2's name, and the last step says how to start it.
    split: bool,
    player2: String,
    friends: bool,
    /// The room Start makes when friends are chosen and there's none yet: made here so
    /// the last step can show and copy its code before anything is saved.
    new_room: String,
    /// A friend's code being pasted or typed on the last step, instead of making one.
    join: Option<JoinPrompt>,
    /// The player joined a friend's room on the last step (overrides any existing room).
    joined: bool,
    public: bool,
    voice: bool,
    public_voice: bool,
    auto_accept: bool,
    /// Run again from Settings: it starts from the settings as they are, and changes
    /// only what is answered differently.
    again: bool,
    phase: ModalPhase,
    step_anim_at: Option<Instant>,
    step_slide_dir: f32,
}

impl Welcome {
    /// The first run: the recommended answers.
    pub fn new(p: &Prefs, backend: &dyn LauncherBackend) -> Welcome {
        Welcome {
            step: WelcomeStep::Hello,
            name: p.name.clone(),
            language: p.language.clone(),
            split: !p.other_name.trim().is_empty(),
            player2: p.other_name.clone(),
            friends: backend.parse_room_code(p.room.trim()).is_some(),
            new_room: backend.generate_room_code(),
            join: None,
            joined: false,
            public: p.public,
            voice: p.voice,
            // Recommended off with strangers, whatever the stored default.
            public_voice: false,
            // On: a public player's invite is asked about whatever this says (the
            // hook's invite.rs never takes one by itself).
            auto_accept: true,
            again: false,
            phase: ModalPhase::Open {
                opened_at: Instant::now(),
            },
            step_anim_at: None,
            step_slide_dir: 0.0,
        }
    }

    /// Settings > Run setup: every answer is the current setting, so Start with nothing
    /// changed changes nothing (it used to turn auto-accept and the internet back on,
    /// and voice with strangers off).
    pub fn again(p: &Prefs, backend: &dyn LauncherBackend) -> Welcome {
        Welcome {
            public_voice: p.public_voice,
            auto_accept: p.auto_accept,
            again: true,
            ..Welcome::new(p, backend)
        }
    }

    pub(super) fn again_mode(&self) -> bool {
        self.again
    }

    pub(super) fn is_closing(&self) -> bool {
        matches!(self.phase, ModalPhase::Closing { .. })
    }

    pub(super) fn begin_close(&mut self, apply: bool) {
        if matches!(self.phase, ModalPhase::Open { .. }) {
            self.phase = ModalPhase::Closing {
                at: Instant::now(),
                apply,
            };
        }
    }

    fn set_step(&mut self, next: WelcomeStep) {
        if next != self.step {
            self.step_slide_dir = if next > self.step { 1.0 } else { -1.0 };
            self.step_anim_at = Some(Instant::now());
            self.step = next;
        }
    }

    pub fn back(&mut self) {
        if let Some(prev) = self.step.prev() {
            self.set_step(prev);
        }
    }

    pub(super) fn dismiss_join(&mut self) -> bool {
        self.join.take().is_some()
    }

    #[cfg(test)]
    pub(super) fn preview_choices(&mut self, split: bool, friends: bool, public: bool) {
        self.split = split;
        self.friends = friends;
        self.public = public;
    }

    /// The answers, as settings. The room code it cleared, if it did (it may be nowhere
    /// else on this PC; Play together offers it back).
    pub fn apply(&self, p: &mut Prefs, backend: &dyn LauncherBackend) -> Option<String> {
        let had_room = backend.parse_room_code(p.room.trim()).is_some();
        // Internet play newly chosen turns the internet on; run again with the same
        // answers, a pause the player chose stays.
        let newly_online =
            (self.friends && (!had_room || self.joined)) || (self.public && !p.public);
        let mut cleared = None;
        p.name = self.name.trim().to_string();
        p.language = self.language.clone();
        if self.split {
            p.other_name = self.player2.trim().to_string();
        }
        if self.friends {
            if self.joined {
                if had_room && p.room.trim() != self.new_room {
                    cleared = Some(p.room.clone());
                }
                p.room = self.new_room.clone();
            } else if !had_room {
                p.room = self.new_room.clone();
            }
        } else if !p.room.trim().is_empty() {
            cleared = had_room.then(|| p.room.clone());
            p.room.clear();
        }
        p.public = self.public;
        if self.public {
            p.public_voice = self.public_voice;
        }
        p.voice = self.voice;
        p.auto_accept = self.auto_accept;
        p.internet = !self.again || p.internet || newly_online;
        cleared
    }

    /// Only split screen picked (your network is always on): nothing online to ask
    /// about, so voice and invites keep their recommended answers unasked.
    fn split_only(&self) -> bool {
        self.split && !self.friends && !self.public
    }

    /// The room code the last step shows: the one joined here, else the one there is,
    /// else the one Start makes.
    fn room_code(&self, p: &Prefs, backend: &dyn LauncherBackend) -> String {
        if self.joined {
            self.new_room.clone()
        } else if backend.parse_room_code(p.room.trim()).is_some() {
            p.room.trim().to_string()
        } else {
            self.new_room.clone()
        }
    }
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
    let right_pad = if let Some(badge) = fixed {
        ui.painter()
            .layout_no_wrap(badge.to_string(), theme::strong(11.0), TEXT)
            .size()
            .x
            + 42.0
    } else {
        56.0
    };
    let text_w = (w - 72.0 - right_pad).max(80.0);
    let title_galley = ui
        .painter()
        .layout(title.to_string(), theme::strong(15.5), TEXT, text_w);
    let galley = ui
        .painter()
        .layout(sub.to_string(), theme::font(12.5), TEXT2, text_w);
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
        let top_hi = egui::Rect::from_min_size(
            rect.min + vec2(14.0, 1.0),
            vec2((rect.width() - 28.0).max(0.0), 1.0),
        );
        p.rect_filled(top_hi, 0.5, Color32::from_white_alpha(14));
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
        let top_hi = egui::Rect::from_min_size(
            rect.min + vec2(14.0, 1.0),
            vec2((rect.width() - 28.0).max(0.0), 1.0),
        );
        p.rect_filled(
            top_hi,
            0.5,
            Color32::from_white_alpha((16.0 + 16.0 * t.max(hot)) as u8),
        );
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
    if let Some(badge) = fixed {
        let bw = p
            .layout_no_wrap(badge.to_string(), theme::strong(11.0), TEXT)
            .size()
            .x
            + 14.0;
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
    pub(super) fn welcome_modal(&mut self, ctx: &egui::Context) {
        let Some(mut w) = self.modals.welcome.take() else {
            return;
        };
        let mut done: Option<bool> = None;
        let screen = ctx.content_rect();
        let closing = w.is_closing();
        let modal_ease = match w.phase {
            ModalPhase::Closing { at, apply } => {
                if theme::effects() {
                    let t = (at.elapsed().as_secs_f32() / 0.11).clamp(0.0, 1.0);
                    if t >= 1.0 {
                        done = Some(apply);
                        ctx.request_repaint();
                        0.0
                    } else {
                        ctx.request_repaint();
                        (1.0 - t).powi(3)
                    }
                } else {
                    done = Some(apply);
                    ctx.request_repaint();
                    0.0
                }
            }
            ModalPhase::Open { opened_at } => {
                if theme::effects() {
                    let t = (opened_at.elapsed().as_secs_f32() / 0.14).clamp(0.0, 1.0);
                    if t < 1.0 {
                        ctx.request_repaint();
                    }
                    1.0 - (1.0 - t).powi(3)
                } else {
                    1.0
                }
            }
        };
        if let Some(apply) = done {
            if apply {
                if let Some(room) = w.apply(&mut self.settings.prefs, &*self.backend) {
                    self.together.left_room(room);
                }
                peerparty_launcher_rt::i18n::set(&self.settings.prefs.language);
            }
            self.settings.onboarded = true;
            self.save_settings();
            return;
        }
        let (step_ease, step_slide) = if theme::effects() {
            if let Some(at) = w.step_anim_at {
                let t = (at.elapsed().as_secs_f32() / 0.12).clamp(0.0, 1.0);
                if t < 1.0 {
                    ctx.request_repaint();
                } else {
                    w.step_anim_at = None;
                }
                let ease = 1.0 - (1.0 - t).powi(3);
                (ease, ((1.0 - ease) * 10.0 * w.step_slide_dir).round() as i8)
            } else {
                (1.0, 0)
            }
        } else {
            w.step_anim_at = None;
            (1.0, 0)
        };
        let mut request_close: Option<bool> = None;
        let modal = egui::Modal::new(egui::Id::unique("welcome"))
            .frame(egui::Frame::NONE)
            .backdrop_color(Color32::from_black_alpha((175.0 * modal_ease) as u8))
            .show(ctx, |ui| {
                ui.multiply_opacity(modal_ease);
                if closing {
                    ui.disable();
                }
                // Clamp to the viewport width (accounting for the card's inner margins) so
                // left/right edges never clip even when the window is resized narrow. Instead
                // of using `widgets::bleed` inside the modal frame (which shifts the frame's
                // outer rect leftward by `slide_pad` relative to the centered modal area),
                // reduce the frame's horizontal margin by `slide_pad` and inset the header and
                // footer rows by `slide_pad` so the card stays symmetrically centered.
                let slide_pad: i8 = 10;
                let card_margin: i8 = if screen.width() < 560.0 { 16 } else { 30 };
                let outer_pad = if screen.width() < 560.0 { 24.0 } else { 40.0 };
                let width =
                    (screen.width() - outer_pad - f32::from(card_margin) * 2.0).clamp(200.0, 640.0);
                let scroll_w = width + f32::from(slide_pad) * 2.0;
                let frame_h_margin = (card_margin - slide_pad).max(0);
                let frame = egui::Frame::new()
                    .fill(theme::SURFACE)
                    .corner_radius(18)
                    .inner_margin(egui::Margin {
                        left: frame_h_margin,
                        right: frame_h_margin,
                        top: card_margin,
                        bottom: card_margin,
                    })
                    .stroke(egui::Stroke::new(1.0, theme::line_strong()));
                let shell = ui.painter().add(egui::Shape::Noop);
                let out = frame.show(ui, |ui| {
                    peerparty_launcher_ui_kit::nav::scope_trapped(ui, "modal-welcome", |ui| {
                        ui.set_width(scroll_w);
                        ui.set_max_width(scroll_w);
                        // Where you are in the setup: animated step pills + step counter.
                        egui::Frame::new()
                            .inner_margin(egui::Margin::symmetric(slide_pad, 0))
                            .show(ui, |ui| {
                                ui.set_width(width);
                                ui.horizontal(|ui| {
                                    let dt = theme::anim_time();
                                    for s in WelcomeStep::ALL {
                                        let i = s.index();
                                        let target_w = if s == w.step { 26.0 } else { 8.0 };
                                        let cur_w = ui.ctx().animate_value_with_time(
                                            egui::Id::unique(("welcome-dot", i)),
                                            target_w,
                                            dt,
                                        );
                                        let (r, _) = ui
                                            .allocate_exact_size(vec2(cur_w, 8.0), Sense::hover());
                                        let c = if s <= w.step {
                                            ACCENT_HI
                                        } else {
                                            Color32::from_white_alpha(40)
                                        };
                                        if s == w.step {
                                            fx::glow(
                                                ui.painter(),
                                                r,
                                                4.0,
                                                ACCENT.gamma_multiply(0.6),
                                                8.0,
                                            );
                                        }
                                        ui.painter().rect_filled(r, 4.0, c);
                                    }
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            ui.label(
                                                RichText::new(format!(
                                                    "{} / 3",
                                                    w.step.index() + 1
                                                ))
                                                .font(theme::strong(11.5))
                                                .color(TEXT3),
                                            );
                                        },
                                    );
                                });
                            });
                        if !closing && w.again && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                            request_close = Some(false);
                        }
                        ui.add_space(16.0);
                        // The step scrolls when the window is too short for it (the smallest
                        // window, a large font, a long language); the dots and the buttons stay
                        // where they are. 220 is the card's margins, the dots, the buttons and a
                        // little air round the card. Each step starts at its top, with a gutter on
                        // the right for the scroll bar. Constant-sum margins keep content width
                        // identical in both forward and backward step transitions.
                        let left_m = (slide_pad + step_slide).max(0);
                        let right_m = (STEP_GUTTER + slide_pad - step_slide).max(0);
                        let content_w = (width - f32::from(STEP_GUTTER)).max(120.0);
                        widgets::vscroll()
                            .id_salt(("welcome-step", w.step))
                            .max_width(scroll_w)
                            .max_height((screen.height() - 220.0).max(160.0))
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                egui::Frame::new()
                                    .inner_margin(egui::Margin {
                                        left: left_m,
                                        right: right_m,
                                        top: 0,
                                        bottom: 0,
                                    })
                                    .show(ui, |ui| {
                                        ui.set_width(content_w);
                                        ui.set_max_width(content_w);
                                        if step_ease < 0.999 {
                                            ui.multiply_opacity(step_ease);
                                        }
                                        match w.step {
                                            WelcomeStep::Hello => {
                                                self.welcome_hello(ui, &mut w, &mut request_close)
                                            }
                                            WelcomeStep::Who => self.welcome_who(ui, &mut w),
                                            WelcomeStep::Done => self.welcome_done(ui, &mut w),
                                        }
                                    });
                            });
                        ui.add_space(20.0);
                        egui::Frame::new()
                            .inner_margin(egui::Margin::symmetric(slide_pad, 0))
                            .show(ui, |ui| {
                                ui.set_width(width);
                                ui.horizontal(|ui| {
                                    if w.step == WelcomeStep::Hello {
                                        // Skipped on the first run: the recommended answers, as Start
                                        // with nothing changed would save (and the name and language
                                        // given here). Run again from Settings, Skip changes nothing.
                                        if widgets::button(
                                            ui,
                                            None,
                                            t!("welcome.skip"),
                                            Kind::Ghost,
                                        )
                                        .clicked()
                                        {
                                            request_close = Some(!w.again);
                                        }
                                    } else if widgets::button(
                                        ui,
                                        Some(Icon::Back),
                                        t!("common.back"),
                                        Kind::Ghost,
                                    )
                                    .clicked()
                                    {
                                        w.back();
                                    }
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            let last = w.step == WelcomeStep::Done;
                                            let label = if last {
                                                t!("welcome.start")
                                            } else {
                                                t!("common.next")
                                            };
                                            let r = widgets::button(
                                                ui,
                                                Some(if last {
                                                    Icon::Play
                                                } else {
                                                    Icon::ChevronRight
                                                }),
                                                label,
                                                Kind::Primary,
                                            );
                                            if w.step != WelcomeStep::Hello {
                                                first_focus(&r, &mut self.nav.focus_first);
                                            }
                                            if r.clicked() {
                                                if let Some(next) = w.step.next() {
                                                    w.set_step(next);
                                                    self.nav.focus_first = true;
                                                } else {
                                                    request_close = Some(true);
                                                }
                                            }
                                        },
                                    );
                                });
                            });
                    });
                });
                // The card's own light: a bloom round it and a glow from its top.
                let r = out.response.rect;
                ui.painter().set(
                    shell,
                    egui::Shape::Vec(vec![
                        fx::glow_shape(r, 18.0, ACCENT.gamma_multiply(0.16), 46.0),
                        egui::Shadow {
                            offset: [0, 18],
                            blur: 48,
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
                #[cfg(test)]
                ui.ctx().data_mut(|d| d.insert_temp(tests::card_id(), r));
            });
        let _ = modal;
        if let Some(apply) = request_close {
            if theme::effects() {
                w.begin_close(apply);
                ctx.request_repaint();
                self.modals.welcome = Some(w);
            } else {
                if apply {
                    if let Some(room) = w.apply(&mut self.settings.prefs, &*self.backend) {
                        self.together.left_room(room);
                    }
                    peerparty_launcher_rt::i18n::set(&self.settings.prefs.language);
                }
                self.settings.onboarded = true;
                self.save_settings();
            }
        } else {
            self.modals.welcome = Some(w);
        }
    }

    fn welcome_hello(&mut self, ui: &mut egui::Ui, w: &mut Welcome, _done: &mut Option<bool>) {
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(54.0, 54.0), Sense::hover());
            super::brand_mark(ui.painter(), r);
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
        labels.extend(
            peerparty_launcher_rt::i18n::LANGS
                .iter()
                .map(|l| l.1.to_string()),
        );
        let mut i = peerparty_launcher_rt::i18n::LANGS
            .iter()
            .position(|l| l.0 == w.language)
            .map_or(0, |i| i + 1);
        let r = widgets::stepper(ui, "welcome-lang", &labels, &mut i, ui.available_width());
        first_focus(&r, &mut self.nav.focus_first);
        if r.changed() {
            w.language = if i == 0 {
                String::new()
            } else {
                peerparty_launcher_rt::i18n::LANGS[i - 1].0.to_string()
            };
            // Shown in the new language straight away (saved only on Start).
            peerparty_launcher_rt::i18n::set(&w.language);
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

    fn welcome_who(&mut self, ui: &mut egui::Ui, w: &mut Welcome) {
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
                widgets::switch(ui, &mut w.voice);
            });
            if w.public {
                widgets::setting(
                    ui,
                    t!("together.public_voice"),
                    t!("welcome.public_voice_sub"),
                    |ui| {
                        widgets::switch(ui, &mut w.public_voice);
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
                    widgets::switch(ui, &mut w.auto_accept);
                },
            );
        }
    }

    /// What was chosen, as what to do next: no list of what's off.
    fn welcome_done(&mut self, ui: &mut egui::Ui, w: &mut Welcome) {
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
                    ui.add(
                        egui::Label::new(RichText::new(t!("together.join_prompt")).color(TEXT2))
                            .wrap(),
                    );
                    let r = widgets::text_field(
                        ui,
                        &mut join.code,
                        "PP1-XXXX-XXXX-…",
                        (ui.available_width() - 24.0).max(80.0),
                        64,
                    );
                    if std::mem::take(&mut join.focus) {
                        r.request_focus();
                    }
                    let valid = self.backend.parse_room_code(join.code.trim()).is_some();
                    if !join.code.trim().is_empty() && !valid {
                        widgets::note(ui, Icon::Warning, WARN, t!("together.join_invalid"));
                    }
                    let mut finish = None;
                    if r.lost_focus() {
                        let (enter, esc) = ui.input(|i| {
                            (
                                i.key_pressed(egui::Key::Enter),
                                i.key_pressed(egui::Key::Escape),
                            )
                        });
                        if enter && valid {
                            finish = Some(Some(join.code.trim().to_string()));
                        } else if esc {
                            finish = Some(None);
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
                            finish = Some(Some(join.code.trim().to_string()));
                        }
                        if widgets::button(
                            ui,
                            Some(Icon::Paste),
                            t!("together.paste"),
                            Kind::Secondary,
                        )
                        .clicked()
                        {
                            ui.ctx()
                                .send_viewport_cmd(egui::ViewportCommand::RequestPaste);
                            r.request_focus();
                        }
                        if widgets::button(ui, None, t!("common.cancel"), Kind::Ghost).clicked() {
                            finish = Some(None);
                        }
                    });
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
mod tests {
    use super::*;
    use peerparty_launcher_rt::store::Settings;

    /// Where the setup's card was last drawn (kept only in tests).
    pub(super) fn card_id() -> egui::Id {
        egui::Id::unique("welcome-card")
    }

    /// In the smallest window the launcher allows (900x560), every step of the setup,
    /// at its longest, keeps its card on screen, Back and Next with it: the step scrolls
    /// instead. PEERPARTY_LANG picks the language (de and ru are the longest).
    #[test]
    fn the_setup_fits_the_smallest_window() {
        peerparty_launcher_rt::i18n::set(
            &std::env::var("PEERPARTY_LANG").unwrap_or_else(|_| "en".into()),
        );
        let ctx = egui::Context::default();
        theme::install_fonts(&ctx);
        theme::apply(&ctx);
        let mut app = crate::IdleShellUi::new_desktop_with_scan(
            ctx.clone(),
            Settings::default(),
            false,
            std::sync::Arc::new(crate::backend::NoopLauncherBackend),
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
                .data(|d| d.get_temp(card_id()))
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
        peerparty_launcher_rt::i18n::set(
            &std::env::var("PEERPARTY_LANG").unwrap_or_else(|_| "en".into()),
        );
        let ctx = egui::Context::default();
        theme::install_fonts(&ctx);
        theme::apply(&ctx);
        let mut app = crate::IdleShellUi::new_desktop_with_scan(
            ctx.clone(),
            Settings::default(),
            false,
            std::sync::Arc::new(crate::backend::NoopLauncherBackend),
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
        let backend = crate::backend::NoopLauncherBackend;
        let mut p = Prefs::default();
        let mut w = Welcome::new(&p, &backend);
        assert!(!w.split && !w.friends && !w.public && w.auto_accept && !w.public_voice);
        w.name = " Kim ".into();
        w.friends = true;
        w.public = true;
        w.voice = false;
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
        let backend = crate::backend::NoopLauncherBackend;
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
        assert!(!w.auto_accept);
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
}
