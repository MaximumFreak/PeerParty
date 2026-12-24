//! The first-run setup, over the library: the language and your name, then how you
//! play (split screen on this PC, your network, friends online, anyone online; voice
//! and invites to match), then what that means, with a new room's code to copy.
//! Nothing is written until Start; Back never writes. Every step works with a
//! controller.

use std::time::Instant;

use eframe::egui::{self, Color32, RichText, Sense, pos2, vec2};

use super::{App, first_focus, fx};
use crate::backend::AppBackend;
use peerparty_rt::store::Prefs;
use peerparty_rt::t;
use peerparty_ui_kit::icons::Icon;
use peerparty_ui_kit::theme::{self, ACCENT, ACCENT_HI, TEXT3};
use peerparty_ui_kit::widgets::{self, Kind};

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

pub(super) struct JoinPrompt {
    pub(super) code: String,
    pub(super) focus: bool,
}

/// Voice and invite-acceptance onboarding toggles.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct WelcomeComms {
    pub(super) voice: bool,
    pub(super) public_voice: bool,
    pub(super) auto_accept: bool,
}

pub struct Welcome {
    pub(super) step: WelcomeStep,
    pub(super) name: String,
    pub(super) language: String,
    /// Split screen on this PC: not a setting (that's each game's), but it asks for
    /// Player 2's name, and the last step says how to start it.
    pub(super) split: bool,
    pub(super) player2: String,
    pub(super) friends: bool,
    /// The room Start makes when friends are chosen and there's none yet: made here so
    /// the last step can show and copy its code before anything is saved.
    pub(super) new_room: String,
    /// A friend's code being pasted or typed on the last step, instead of making one.
    pub(super) join: Option<JoinPrompt>,
    /// The player joined a friend's room on the last step (overrides any existing room).
    pub(super) joined: bool,
    pub(super) public: bool,
    pub(super) comms: WelcomeComms,
    /// Run again from Settings: it starts from the settings as they are, and changes
    /// only what is answered differently.
    again: bool,
    phase: ModalPhase,
    step_anim_at: Option<Instant>,
    step_slide_dir: f32,
}

impl Welcome {
    /// The first run: the recommended answers.
    pub fn new(p: &Prefs, backend: &dyn AppBackend) -> Welcome {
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
            comms: WelcomeComms {
                voice: p.voice,
                // Recommended off with strangers, whatever the stored default.
                public_voice: false,
                // On: a public player's invite is asked about whatever this says (the
                // hook's invite.rs never takes one by itself).
                auto_accept: true,
            },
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
    pub fn again(p: &Prefs, backend: &dyn AppBackend) -> Welcome {
        Welcome {
            comms: WelcomeComms {
                voice: p.voice,
                public_voice: p.public_voice,
                auto_accept: p.auto_accept,
            },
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
    pub fn apply(&self, p: &mut Prefs, backend: &dyn AppBackend) -> Option<String> {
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
            p.public_voice = self.comms.public_voice;
        }
        p.voice = self.comms.voice;
        p.auto_accept = self.comms.auto_accept;
        p.internet = !self.again || p.internet || newly_online;
        cleared
    }

    /// Only split screen picked (your network is always on): nothing online to ask
    /// about, so voice and invites keep their recommended answers unasked.
    pub(super) fn split_only(&self) -> bool {
        self.split && !self.friends && !self.public
    }

    /// The room code the last step shows: the one joined here, else the one there is,
    /// else the one Start makes.
    pub(super) fn room_code(&self, p: &Prefs, backend: &dyn AppBackend) -> String {
        if self.joined {
            self.new_room.clone()
        } else if backend.parse_room_code(p.room.trim()).is_some() {
            p.room.trim().to_string()
        } else {
            self.new_room.clone()
        }
    }
}

fn welcome_step_pills(ui: &mut egui::Ui, step: WelcomeStep, slide_pad: i8, width: f32) {
    egui::Frame::new()
        .inner_margin(egui::Margin::symmetric(slide_pad, 0))
        .show(ui, |ui| {
            ui.set_width(width);
            ui.horizontal(|ui| {
                let dt = theme::anim_time();
                for s in WelcomeStep::ALL {
                    let i = s.index();
                    let target_w = if s == step { 26.0 } else { 8.0 };
                    let cur_w = ui.ctx().animate_value_with_time(
                        egui::Id::unique(("welcome-dot", i)),
                        target_w,
                        dt,
                    );
                    let (r, _) = ui.allocate_exact_size(vec2(cur_w, 8.0), Sense::hover());
                    let c = if s <= step {
                        ACCENT_HI
                    } else {
                        Color32::from_white_alpha(40)
                    };
                    if s == step {
                        fx::glow(ui.painter(), r, 4.0, ACCENT.gamma_multiply(0.6), 8.0);
                    }
                    ui.painter().rect_filled(r, 4.0, c);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!("{} / 3", step.index() + 1))
                            .font(theme::strong(11.5))
                            .color(TEXT3),
                    );
                });
            });
        });
}

