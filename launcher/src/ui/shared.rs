//! Shared UI primitives, option tables, timers, and background helpers used by both the
//! launcher window (`ui/`) and the in-game overlay host (`host/`).

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, Rect, Stroke, StrokeKind, TextureHandle, TextureOptions, pos2, vec2};

use crate::firewall;
use crate::host::pad;
use crate::t;
use crate::ui::fx;
use crate::ui::theme::{self, ACCENT, CARD_HI, FIELD, TEXT3, VIOLET};

/// Controller glyph style values, in display/cycle order.
pub const GLYPH_VALUES: [&str; 4] = ["auto", "xbox", "playstation", "nintendo"];

/// Translated label for a `glyphs` value.
pub fn glyph_label(value: &str) -> &'static str {
    match value {
        "xbox" => "Xbox",
        "playstation" => "PlayStation",
        "nintendo" => "Nintendo",
        _ => t!("settings.glyphs_auto"),
    }
}

/// Overlay scale presets (75% to 150% in 12.5% steps).
pub const OVERLAY_SCALES: [f32; 7] = [0.75, 0.875, 1.0, 1.125, 1.25, 1.375, 1.5];

/// Opening hotkeys in `Prefs.hotkeys` order: `(display_label, i18n_sub_key)`.
pub const HOTKEY_LABELS: [(&str, &str); 4] = [
    ("Shift+Tab", "settings.key_steam"),
    ("Shift+F3", "settings.key_epic"),
    ("Shift+F1", "settings.key_ea"),
    ("Shift+F2", "settings.key_ubisoft"),
];

/// Paints PeerParty's toggle switch pill at `rect` (`t` in `0.0..=1.0`, `hot` highlighted,
/// `enabled` controls active vs. muted disabled rendering).
pub fn paint_switch(p: &egui::Painter, rect: Rect, t: f32, hot: bool, enabled: bool) {
    let r = rect.height() / 2.0;
    if enabled {
        if t > 0.0 {
            fx::glow(p, rect, r, ACCENT.gamma_multiply(0.30 * t), 8.0);
        }
        p.rect_filled(rect, r, theme::mix(FIELD, ACCENT, t));
        if t > 0.0 {
            fx::gradient(p, rect, r, false, &[(0.0, ACCENT.gamma_multiply(t)), (1.0, theme::mix(ACCENT, VIOLET, 0.5).gamma_multiply(t))]);
            let hi = Rect::from_min_size(rect.min + vec2(r * 0.75, 1.0), vec2((rect.width() - r * 1.5).max(0.0), 1.0));
            p.rect_filled(hi, 0.5, Color32::from_white_alpha((44.0 * t) as u8));
        }
        p.rect_stroke(rect, r, Stroke::new(1.0, if hot { theme::line_strong() } else { theme::line() }), StrokeKind::Inside);
    } else {
        p.rect_filled(rect, r, theme::mix(FIELD, CARD_HI, 0.5 + 0.35 * t));
        p.rect_stroke(rect, r, Stroke::new(1.0, theme::line()), StrokeKind::Inside);
    }
    let x = egui::lerp(rect.left() + r..=rect.right() - r, t);
    let knob = pos2(x, rect.center().y);
    let kr = r - 3.5;
    p.circle_filled(knob + vec2(0.0, 1.0), r - 3.0, Color32::from_black_alpha(if enabled { 70 } else { 40 }));
    let knob_col = if enabled { theme::mix(Color32::from_gray(200), Color32::WHITE, t) } else { TEXT3 };
    p.circle_filled(knob, kr, knob_col);
    if enabled {
        p.circle_filled(knob - vec2(kr * 0.25, kr * 0.28), kr * 0.35, Color32::from_white_alpha(90));
    }
}

