//! The visual "Input Stage" modal: live hardware dock (Keyboards, Mice, Controllers) with
//! Touch-to-Identify activity glow, color-coded instance cards supporting completely
//! independent Keyboard & Mouse assignment (including splitting a keyboard and mouse across
//! different instances), stacked 0..=8 controller ports per instance, quick presets, a
//! "Press to Assign All" guided wizard, and an expandable Live Input Monitor.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use eframe::egui::{self, Align2, Color32, CornerRadius, Margin, Rect, Sense, Stroke, pos2, vec2};
use peerparty_protocol::input_shm::MAX_PADS_PER_INSTANCE;

use super::icons::Icon;
use super::store::GameOptions;
use super::theme::{self, ACCENT, ACCENT_HI, GOOD, TEXT, TEXT2, TEXT3, WARN};
use super::{fx, widgets};
use crate::host::input_hub::{self, KbmDeviceInfo, KbmKind};
use crate::host::layout_studio::PLAYER_COLORS;
use crate::host::pad::{DeviceInfo, DevicePin};
use crate::launch::{InstanceInputMode, InstanceInputs, KbmDeviceBinding, PadPortBinding, SplitScreen};
use crate::t;

/// A physical device on the Input Stage dock that can be assigned to any instance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StageDevice {
    Keyboard { key: u64, label: String },
    Mouse { key: u64, label: String },
    Pad { pin: DevicePin, token: String, label: String },
}

impl StageDevice {
    pub fn name_entry(&self) -> (String, String) {
        match self {
            StageDevice::Keyboard { key, label } => (format!("kb:{key:016x}"), label.clone()),
            StageDevice::Mouse { key, label } => (format!("mouse:{key:016x}"), label.clone()),
            StageDevice::Pad { token, label, .. } => (token.clone(), label.clone()),
        }
    }
}

/// Guided "Press to Assign All" walkthrough state.
#[derive(Clone, Debug, Default)]
struct WizardState {
    slot: usize,
    kbm_seen_active: HashMap<u64, bool>,
    last_pad_id: Option<String>,
    pad_armed: bool,
}

/// Interactive Input Stage modal state held on `App` while open.
pub struct InputStage {
    pub game_key: String,
    pub game_name: String,
    selected: Option<StageDevice>,
    wizard: Option<WizardState>,
    show_monitor: bool,
    /// Snapshot of player count when opened.
    count: usize,
    opened_at: Instant,
    closing_at: Option<Instant>,
    /// Moves controller/keyboard focus into the modal's primary control on open or recovery.
    focus_first: bool,
    /// Frame-rate-independent vertical scroll velocity (points/sec) from right stick.
    pub pad_scroll_vel: f32,
}

impl InputStage {
    pub fn open(game_key: String, game_name: String, count: usize) -> InputStage {
        input_hub::ensure_kbm_monitor();
        InputStage {
            game_key,
            game_name,
            selected: None,
            wizard: None,
            show_monitor: false,
            count: count.clamp(2, SplitScreen::MAX_INSTANCES as usize),
            opened_at: Instant::now(),
            closing_at: None,
            focus_first: true,
            pad_scroll_vel: 0.0,
        }
    }

    pub fn request_focus_first(&mut self) {
        self.focus_first = true;
    }

    pub fn begin_close(&mut self) {
        self.closing_at.get_or_insert_with(Instant::now);
    }

    pub fn is_closing(&self) -> bool {
        self.closing_at.is_some()
    }

    pub fn wizard_active(&self) -> bool {
        self.wizard.is_some()
    }

    /// Steps through the modal's staged Esc/B hierarchy (wizard -> selected device -> close).
    /// Returns `true` when the modal itself should begin closing.
    pub fn dismiss_step(&mut self) -> bool {
        if self.wizard.take().is_some() {
            return false;
        }
        if self.selected.take().is_some() {
            return false;
        }
        true
    }
}

/// Pure helper: assigns `dev` to instance `target`, deduplicating it from all other
/// instances while keeping Keyboard, Mouse, and Controller slots completely independent.
pub fn assign_device_to_instance(profiles: &mut [InstanceInputs], target: usize, dev: &StageDevice) {
    if target >= profiles.len() {
        return;
    }
    match dev {
        StageDevice::Keyboard { key, .. } => {
            for (i, p) in profiles.iter_mut().enumerate() {
                if i != target && p.keyboard == KbmDeviceBinding::Pinned(*key) {
                    p.keyboard = KbmDeviceBinding::None;
                    if p.mode != InstanceInputMode::WatchOnly && p.mouse == KbmDeviceBinding::None && p.pads.is_empty() {
                        *p = InstanceInputs::auto();
                    }
                }
            }
            profiles[target].keyboard = KbmDeviceBinding::Pinned(*key);
            profiles[target].mode = InstanceInputMode::Custom;
        }
        StageDevice::Mouse { key, .. } => {
            for (i, p) in profiles.iter_mut().enumerate() {
                if i != target && p.mouse == KbmDeviceBinding::Pinned(*key) {
                    p.mouse = KbmDeviceBinding::None;
                    if p.mode != InstanceInputMode::WatchOnly && p.keyboard == KbmDeviceBinding::None && p.pads.is_empty() {
                        *p = InstanceInputs::auto();
                    }
                }
            }
            profiles[target].mouse = KbmDeviceBinding::Pinned(*key);
            profiles[target].mode = InstanceInputMode::Custom;
        }
        StageDevice::Pad { pin, .. } => {
            for (i, p) in profiles.iter_mut().enumerate() {
                if i != target {
                    let was_single_pad_only = p.pads.len() == 1
                        && p.keyboard == KbmDeviceBinding::Shared
                        && p.mouse == KbmDeviceBinding::Shared;
                    let before = p.pads.len();
                    p.pads.retain(|b| !matches!(b, PadPortBinding::Pinned(existing) if existing == pin));
                    if p.pads.len() != before
                        && p.pads.is_empty()
                        && p.mode != InstanceInputMode::WatchOnly
                        && (was_single_pad_only || (p.keyboard == KbmDeviceBinding::None && p.mouse == KbmDeviceBinding::None))
                    {
                        *p = InstanceInputs::auto();
                    }
                }
            }
            let dest = &mut profiles[target];
            dest.mode = InstanceInputMode::Custom;
            if dest.pads.iter().any(|b| matches!(b, PadPortBinding::Pinned(existing) if existing == pin)) {
                return;
            }
            if let Some(slot) = dest.pads.iter_mut().find(|b| matches!(b, PadPortBinding::Auto | PadPortBinding::AnyPad)) {
                *slot = PadPortBinding::Pinned(*pin);
            } else if dest.pads.len() < MAX_PADS_PER_INSTANCE {
                dest.pads.push(PadPortBinding::Pinned(*pin));
            }
        }
    }
}

/// Pure helper: removes `dev` from instance `target` without disturbing its other slots.
/// When clearing `dev` leaves no explicit bindings (and not `WatchOnly`), resets the slot
/// cleanly to `InstanceInputs::auto()`.
pub fn unassign_device_from_instance(profiles: &mut [InstanceInputs], target: usize, dev: &StageDevice) {
    let Some(p) = profiles.get_mut(target) else {
        return;
    };
    let pads_default = p.pads.is_empty() || p.pads == [PadPortBinding::Auto];
    match dev {
        StageDevice::Keyboard { key, .. } => {
            if p.keyboard == KbmDeviceBinding::Pinned(*key) {
                p.keyboard = KbmDeviceBinding::None;
                if p.mode != InstanceInputMode::WatchOnly {
                    if (p.mouse == KbmDeviceBinding::None && p.pads.is_empty())
                        || (p.mouse == KbmDeviceBinding::Shared && pads_default)
                    {
                        *p = InstanceInputs::auto();
                    } else {
                        p.mode = InstanceInputMode::Custom;
                    }
                }
            }
        }
        StageDevice::Mouse { key, .. } => {
            if p.mouse == KbmDeviceBinding::Pinned(*key) {
                p.mouse = KbmDeviceBinding::None;
                if p.mode != InstanceInputMode::WatchOnly {
                    if (p.keyboard == KbmDeviceBinding::None && p.pads.is_empty())
                        || (p.keyboard == KbmDeviceBinding::Shared && pads_default)
                    {
                        *p = InstanceInputs::auto();
                    } else {
                        p.mode = InstanceInputMode::Custom;
                    }
                }
            }
        }
        StageDevice::Pad { pin, .. } => {
            let before = p.pads.len();
            let was_single_pad_only = p.pads.len() == 1
                && p.keyboard == KbmDeviceBinding::Shared
                && p.mouse == KbmDeviceBinding::Shared;
            p.pads.retain(|b| !matches!(b, PadPortBinding::Pinned(existing) if existing == pin));
            if p.pads.len() != before && p.mode != InstanceInputMode::WatchOnly {
                if p.pads.is_empty()
                    && (was_single_pad_only || (p.keyboard == KbmDeviceBinding::None && p.mouse == KbmDeviceBinding::None))
                {
                    *p = InstanceInputs::auto();
                } else {
                    p.mode = InstanceInputMode::Custom;
                }
            }
        }
    }
}

/// Pure helper: applies the "Split KB/M" preset, assigning distinct detected keyboards
/// and mice 1-to-1 across instances (leaving remaining instances as `Auto`).
pub fn apply_preset_split_kbm(count: usize, kbm: &[KbmDeviceInfo]) -> Vec<InstanceInputs> {
    let kbs: Vec<&KbmDeviceInfo> = kbm.iter().filter(|d| d.kind == KbmKind::Keyboard).collect();
    let mice: Vec<&KbmDeviceInfo> = kbm.iter().filter(|d| d.kind == KbmKind::Mouse).collect();
    (0..count)
        .map(|i| {
            let keyboard = kbs.get(i).map_or(KbmDeviceBinding::None, |d| KbmDeviceBinding::Pinned(d.key));
            let mouse = mice.get(i).map_or(KbmDeviceBinding::None, |d| KbmDeviceBinding::Pinned(d.key));
            if keyboard == KbmDeviceBinding::None && mouse == KbmDeviceBinding::None {
                InstanceInputs::auto()
            } else {
                InstanceInputs { keyboard, mouse, pads: Vec::new(), mode: InstanceInputMode::Custom }
            }
        })
        .collect()
}

