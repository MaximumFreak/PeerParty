//! Shared UI primitives, option tables, timers, and background helpers used by both the
//! launcher window (`ui/`) and the in-game overlay host (`host/`).

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use egui::{self, Color32, Rect, Stroke, StrokeKind, TextureHandle, TextureOptions, pos2, vec2};

use crate::fx;
use crate::theme::{self, ACCENT, CARD_HI, FIELD, TEXT3, VIOLET};
use peerparty_input::pad;
use peerparty_rt::t;
use peerparty_sys::firewall;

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

/// Pointer movement distance (in logical points) required to exit gamepad navigation mode.
pub const POINTER_EXIT_PAD_DIST: f32 = 8.0;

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
            fx::gradient(
                p,
                rect,
                r,
                false,
                &[
                    (0.0, ACCENT.gamma_multiply(t)),
                    (1.0, theme::mix(ACCENT, VIOLET, 0.5).gamma_multiply(t)),
                ],
            );
            let hi = Rect::from_min_size(
                rect.min + vec2(r * 0.75, 1.0),
                vec2((rect.width() - r * 1.5).max(0.0), 1.0),
            );
            p.rect_filled(hi, 0.5, Color32::from_white_alpha((44.0 * t) as u8));
        }
        p.rect_stroke(
            rect,
            r,
            Stroke::new(
                1.0,
                if hot {
                    theme::line_strong()
                } else {
                    theme::line()
                },
            ),
            StrokeKind::Inside,
        );
    } else {
        p.rect_filled(rect, r, theme::mix(FIELD, CARD_HI, 0.5 + 0.35 * t));
        p.rect_stroke(rect, r, Stroke::new(1.0, theme::line()), StrokeKind::Inside);
    }
    let x = egui::lerp(rect.left() + r..=rect.right() - r, t);
    let knob = pos2(x, rect.center().y);
    let kr = r - 3.5;
    p.circle_filled(
        knob + vec2(0.0, 1.0),
        r - 3.0,
        Color32::from_black_alpha(if enabled { 70 } else { 40 }),
    );
    let knob_col = if enabled {
        theme::mix(Color32::from_gray(200), Color32::WHITE, t)
    } else {
        TEXT3
    };
    p.circle_filled(knob, kr, knob_col);
    if enabled {
        p.circle_filled(
            knob - vec2(kr * 0.25, kr * 0.28),
            kr * 0.35,
            Color32::from_white_alpha(90),
        );
    }
}

/// PeerParty's 3-node brand mark (`icon_art`), rendered crisp at `r`'s pixel size and
/// cached on the egui context so both the launcher window and overlay draw the same icon.
pub fn brand_mark(p: &egui::Painter, r: Rect) {
    let ppp = p.ctx().pixels_per_point();
    let n = (r.width() * ppp).round().max(16.0) as usize;
    let id = egui::Id::unique(("brand_mark", n));
    let tex = p
        .ctx()
        .data(|d| d.get_temp::<TextureHandle>(id))
        .unwrap_or_else(|| {
            let img = egui::ColorImage::from_rgba_unmultiplied(
                [n, n],
                &peerparty_rt::icon_art::icon_rgba(n),
            );
            let tex = p
                .ctx()
                .load_texture(format!("brand_mark_{n}"), img, TextureOptions::LINEAR);
            p.ctx().data_mut(|d| d.insert_temp(id, tex.clone()));
            tex
        });
    let min = pos2((r.min.x * ppp).round() / ppp, (r.min.y * ppp).round() / ppp);
    let r = Rect::from_min_size(min, vec2(n as f32 / ppp, n as f32 / ppp));
    fx::glow(
        p,
        r,
        r.width() * 14.0 / 64.0,
        VIOLET.gamma_multiply(0.30),
        12.0,
    );
    p.image(
        tex.id(),
        r,
        Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
        Color32::WHITE,
    );
}

/// Single-boolean rising-edge latch for polled keys and buttons.
///
/// Tracks whether the input was held on the previous tick so callers can detect
/// `false -> true` transitions via [`Self::update`] or pre-latch high via [`Self::latched`]
/// / [`Self::latch`] to suppress a spurious edge while a key is already held.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EdgeLatch {
    down: bool,
}