fn welcome_footer(
    ui: &mut egui::Ui,
    w: &mut Welcome,
    focus_first: &mut bool,
    slide_pad: i8,
    width: f32,
    request_close: &mut Option<bool>,
) {
    egui::Frame::new()
        .inner_margin(egui::Margin::symmetric(slide_pad, 0))
        .show(ui, |ui| {
            ui.set_width(width);
            ui.horizontal(|ui| {
                if w.step == WelcomeStep::Hello {
                    // Skipped on the first run: the recommended answers, as Start
                    // with nothing changed would save (and the name and language
                    // given here). Run again from Settings, Skip changes nothing.
                    if widgets::button(ui, None, t!("welcome.skip"), Kind::Ghost).clicked() {
                        *request_close = Some(!w.again);
                    }
                } else if widgets::button(ui, Some(Icon::Back), t!("common.back"), Kind::Ghost)
                    .clicked()
                {
                    w.back();
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let last = w.step == WelcomeStep::Done;
                    let label = if last {
                        t!("welcome.start")
                    } else {
                        t!("common.next")
                    };
                    let r = widgets::button(
                        ui,
                        Some(if last { Icon::Play } else { Icon::ChevronRight }),
                        label,
                        Kind::Primary,
                    );
                    if w.step != WelcomeStep::Hello {
                        first_focus(&r, focus_first);
                    }
                    if r.clicked() {
                        if let Some(next) = w.step.next() {
                            w.set_step(next);
                            *focus_first = true;
                        } else {
                            *request_close = Some(true);
                        }
                    }
                });
            });
        });
}

fn paint_welcome_chrome(ui: &egui::Ui, shell: egui::layers::ShapeIdx, r: egui::Rect) {
    // The card's own light: a bloom round it and a glow from its top.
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
                peerparty_rt::i18n::set(&self.settings.prefs.language);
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
                    peerparty_ui_kit::nav::scope_trapped(ui, "modal-welcome", |ui| {
                        ui.set_width(scroll_w);
                        ui.set_max_width(scroll_w);
                        welcome_step_pills(ui, w.step, slide_pad, width);
                        if !closing && w.again && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                            request_close = Some(false);
                        }
                        ui.add_space(16.0);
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
                        welcome_footer(
                            ui,
                            &mut w,
                            &mut self.nav.focus_first,
                            slide_pad,
                            width,
                            &mut request_close,
                        );
                    });
                });
                let r = out.response.rect;
                paint_welcome_chrome(ui, shell, r);
                #[cfg(test)]
                ui.ctx()
                    .data_mut(|d| d.insert_temp(super::welcome_steps::tests::card_id(), r));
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
                    peerparty_rt::i18n::set(&self.settings.prefs.language);
                }
                self.settings.onboarded = true;
                self.save_settings();
            }
        } else {
            self.modals.welcome = Some(w);
        }
    }
}