/// Pure helper: applies the "2 Pads / Player" preset for games with native local co-op
/// inside each split-screen instance.
pub fn apply_preset_two_pads(count: usize) -> Vec<InstanceInputs> {
    (0..count)
        .map(|_| InstanceInputs {
            keyboard: KbmDeviceBinding::Shared,
            mouse: KbmDeviceBinding::Shared,
            pads: vec![PadPortBinding::AnyPad, PadPortBinding::AnyPad],
            mode: InstanceInputMode::Custom,
        })
        .collect()
}

/// Pure helper: applies the "Controllers Only" preset (no KB/M forwarded to any copy).
pub fn apply_preset_pads_only(count: usize) -> Vec<InstanceInputs> {
    (0..count)
        .map(|_| InstanceInputs {
            keyboard: KbmDeviceBinding::None,
            mouse: KbmDeviceBinding::None,
            pads: vec![PadPortBinding::AnyPad],
            mode: InstanceInputMode::Custom,
        })
        .collect()
}

/// Compact human-readable device summary chips for a game card or Layout Studio pill.
pub fn profile_chips(profile: &InstanceInputs, names: &HashMap<String, String>, pads: &[DeviceInfo], kbm: &[KbmDeviceInfo]) -> Vec<(Icon, String, Color32)> {
    if profile.mode == InstanceInputMode::WatchOnly {
        return vec![(Icon::Hidden, t!("input_stage.watch_only").to_string(), TEXT3)];
    }
    if profile.is_auto() {
        return vec![(Icon::Bolt, t!("game.input_auto").to_string(), ACCENT_HI)];
    }
    let mut chips = Vec::new();
    match profile.keyboard {
        KbmDeviceBinding::Pinned(key) => {
            let label = kbm_label(key, KbmKind::Keyboard, kbm, names);
            chips.push((Icon::Keyboard, label, ACCENT_HI));
        }
        KbmDeviceBinding::Shared if profile.mouse == KbmDeviceBinding::Shared && profile.pads.is_empty() => {
            chips.push((Icon::Keyboard, t!("game.input_kbm").to_string(), TEXT2));
            return chips;
        }
        KbmDeviceBinding::Shared => {
            chips.push((Icon::Keyboard, t!("input_stage.kb_shared").to_string(), TEXT2));
        }
        KbmDeviceBinding::None => {}
    }
    match profile.mouse {
        KbmDeviceBinding::Pinned(key) => {
            let label = kbm_label(key, KbmKind::Mouse, kbm, names);
            chips.push((Icon::Mouse, label, ACCENT_HI));
        }
        KbmDeviceBinding::Shared => {
            chips.push((Icon::Mouse, t!("input_stage.mouse_shared").to_string(), TEXT2));
        }
        KbmDeviceBinding::None => {}
    }
    for port in &profile.pads {
        match port {
            PadPortBinding::Auto => chips.push((Icon::Gamepad, t!("game.input_auto").to_string(), TEXT2)),
            PadPortBinding::AnyPad => chips.push((Icon::Gamepad, t!("game.input_any_pad").to_string(), TEXT2)),
            PadPortBinding::Pinned(pin) => {
                let tok = pin.to_token();
                let (label, col) = match pads.iter().find(|d| d.id == tok) {
                    Some(dev) => (dev.label.clone(), GOOD),
                    None => (names.get(&tok).cloned().unwrap_or(tok), WARN),
                };
                chips.push((Icon::Gamepad, label, col));
            }
        }
    }
    if chips.is_empty() {
        chips.push((Icon::Hidden, t!("input_stage.watch_only").to_string(), TEXT3));
    }
    chips
}

fn kbm_label(key: u64, kind: KbmKind, kbm: &[KbmDeviceInfo], names: &HashMap<String, String>) -> String {
    if let Some(dev) = kbm.iter().find(|d| d.key == key && d.kind == kind) {
        return dev.label.clone();
    }
    let prefix = match kind {
        KbmKind::Keyboard => "kb",
        KbmKind::Mouse => "mouse",
    };
    let tok = format!("{prefix}:{key:016x}");
    names.get(&tok).cloned().unwrap_or_else(|| {
        let short = &format!("{key:016x}")[..4];
        match kind {
            KbmKind::Keyboard => format!("Keyboard #{short}"),
            KbmKind::Mouse => format!("Mouse #{short}"),
        }
    })
}

fn owner_of_kbm(profiles: &[InstanceInputs], kind: KbmKind, key: u64) -> Option<usize> {
    profiles.iter().position(|p| match kind {
        KbmKind::Keyboard => p.keyboard == KbmDeviceBinding::Pinned(key),
        KbmKind::Mouse => p.mouse == KbmDeviceBinding::Pinned(key),
    })
}

fn owner_of_pad(profiles: &[InstanceInputs], token: &str) -> Option<(usize, usize)> {
    let pin = DevicePin::parse(token)?;
    for (i, p) in profiles.iter().enumerate() {
        if let Some(port) = p.pads.iter().position(|b| *b == PadPortBinding::Pinned(pin)) {
            return Some((i, port));
        }
    }
    None
}

pub fn multi_mouse_in(profiles: &[InstanceInputs]) -> bool {
    let mut mice = Vec::new();
    let mut has_shared = false;
    for p in profiles {
        if p.mode == InstanceInputMode::WatchOnly {
            continue;
        }
        match p.mouse {
            KbmDeviceBinding::Pinned(k) => {
                if !mice.contains(&k) {
                    mice.push(k);
                }
            }
            KbmDeviceBinding::Shared => has_shared = true,
            KbmDeviceBinding::None => {}
        }
    }
    mice.len() >= 2 || (mice.len() == 1 && has_shared)
}

