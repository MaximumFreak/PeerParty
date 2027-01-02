//! Pane chip collection, layout, and drag/drop FX helpers extracted from `inputs_stage.rs`.

use eframe::egui::{self, Color32, Pos2, Rect, Stroke, pos2};

use super::{
    INPUT_DRAG_PICKUP_SECS, INPUT_DROP_RIPPLE_SECS, INPUT_SNAP_BACK_SECS, ShellSessionView, ShellUi,
};
use peerparty_input::input_hub::KbmKind;
use peerparty_input::stage::StageDevice;
use peerparty_rt::launch_types::{
    InstanceInputMode, InstanceInputs, KbmDeviceBinding, PadPortBinding,
};
use peerparty_rt::t;
use peerparty_ui_kit::icons::Icon;
use peerparty_ui_kit::input_stage::{
    draw_drag_ghost_card, kbm_info_for, layout_pane_chips, owner_of_device,
};
use peerparty_ui_kit::theme::{self, GOOD, TEXT2, WARN};

pub(super) struct StagePointer {
    pub(super) cursor: Pos2,
    pub(super) pointer_down: bool,
    pub(super) pressed_now: bool,
    pub(super) released_now: bool,
    pub(super) pointer_free: bool,
}

pub(super) struct StageDrawCtx<'a> {
    pub(super) stage_rect: Rect,
    pub(super) ease: f32,
    pub(super) pulse_wave: f32,
    pub(super) view: &'a ShellSessionView,
    pub(super) profiles: &'a [InstanceInputs],
    pub(super) pointer: StagePointer,
    pub(super) has_active_drag: bool,
    pub(super) is_targeting: bool,
    pub(super) hovered_drag_pane: Option<usize>,
    pub(super) hovered_select_pane: Option<usize>,
}

#[derive(Default)]
pub(super) struct ChipLayoutScratch {
    pub(super) chip_font: f32,
    pub(super) chip_icon: f32,
    pub(super) chip_h: f32,
    pub(super) chip_pad_x: f32,
    pub(super) chip_gap: f32,
    pub(super) measured: Vec<(f32, f32, Option<std::sync::Arc<egui::Galley>>)>,
    pub(super) ideal_ws: Vec<f32>,
    pub(super) rows: Vec<Vec<(usize, f32)>>,
}