impl EdgeLatch {
    /// Creates a new latch with initial pressed state `down`.
    pub const fn new(down: bool) -> Self {
        Self { down }
    }

    /// Creates a latch pre-armed as already pressed so the next `true` poll does not rise.
    pub const fn latched() -> Self {
        Self { down: true }
    }

    /// Returns whether the input is currently recorded as down.
    pub const fn is_down(&self) -> bool {
        self.down
    }

    /// Overwrites the tracked pressed state directly.
    pub fn set(&mut self, down: bool) {
        self.down = down;
    }

    /// Marks the input as held down so a fresh release is required before the next edge.
    pub fn latch(&mut self) {
        self.down = true;
    }

    /// Updates the tracked state and returns `true` on a `false -> true` rising edge.
    pub fn update(&mut self, now: bool) -> bool {
        let rose = now && !self.down;
        self.down = now;
        rose
    }

    /// Returns `true` if `now` would produce a rising edge without mutating the latch.
    pub const fn would_rise(&self, now: bool) -> bool {
        now && !self.down
    }
}

/// Fixed-size array of rising-edge latches for polled hotkey and shortcut tables.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyEdges<const N: usize> {
    down: [bool; N],
}

impl<const N: usize> Default for KeyEdges<N> {
    fn default() -> Self {
        Self::new(false)
    }
}

impl<const N: usize> KeyEdges<N> {
    /// Creates a latch array with every slot initialized to `initial`.
    pub const fn new(initial: bool) -> Self {
        Self { down: [initial; N] }
    }

    /// Creates a latch array with every slot pre-latched as pressed.
    pub const fn latched() -> Self {
        Self::new(true)
    }

    /// Wraps an explicit array of per-slot pressed states.
    pub const fn from_array(down: [bool; N]) -> Self {
        Self { down }
    }

    /// Returns the underlying per-slot pressed states.
    pub const fn as_array(&self) -> &[bool; N] {
        &self.down
    }

    /// Sets every slot to `down`.
    pub fn set_all(&mut self, down: bool) {
        self.down = [down; N];
    }

    /// Pre-latches every slot as pressed.
    pub fn latch_all(&mut self) {
        self.down = [true; N];
    }

    /// Replaces all slot states from `down`.
    pub fn set_from(&mut self, down: [bool; N]) {
        self.down = down;
    }

    /// Pre-latches slot `index` as pressed.
    pub fn latch(&mut self, index: usize) {
        if let Some(slot) = self.down.get_mut(index) {
            *slot = true;
        }
    }

    /// Updates slot `index` and returns `true` on a `false -> true` rising edge.
    pub fn update(&mut self, index: usize, now: bool) -> bool {
        let Some(slot) = self.down.get_mut(index) else {
            return false;
        };
        let rose = now && !*slot;
        *slot = now;
        rose
    }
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
    /// Creates a repeat timer with the given initial delay and subsequent repeat period.
    pub fn with_cadence(initial: Duration, period: Duration) -> Self {
        Self {
            held: None,
            initial,
            period,
        }
    }

    /// Clears the currently tracked held direction and repeat schedule.
    pub fn reset(&mut self) {
        self.held = None;
    }