/// Renders the Input Stage modal over the launcher window. Returns `(closed, changed)`.
#[allow(clippy::too_many_arguments)]
pub fn show_modal(
    ctx: &egui::Context,
    stage: &mut InputStage,
    o: &mut GameOptions,
    player_names: &[String],
    pads: &[DeviceInfo],
    active_pad: Option<&DeviceInfo>,
    kbm: &[KbmDeviceInfo],
) -> (bool, bool) {
    let count = usize::from(o.players.clamp(2, SplitScreen::MAX_INSTANCES as u8)).max(stage.count);
    let mut profiles: Vec<InstanceInputs> = (0..count).map(|i| o.split_profile(i)).collect();
    let mut changed = false;
    let mut closed = false;

    // Poll smoothly while modal is open so Touch-to-Identify activity glows in real time.
    ctx.request_repaint_after(Duration::from_millis(50));

    let closing = stage.is_closing();
    let esc_pressed = !closing && ctx.input(|i| i.key_pressed(egui::Key::Escape));
    if esc_pressed {
        if stage.wizard.is_some() {
            stage.wizard = None;
        } else if stage.selected.is_some() {
            stage.selected = None;
        } else {
            closed = true;
        }
    }
    let mut wizard_ui_acted = esc_pressed;
    let mut wizard_banner_hovered = false;

    let ease = if let Some(at) = stage.closing_at {
        if theme::effects() {
            let t = (at.elapsed().as_secs_f32() / 0.11).clamp(0.0, 1.0);
            if t >= 1.0 {
                ctx.request_repaint();
                return (true, false);
            }
            ctx.request_repaint();
            (1.0 - t).powi(3)
        } else {
            ctx.request_repaint();
            return (true, false);
        }
    } else if theme::effects() {
        let t = (stage.opened_at.elapsed().as_secs_f32() / 0.14).clamp(0.0, 1.0);
        if t < 1.0 {
            ctx.request_repaint();
        }
        1.0 - (1.0 - t).powi(3)
    } else {
        1.0
    };

    let screen = ctx.content_rect();
    // Dimmed backdrop covering the launcher window.
    let backdrop = egui::Area::new(egui::Id::unique("input-stage-backdrop"))
        .order(egui::Order::Middle)
        .interactable(!closing)
        .fixed_pos(screen.min)
        .show(ctx, |ui| {
            let (rect, resp) = ui.allocate_exact_size(screen.size(), Sense::click());
            ui.painter().rect_filled(rect, 0.0, Color32::from_black_alpha((175.0 * ease) as u8));
            if resp.clicked() {
                closed = true;
            }
        });
    let _ = backdrop;

    let modal_w = (screen.width() - 32.0).min(1080.0).max(320.0);
    let modal_h = (screen.height() - 32.0).min(720.0).max(320.0);
    let y_glide = if theme::effects() { (1.0 - ease) * if closing { 6.0 } else { 8.0 } } else { 0.0 };
    let modal_rect = Rect::from_center_size(screen.center() + vec2(0.0, y_glide), vec2(modal_w, modal_h));

    egui::Area::new(egui::Id::unique("input-stage-modal"))
        .order(egui::Order::Foreground)
        .interactable(!closing)
        .fixed_pos(modal_rect.min)
        .show(ctx, |ui| {
            ui.multiply_opacity(ease);
            let p = ui.painter();
            fx::shadow(p, modal_rect, 16.0, 36, 12, 160);
            ui.set_clip_rect(modal_rect);
            let p = ui.painter();
            p.rect_filled(modal_rect, 16.0, theme::SURFACE);
            let top_hi = Rect::from_min_size(modal_rect.min + vec2(16.0, 1.0), vec2((modal_rect.width() - 32.0).max(0.0), 1.0));
            p.rect_filled(top_hi, 0.5, Color32::from_white_alpha(28));
            p.rect_stroke(modal_rect, 16.0, Stroke::new(1.0, theme::line_strong()), egui::StrokeKind::Inside);

            let frame = egui::Frame::new().inner_margin(Margin::same(18));
            ui.scope_builder(egui::UiBuilder::new().max_rect(modal_rect), |ui| {
                frame.show(ui, |ui| {
                    super::nav::scope_trapped(ui, "modal-input-stage", |ui| {
                    // --- Header & Quick Presets ---
                    let full_title = format!("{} — {}", t!("input_stage.title"), stage.game_name);
                    let spacing_x = ui.spacing().item_spacing.x;
                    let right_btns_w = button_width(ui, true, t!("input_stage.done"))
                        + button_width(ui, true, t!("input_stage.monitor"))
                        + spacing_x * 2.0
                        + 8.0;
                    let title_w = (ui.available_width() - 32.0 - 6.0 - spacing_x * 2.0 - right_btns_w).max(140.0);
                    ui.horizontal(|ui| {
                        let (ir, _) = ui.allocate_exact_size(vec2(32.0, 32.0), Sense::hover());
                        ui.painter().rect_filled(ir, 9.0, ACCENT.gamma_multiply(0.16));
                        Icon::Sliders.paint(ui.painter(), ir.center(), 16.0, ACCENT_HI);
                        ui.add_space(6.0);
                        ui.vertical(|ui| {
                            ui.set_width(title_w);
                            ui.set_max_width(title_w);
                            ui.add(
                                egui::Label::new(egui::RichText::new(&full_title).font(theme::strong(17.0)).color(TEXT))
                                    .truncate(),
                            )
                            .on_hover_text(&full_title);
                            ui.add(egui::Label::new(egui::RichText::new(t!("input_stage.sub")).size(12.0).color(TEXT2)).wrap());
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let done_resp = widgets::button(ui, Some(Icon::Check), t!("input_stage.done"), widgets::Kind::Primary);
                            if std::mem::take(&mut stage.focus_first) && widgets::nav_mode() {
                                done_resp.request_focus();
                            }
                            if done_resp.clicked() {
                                closed = true;
                            }
                            if widgets::button(
                                ui,
                                Some(Icon::Info),
                                t!("input_stage.monitor"),
                                if stage.show_monitor { widgets::Kind::Secondary } else { widgets::Kind::Ghost },
                            )
                            .clicked()
                            {
                                stage.show_monitor = !stage.show_monitor;
                            }
                        });
                    });

                    ui.add_space(10.0);

                    // --- Preset Toolbar + Wizard trigger ---
                    ui.horizontal_wrapped(|ui| {
                        if widgets::button(ui, Some(Icon::Bolt), t!("input_stage.preset_auto"), widgets::Kind::Secondary).clicked() {
                            profiles = vec![InstanceInputs::auto(); count];
                            changed = true;
                        }
                        if widgets::button(ui, Some(Icon::Keyboard), t!("input_stage.preset_split_kbm"), widgets::Kind::Secondary).clicked() {
                            profiles = apply_preset_split_kbm(count, kbm);
                            for dev in kbm {
                                let prefix = if dev.kind == KbmKind::Keyboard { "kb" } else { "mouse" };
                                o.remember_input_name(&format!("{prefix}:{:016x}", dev.key), &dev.label);
                            }
                            changed = true;
                        }
                        if widgets::button(ui, Some(Icon::Gamepad), t!("input_stage.preset_two_pads"), widgets::Kind::Secondary).clicked() {
                            profiles = apply_preset_two_pads(count);
                            changed = true;
                        }
                        if widgets::button(ui, Some(Icon::Gamepad), t!("input_stage.preset_pads_only"), widgets::Kind::Secondary).clicked() {
                            profiles = apply_preset_pads_only(count);
                            changed = true;
                        }
                        ui.add_space(8.0);
                        let wiz_on = stage.wizard.is_some();
                        if widgets::button(
                            ui,
                            Some(Icon::Search),
                            t!("input_stage.wizard"),
                            if wiz_on { widgets::Kind::Primary } else { widgets::Kind::Secondary },
                        )
                        .clicked()
                        {
                            wizard_ui_acted = true;
                            if wiz_on {
                                stage.wizard = None;
                            } else {
                                let seen: HashMap<u64, bool> = kbm.iter().map(|d| (d.key, d.active)).collect();
                                stage.wizard = Some(WizardState { slot: 0, kbm_seen_active: seen, last_pad_id: None, pad_armed: false });
                                stage.selected = None;
                            }
                        }
                    });

                    // --- Active Guided Wizard Banner ---
                    if let Some(wiz) = stage.wizard.as_mut() {
                        ui.add_space(8.0);
                        let slot = wiz.slot;
                        let col = PLAYER_COLORS[slot % PLAYER_COLORS.len()];
                        let banner = egui::Frame::new()
                            .fill(col.gamma_multiply(0.14))
                            .stroke(Stroke::new(1.2, col.gamma_multiply(0.75)))
                            .corner_radius(CornerRadius::same(10))
                            .inner_margin(Margin::symmetric(12, 8));
                        let mut advance = false;
                        let mut finish = false;
                        let is_last = slot + 1 >= count;
                        let next_lbl = if is_last { t!("input_stage.wizard_done") } else { t!("input_stage.wizard_next") };
                        let banner_resp = banner.show(ui, |ui| {
                            let sx = ui.spacing().item_spacing.x;
                            let btns_w = button_width(ui, false, t!("game.input_cancel"))
                                + button_width(ui, false, next_lbl)
                                + sx * 2.0
                                + 8.0;
                            let prompt_w = (ui.available_width() - 12.0 - sx - btns_w).max(120.0);
                            ui.horizontal(|ui| {
                                let pulse = ((ctx.input(|i| i.time) * 5.0).sin() as f32 * 0.5 + 0.5).clamp(0.4, 1.0);
                                let (dr, _) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
                                fx::dot(ui.painter(), dr.center(), 4.5, col.gamma_multiply(pulse));
                                ui.vertical(|ui| {
                                    ui.set_width(prompt_w);
                                    ui.set_max_width(prompt_w);
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(t!("input_stage.wizard_prompt", n = slot + 1))
                                                .font(theme::strong(13.0))
                                                .color(TEXT),
                                        )
                                        .wrap(),
                                    );
                                });
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if widgets::button(ui, None, t!("game.input_cancel"), widgets::Kind::Ghost).clicked() {
                                        finish = true;
                                    }
                                    if widgets::button(ui, None, next_lbl, widgets::Kind::Primary).clicked() {
                                        if is_last {
                                            finish = true;
                                        } else {
                                            advance = true;
                                        }
                                    }
                                });
                            });
                        });
                        wizard_banner_hovered = banner_resp.response.contains_pointer();
                        if finish {
                            wizard_ui_acted = true;
                            stage.wizard = None;
                        } else if advance {
                            wizard_ui_acted = true;
                            wiz.slot += 1;
                            wiz.kbm_seen_active = kbm.iter().map(|d| (d.key, d.active)).collect();
                            wiz.last_pad_id = None;
                            wiz.pad_armed = false;
                        }
                    } else if let Some(sel) = stage.selected.clone() {
                        ui.add_space(6.0);
                        let mut clear_sel = false;
                        egui::Frame::new()
                            .fill(ACCENT.gamma_multiply(0.14))
                            .stroke(Stroke::new(1.0, ACCENT.gamma_multiply(0.6)))
                            .corner_radius(CornerRadius::same(9))
                            .inner_margin(Margin::symmetric(10, 6))
                            .show(ui, |ui| {
                                let cancel_w = mini_btn_width(ui, t!("game.input_cancel")) + ui.spacing().item_spacing.x + 8.0;
                                let text_w = (ui.available_width() - cancel_w).max(120.0);
                                ui.horizontal(|ui| {
                                    ui.vertical(|ui| {
                                        ui.set_width(text_w);
                                        ui.set_max_width(text_w);
                                        let (_, lbl) = sel.name_entry();
                                        ui.add(
                                            egui::Label::new(
                                                egui::RichText::new(format!("{lbl} — {}", t!("input_stage.select_hint")))
                                                    .size(12.0)
                                                    .color(TEXT),
                                            )
                                            .wrap(),
                                        );
                                    });
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        if mini_btn(ui, t!("game.input_cancel"), TEXT2) {
                                            clear_sel = true;
                                        }
                                    });
                                });
                            });
                        if clear_sel {
                            stage.selected = None;
                        }
                    }

                    ui.add_space(8.0);

                    // Reserve space for optional live monitor drawer at the bottom without
                    // ever pushing the body or drawer past the modal's bottom edge.
                    let avail_h = ui.available_height();
                    let monitor_reserve = if stage.show_monitor { 114.0 } else { 0.0 };
                    let body_h = (avail_h - monitor_reserve).max(120.0).min(avail_h);

                    ui.allocate_ui_with_layout(vec2(ui.available_width(), body_h), egui::Layout::left_to_right(egui::Align::Min), |ui| {
                        let gap_cols = 12.0;
                        let total_w = ui.available_width();
                        // --- Left Column: Live Hardware Dock ---
                        let dock_w = (total_w * 0.34).clamp(160.0, 300.0).min(((total_w - gap_cols) * 0.45).max(120.0));
                        let cards_w = (total_w - dock_w - gap_cols).max(120.0);
                        ui.spacing_mut().item_spacing.x = 0.0;
                        ui.allocate_ui_with_layout(vec2(dock_w, body_h), egui::Layout::top_down(egui::Align::Min), |ui| {
                            egui::Frame::new()
                                .fill(theme::BG)
                                .stroke(Stroke::new(1.0, theme::line()))
                                .corner_radius(CornerRadius::same(12))
                                .inner_margin(Margin::same(10))
                                .show(ui, |ui| {
                                    ui.set_min_width((dock_w - 20.0).max(160.0));
                                    ui.set_min_height((body_h - 20.0).max(80.0));
                                    ui.label(egui::RichText::new(t!("input_stage.dock_title")).font(theme::strong(13.5)).color(TEXT));
                                    ui.add(egui::Label::new(egui::RichText::new(t!("input_stage.select_hint")).size(11.0).color(TEXT3)).wrap());
                                    ui.add_space(6.0);
                                    // Keep default ScrollSource on the device dock so dragging device pills
                                    // onto player cards never fights vertical list scrolling.
                                    egui::ScrollArea::vertical()
                                        .id_salt("input-stage-dock")
                                        .auto_shrink([false, false])
                                        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded)
                                        .show(ui, |ui| {
                                            egui::Frame::new()
                                                .inner_margin(Margin { left: 0, right: 6, top: 0, bottom: 0 })
                                                .show(ui, |ui| {
                                        // Keyboards
                                        dock_section(ui, t!("input_stage.sec_keyboards"));
                                        let kbs: Vec<&KbmDeviceInfo> = kbm.iter().filter(|d| d.kind == KbmKind::Keyboard).collect();
                                        if kbs.is_empty() {
                                            ui.label(egui::RichText::new(t!("input_stage.none")).size(11.5).color(TEXT3));
                                        } else {
                                            for dev in kbs {
                                                let sd = StageDevice::Keyboard { key: dev.key, label: dev.label.clone() };
                                                let owner = owner_of_kbm(&profiles, KbmKind::Keyboard, dev.key);
                                                let sub_badge = if dev.active && !dev.last_activity.is_empty() {
                                                    format!("{} · {}", dev.last_activity, dev.badge)
                                                } else {
                                                    dev.badge.clone()
                                                };
                                                if let Some(assign_to) = draw_dock_device(
                                                    ui,
                                                    Icon::Keyboard,
                                                    &dev.label,
                                                    &sub_badge,
                                                    dev.active,
                                                    owner.map(|p| (p, None)),
                                                    stage.selected.as_ref() == Some(&sd),
                                                    count,
                                                    &sd,
                                                ) {
                                                    if let Some(target) = assign_to {
                                                        assign_device_to_instance(&mut profiles, target, &sd);
                                                        let (tok, lbl) = sd.name_entry();
                                                        o.remember_input_name(&tok, &lbl);
                                                        stage.selected = None;
                                                        changed = true;
                                                    } else {
                                                        stage.selected = if stage.selected.as_ref() == Some(&sd) { None } else { Some(sd) };
                                                    }
                                                }
                                            }
                                        }

                                        ui.add_space(8.0);
                                        // Mice
                                        dock_section(ui, t!("input_stage.sec_mice"));
                                        let mice: Vec<&KbmDeviceInfo> = kbm.iter().filter(|d| d.kind == KbmKind::Mouse).collect();
                                        if mice.is_empty() {
                                            ui.label(egui::RichText::new(t!("input_stage.none")).size(11.5).color(TEXT3));
                                        } else {
                                            for dev in mice {
                                                let sd = StageDevice::Mouse { key: dev.key, label: dev.label.clone() };
                                                let owner = owner_of_kbm(&profiles, KbmKind::Mouse, dev.key);
                                                let sub_badge = if dev.active && !dev.last_activity.is_empty() {
                                                    format!("{} · {}", dev.last_activity, dev.badge)
                                                } else {
                                                    dev.badge.clone()
                                                };
                                                if let Some(assign_to) = draw_dock_device(
                                                    ui,
                                                    Icon::Mouse,
                                                    &dev.label,
                                                    &sub_badge,
                                                    dev.active,
                                                    owner.map(|p| (p, None)),
                                                    stage.selected.as_ref() == Some(&sd),
                                                    count,
                                                    &sd,
                                                ) {
                                                    if let Some(target) = assign_to {
                                                        assign_device_to_instance(&mut profiles, target, &sd);
                                                        let (tok, lbl) = sd.name_entry();
                                                        o.remember_input_name(&tok, &lbl);
                                                        stage.selected = None;
                                                        changed = true;
                                                    } else {
                                                        stage.selected = if stage.selected.as_ref() == Some(&sd) { None } else { Some(sd) };
                                                    }
                                                }
                                            }
                                        }

                                        ui.add_space(8.0);
                                        // Controllers & Wheels
                                        dock_section(ui, t!("input_stage.sec_controllers"));
                                        if pads.is_empty() {
                                            ui.label(egui::RichText::new(t!("input_stage.none")).size(11.5).color(TEXT3));
                                        } else {
                                            for dev in pads {
                                                let Some(pin) = DevicePin::parse(&dev.id) else { continue };
                                                let sd = StageDevice::Pad { pin, token: dev.id.clone(), label: dev.label.clone() };
                                                let owner = owner_of_pad(&profiles, &dev.id);
                                                if let Some(assign_to) = draw_dock_device(
                                                    ui,
                                                    Icon::Gamepad,
                                                    &dev.label,
                                                    &dev.badge,
                                                    dev.active,
                                                    owner.map(|(p, port)| (p, Some(port))),
                                                    stage.selected.as_ref() == Some(&sd),
                                                    count,
                                                    &sd,
                                                ) {
                                                    if let Some(target) = assign_to {
                                                        assign_device_to_instance(&mut profiles, target, &sd);
                                                        o.remember_input_name(&dev.id, &dev.label);
                                                        stage.selected = None;
                                                        changed = true;
                                                    } else {
                                                        stage.selected = if stage.selected.as_ref() == Some(&sd) { None } else { Some(sd) };
                                                    }
                                                }
                                            }
                                        }
                                                });
                                    });
                                });
                        });

                        ui.add_space(gap_cols);

                        // --- Right Column: Color-Coded Instance Cards ---
                        ui.allocate_ui_with_layout(vec2(cards_w, body_h), egui::Layout::top_down(egui::Align::Min), |ui| {
                            widgets::vscroll()
                                .id_salt("input-stage-cards")
                                .auto_shrink([false, false])
                                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded)
                                .show(ui, |ui| {
                                    if stage.pad_scroll_vel.abs() > 1.0 && stage.wizard.is_none() {
                                        let dy = stage.pad_scroll_vel * ui.input(|i| i.stable_dt).clamp(0.004, 0.05);
                                        ui.scroll_with_delta_animation(vec2(0.0, dy), egui::style::ScrollAnimation::none());
                                    }
                                    egui::Frame::new()
                                        .inner_margin(Margin { left: 0, right: 8, top: 0, bottom: 2 })
                                        .show(ui, |ui| {
                                            let avail_w = ui.available_width();
                                            let cols = if avail_w >= 480.0 { 2 } else { 1 };
                                            let gap = 10.0;
                                            let card_w = ((avail_w - gap * (cols as f32 - 1.0)) / cols as f32).floor().max(200.0);
                                            let mut row_start = 0;
                                            while row_start < count {
                                                ui.horizontal_top(|ui| {
                                                    ui.spacing_mut().item_spacing.x = gap;
                                                    for col_i in 0..cols {
                                                        let idx = row_start + col_i;
                                                        if idx >= count {
                                                            break;
                                                        }
                                                        let pname = player_names.get(idx).cloned().unwrap_or_else(|| t!("game.input_player", n = idx + 1));
                                                        let wiz_focus = stage.wizard.as_ref().is_some_and(|w| w.slot == idx);
                                                        ui.allocate_ui_with_layout(vec2(card_w, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                                                            ui.set_width(card_w);
                                                            ui.set_max_width(card_w);
                                                            if draw_instance_card(
                                                                ui,
                                                                idx,
                                                                card_w,
                                                                &pname,
                                                                &mut profiles,
                                                                stage.selected.as_ref(),
                                                                wiz_focus,
                                                                kbm,
                                                                pads,
                                                                &mut o.split_input_names,
                                                            ) {
                                                                if stage.selected.is_some() {
                                                                    stage.selected = None;
                                                                }
                                                                changed = true;
                                                            }
                                                        });
                                                    }
                                                });
                                                ui.add_space(gap);
                                                row_start += cols;
                                            }
                                        });
                                });
                        });
                    });

                    // --- Optional Live Input Monitor Drawer ---
                    if stage.show_monitor {
                        ui.add_space(8.0);
                        let cursor_mode = if multi_mouse_in(&profiles) {
                            t!("input_stage.cursor_multi")
                        } else {
                            t!("input_stage.cursor_hw")
                        };
                        let mon_out = egui::Frame::new()
                            .fill(theme::FIELD)
                            .stroke(Stroke::new(1.0, theme::line()))
                            .corner_radius(CornerRadius::same(10))
                            .inner_margin(Margin::symmetric(12, 8))
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(egui::RichText::new(t!("input_stage.monitor")).font(theme::strong(12.0)).color(TEXT));
                                    super::shell_chrome::top_bar_divider_h(ui, 14.0);
                                    ui.label(egui::RichText::new(cursor_mode).size(11.5).color(ACCENT_HI));
                                    super::shell_chrome::top_bar_divider_h(ui, 14.0);
                                    let kb_n = kbm.iter().filter(|d| d.kind == KbmKind::Keyboard).count();
                                    let ms_n = kbm.iter().filter(|d| d.kind == KbmKind::Mouse).count();
                                    let counts = format!(
                                        "{} · {} · {}",
                                        t!("game.input_kb_count", n = kb_n),
                                        t!("game.input_mouse_count", n = ms_n),
                                        t!("game.input_pad_count", n = pads.len()),
                                    );
                                    ui.label(egui::RichText::new(counts).size(11.5).color(TEXT2));
                                });
                                ui.add_space(4.0);
                                widgets::vscroll()
                                    .id_salt("input-stage-monitor-tokens")
                                    .max_height(52.0)
                                    .show(ui, |ui| {
                                        ui.horizontal_wrapped(|ui| {
                                            for (i, prof) in profiles.iter().enumerate() {
                                                let col = PLAYER_COLORS[i % PLAYER_COLORS.len()];
                                                ui.label(egui::RichText::new(format!("P{}: {}", i + 1, prof.to_token())).size(11.0).color(col));
                                                ui.add_space(8.0);
                                            }
                                        });
                                    });
                            });
                        let mr = mon_out.response.rect;
                        let mhi = Rect::from_min_size(mr.min + vec2(10.0, 1.0), vec2((mr.width() - 20.0).max(0.0), 1.0));
                        ui.painter().rect_filled(mhi, 0.5, Color32::from_white_alpha(16));
                    }
                    });
                });
            });
        });

    // Floating drag-and-drop ghost pill under the cursor while dragging a device.
    if let Some(drag_dev) = egui::DragAndDrop::payload::<StageDevice>(ctx)
        && let Some(pos) = ctx.pointer_hover_pos()
    {
        let (icon, label) = match drag_dev.as_ref() {
            StageDevice::Keyboard { label, .. } => (Icon::Keyboard, label.as_str()),
            StageDevice::Mouse { label, .. } => (Icon::Mouse, label.as_str()),
            StageDevice::Pad { label, .. } => (Icon::Gamepad, label.as_str()),
        };
        egui::Area::new(egui::Id::unique("input-stage-drag-ghost"))
            .order(egui::Order::Tooltip)
            .constrain(true)
            .interactable(false)
            .fixed_pos(pos + vec2(14.0, 14.0))
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(theme::CARD_HI)
                    .stroke(Stroke::new(1.2, ACCENT_HI))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::symmetric(10, 5))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let (ir, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
                            icon.paint(ui.painter(), ir.center(), 13.0, ACCENT_HI);
                            ui.label(egui::RichText::new(label).font(theme::strong(12.0)).color(TEXT));
                        });
                    });
            });
    }

    // Step the "Press to Assign All" guided wizard after modal controls so clicking
    // Next/Cancel or pressing Escape never accidentally pins that mouse/keyboard.
    if !closing && let Some(wiz) = stage.wizard.as_mut() {
        for dev in kbm {
            let was = wiz.kbm_seen_active.insert(dev.key, dev.active).unwrap_or(false);
            let skip = wizard_ui_acted
                || closed
                || (dev.kind == KbmKind::Mouse && wizard_banner_hovered)
                || (dev.kind == KbmKind::Keyboard && dev.last_activity == "Esc");
            if dev.active && !was && !skip {
                let sd = match dev.kind {
                    KbmKind::Keyboard => StageDevice::Keyboard { key: dev.key, label: dev.label.clone() },
                    KbmKind::Mouse => StageDevice::Mouse { key: dev.key, label: dev.label.clone() },
                };
                assign_device_to_instance(&mut profiles, wiz.slot, &sd);
                let (tok, lbl) = sd.name_entry();
                o.remember_input_name(&tok, &lbl);
                changed = true;
            }
        }
        if !wiz.pad_armed {
            if active_pad.is_none() {
                wiz.pad_armed = true;
            }
        } else if !wizard_ui_acted && !closed
            && let Some(dev) = active_pad
            && wiz.last_pad_id.as_deref() != Some(dev.id.as_str())
            && let Some(pin) = DevicePin::parse(&dev.id)
        {
            let sd = StageDevice::Pad { pin, token: dev.id.clone(), label: dev.label.clone() };
            assign_device_to_instance(&mut profiles, wiz.slot, &sd);
            o.remember_input_name(&dev.id, &dev.label);
            wiz.last_pad_id = Some(dev.id.clone());
            wiz.pad_armed = false;
            changed = true;
        }
    }

    if changed {
        for (i, prof) in profiles.iter().enumerate() {
            o.set_split_profile(i, prof);
        }
    }
    if closed && !closing && theme::effects() {
        stage.begin_close();
        ctx.request_repaint();
        return (false, changed);
    }
    (closed, changed)
}