pub(super) fn compute_chip_layout_into(
    clip: &egui::Painter,
    pane_idx: usize,
    chips: &[PaneChip<'_>],
    avail_w: f32,
    avail_h: f32,
    is_auto: bool,
    out: &mut ChipLayoutScratch,
) {
    let size_basis = avail_w.min(avail_h * 1.6);
    let scale = ((size_basis - 180.0) / 360.0).clamp(0.0, 1.0);
    let mut chip_font = 11.5 + 5.5 * scale;
    let mut chip_icon = 13.0 + 7.0 * scale;
    let mut chip_h = 28.0 + 16.0 * scale;
    let mut chip_pad_x = 10.0 + 6.0 * scale;
    let mut chip_gap = 6.0 + 4.0 * scale;

    let measure_into = |font_sz: f32,
                        icon_sz: f32,
                        pad_x: f32,
                        measured: &mut Vec<(f32, f32, Option<std::sync::Arc<egui::Galley>>)>,
                        ideal_ws: &mut Vec<f32>| {
        measured.clear();
        ideal_ws.clear();
        for (chip_idx, chip) in chips.iter().enumerate() {
            let removable = chip.pinned_dev.is_some();
            let dot_w = if chip.active { icon_sz * 0.65 } else { 0.0 };
            let x_w = if removable { icon_sz * 1.15 + 4.0 } else { 0.0 };
            let extra_w = pad_x * 2.0 + icon_sz + 8.0 + dot_w + x_w;
            let gal = cached_no_wrap_galley(
                clip,
                egui::Id::unique(("stage-chip-lbl", pane_idx, chip_idx)),
                &chip.label,
                theme::strong(font_sz),
            );
            let total_w = gal.size().x + extra_w;
            let fits = total_w <= avail_w;
            let w = total_w.min(avail_w);
            measured.push((w, extra_w, fits.then_some(gal)));
            ideal_ws.push(w);
        }
    };

    measure_into(
        chip_font,
        chip_icon,
        chip_pad_x,
        &mut out.measured,
        &mut out.ideal_ws,
    );
    out.rows = layout_pane_chips(&out.ideal_ws, avail_w, chip_gap);
    let auto_hint_h = if is_auto { 20.0 } else { 0.0 };
    let rows_h =
        |n: usize, ch: f32, gap: f32| -> f32 { n as f32 * ch + (n.saturating_sub(1)) as f32 * gap };
    let needed_h = rows_h(out.rows.len(), chip_h, chip_gap) + auto_hint_h;
    if needed_h > avail_h && chip_h > 26.0 {
        let shrink = ((avail_h - auto_hint_h).max(26.0)
            / rows_h(out.rows.len(), chip_h, chip_gap).max(1.0))
        .clamp(0.55, 1.0);
        chip_h = (chip_h * shrink).max(26.0);
        chip_font = (chip_font * shrink).max(11.0);
        chip_icon = (chip_icon * shrink).max(12.5);
        chip_pad_x = (chip_pad_x * shrink).max(9.0);
        chip_gap = (chip_gap * shrink).max(5.0);
        measure_into(
            chip_font,
            chip_icon,
            chip_pad_x,
            &mut out.measured,
            &mut out.ideal_ws,
        );
        out.rows = layout_pane_chips(&out.ideal_ws, avail_w, chip_gap);
    }

    out.chip_font = chip_font;
    out.chip_icon = chip_icon;
    out.chip_h = chip_h;
    out.chip_pad_x = chip_pad_x;
    out.chip_gap = chip_gap;
}

impl ShellUi {
    pub(super) fn paint_stage_fx(&self, ctx: &egui::Context, stage: &StageDrawCtx<'_>) {
        let fx_layer =
            egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("shell-inputs-fx"));
        let fx_p = ctx.layer_painter(fx_layer);

        for rip in &self.inputs_tab.drop_ripples {
            let t =
                (rip.started_at.elapsed().as_secs_f32() / INPUT_DROP_RIPPLE_SECS).clamp(0.0, 1.0);
            let rease = 1.0 - (1.0 - t).powi(3);
            let radius = 14.0 + 72.0 * rease;
            let alpha = (1.0 - t).powi(2) * stage.ease;
            fx_p.circle_stroke(
                rip.center,
                radius,
                Stroke::new(2.5 * (1.0 - t * 0.5), rip.color.gamma_multiply(alpha)),
            );
            fx_p.circle_filled(
                rip.center,
                radius * 0.45,
                rip.color.gamma_multiply(0.16 * alpha),
            );
        }

        for sb in &self.inputs_tab.snap_backs {
            let t = (sb.started_at.elapsed().as_secs_f32() / INPUT_SNAP_BACK_SECS).clamp(0.0, 1.0);
            let sease = 1.0 - (1.0 - t).powi(3);
            let pos = pos2(
                sb.from.x + (sb.to.x - sb.from.x) * sease,
                sb.from.y + (sb.to.y - sb.from.y) * sease,
            );
            let fade = (1.0 - t) * stage.ease;
            draw_drag_ghost_card(&fx_p, pos, &sb.device, None, false, 1.0 - 0.08 * t, fade);
        }

        if let Some(drag) = self
            .inputs_tab
            .input_drag
            .as_ref()
            .filter(|d| d.is_active())
        {
            let pick_t = if self.feedback.animations {
                drag.picked_at().map_or(1.0, |at| {
                    (at.elapsed().as_secs_f32() / INPUT_DRAG_PICKUP_SECS).clamp(0.0, 1.0)
                })
            } else {
                1.0
            };
            let pick_scale = 0.92 + 0.08 * (1.0 - (1.0 - pick_t).powi(3));
            let is_move = drag.from_pane.is_some()
                || stage.hovered_drag_pane.is_some_and(|h| {
                    owner_of_device(stage.profiles, &drag.device).is_some_and(|(o, _)| o != h)
                });
            let badge = match stage.hovered_drag_pane {
                Some(h) if drag.from_pane != Some(h) => {
                    let prefix = if is_move { "⇄" } else { "→" };
                    Some((
                        format!("{prefix} P{}", h + 1),
                        crate::input_widgets::player_color(h),
                    ))
                }
                None if drag.from_pane.is_some() => {
                    Some((t!("shell.inputs_unassign").to_string(), WARN))
                }
                _ => None,
            };
            draw_drag_ghost_card(
                &fx_p,
                drag.ghost_pos,
                &drag.device,
                badge.as_ref().map(|(s, c)| (s.as_str(), *c)),
                true,
                pick_scale,
                stage.ease,
            );
        }
    }
}