    /// Returns any repeated direction bits due at `now` for the currently held `dirs`.
    pub fn step(&mut self, dirs: u32, now: Instant) -> u32 {
        match self.held {
            Some((d, t))
                if d == dirs && dirs != 0 && now.saturating_duration_since(t) > self.initial =>
            {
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
    /// No active hold ramp is progressing.
    Idle,
    /// The hold is actively ramping, optionally emitting a haptic pulse this frame.
    Holding(Option<pad::Haptic>),
    /// The hold completed this frame (fires once until released).
    Completed,
}

#[derive(Default)]
enum HoldState {
    #[default]
    Idle,
    Ready {
        target: egui::Id,
    },
    Holding {
        target: egui::Id,
        started: Instant,
        half_ticked: bool,
    },
    Decaying {
        target: egui::Id,
        from: f32,
        at: Instant,
    },
    Latched {
        target: egui::Id,
    },
}

impl HoldState {
    fn target(&self) -> Option<egui::Id> {
        match *self {
            HoldState::Idle => None,
            HoldState::Ready { target }
            | HoldState::Holding { target, .. }
            | HoldState::Decaying { target, .. }
            | HoldState::Latched { target } => Some(target),
        }
    }
}

/// Tracks a controller hold-to-confirm ramp (e.g. holding `A` on a destructive close button)
/// with start + midpoint tactile ticks, a focus-entry release latch (so pre-held `A` never
/// ramps accidentally), per-target reset (preventing cross-button hold/decay bleed), smooth
/// cancel-decay retraction on early release, and a one-shot completion latch until released.
#[derive(Default)]
pub struct HoldConfirm {
    state: HoldState,
}

impl HoldConfirm {
    /// Total duration (in seconds) the button must be held to confirm.
    pub const DURATION_SECS: f32 = 0.55;
    /// Duration (in seconds) of the retract animation after an early release.
    pub const DECAY_SECS: f32 = 0.16;

    /// Resets the hold state back to idle.
    pub fn reset(&mut self) {
        self.state = HoldState::Idle;
    }

    /// Returns the normalized progress (`0.0..=1.0`) of the current hold or decay ramp.
    pub fn progress(&self, now: Instant) -> f32 {
        self.progress_with_effects(now, theme::effects())
    }

    fn progress_with_effects(&self, now: Instant, effects: bool) -> f32 {
        match self.state {
            HoldState::Holding { started, .. } => {
                (now.saturating_duration_since(started).as_secs_f32() / Self::DURATION_SECS)
                    .clamp(0.0, 1.0)
            }
            HoldState::Decaying { from, at, .. } if effects => {
                let t = (now.saturating_duration_since(at).as_secs_f32() / Self::DECAY_SECS)
                    .clamp(0.0, 1.0);
                (from * (1.0 - t)).clamp(0.0, 1.0)
            }
            _ => 0.0,
        }
    }

    /// Whether a hold ramp or cancel-decay retraction is visually animating right now.
    pub fn is_animating(&self, now: Instant) -> bool {
        self.progress(now) > 0.005
    }

    /// Steps the hold state keyed by the focused button's `egui::Id`. If `target` is `None`,
    /// resets everything; if `target` changes to a different button, resets prior ramp/decay
    /// and latches if `active` is already `true` so a carried-over press can never confirm.
    pub fn step_target(
        &mut self,
        target: Option<egui::Id>,
        active: bool,
        now: Instant,
    ) -> HoldStep {
        let Some(id) = target else {
            self.reset();
            return HoldStep::Idle;
        };
        if self.state.target() != Some(id) {
            self.state = if active {
                HoldState::Latched { target: id }
            } else {
                HoldState::Ready { target: id }
            };
            return HoldStep::Idle;
        }
        if !active {
            self.state = match self.state {
                HoldState::Holding { started, .. } => {
                    let prev = (now.saturating_duration_since(started).as_secs_f32()
                        / Self::DURATION_SECS)
                        .clamp(0.0, 1.0);
                    if prev > 0.01 {
                        HoldState::Decaying {
                            target: id,
                            from: prev,
                            at: now,
                        }
                    } else {
                        HoldState::Ready { target: id }
                    }
                }
                HoldState::Decaying { from, at, .. }
                    if now.saturating_duration_since(at).as_secs_f32() < Self::DECAY_SECS =>
                {
                    HoldState::Decaying {
                        target: id,
                        from,
                        at,
                    }
                }
                _ => HoldState::Ready { target: id },
            };
            return HoldStep::Idle;
        }
        match &mut self.state {
            HoldState::Latched { .. } => HoldStep::Idle,
            HoldState::Holding {
                started,
                half_ticked,
                ..
            } => {
                let progress = (now.saturating_duration_since(*started).as_secs_f32()
                    / Self::DURATION_SECS)
                    .clamp(0.0, 1.0);
                if progress >= 1.0 {
                    self.state = HoldState::Latched { target: id };
                    return HoldStep::Completed;
                }
                let haptic = if progress >= 0.5 && !*half_ticked {
                    *half_ticked = true;
                    Some(pad::Haptic::Tick)
                } else {
                    None
                };
                HoldStep::Holding(haptic)
            }
            HoldState::Idle | HoldState::Ready { .. } | HoldState::Decaying { .. } => {
                self.state = HoldState::Holding {
                    target: id,
                    started: now,
                    half_ticked: false,
                };
                HoldStep::Holding(Some(pad::Haptic::Tick))
            }
        }
    }
}

/// Runs `firewall::fix_or_open` off the UI/host thread, notifying `on_done` when it finishes.
pub fn spawn_firewall_fix(
    peerparty: PathBuf,
    exe: PathBuf,
    public: bool,
    on_done: impl FnOnce() + Send + 'static,
) -> Receiver<(String, bool)> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let _ = tx.send(firewall::fix_or_open(&peerparty, &exe, public));
        on_done();
    });
    rx
}