/// PeerParty's 3-node brand mark (`icon_art`), rendered crisp at `r`'s pixel size and
/// cached on the egui context so both the launcher window and overlay draw the same icon.
pub fn brand_mark(p: &egui::Painter, r: Rect) {
    let ppp = p.ctx().pixels_per_point();
    let n = (r.width() * ppp).round().max(16.0) as usize;
    let id = egui::Id::unique(("brand_mark", n));
    let tex = p.ctx().data(|d| d.get_temp::<TextureHandle>(id)).unwrap_or_else(|| {
        let img = egui::ColorImage::from_rgba_unmultiplied([n, n], &crate::icon_art::icon_rgba(n));
        let tex = p.ctx().load_texture(format!("brand_mark_{n}"), img, TextureOptions::LINEAR);
        p.ctx().data_mut(|d| d.insert_temp(id, tex.clone()));
        tex
    });
    let min = pos2((r.min.x * ppp).round() / ppp, (r.min.y * ppp).round() / ppp);
    let r = Rect::from_min_size(min, vec2(n as f32 / ppp, n as f32 / ppp));
    fx::glow(p, r, r.width() * 14.0 / 64.0, VIOLET.gamma_multiply(0.30), 12.0);
    p.image(tex.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
}

/// D-pad / stick / trigger repeat timer: fires once after `initial`, then every `period`
/// while the exact same bitmask stays held.
pub struct RepeatTimer {
    held: Option<(u32, Instant)>,
    initial: Duration,
    period: Duration,
}

impl Default for RepeatTimer {
    fn default() -> Self {
        Self::with_cadence(Duration::from_millis(400), Duration::from_millis(110))
    }
}

impl RepeatTimer {
    pub fn with_cadence(initial: Duration, period: Duration) -> Self {
        Self { held: None, initial, period }
    }

    pub fn reset(&mut self) {
        self.held = None;
    }

    /// Returns any repeated direction bits due at `now` for the currently held `dirs`.
    pub fn step(&mut self, dirs: u32, now: Instant) -> u32 {
        match self.held {
            Some((d, t)) if d == dirs && dirs != 0 && now.saturating_duration_since(t) > self.initial => {
                self.held = Some((d, t + self.period));
                dirs
            }
            Some((d, _)) if d == dirs => 0,
            _ => {
                self.held = (dirs != 0).then_some((dirs, now));
                0
            }
        }
    }
}

/// Outcome of one frame of a controller hold-to-confirm destructive guardrail.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HoldStep {
    Idle,
    Holding(Option<pad::Haptic>),
    Completed,
}

/// Tracks a controller hold-to-confirm ramp (e.g. holding `A` on a destructive close button)
/// with start + midpoint tactile ticks, a focus-entry release latch (so pre-held `A` never
/// ramps accidentally), per-target reset (preventing cross-button hold/decay bleed), smooth
/// cancel-decay retraction on early release, and a one-shot completion latch until released.
#[derive(Default)]
pub struct HoldConfirm {
    target: Option<egui::Id>,
    started: Option<Instant>,
    decay: Option<(f32, Instant)>,
    half_ticked: bool,
    fired: bool,
}

impl HoldConfirm {
    pub const DURATION_SECS: f32 = 0.55;
    pub const DECAY_SECS: f32 = 0.16;

    pub fn reset(&mut self) {
        self.target = None;
        self.started = None;
        self.decay = None;
        self.half_ticked = false;
        self.fired = false;
    }

    pub fn progress(&self, now: Instant) -> f32 {
        self.progress_with_effects(now, theme::effects())
    }

    fn progress_with_effects(&self, now: Instant, effects: bool) -> f32 {
        if let Some(start) = self.started && !self.fired {
            return (now.saturating_duration_since(start).as_secs_f32() / Self::DURATION_SECS).clamp(0.0, 1.0);
        }
        if let Some((from, at)) = self.decay && effects {
            let t = (now.saturating_duration_since(at).as_secs_f32() / Self::DECAY_SECS).clamp(0.0, 1.0);
            return (from * (1.0 - t)).clamp(0.0, 1.0);
        }
        0.0
    }