fn dock_section(ui: &mut egui::Ui, label: &str) {
    ui.label(egui::RichText::new(label.to_uppercase()).font(theme::strong(10.5)).color(TEXT3));
    ui.add_space(3.0);
}

/// Renders one live device pill on the Left Dock with Touch-to-Identify glow, owner badge,
/// drag-and-drop payload, and 1-click quick-assign `P1..PN` pills.
/// Returns `Some(Some(target))` if a quick-assign player pill was clicked, `Some(None)` if
/// the device itself was clicked (toggle select), or `None` otherwise.
#[allow(clippy::too_many_arguments)]
fn draw_dock_device(
    ui: &mut egui::Ui,
    icon: Icon,
    label: &str,
    badge: &str,
    active: bool,
    owner: Option<(usize, Option<usize>)>,
    selected: bool,
    player_count: usize,
    payload: &StageDevice,
) -> Option<Option<usize>> {
    let mut result = None;
    let w = ui.available_width();
    let row_h = 48.0;
    let id = ui.make_persistent_id(("stage-dev", payload.name_entry().0));
    let (rect, resp) = ui.allocate_exact_size(vec2(w, row_h), Sense::click_and_drag());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    if resp.dragged() {
        egui::DragAndDrop::set_payload(ui.ctx(), payload.clone());
    }
    let hot = theme::anim(ui.ctx(), id.with("hot"), resp.hovered() || widgets::is_focused(&resp) || selected);
    let p = ui.painter();
    if active {
        fx::glow(p, rect, 9.0, GOOD.gamma_multiply(0.26), 10.0);
    } else if selected {
        fx::glow(p, rect, 9.0, ACCENT.gamma_multiply(0.25), 8.0);
    }
    let bg = if selected {
        ACCENT.gamma_multiply(0.18)
    } else {
        theme::mix(theme::CARD, theme::CARD_HI, hot)
    };
    let border = if active {
        GOOD
    } else if selected {
        ACCENT_HI
    } else {
        theme::mix(theme::line(), theme::line_strong(), hot)
    };
    p.rect_filled(rect, 9.0, bg);
    let top_hi = Rect::from_min_size(rect.min + vec2(9.0, 1.0), vec2((rect.width() - 18.0).max(0.0), 1.0));
    p.rect_filled(top_hi, 0.5, Color32::from_white_alpha((10.0 + 12.0 * hot) as u8));
    p.rect_stroke(rect, 9.0, Stroke::new(if active || selected { 1.4 } else { 1.0 }, border), egui::StrokeKind::Inside);

    // Left icon + Touch-to-Identify status dot.
    icon.paint(p, pos2(rect.left() + 18.0, rect.top() + 16.0), 14.0, if active { GOOD } else if selected { ACCENT_HI } else { TEXT2 });
    if active {
        fx::dot(p, pos2(rect.left() + 26.0, rect.top() + 10.0), 3.0, GOOD);
    }

    // Owner badge on top-right.
    let (owner_text, owner_col) = match owner {
        Some((idx, Some(port))) => (format!("P{}·{}", idx + 1, port + 1), PLAYER_COLORS[idx % PLAYER_COLORS.len()]),
        Some((idx, None)) => (format!("P{}", idx + 1), PLAYER_COLORS[idx % PLAYER_COLORS.len()]),
        None => (t!("input_stage.free").to_string(), TEXT3),
    };
    let ogal = p.layout_no_wrap(owner_text, theme::strong(10.5), owner_col);
    let ow = ogal.size().x + 10.0;
    let orect = Rect::from_min_size(pos2(rect.right() - ow - 8.0, rect.top() + 7.0), vec2(ow, 17.0));
    p.rect_filled(orect, 5.0, owner_col.gamma_multiply(0.16));
    p.galley(pos2(orect.left() + 5.0, orect.center().y - ogal.size().y / 2.0), ogal, owner_col);

    // Device name (top-left).
    let name_rect = Rect::from_min_max(pos2(rect.left() + 34.0, rect.top() + 5.0), pos2((orect.left() - 6.0).max(rect.left() + 54.0), rect.top() + 25.0));
    let mut job = egui::text::LayoutJob::simple_singleline(label.to_string(), theme::strong(12.0), TEXT);
    job.wrap = egui::text::TextWrapping::truncate_at_width(name_rect.width());
    let ngal = p.layout_job(job);
    p.with_clip_rect(name_rect).galley(pos2(name_rect.left(), name_rect.center().y - ngal.size().y / 2.0), ngal, TEXT);

    // Quick-assign P1..PN mini-buttons at bottom-right (wrap into 2 rows when >8 players so
    // 9–16 player sessions stay legible and never crowd out the device badge).
    let (pill_w, pill_gap, pill_font) = if player_count <= 4 {
        (22.0, 3.0, 9.5)
    } else if player_count <= 6 {
        (19.0, 2.0, 9.0)
    } else {
        (20.0, 2.0, 8.5)
    };
    let pill_h = 15.0;
    let rows = if player_count > 8 { 2 } else { 1 };
    let per_row = player_count.div_ceil(rows).max(1);
    let pills_total_w = if player_count > 0 { per_row as f32 * pill_w + (per_row - 1) as f32 * pill_gap } else { 0.0 };
    let pills_left = rect.right() - 8.0 - pills_total_w;

    // Bottom sub-row: badge + active indicator on left, clipped before the P1..PN pills.
    let sub = if active {
        format!("● {} · {badge}", t!("input_stage.active"))
    } else {
        badge.to_string()
    };
    let sub_col = if active { GOOD } else { TEXT3 };
    let sub_right = (pills_left - 6.0).max(rect.left() + 34.0);
    if sub_right > rect.left() + 44.0 {
        let sub_rect = Rect::from_min_max(
            pos2(rect.left() + 34.0, rect.bottom() - 21.0),
            pos2(sub_right, rect.bottom() - 3.0),
        );
        let mut sjob = egui::text::LayoutJob::simple_singleline(sub, theme::font(10.5), sub_col);
        sjob.wrap = egui::text::TextWrapping::truncate_at_width(sub_rect.width());
        let sgal = p.layout_job(sjob);
        p.with_clip_rect(sub_rect).galley(pos2(sub_rect.left(), sub_rect.center().y - sgal.size().y / 2.0), sgal, sub_col);
    }

    let mut pill_clicked = false;
    for r in 0..rows {
        let row_start = r * per_row;
        let row_end = (row_start + per_row).min(player_count);
        let row_y = rect.bottom() - pill_h - 4.0 - ((rows - 1 - r) as f32) * (pill_h + 2.0);
        let mut px = rect.right() - 8.0;
        for i in (row_start..row_end).rev() {
            px -= pill_w;
            let pr = Rect::from_min_size(pos2(px, row_y), vec2(pill_w, pill_h));
            let presp = ui.interact(pr, id.with(("p", i)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
            let pcol = PLAYER_COLORS[i % PLAYER_COLORS.len()];
            let is_owner = owner.is_some_and(|(o, _)| o == i);
            let phot = theme::anim(ui.ctx(), id.with(("phot", i)), presp.hovered() || widgets::is_focused(&presp));
            let fill = if is_owner {
                pcol.gamma_multiply(0.32 + 0.10 * phot)
            } else {
                theme::mix(Color32::from_white_alpha(10), pcol.gamma_multiply(0.24), phot)
            };
            ui.painter().rect_filled(pr, 4.0, fill);
            ui.painter().text(pr.center(), Align2::CENTER_CENTER, format!("P{}", i + 1), theme::strong(pill_font), if is_owner { pcol } else { theme::mix(TEXT3, pcol, phot) });
            widgets::ring(ui, &presp, 4.0);
            if presp.clicked() {
                result = Some(Some(i));
                pill_clicked = true;
            }
            presp.on_hover_text(t!("game.input_player", n = i + 1));
            px -= pill_gap;
        }
    }

    widgets::ring(ui, &resp, 9.0);
    if !pill_clicked && resp.clicked() {
        result = Some(None);
    }
    resp.on_hover_text(if badge.is_empty() { label.to_string() } else { format!("{label}\n{badge}") });
    ui.add_space(4.0);
    result
}

/// Renders one color-coded Player Instance Card (independent KB slot, independent Mouse
/// slot, stacked 0..=8 controller ports, Watch Only / Reset toggles, and drop target).
/// Returns `true` if `profiles` was modified.
#[allow(clippy::too_many_arguments)]
fn draw_instance_card(
    ui: &mut egui::Ui,
    idx: usize,
    width: f32,
    player_name: &str,
    profiles: &mut [InstanceInputs],
    selected: Option<&StageDevice>,
    wizard_focus: bool,
    kbm: &[KbmDeviceInfo],
    pads: &[DeviceInfo],
    saved_names: &mut HashMap<String, String>,
) -> bool {
    let mut changed = false;
    let accent = PLAYER_COLORS[idx % PLAYER_COLORS.len()];
    let drag_payload: Option<std::sync::Arc<StageDevice>> = egui::DragAndDrop::payload::<StageDevice>(ui.ctx());
    let accepting = selected.is_some() || drag_payload.is_some();

    let border_col = if wizard_focus {
        accent
    } else if accepting {
        accent.gamma_multiply(0.65)
    } else {
        theme::line()
    };

    let card = egui::Frame::new()
        .fill(theme::CARD)
        .stroke(Stroke::new(if wizard_focus { 1.8 } else { 1.0 }, border_col))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(10));

    let resp = card.show(ui, |ui| {
        let inner_w = (width - 20.0).max(160.0);
        ui.set_width(inner_w);
        ui.set_max_width(inner_w);
        // Header row: player pill + name (constrained so right buttons never overflow) + mode / reset controls.
        let sx = ui.spacing().item_spacing.x;
        let show_reset = !profiles[idx].is_auto();
        let watch_w = mini_btn_width(ui, t!("input_stage.watch_only"));
        let reset_w = if show_reset { mini_btn_width(ui, t!("input_stage.reset")) + sx } else { 0.0 };
        let name_w = (inner_w - 28.0 - watch_w - reset_w - sx * 2.0 - 4.0).max(36.0);
        ui.horizontal(|ui| {
            let (pr, _) = ui.allocate_exact_size(vec2(28.0, 22.0), Sense::hover());
            ui.painter().rect_filled(pr, 6.0, accent.gamma_multiply(0.22));
            ui.painter().text(pr.center(), Align2::CENTER_CENTER, format!("P{}", idx + 1), theme::strong(11.5), accent);
            ui.allocate_ui_with_layout(vec2(name_w, 22.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.set_max_width(name_w);
                ui.add(egui::Label::new(egui::RichText::new(player_name).font(theme::strong(13.0)).color(TEXT)).truncate())
                    .on_hover_text(player_name);
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if show_reset {
                    if mini_btn(ui, t!("input_stage.reset"), TEXT3) {
                        profiles[idx] = InstanceInputs::auto();
                        changed = true;
                    }
                }
                let watch = profiles[idx].mode == InstanceInputMode::WatchOnly;
                if mini_btn(ui, t!("input_stage.watch_only"), if watch { WARN } else { TEXT3 }) {
                    profiles[idx].mode = if watch { InstanceInputMode::Custom } else { InstanceInputMode::WatchOnly };
                    changed = true;
                }
            });
        });

        ui.add_space(6.0);

        if profiles[idx].mode == InstanceInputMode::WatchOnly {
            ui.label(egui::RichText::new(t!("input_stage.watch_only")).size(12.0).color(TEXT3));
            return;
        }

        // --- Independent Keyboard Slot ---
        let (kb_text, kb_col, kb_pinned) = match profiles[idx].keyboard {
            KbmDeviceBinding::Pinned(key) => (kbm_label(key, KbmKind::Keyboard, kbm, saved_names), accent, true),
            KbmDeviceBinding::Shared => (t!("input_stage.kb_shared").to_string(), TEXT2, false),
            KbmDeviceBinding::None => (t!("input_stage.kb_none").to_string(), TEXT3, false),
        };
        if let Some(act) = draw_slot_row(ui, Icon::Keyboard, &kb_text, kb_col, kb_pinned) {
            match act {
                SlotAction::Click => {
                    profiles[idx].keyboard = match profiles[idx].keyboard {
                        KbmDeviceBinding::None => KbmDeviceBinding::Shared,
                        KbmDeviceBinding::Shared | KbmDeviceBinding::Pinned(_) => KbmDeviceBinding::None,
                    };
                    profiles[idx].mode = InstanceInputMode::Custom;
                    changed = true;
                }
                SlotAction::Clear => {
                    profiles[idx].keyboard = KbmDeviceBinding::None;
                    profiles[idx].mode = InstanceInputMode::Custom;
                    changed = true;
                }
            }
        }

        ui.add_space(3.0);

        // --- Independent Mouse Slot ---
        let (ms_text, ms_col, ms_pinned) = match profiles[idx].mouse {
            KbmDeviceBinding::Pinned(key) => (kbm_label(key, KbmKind::Mouse, kbm, saved_names), accent, true),
            KbmDeviceBinding::Shared => (t!("input_stage.mouse_shared").to_string(), TEXT2, false),
            KbmDeviceBinding::None => (t!("input_stage.mouse_none").to_string(), TEXT3, false),
        };
        if let Some(act) = draw_slot_row(ui, Icon::Mouse, &ms_text, ms_col, ms_pinned) {
            match act {
                SlotAction::Click => {
                    profiles[idx].mouse = match profiles[idx].mouse {
                        KbmDeviceBinding::None => KbmDeviceBinding::Shared,
                        KbmDeviceBinding::Shared | KbmDeviceBinding::Pinned(_) => KbmDeviceBinding::None,
                    };
                    profiles[idx].mode = InstanceInputMode::Custom;
                    changed = true;
                }
                SlotAction::Clear => {
                    profiles[idx].mouse = KbmDeviceBinding::None;
                    profiles[idx].mode = InstanceInputMode::Custom;
                    changed = true;
                }
            }
        }

        ui.add_space(5.0);

        // --- Stacked Controller Ports (0..=8) ---
        let mut remove_port: Option<usize> = None;
        let mut swap_ports: Option<(usize, usize)> = None;
        let pad_len = profiles[idx].pads.len();
        for port_i in 0..pad_len {
            let binding = profiles[idx].pads[port_i];
            let (label, col, dot) = match binding {
                PadPortBinding::Auto => (format!("{} · {}", t!("input_stage.port", n = port_i + 1), t!("game.input_auto")), TEXT2, None),
                PadPortBinding::AnyPad => (format!("{} · {}", t!("input_stage.port", n = port_i + 1), t!("game.input_any_pad")), TEXT, None),
                PadPortBinding::Pinned(pin) => {
                    let tok = pin.to_token();
                    match pads.iter().find(|d| d.id == tok) {
                        Some(dev) => (format!("{} · {}", t!("input_stage.port", n = port_i + 1), dev.label), TEXT, Some(GOOD)),
                        None => {
                            let saved = saved_names.get(&tok).cloned().unwrap_or(tok);
                            (format!("{} · {saved} ({})", t!("input_stage.port", n = port_i + 1), t!("game.input_offline")), WARN, Some(WARN))
                        }
                    }
                }
            };
            ui.horizontal(|ui| {
                let sx = ui.spacing().item_spacing.x;
                let show_up = pad_len > 1 && port_i > 0;
                let show_down = pad_len > 1 && port_i + 1 < pad_len;
                let mut btn_area = mini_btn_width(ui, "×") + sx;
                if show_up {
                    btn_area += mini_btn_width(ui, "↑") + sx;
                }
                if show_down {
                    btn_area += mini_btn_width(ui, "↓") + sx;
                }
                let row_w = (ui.available_width() - btn_area).max(60.0);
                let (r, rresp) = ui.allocate_exact_size(vec2(row_w, 24.0), Sense::hover());
                let p = ui.painter();
                p.rect_filled(r, 7.0, theme::FIELD);
                p.rect_stroke(r, 7.0, Stroke::new(1.0, theme::line()), egui::StrokeKind::Inside);
                let mut x = r.left() + 8.0;
                if let Some(dc) = dot {
                    fx::dot(p, pos2(x + 3.0, r.center().y), 3.0, dc);
                    x += 12.0;
                } else {
                    Icon::Gamepad.paint(p, pos2(x + 5.0, r.center().y), 12.0, TEXT2);
                    x += 16.0;
                }
                let tr = Rect::from_min_max(pos2(x, r.top()), pos2((r.right() - 6.0).max(x + 12.0), r.bottom()));
                let mut job = egui::text::LayoutJob::simple_singleline(label.clone(), theme::font(11.5), col);
                job.wrap = egui::text::TextWrapping::truncate_at_width(tr.width());
                let g = p.layout_job(job);
                p.with_clip_rect(tr).galley(pos2(tr.left(), r.center().y - g.size().y / 2.0), g, col);
                rresp.on_hover_text(&label);

                if show_up && mini_btn(ui, "↑", TEXT2) {
                    swap_ports = Some((port_i, port_i - 1));
                }
                if show_down && mini_btn(ui, "↓", TEXT2) {
                    swap_ports = Some((port_i, port_i + 1));
                }
                if mini_btn(ui, "×", TEXT3) {
                    remove_port = Some(port_i);
                }
            });
            ui.add_space(2.0);
        }
        if let Some((a, b)) = swap_ports {
            profiles[idx].pads.swap(a, b);
            profiles[idx].mode = InstanceInputMode::Custom;
            changed = true;
        }
        if let Some(rm) = remove_port {
            profiles[idx].pads.remove(rm);
            profiles[idx].mode = InstanceInputMode::Custom;
            changed = true;
        }
        if profiles[idx].pads.len() < MAX_PADS_PER_INSTANCE {
            if mini_btn(ui, &format!("+ {}", t!("input_stage.add_pad")), ACCENT_HI) {
                profiles[idx].pads.push(PadPortBinding::AnyPad);
                profiles[idx].mode = InstanceInputMode::Custom;
                changed = true;
            }
        }
    });

    // Click-to-assign or drag-and-drop onto this instance card.
    // Only capture clicks over the full card while click-to-assign (`selected.is_some()`)
    // is active; otherwise use `Sense::hover()` so child buttons/slots receive clicks.
    let card_rect = resp.response.rect;
    let top_hi = Rect::from_min_size(card_rect.min + vec2(12.0, 1.0), vec2((card_rect.width() - 24.0).max(0.0), 1.0));
    ui.painter().rect_filled(top_hi, 0.5, Color32::from_white_alpha(18));
    #[cfg(test)]
    ui.ctx().data_mut(|d| d.insert_temp(egui::Id::unique(("stage-card-rect", idx)), card_rect));
    let drop_sense = if selected.is_some() { Sense::click() } else { Sense::hover() };
    let mut drop_resp = ui.interact(card_rect, ui.make_persistent_id(("stage-card-drop", idx)), drop_sense);
    if selected.is_some() {
        drop_resp = drop_resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    if let Some(payload) = drop_resp.dnd_release_payload::<StageDevice>() {
        assign_device_to_instance(profiles, idx, &payload);
        let (tok, lbl) = payload.name_entry();
        saved_names.insert(tok, lbl);
        changed = true;
    } else if drop_resp.clicked()
        && let Some(sel) = selected
    {
        assign_device_to_instance(profiles, idx, sel);
        let (tok, lbl) = sel.name_entry();
        saved_names.insert(tok, lbl);
        changed = true;
    }
    if drop_resp.dnd_hover_payload::<StageDevice>().is_some() || (selected.is_some() && drop_resp.hovered()) {
        ui.painter().rect_stroke(card_rect, 12.0, Stroke::new(2.0, accent), egui::StrokeKind::Inside);
    }

    changed
}

enum SlotAction {
    Click,
    Clear,
}

fn draw_slot_row(ui: &mut egui::Ui, icon: Icon, label: &str, color: Color32, show_clear: bool) -> Option<SlotAction> {
    let mut act = None;
    ui.horizontal(|ui| {
        let clear_w = if show_clear { mini_btn_width(ui, "×") + ui.spacing().item_spacing.x } else { 0.0 };
        let row_w = (ui.available_width() - clear_w).max(60.0);
        let (r, resp) = ui.allocate_exact_size(vec2(row_w, 24.0), Sense::click());
        let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
        let hot = theme::anim(ui.ctx(), resp.id.with("hot"), resp.hovered() || widgets::is_focused(&resp));
        let p = ui.painter();
        p.rect_filled(r, 7.0, theme::mix(theme::FIELD, theme::CARD_HI, hot));
        let top_hi = Rect::from_min_size(r.min + vec2(7.0, 1.0), vec2((r.width() - 14.0).max(0.0), 1.0));
        p.rect_filled(top_hi, 0.5, Color32::from_white_alpha((8.0 + 12.0 * hot) as u8));
        p.rect_stroke(r, 7.0, Stroke::new(1.0, theme::mix(theme::line(), theme::line_strong(), hot)), egui::StrokeKind::Inside);
        icon.paint(p, pos2(r.left() + 13.0, r.center().y), 12.5, color);
        let tr = Rect::from_min_max(pos2(r.left() + 26.0, r.top()), pos2((r.right() - 6.0).max(r.left() + 38.0), r.bottom()));
        let mut job = egui::text::LayoutJob::simple_singleline(label.to_string(), theme::font(11.5), color);
        job.wrap = egui::text::TextWrapping::truncate_at_width(tr.width());
        let g = p.layout_job(job);
        p.with_clip_rect(tr).galley(pos2(tr.left(), r.center().y - g.size().y / 2.0), g, color);
        widgets::ring(ui, &resp, 7.0);
        if resp.clicked() {
            act = Some(SlotAction::Click);
        }
        resp.on_hover_text(label);
        if show_clear && mini_btn(ui, "×", TEXT3) {
            act = Some(SlotAction::Clear);
        }
    });
    act
}

fn button_width(ui: &egui::Ui, has_icon: bool, label: &str) -> f32 {
    let galley = ui.painter().layout_no_wrap(label.to_string(), theme::strong(14.0), TEXT);
    let icon_w = if has_icon { if label.is_empty() { 16.0 } else { 24.0 } } else { 0.0 };
    galley.size().x + icon_w + if label.is_empty() { 18.0 } else { 30.0 }
}

fn mini_btn_width(ui: &egui::Ui, label: &str) -> f32 {
    ui.painter().layout_no_wrap(label.to_string(), theme::strong(11.0), TEXT).size().x + 12.0
}

fn mini_btn(ui: &mut egui::Ui, label: &str, color: Color32) -> bool {
    let gal = ui.painter().layout_no_wrap(label.to_string(), theme::strong(11.0), Color32::PLACEHOLDER);
    let (r, resp) = ui.allocate_exact_size(vec2(gal.size().x + 12.0, 22.0), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let hot = theme::anim(ui.ctx(), resp.id.with("hot"), resp.hovered() || widgets::is_focused(&resp));
    ui.painter().rect_filled(r, 6.0, Color32::from_white_alpha((8.0 + 12.0 * hot) as u8));
    ui.painter().galley(pos2(r.center().x - gal.size().x / 2.0, r.center().y - gal.size().y / 2.0), gal, theme::mix(color, TEXT, hot));
    widgets::ring(ui, &resp, 6.0);
    resp.clicked()
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::Pos2;

    #[test]
    fn split_kb_and_mouse_across_different_instances_and_stack_pads() {
        let mut profiles = vec![InstanceInputs::auto(), InstanceInputs::auto()];
        let kb1 = StageDevice::Keyboard { key: 0x1111, label: "KB 1".into() };
        let ms1 = StageDevice::Mouse { key: 0x2222, label: "Mouse 1".into() };
        let pad1 = StageDevice::Pad { pin: DevicePin::XInput(0), token: "xinput:0".into(), label: "Xbox #1".into() };
        let pad2 = StageDevice::Pad { pin: DevicePin::Wgi(0x5555), token: "wgi:0000000000005555".into(), label: "Xbox #5".into() };

        // Assign Keyboard #1 to P1 and Mouse #1 to P2 (split pair!).
        assign_device_to_instance(&mut profiles, 0, &kb1);
        assign_device_to_instance(&mut profiles, 1, &ms1);
        assert_eq!(profiles[0].keyboard, KbmDeviceBinding::Pinned(0x1111));
        assert_eq!(profiles[0].mouse, KbmDeviceBinding::Shared);
        assert_eq!(profiles[1].mouse, KbmDeviceBinding::Pinned(0x2222));
        assert_eq!(profiles[1].keyboard, KbmDeviceBinding::Shared);

        // Stack two controllers (including >4 Xbox WGI overflow pad) onto P1.
        assign_device_to_instance(&mut profiles, 0, &pad1);
        assign_device_to_instance(&mut profiles, 0, &pad2);
        assert_eq!(profiles[0].pads, vec![PadPortBinding::Pinned(DevicePin::XInput(0)), PadPortBinding::Pinned(DevicePin::Wgi(0x5555))]);

        // Reassigning KB #1 to P2 deduplicates it from P1 cleanly without touching P1's pads.
        assign_device_to_instance(&mut profiles, 1, &kb1);
        assert_eq!(profiles[0].keyboard, KbmDeviceBinding::None);
        assert_eq!(profiles[1].keyboard, KbmDeviceBinding::Pinned(0x1111));
        assert_eq!(profiles[0].pads.len(), 2);
    }

    #[test]
    fn unassign_device_removes_target_without_touching_other_slots() {
        let mut profiles = vec![InstanceInputs::auto(), InstanceInputs::auto()];
        let kb1 = StageDevice::Keyboard { key: 0x1111, label: "KB 1".into() };
        let ms1 = StageDevice::Mouse { key: 0x2222, label: "Mouse 1".into() };
        let pad1 = StageDevice::Pad { pin: DevicePin::XInput(0), token: "xinput:0".into(), label: "Xbox #1".into() };
        let pad2 = StageDevice::Pad { pin: DevicePin::XInput(1), token: "xinput:1".into(), label: "Xbox #2".into() };

        // Assign KB + Mouse + 2 pads to P1, then unassign each one cleanly.
        assign_device_to_instance(&mut profiles, 0, &kb1);
        assign_device_to_instance(&mut profiles, 0, &ms1);
        assign_device_to_instance(&mut profiles, 0, &pad1);
        assign_device_to_instance(&mut profiles, 0, &pad2);

        unassign_device_from_instance(&mut profiles, 0, &kb1);
        assert_eq!(profiles[0].keyboard, KbmDeviceBinding::None);
        assert_eq!(profiles[0].mouse, KbmDeviceBinding::Pinned(0x2222));
        assert_eq!(profiles[0].pads.len(), 2);

        unassign_device_from_instance(&mut profiles, 0, &ms1);
        assert_eq!(profiles[0].mouse, KbmDeviceBinding::None);
        assert_eq!(profiles[0].pads.len(), 2);

        unassign_device_from_instance(&mut profiles, 0, &pad1);
        assert_eq!(profiles[0].pads, vec![PadPortBinding::Pinned(DevicePin::XInput(1))]);

        // Removing the last pinned device resets P1 back to Auto cleanly.
        unassign_device_from_instance(&mut profiles, 0, &pad2);
        assert!(profiles[0].is_auto());

        // Single pad on a fresh Auto slot also resets to Auto when unassigned.
        assign_device_to_instance(&mut profiles, 1, &pad1);
        assert_eq!(profiles[1].pads, vec![PadPortBinding::Pinned(DevicePin::XInput(0))]);
        unassign_device_from_instance(&mut profiles, 1, &pad1);
        assert!(profiles[1].is_auto());

        // Out-of-bounds target is a safe no-op.
        unassign_device_from_instance(&mut profiles, 99, &kb1);
    }

    #[test]
    fn unassign_device_preserves_watch_only_and_restores_auto_for_kbm() {
        let kb1 = StageDevice::Keyboard { key: 0x1111, label: "KB 1".into() };
        let ms1 = StageDevice::Mouse { key: 0x2222, label: "Mouse 1".into() };

        // Pinning then unpinning a keyboard or mouse on a fresh Auto slot restores Auto cleanly.
        let mut profiles = vec![InstanceInputs::auto(), InstanceInputs::auto()];
        assign_device_to_instance(&mut profiles, 0, &kb1);
        unassign_device_from_instance(&mut profiles, 0, &kb1);
        assert!(profiles[0].is_auto(), "unpinning sole keyboard on Auto slot should restore Auto");

        assign_device_to_instance(&mut profiles, 1, &ms1);
        unassign_device_from_instance(&mut profiles, 1, &ms1);
        assert!(profiles[1].is_auto(), "unpinning sole mouse on Auto slot should restore Auto");

        // WatchOnly mode must be preserved when unassigning or deduplicating a pinned device.
        profiles[0] = InstanceInputs {
            keyboard: KbmDeviceBinding::Pinned(0x1111),
            mouse: KbmDeviceBinding::Pinned(0x2222),
            pads: Vec::new(),
            mode: InstanceInputMode::WatchOnly,
        };
        unassign_device_from_instance(&mut profiles, 0, &kb1);
        assert_eq!(profiles[0].mode, InstanceInputMode::WatchOnly);
        assert_eq!(profiles[0].keyboard, KbmDeviceBinding::None);

        assign_device_to_instance(&mut profiles, 1, &ms1);
        assert_eq!(profiles[0].mode, InstanceInputMode::WatchOnly, "deduplicating from WatchOnly must not reset it to Auto");
        assert_eq!(profiles[0].mouse, KbmDeviceBinding::None);
    }

    #[test]
    fn presets_build_expected_profiles() {
        let kbm = vec![
            KbmDeviceInfo { key: 0x1, token: "kb:0000000000000001".into(), kind: KbmKind::Keyboard, label: "KB A".into(), badge: "USB".into(), active: false, last_activity: String::new() },
            KbmDeviceInfo { key: 0x2, token: "kb:0000000000000002".into(), kind: KbmKind::Keyboard, label: "KB B".into(), badge: "USB".into(), active: false, last_activity: String::new() },
            KbmDeviceInfo { key: 0x3, token: "mouse:0000000000000003".into(), kind: KbmKind::Mouse, label: "Mouse A".into(), badge: "USB".into(), active: false, last_activity: String::new() },
            KbmDeviceInfo { key: 0x4, token: "mouse:0000000000000004".into(), kind: KbmKind::Mouse, label: "Mouse B".into(), badge: "USB".into(), active: false, last_activity: String::new() },
        ];
        let split = apply_preset_split_kbm(2, &kbm);
        assert_eq!(split[0].keyboard, KbmDeviceBinding::Pinned(0x1));
        assert_eq!(split[0].mouse, KbmDeviceBinding::Pinned(0x3));
        assert_eq!(split[1].keyboard, KbmDeviceBinding::Pinned(0x2));
        assert_eq!(split[1].mouse, KbmDeviceBinding::Pinned(0x4));
        assert!(multi_mouse_in(&split));

        let two = apply_preset_two_pads(2);
        assert_eq!(two[0].pads.len(), 2);
        assert_eq!(two[1].pads.len(), 2);
        assert!(!multi_mouse_in(&two));

        let pads_only = apply_preset_pads_only(2);
        assert_eq!(pads_only[0].keyboard, KbmDeviceBinding::None);
        assert_eq!(pads_only[0].mouse, KbmDeviceBinding::None);
        assert_eq!(pads_only[0].pads, vec![PadPortBinding::AnyPad]);
    }

    #[test]
    fn input_stage_modal_renders_cleanly_with_split_kbm_and_multi_pad() {
        let ctx = egui::Context::default();
        let mut stage = InputStage {
            game_key: "test".into(),
            game_name: "Starlight Co-op".into(),
            selected: None,
            wizard: None,
            show_monitor: true,
            count: 2,
            opened_at: Instant::now(),
            closing_at: None,
            focus_first: false,
            pad_scroll_vel: 0.0,
        };
        let mut o = GameOptions { players: 2, split_screen: true, ..Default::default() };
        o.set_split_profile(
            0,
            &InstanceInputs {
                keyboard: KbmDeviceBinding::Pinned(0x1111),
                mouse: KbmDeviceBinding::None,
                pads: vec![PadPortBinding::Pinned(DevicePin::XInput(0)), PadPortBinding::Pinned(DevicePin::Wgi(0x5555))],
                mode: InstanceInputMode::Custom,
            },
        );
        o.set_split_profile(
            1,
            &InstanceInputs {
                keyboard: KbmDeviceBinding::None,
                mouse: KbmDeviceBinding::Pinned(0x2222),
                pads: Vec::new(),
                mode: InstanceInputMode::Custom,
            },
        );
        let pads = vec![
            DeviceInfo { id: "xinput:0".into(), label: "Xbox Controller #1".into(), badge: "XInput #1".into(), kind: crate::host::pad::DeviceKind::Gamepad, style: crate::host::pad::Style::Xbox, active: true },
            DeviceInfo { id: "wgi:0000000000005555".into(), label: "Xbox Controller #5".into(), badge: "Xbox #5".into(), kind: crate::host::pad::DeviceKind::Gamepad, style: crate::host::pad::Style::Xbox, active: false },
        ];
        let kbm = vec![
            KbmDeviceInfo { key: 0x1111, token: "kb:0000000000001111".into(), kind: KbmKind::Keyboard, label: "Keyboard #1".into(), badge: "USB".into(), active: true, last_activity: "W".into() },
            KbmDeviceInfo { key: 0x2222, token: "mouse:0000000000002222".into(), kind: KbmKind::Mouse, label: "Mouse #1".into(), badge: "USB".into(), active: false, last_activity: String::new() },
        ];
        let names = vec!["Alice".to_string(), "Bob".to_string()];
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0))),
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, |_ui| {
            let (closed, changed) = show_modal(&ctx, &mut stage, &mut o, &names, &pads, Some(&pads[0]), &kbm);
            assert!(!closed);
            assert!(!changed);
        });
        assert!(!out.shapes.is_empty());
        out.textures_delta.clear();
    }

    #[test]
    fn four_player_input_stage_keeps_all_four_cards_inside_modal() {
        let ctx = egui::Context::default();
        let mut stage = InputStage {
            game_key: "test4".into(),
            game_name: "Starlight Co-op".into(),
            selected: None,
            wizard: None,
            show_monitor: false,
            count: 4,
            opened_at: Instant::now(),
            closing_at: None,
            focus_first: false,
            pad_scroll_vel: 0.0,
        };
        let mut o = GameOptions { players: 4, split_screen: true, ..Default::default() };
        let names = vec!["Player 1".into(), "Player 2".into(), "Player 3".into(), "Player 4".into()];
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0));
        let modal_w = (screen.width() - 32.0).min(1080.0).max(320.0);
        let modal_h = (screen.height() - 32.0).min(720.0).max(320.0);
        let modal_rect = Rect::from_center_size(screen.center(), vec2(modal_w, modal_h));
        for _ in 0..2 {
            let raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
            let mut out = ctx.run_ui(raw, |_ui| {
                show_modal(&ctx, &mut stage, &mut o, &names, &[], None, &[]);
            });
            out.textures_delta.clear();
        }
        let rects: Vec<Rect> = (0..4)
            .map(|i| ctx.data(|d| d.get_temp::<Rect>(egui::Id::unique(("stage-card-rect", i)))).expect("card rect recorded"))
            .collect();
        for (i, r) in rects.iter().enumerate() {
            assert!(r.min.x >= modal_rect.min.x, "P{} left edge clipped: {r:?} vs {modal_rect:?}", i + 1);
            assert!(r.max.x <= modal_rect.max.x, "P{} right edge overflows modal: {r:?} vs {modal_rect:?}", i + 1);
            assert!(r.width() >= 180.0 && r.width() <= 400.0, "P{} unexpected card width: {r:?}", i + 1);
        }
        assert!(rects[0].max.x < rects[1].min.x, "P1 and P2 should sit side-by-side without overlapping: {:?} vs {:?}", rects[0], rects[1]);
        assert!(rects[2].max.x < rects[3].min.x, "P3 and P4 should sit side-by-side without overlapping: {:?} vs {:?}", rects[2], rects[3]);
        assert!(rects[0].max.y < rects[2].min.y, "Row 2 should sit below Row 1: {:?} vs {:?}", rects[0], rects[2]);
    }
}