/// Shared height of the compact bottom hint bar across launcher shell and Layout Studio.
pub const BOTTOM_BAR_H: f32 = 34.0;

/// Minimum gap between overlay/studio repaints (~144 Hz cap).
pub const FRAME_GAP: Duration = Duration::from_millis(7);

/// The overlay's scale on a game `height` pixels tall, with the player's own on top.
pub fn scale_for(height: f32, overlay_scale: f32) -> f32 {
    let base = if height.is_finite() {
        (height / 900.0).clamp(0.8, 3.0)
    } else {
        1.0
    };
    let user = if overlay_scale.is_finite() {
        overlay_scale.clamp(0.75, 1.5)
    } else {
        1.0
    };
    base * user
}

/// Renders a vertical subtle separator of default height (22px) in top bars.
pub fn top_bar_divider(ui: &mut egui::Ui) {
    top_bar_divider_h(ui, 22.0);
}

/// Renders a vertical subtle separator of height `h` for compact horizontal toolbars or text bars.
pub fn top_bar_divider_h(ui: &mut egui::Ui, h: f32) {
    let (r, _) = ui.allocate_exact_size(vec2(9.0, h), egui::Sense::hover());
    ui.painter().rect_filled(
        Rect::from_center_size(r.center(), vec2(1.0, (h - 4.0).max(8.0))),
        0.0,
        theme::line_strong(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edge_latch_detects_rising_edges_and_respects_initial_latch() {
        let mut e = EdgeLatch::default();
        assert!(!e.is_down());
        assert!(!e.would_rise(false));
        assert!(e.would_rise(true));
        // Still unmutated after `would_rise`.
        assert!(!e.is_down());
        assert!(e.update(true));
        assert!(e.is_down());
        // Holding stays quiet.
        assert!(!e.would_rise(true));
        assert!(!e.update(true));
        // Release re-arms.
        assert!(!e.update(false));
        assert!(!e.is_down());
        assert!(e.update(true));

        // Pre-latched state suppresses held key until released.
        let mut latched = EdgeLatch::latched();
        assert!(latched.is_down());
        assert!(!latched.update(true));
        assert!(!latched.update(false));
        assert!(latched.update(true));

        latched.set(false);
        assert!(!latched.is_down());
        latched.latch();
        assert!(latched.is_down());
        assert!(!latched.update(true));
    }

    #[test]
    fn key_edges_tracks_independent_slots_and_latched_defaults() {
        let mut keys = KeyEdges::<4>::latched();
        assert_eq!(keys.as_array(), &[true; 4]);
        // Held keys on initial latched state do not fire.
        assert!(!keys.update(0, true));
        assert!(!keys.update(1, true));
        // Releasing slot 0 re-arms only slot 0.
        assert!(!keys.update(0, false));
        assert!(keys.update(0, true));
        assert!(!keys.update(0, true));
        assert!(!keys.update(1, true));

        // Latching all suppresses subsequent held polls across every slot.
        keys.set_all(false);
        assert_eq!(keys.as_array(), &[false; 4]);
        keys.latch(2);
        assert_eq!(keys.as_array(), &[false, false, true, false]);
        assert!(!keys.update(2, true));
        assert!(keys.update(3, true));

        keys.set_from([true, false, true, false]);
        assert_eq!(keys.as_array(), &[true, false, true, false]);
        keys.latch_all();
        assert_eq!(keys.as_array(), &[true; 4]);
    }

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
        let mut page =
            RepeatTimer::with_cadence(Duration::from_millis(360), Duration::from_millis(240));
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
        assert_eq!(
            h.step_target(Some(btn_a), true, t0),
            HoldStep::Holding(Some(pad::Haptic::Tick))
        );

        // Releasing early triggers smooth cancel-decay retraction when effects are on,
        // and snaps to 0 immediately when reduced motion disables effects.
        assert_eq!(
            h.step_target(Some(btn_a), false, t0 + Duration::from_millis(120)),
            HoldStep::Idle
        );
        let decay_mid = h.progress_with_effects(t0 + Duration::from_millis(160), true);
        assert!(
            decay_mid > 0.0 && decay_mid < 0.25,
            "expected smooth cancel-decay, got {decay_mid}"
        );
        assert_eq!(
            h.progress_with_effects(t0 + Duration::from_millis(160), false),
            0.0
        );
        assert_eq!(
            h.progress_with_effects(t0 + Duration::from_millis(300), true),
            0.0
        );
        assert!(!h.is_animating(t0 + Duration::from_millis(300)));

        // Full hold emits start tick -> midpoint tick at >=50% -> Completed once at >=550ms.
        let t1 = t0 + Duration::from_millis(350);
        assert_eq!(
            h.step_target(Some(btn_a), true, t1),
            HoldStep::Holding(Some(pad::Haptic::Tick))
        );
        assert_eq!(
            h.step_target(Some(btn_a), true, t1 + Duration::from_millis(300)),
            HoldStep::Holding(Some(pad::Haptic::Tick))
        );
        let mid_p = h.progress(t1 + Duration::from_millis(300));
        assert!((0.5..1.0).contains(&mid_p));
        // Subsequent mid-hold frame does not re-emit midpoint tick.
        assert_eq!(
            h.step_target(Some(btn_a), true, t1 + Duration::from_millis(400)),
            HoldStep::Holding(None)
        );
        assert_eq!(
            h.step_target(Some(btn_a), true, t1 + Duration::from_millis(560)),
            HoldStep::Completed
        );
        // Continuing to hold after completion never double-fires.
        assert_eq!(
            h.step_target(Some(btn_a), true, t1 + Duration::from_millis(900)),
            HoldStep::Idle
        );
        // Releasing re-arms for a future confirmation.
        assert_eq!(
            h.step_target(Some(btn_a), false, t1 + Duration::from_millis(950)),
            HoldStep::Idle
        );
        assert_eq!(
            h.step_target(Some(btn_a), true, t1 + Duration::from_millis(1000)),
            HoldStep::Holding(Some(pad::Haptic::Tick))
        );

        // Switching directly to a different danger button while holding resets progress and latches until released.
        assert_eq!(
            h.step_target(Some(btn_b), true, t1 + Duration::from_millis(1450)),
            HoldStep::Idle
        );
        assert_eq!(h.progress(t1 + Duration::from_millis(1450)), 0.0);
        assert_eq!(
            h.step_target(Some(btn_b), true, t1 + Duration::from_millis(2100)),
            HoldStep::Idle
        );
        assert_eq!(
            h.step_target(Some(btn_b), false, t1 + Duration::from_millis(2150)),
            HoldStep::Idle
        );
        assert_eq!(
            h.step_target(Some(btn_b), true, t1 + Duration::from_millis(2200)),
            HoldStep::Holding(Some(pad::Haptic::Tick))
        );

        // Losing focus resets cleanly.
        assert_eq!(
            h.step_target(None, true, t1 + Duration::from_millis(2250)),
            HoldStep::Idle
        );
        assert_eq!(h.progress(t1 + Duration::from_millis(2250)), 0.0);
    }

    #[test]
    fn scale_for_sanitizes_zero_negative_and_non_finite_inputs() {
        assert_eq!(scale_for(900.0, 1.0), 1.0);
        assert_eq!(scale_for(900.0, 0.0), 0.75);
        assert_eq!(scale_for(900.0, -2.0), 0.75);
        assert_eq!(scale_for(900.0, 5.0), 1.5);
        assert_eq!(scale_for(900.0, f32::NAN), 1.0);
        assert_eq!(scale_for(900.0, f32::INFINITY), 1.0);
        assert_eq!(scale_for(f32::NAN, 1.25), 1.25);
        assert!(scale_for(0.0, 0.0) > 0.0);
    }
}