    /// Whether a hold ramp or cancel-decay retraction is visually animating right now.
    pub fn is_animating(&self, now: Instant) -> bool {
        self.progress(now) > 0.005
    }

    /// Steps the hold state keyed by the focused button's `egui::Id`. If `target` is `None`,
    /// resets everything; if `target` changes to a different button, resets prior ramp/decay
    /// and latches if `active` is already `true` so a carried-over press can never confirm.
    pub fn step_target(&mut self, target: Option<egui::Id>, active: bool, now: Instant) -> HoldStep {
        let Some(id) = target else {
            self.reset();
            return HoldStep::Idle;
        };
        if self.target != Some(id) {
            self.target = Some(id);
            self.started = None;
            self.decay = None;
            self.half_ticked = false;
            if active {
                self.fired = true;
                return HoldStep::Idle;
            }
            self.fired = false;
        }
        if !active {
            if let Some(start) = self.started.take() && !self.fired {
                let prev = (now.saturating_duration_since(start).as_secs_f32() / Self::DURATION_SECS).clamp(0.0, 1.0);
                self.decay = (prev > 0.01).then_some((prev, now));
            } else if self.decay.is_some_and(|(_, at)| now.saturating_duration_since(at).as_secs_f32() >= Self::DECAY_SECS) {
                self.decay = None;
            }
            self.half_ticked = false;
            self.fired = false;
            return HoldStep::Idle;
        }
        if self.fired {
            return HoldStep::Idle;
        }
        let Some(start) = self.started else {
            self.started = Some(now);
            self.decay = None;
            self.half_ticked = false;
            return HoldStep::Holding(Some(pad::Haptic::Tick));
        };
        let progress = (now.saturating_duration_since(start).as_secs_f32() / Self::DURATION_SECS).clamp(0.0, 1.0);
        if progress >= 1.0 {
            self.fired = true;
            self.decay = None;
            return HoldStep::Completed;
        }
        let haptic = if progress >= 0.5 && !self.half_ticked {
            self.half_ticked = true;
            Some(pad::Haptic::Tick)
        } else {
            None
        };
        HoldStep::Holding(haptic)
    }
}