pub(super) fn collect_pane_chips_into<'a>(
    view: &'a ShellSessionView,
    pane_idx: usize,
    prof: &InstanceInputs,
    col: Color32,
    chips: &mut Vec<PaneChip<'a>>,
) {
    chips.clear();
    if prof.mode == InstanceInputMode::WatchOnly {
        return;
    }
    // Keyboard chip
    match prof.keyboard {
        KbmDeviceBinding::Pinned(key) => {
            let (lbl, active) = kbm_info_for(key, KbmKind::Keyboard, &view.input.kbm_devices);
            chips.push(PaneChip {
                icon: Icon::Keyboard,
                label: std::borrow::Cow::Owned(lbl.clone()),
                active,
                accent: col,
                pinned_dev: Some(StageDevice::Keyboard { key, label: lbl }),
            });
        }
        KbmDeviceBinding::Shared
            if !view.input.kbm_off && view.input.kbm_player == Some(pane_idx) =>
        {
            chips.push(PaneChip {
                icon: Icon::Keyboard,
                label: std::borrow::Cow::Borrowed(t!("input_stage.kb_shared")),
                active: view
                    .input
                    .kbm_devices
                    .iter()
                    .any(|d| d.kind == KbmKind::Keyboard && d.active),
                accent: TEXT2,
                pinned_dev: None,
            });
        }
        _ => {}
    }
    // Mouse chip
    match prof.mouse {
        KbmDeviceBinding::Pinned(key) => {
            let (lbl, active) = kbm_info_for(key, KbmKind::Mouse, &view.input.kbm_devices);
            chips.push(PaneChip {
                icon: Icon::Mouse,
                label: std::borrow::Cow::Owned(lbl.clone()),
                active,
                accent: col,
                pinned_dev: Some(StageDevice::Mouse { key, label: lbl }),
            });
        }
        KbmDeviceBinding::Shared
            if !view.input.kbm_off && view.input.kbm_player == Some(pane_idx) =>
        {
            chips.push(PaneChip {
                icon: Icon::Mouse,
                label: std::borrow::Cow::Borrowed(t!("input_stage.mouse_shared")),
                active: view
                    .input
                    .kbm_devices
                    .iter()
                    .any(|d| d.kind == KbmKind::Mouse && d.active),
                accent: TEXT2,
                pinned_dev: None,
            });
        }
        _ => {}
    }
    // Controller chip(s)
    let multi_pad = prof.pads.len() > 1;
    let pad_pressed = view
        .session
        .players
        .get(pane_idx)
        .is_some_and(|pl| pl.pad_pressed);
    for (port_idx, binding) in prof.pads.iter().enumerate() {
        match binding {
            PadPortBinding::Pinned(pin) => {
                let tok = pin.to_token();
                let (raw_lbl, active) = match view.input.pad_devices.iter().find(|d| d.id == tok) {
                    Some(dev) => (dev.label.clone(), dev.active || pad_pressed),
                    None => (tok.clone(), pad_pressed),
                };
                let lbl = if multi_pad {
                    std::borrow::Cow::Owned(format!(
                        "{} · {raw_lbl}",
                        t!("input_stage.port", n = port_idx + 1)
                    ))
                } else {
                    std::borrow::Cow::Owned(raw_lbl.clone())
                };
                chips.push(PaneChip {
                    icon: Icon::Gamepad,
                    label: lbl,
                    active,
                    accent: col,
                    pinned_dev: Some(StageDevice::Pad {
                        pin: *pin,
                        token: tok,
                        label: raw_lbl,
                    }),
                });
            }
            PadPortBinding::Auto | PadPortBinding::AnyPad => {
                if let Some(name) = view
                    .input
                    .seated_pads
                    .get(pane_idx)
                    .and_then(|v| v.get(port_idx))
                    .filter(|s| !s.is_empty())
                {
                    let lbl = if multi_pad {
                        std::borrow::Cow::Owned(format!(
                            "{} · {name}",
                            t!("input_stage.port", n = port_idx + 1)
                        ))
                    } else {
                        std::borrow::Cow::Borrowed(name.as_str())
                    };
                    let dev_active = view
                        .input
                        .pad_devices
                        .iter()
                        .find(|d| d.label == *name)
                        .is_some_and(|d| d.active);
                    chips.push(PaneChip {
                        icon: Icon::Gamepad,
                        label: lbl,
                        active: dev_active || pad_pressed,
                        accent: GOOD,
                        pinned_dev: None,
                    });
                }
            }
        }
    }
}

pub(super) struct PaneChip<'a> {
    pub(super) icon: Icon,
    pub(super) label: std::borrow::Cow<'a, str>,
    pub(super) active: bool,
    pub(super) accent: Color32,
    pub(super) pinned_dev: Option<StageDevice>,
}

pub(super) fn effective_profiles(view: &ShellSessionView, count: usize) -> Vec<InstanceInputs> {
    let mut out = view.input.profiles.clone();
    out.resize_with(count, InstanceInputs::auto);
    out
}

pub(crate) fn assign_toast_msg(label: &str, target: usize, moved: bool) -> String {
    if moved {
        t!("shell.inputs_toast_moved", dev = label, n = target + 1)
    } else {
        t!("shell.inputs_toast_assigned", dev = label, n = target + 1)
    }
}

pub(super) use peerparty_ui_kit::galley_cache::{
    cached_no_wrap as cached_no_wrap_galley, cached_truncated as cached_truncated_galley,
};