/// Runs `firewall::fix_or_open` off the UI/host thread, notifying `on_done` when it finishes.
pub fn spawn_firewall_fix(peerparty: PathBuf, exe: PathBuf, public: bool, on_done: impl FnOnce() + Send + 'static) -> Receiver<(String, bool)> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let _ = tx.send(firewall::fix_or_open(&peerparty, &exe, public));
        on_done();
    });
    rx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeat_timer_fires_after_initial_delay_and_period() {
        let mut r = RepeatTimer::default();
        let t0 = Instant::now();
        assert_eq!(r.step(1, t0), 0);
        assert_eq!(r.step(1, t0 + Duration::from_millis(350)), 0);
        assert_eq!(r.step(1, t0 + Duration::from_millis(401)), 1);
        assert_eq!(r.step(1, t0 + Duration::from_millis(480)), 0);
        assert_eq!(r.step(1, t0 + Duration::from_millis(515)), 1);
        // Changing direction resets the initial wait.
        assert_eq!(r.step(2, t0 + Duration::from_millis(520)), 0);
        assert_eq!(r.step(2, t0 + Duration::from_millis(700)), 0);
        r.reset();
        assert_eq!(r.step(0, t0 + Duration::from_millis(800)), 0);

        // Custom slower cadence for LT/RT page jumps.
        let mut page = RepeatTimer::with_cadence(Duration::from_millis(360), Duration::from_millis(240));
        assert_eq!(page.step(2, t0), 0);
        assert_eq!(page.step(2, t0 + Duration::from_millis(300)), 0);
        assert_eq!(page.step(2, t0 + Duration::from_millis(361)), 2);
        assert_eq!(page.step(2, t0 + Duration::from_millis(550)), 0);
        assert_eq!(page.step(2, t0 + Duration::from_millis(605)), 2);
    }

    #[test]
    fn hold_confirm_ramps_emits_haptics_and_resets_on_release() {
        let mut h = HoldConfirm::default();
        let t0 = Instant::now();
        let btn_a = egui::Id::unique("danger-a");
        let btn_b = egui::Id::unique("danger-b");
        assert_eq!(h.step_target(Some(btn_a), false, t0), HoldStep::Idle);
        assert_eq!(h.progress(t0), 0.0);

        // First press emits initial tick at progress 0.
        assert_eq!(h.step_target(Some(btn_a), true, t0), HoldStep::Holding(Some(pad::Haptic::Tick)));

        // Releasing early triggers smooth cancel-decay retraction when effects are on,
        // and snaps to 0 immediately when reduced motion disables effects.
        assert_eq!(h.step_target(Some(btn_a), false, t0 + Duration::from_millis(120)), HoldStep::Idle);
        let decay_mid = h.progress_with_effects(t0 + Duration::from_millis(160), true);
        assert!(decay_mid > 0.0 && decay_mid < 0.25, "expected smooth cancel-decay, got {decay_mid}");
        assert_eq!(h.progress_with_effects(t0 + Duration::from_millis(160), false), 0.0);
        assert_eq!(h.progress_with_effects(t0 + Duration::from_millis(300), true), 0.0);
        assert!(!h.is_animating(t0 + Duration::from_millis(300)));

        // Full hold emits start tick -> midpoint tick at >=50% -> Completed once at >=550ms.
        let t1 = t0 + Duration::from_millis(350);
        assert_eq!(h.step_target(Some(btn_a), true, t1), HoldStep::Holding(Some(pad::Haptic::Tick)));
        assert_eq!(h.step_target(Some(btn_a), true, t1 + Duration::from_millis(300)), HoldStep::Holding(Some(pad::Haptic::Tick)));
        let mid_p = h.progress(t1 + Duration::from_millis(300));
        assert!(mid_p >= 0.5 && mid_p < 1.0);
        // Subsequent mid-hold frame does not re-emit midpoint tick.
        assert_eq!(h.step_target(Some(btn_a), true, t1 + Duration::from_millis(400)), HoldStep::Holding(None));
        assert_eq!(h.step_target(Some(btn_a), true, t1 + Duration::from_millis(560)), HoldStep::Completed);
        // Continuing to hold after completion never double-fires.
        assert_eq!(h.step_target(Some(btn_a), true, t1 + Duration::from_millis(900)), HoldStep::Idle);
        // Releasing re-arms for a future confirmation.
        assert_eq!(h.step_target(Some(btn_a), false, t1 + Duration::from_millis(950)), HoldStep::Idle);
        assert_eq!(h.step_target(Some(btn_a), true, t1 + Duration::from_millis(1000)), HoldStep::Holding(Some(pad::Haptic::Tick)));

        // Switching directly to a different danger button while holding resets progress and latches until released.
        assert_eq!(h.step_target(Some(btn_b), true, t1 + Duration::from_millis(1450)), HoldStep::Idle);
        assert_eq!(h.progress(t1 + Duration::from_millis(1450)), 0.0);
        assert_eq!(h.step_target(Some(btn_b), true, t1 + Duration::from_millis(2100)), HoldStep::Idle);
        assert_eq!(h.step_target(Some(btn_b), false, t1 + Duration::from_millis(2150)), HoldStep::Idle);
        assert_eq!(h.step_target(Some(btn_b), true, t1 + Duration::from_millis(2200)), HoldStep::Holding(Some(pad::Haptic::Tick)));

        // Losing focus resets cleanly.
        assert_eq!(h.step_target(None, true, t1 + Duration::from_millis(2250)), HoldStep::Idle);
        assert_eq!(h.progress(t1 + Duration::from_millis(2250)), 0.0);
    }
}
