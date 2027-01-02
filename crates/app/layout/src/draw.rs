mod overlay;
mod pills;

use egui::{self, Align2, Color32, CornerRadius, Pos2, Rect, Stroke, Vec2, pos2, vec2};
use peerparty_protocol::session::NormRect;

use super::controls::*;
use super::geometry::*;
use super::pad_nav::ToolbarItem;
use super::*;
use peerparty_rt::t;
use peerparty_ui_kit::icons::Glyph;
use peerparty_ui_kit::theme::TEXT;

use self::overlay::CanvasOverlayArgs;
use self::pills::PanePillsArgs;

pub(super) struct CanvasDrawArgs<'a> {
    screen: Vec2,
    canvas: Rect,
    bar_y: f32,
    info: &'a StudioInfo,
    pressed_now: bool,
    released_now: bool,
    embedded: bool,
}

#[derive(Clone)]
struct ActivePresetCache {
    count: usize,
    mon_count: usize,
    slots: Vec<PaneSlot>,
    matched_mask: u64,
}

fn matched_presets_mask(
    ctx: &egui::Context,
    count: usize,
    mon_count: usize,
    slots: &[PaneSlot],
    presets: &[(&'static str, LayoutPreset, Option<&'static str>)],
) -> u64 {
    let id = egui::Id::unique("studio-active-presets");
    if let Some(mask) = ctx.data(|d| {
        d.get_temp::<ActivePresetCache>(id)
            .filter(|c| c.count == count && c.mon_count == mon_count && c.slots.as_slice() == slots)
            .map(|c| c.matched_mask)
    }) {
        return mask;
    }
    let mut mask = 0u64;
    for (idx, (_, preset, _)) in presets.iter().enumerate() {
        if idx < 64 && preset.to_slots_for(count, mon_count).as_slice() == slots {
            mask |= 1u64 << idx;
        }
    }
    ctx.data_mut(|d| {
        d.insert_temp(
            id,
            ActivePresetCache {
                count,
                mon_count,
                slots: slots.to_vec(),
                matched_mask: mask,
            },
        );
    });
    mask
}

fn format_monitor_label(buf: &mut [u8; 24], display_index: usize, count: usize) -> &str {
    use std::io::Write;
    let mut cursor = std::io::Cursor::new(buf.as_mut_slice());
    let _ = write!(cursor, "M{display_index} ({count})");
    let n = cursor.position() as usize;
    std::str::from_utf8(buf.get(..n).unwrap_or_default()).unwrap_or("")
}

struct ToolbarArgs<'a> {
    screen: Vec2,
    bar_y: f32,
    count: usize,
    mon_count: usize,
    active_mon: usize,
    fitted: &'a Option<Vec<PaneSlot>>,
    style: pad::Style,
    pad_browse: bool,
    pad_adjust: bool,
    toolbar_focus: Option<&'a ToolbarItem>,
    embedded: bool,
}

struct CanvasDragArgs<'a> {
    canvas: Rect,
    canvas_size: Vec2,
    local_cursor: Pos2,
    info: &'a StudioInfo,
    dividers: &'a [SharedDivider],
    shown: &'a [NormRect],
    pictures: &'a [Option<NormRect>],
    active_mon: usize,
    mon_count: usize,
    snap_on: bool,
    pressed_now: bool,
    released_now: bool,
    ui_blocked: &'a [Rect],
}

/// Input parameters for [`LayoutStudio::draw_embedded`].
pub struct EmbeddedDrawArgs<'a> {
    /// Outer shell screen size in points.
    pub screen: Vec2,
    /// Stage rectangle available to the interactive Layout Studio canvas.
    pub stage_rect: Rect,
    /// Vertical offset for the docked floating toolbar.
    pub toolbar_y: f32,
    /// Read-only snapshot describing panes, monitors, and picture rects.
    pub info: &'a StudioInfo,
    /// Current pointer position in screen coordinates.
    pub cursor: Pos2,
    /// Whether the primary pointer button is currently held.
    pub pointer_down: bool,
    /// Whether the primary pointer button transitioned down this frame.
    pub pressed_now: bool,
    /// Whether the primary pointer button transitioned up this frame.
    pub released_now: bool,
    /// Whether the Alt modifier key is held (disables snapping).
    pub alt_down: bool,
}

impl LayoutStudio {
    /// Embedded interactive Layout Studio canvas inside the unified zoom-out shell's
    /// `stage_rect` (with floating toolbar docked at `toolbar_y` below the shell tab bar).
    pub fn draw_embedded(
        &mut self,
        ui: &mut egui::Ui,
        args: EmbeddedDrawArgs<'_>,
        actions: &mut Vec<StudioAction>,
    ) {
        self.cursor = args.cursor;
        self.kbm.pointer_down = args.pointer_down;
        self.kbm.alt_down = args.alt_down;
        self.draw_ui_in_canvas(
            ui,
            CanvasDrawArgs {
                screen: args.screen,
                canvas: args.stage_rect,
                bar_y: args.toolbar_y,
                info: args.info,
                pressed_now: args.pressed_now,
                released_now: args.released_now,
                embedded: true,
            },
            actions,
        );
    }

    pub(super) fn draw_ui(
        &mut self,
        ui: &mut egui::Ui,
        screen: Vec2,
        info: &StudioInfo,
        pressed_now: bool,
        released_now: bool,
        actions: &mut Vec<StudioAction>,
    ) {
        let canvas = Rect::from_min_size(Pos2::ZERO, screen);
        self.draw_ui_in_canvas(
            ui,
            CanvasDrawArgs {
                screen,
                canvas,
                bar_y: 14.0,
                info,
                pressed_now,
                released_now,
                embedded: false,
            },
            actions,
        );
    }

    pub(super) fn draw_ui_in_canvas(
        &mut self,
        ui: &mut egui::Ui,
        args: CanvasDrawArgs<'_>,
        actions: &mut Vec<StudioAction>,
    ) {
        let CanvasDrawArgs {
            screen,
            canvas,
            bar_y,
            info,
            pressed_now,
            released_now,
            embedded,
        } = args;
        let canvas_size = canvas.size();
        let origin = canvas.min.to_vec2();
        let local_cursor = pos2(self.cursor.x - origin.x, self.cursor.y - origin.y);
        let count = self.slots.len();
        let mon_count = info.monitor_count.max(1);
        self.active_monitor = self.active_monitor.min(mon_count - 1);
        let active_mon = self.active_monitor;
        let snap_on = self.snap && !self.kbm.alt_down;
        let mut dividers = std::mem::take(&mut self.scratch_dividers);
        find_shared_dividers_on_into(&self.slots, active_mon, mon_count, &mut dividers);
        // Where each pane's picture is when it leaves black bars: the box, the handles
        // and the grab are the picture's, and the bars are empty room.
        let picture = |i: usize| info.pictures.get(i).copied().flatten();
        let mut pictures = std::mem::take(&mut self.scratch_pictures);
        pictures.clear();
        pictures.extend(
            self.slots
                .iter()
                .enumerate()
                .map(|(i, slot)| picture_rect(slot, picture(i), info.screen)),
        );
        let mut shown = std::mem::take(&mut self.scratch_shown);
        shown.clear();
        shown.extend(
            self.slots
                .iter()
                .enumerate()
                .map(|(i, slot)| pictures.get(i).copied().flatten().unwrap_or(slot.rect)),
        );
        let fitted = fit_pictures_on(
            &self.slots,
            &info.pictures,
            info.screen,
            active_mon,
            mon_count,
        )
        .filter(|f| *f != self.slots);
        let fixed_res = fixed_res_panes(
            &self.slots,
            info,
            active_mon,
            self.drag.is_none() && self.notice_due.is_none(),
        );
        let style = self.pad.style;
        let pad_browse = self.pad.using_pad && self.pad.mode == PadMode::Browse;
        let pad_adjust = self.pad.using_pad && self.pad.mode == PadMode::Adjust;
        let toolbar_focus = self.focused_toolbar_item(info);

        // Track interactive button rects so direct pane drags don't steal button clicks.
        let mut ui_blocked = std::mem::take(&mut self.scratch_ui_blocked);
        ui_blocked.clear();

        // 1. Top floating toolbar (docked below the shell tab bar when embedded).
        let bar_rect = self.draw_top_toolbar(
            ui,
            ToolbarArgs {
                screen,
                bar_y,
                count,
                mon_count,
                active_mon,
                fitted: &fitted,
                style,
                pad_browse,
                pad_adjust,
                toolbar_focus: toolbar_focus.as_ref(),
                embedded,
            },
            actions,
        );
        ui_blocked.push(bar_rect.expand(4.0));

        // 2. Per-pane control pills on the active monitor (avoiding overlap with top toolbar).
        let active_mon = self.active_monitor.min(mon_count - 1);
        let mut order: Vec<usize> = (0..count)
            .filter(|&i| {
                self.slots
                    .get(i)
                    .is_some_and(|s| slot_monitor(s, mon_count) == active_mon)
            })
            .collect();
        order.sort_by_key(|&i| (self.slots.get(i).map_or(0, |s| s.z), i));

        self.draw_pane_pills(
            ui,
            PanePillsArgs {
                screen,
                canvas_size,
                origin,
                bar_rect,
                info,
                order: &order,
                shown: &shown,
                pictures: &pictures,
                fixed_res: &fixed_res,
                mon_count,
                style,
                pad_browse,
                embedded,
            },
            &mut ui_blocked,
            actions,
        );

        // 3. Direct manipulation (dividers, corners/edges, move/swap) inside `canvas`.
        let hovered_divider = self.handle_canvas_drag(
            ui,
            CanvasDragArgs {
                canvas,
                canvas_size,
                local_cursor,
                info,
                dividers: &dividers,
                shown: &shown,
                pictures: &pictures,
                active_mon,
                mon_count,
                snap_on,
                pressed_now,
                released_now,
                ui_blocked: &ui_blocked,
            },
            actions,
        );

        // 4. Paint pane frames, corner handles, shared dividers, and swap/adjust indicators.
        self.paint_canvas_overlay(
            ui,
            CanvasOverlayArgs {
                screen,
                canvas,
                canvas_size,
                origin,
                info,
                order: &order,
                shown: &shown,
                pictures: &pictures,
                dividers: &dividers,
                hovered_divider,
                active_mon,
                mon_count,
                snap_on,
                style,
                pad_adjust,
            },
        );

        // 5. Bottom prompt / hint bar & fixed-resolution notice.
        self.draw_bottom_hints_and_notice(ui, screen, mon_count, style, embedded, &fixed_res);
        self.scratch_dividers = dividers;
        self.scratch_pictures = pictures;
        self.scratch_shown = shown;
        self.scratch_ui_blocked = ui_blocked;
    }

    fn draw_top_toolbar(
        &mut self,
        ui: &mut egui::Ui,
        args: ToolbarArgs<'_>,
        actions: &mut Vec<StudioAction>,
    ) -> Rect {
        let ToolbarArgs {
            screen,
            bar_y,
            count,
            mon_count,
            active_mon,
            fitted,
            style,
            pad_browse,
            pad_adjust,
            toolbar_focus,
            embedded,
        } = args;
        let bar_h = 42.0;
        let top_area = egui::Area::new(egui::Id::unique("studio-toolbar"))
            .order(egui::Order::Foreground)
            .constrain(true)
            .anchor(Align2::CENTER_TOP, vec2(0.0, bar_y))
            .show(ui.ctx(), |ui| {
                ui.set_max_width((screen.x - 24.0).max(320.0));
                let shadow_slot = ui.painter().add(egui::Shape::Noop);
                let out = egui::Frame::new()
                    .fill(BAR_BG)
                    .stroke(Stroke::new(1.0, BORDER))
                    .corner_radius(CornerRadius::same(12))
                    .inner_margin(egui::Margin::symmetric(12, 6))
                    .show(ui, |ui| {
                        ui.set_min_height(bar_h - 12.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
                            if !embedded {
                                ui.label(
                                    egui::RichText::new(t!("studio.title"))
                                        .font(theme::strong(13.5))
                                        .color(TEXT),
                                );
                            }
                            if mon_count > 1 {
                                if !embedded {
                                    peerparty_ui_kit::shared::top_bar_divider(ui);
                                }
                                if pad_browse && embedded {
                                    inline_glyph(ui, Glyph::Back, style);
                                }
                                for m in 0..mon_count {
                                    let n_here = self
                                        .slots
                                        .iter()
                                        .filter(|s| slot_monitor(s, mon_count) == m)
                                        .count();
                                    let mut lbl_buf = [0u8; 24];
                                    let lbl = format_monitor_label(&mut lbl_buf, m + 1, n_here);
                                    let focused = toolbar_focus == Some(&ToolbarItem::Monitor(m));
                                    if pill_button_ex(
                                        ui,
                                        PillButton {
                                            active: m == active_mon,
                                            pad_focused: focused,
                                            tip: Some(t!("studio.tip_monitor")),
                                            ..PillButton::new(lbl, style)
                                        },
                                    ) {
                                        self.set_active_monitor(m, mon_count);
                                    }
                                }
                            }
                            peerparty_ui_kit::shared::top_bar_divider(ui);
                            if pad_browse && !embedded {
                                inline_glyph(ui, Glyph::Lb, style);
                            }
                            let presets = preset_list(count, mon_count);
                            let active_mask = matched_presets_mask(
                                ui.ctx(),
                                count,
                                mon_count,
                                &self.slots,
                                &presets,
                            );
                            for (idx, (label, preset, tip)) in presets.into_iter().enumerate() {
                                let is_cur = if idx < 64 {
                                    (active_mask & (1u64 << idx)) != 0
                                } else {
                                    preset.to_slots_for(count, mon_count) == self.slots
                                };
                                let focused = matches!(
                                    toolbar_focus,
                                    Some(ToolbarItem::Preset(p)) if *p == preset
                                );
                                if pill_button_ex(
                                    ui,
                                    PillButton {
                                        active: is_cur,
                                        pad_focused: focused,
                                        tip,
                                        ..PillButton::new(label, style)
                                    },
                                ) {
                                    self.slots = preset.to_slots_for(count, mon_count);
                                    self.active_monitor = self
                                        .slots
                                        .get(self.selected)
                                        .map_or(0, |s| slot_monitor(s, mon_count));
                                    self.drag = None;
                                    actions.push(StudioAction::Preset(preset));
                                    self.dirty = true;
                                }
                            }
                            if pad_browse && !embedded {
                                inline_glyph(ui, Glyph::Rb, style);
                            }
                            if let Some(f) = fitted
                                && pill_button_ex(
                                    ui,
                                    PillButton {
                                        pad_focused: toolbar_focus
                                            == Some(&ToolbarItem::FitPictures),
                                        glyph: pad_browse.then_some(Glyph::LStick),
                                        tip: Some(t!("studio.tip_fit_pictures")),
                                        ..PillButton::new(t!("studio.fit_pictures"), style)
                                    },
                                )
                            {
                                self.slots = f.clone();
                                self.drag = None;
                                actions.push(StudioAction::Commit(self.slots.clone()));
                                self.dirty = true;
                            }
                            peerparty_ui_kit::shared::top_bar_divider(ui);
                            let alt_bypass = self.snap && self.kbm.alt_down;
                            let snap_label = if alt_bypass {
                                t!("studio.snap_alt_off")
                            } else {
                                t!("studio.snap")
                            };
                            let snap_glyph = pad_adjust.then_some(Glyph::North);
                            let snap_focused = toolbar_focus == Some(&ToolbarItem::Snap);
                            if pill_button_ex(
                                ui,
                                PillButton {
                                    active: self.snap && !alt_bypass,
                                    warn: alt_bypass,
                                    pad_focused: snap_focused,
                                    glyph: snap_glyph,
                                    tip: Some(t!("studio.tip_snap")),
                                    ..PillButton::new(snap_label, style)
                                },
                            ) {
                                self.snap = !self.snap;
                                self.dirty = true;
                            }
                            let layout_changed = self.slots != self.initial;
                            if layout_changed {
                                peerparty_ui_kit::shared::top_bar_divider(ui);
                            }
                            if layout_changed
                                && pill_button_ex(
                                    ui,
                                    PillButton {
                                        pad_focused: toolbar_focus == Some(&ToolbarItem::Reset),
                                        glyph: pad_browse.then_some(Glyph::RStick),
                                        tip: Some(t!("studio.tip_reset")),
                                        ..PillButton::new(t!("studio.reset"), style)
                                    },
                                )
                            {
                                self.slots = self.initial.clone();
                                self.drag = None;
                                self.sync_selected_to_monitor(mon_count);
                                actions.push(StudioAction::Commit(self.slots.clone()));
                                self.dirty = true;
                            }
                            let done_glyph = if pad_browse {
                                Some(Glyph::East)
                            } else if pad_adjust {
                                Some(Glyph::Start)
                            } else {
                                None
                            };
                            if !embedded
                                && pill_button(
                                    ui,
                                    t!("studio.done"),
                                    false,
                                    true,
                                    done_glyph,
                                    style,
                                    Some(t!("studio.tip_done")),
                                )
                            {
                                if layout_changed {
                                    actions.push(StudioAction::Save(self.slots.clone()));
                                }
                                actions.push(StudioAction::Close);
                            }
                        });
                    });
                let tr = out.response.rect;
                ui.painter().set(
                    shadow_slot,
                    egui::Shadow {
                        offset: [0, 8],
                        blur: 24,
                        spread: 0,
                        color: Color32::from_black_alpha(115),
                    }
                    .as_shape(tr, 12.0),
                );
                paint_specular_top(ui.painter(), tr, 12.0, 28);
            });
        top_area.response.rect
    }

    fn handle_canvas_drag(
        &mut self,
        ui: &mut egui::Ui,
        args: CanvasDragArgs<'_>,
        actions: &mut Vec<StudioAction>,
    ) -> Option<usize> {
        let CanvasDragArgs {
            canvas,
            canvas_size,
            local_cursor,
            info,
            dividers,
            shown,
            pictures,
            active_mon,
            mon_count,
            snap_on,
            pressed_now,
            released_now,
            ui_blocked,
        } = args;
        let picture = |i: usize| info.pictures.get(i).copied().flatten();
        let over_ui = ui_blocked.iter().any(|r| r.contains(self.cursor));
        let in_canvas = canvas.expand(12.0).contains(self.cursor);
        let hovered_divider = if !over_ui && in_canvas && !self.pad.using_pad && self.drag.is_none()
        {
            hit_divider(dividers, local_cursor, canvas_size)
        } else {
            None
        };
        if !self.pad.using_pad {
            let cursor_icon = match &self.drag {
                Some(DragMode::Divider { divider, .. }) => Some(match divider.axis {
                    Axis::Vertical => egui::CursorIcon::ResizeHorizontal,
                    Axis::Horizontal => egui::CursorIcon::ResizeVertical,
                }),
                Some(DragMode::Resize { edges, .. }) => Some(edges_cursor(*edges)),
                Some(DragMode::Move { .. }) => Some(egui::CursorIcon::Grabbing),
                None if !over_ui && canvas.contains(self.cursor) => {
                    if let Some(div) = hovered_divider.and_then(|di| dividers.get(di)) {
                        Some(match div.axis {
                            Axis::Vertical => egui::CursorIcon::ResizeHorizontal,
                            Axis::Horizontal => egui::CursorIcon::ResizeVertical,
                        })
                    } else if let Some((_, edges)) = hit_pane_edges_on_shown(
                        &self.slots,
                        shown,
                        active_mon,
                        mon_count,
                        local_cursor,
                        canvas_size,
                    ) {
                        Some(edges_cursor(edges))
                    } else {
                        None
                    }
                }
                None => None,
            };
            if let Some(icon) = cursor_icon {
                ui.ctx().set_cursor_icon(icon);
            }
        }

        if pressed_now && !over_ui && in_canvas {
            if let Some(div) = hovered_divider.and_then(|di| dividers.get(di)) {
                self.drag = Some(DragMode::Divider {
                    divider: div.clone(),
                    start_slots: self.slots.clone(),
                });
                self.dirty = true;
            } else if let Some((pane, edges)) = hit_pane_edges_on_shown(
                &self.slots,
                shown,
                active_mon,
                mon_count,
                local_cursor,
                canvas_size,
            ) && let (Some(&start_rect), Some(slot)) =
                (shown.get(pane), self.slots.get(pane))
            {
                let pane_rect = slot.rect;
                let orig_keep_picture = slot.keep_picture;
                self.selected = pane;
                // A pane with black bars is grabbed by its picture: dragged, it becomes
                // the picture's size, and the bars' room is free.
                bring_to_front(&mut self.slots, pane, mon_count);
                if edges.any() {
                    let locked = pictures.get(pane).and_then(|x| *x).is_some() || orig_keep_picture;
                    let aspect = (locked && !self.kbm.alt_down)
                        .then(|| picture(pane))
                        .flatten()
                        .filter(|(w, h)| *w > 0 && *h > 0)
                        .map(|(w, h)| w as f32 / h as f32);
                    self.drag = Some(DragMode::Resize {
                        pane,
                        edges,
                        start_rect,
                        anchor: local_cursor,
                        aspect,
                    });
                } else {
                    self.drag = Some(DragMode::Move {
                        pane,
                        start_rect,
                        anchor: local_cursor,
                        swap_target: None,
                        pane_rect,
                        orig_keep_picture,
                    });
                }
                self.dirty = true;
            }
        }

        if self.kbm.pointer_down
            && let Some(mut drag) = self.drag.take()
        {
            let mut preview_changed = false;
            match &mut drag {
                DragMode::Divider {
                    divider,
                    start_slots,
                } => {
                    let mut next = apply_divider_drag(
                        start_slots,
                        divider,
                        local_cursor,
                        canvas_size,
                        snap_on,
                    );
                    relock_divider(start_slots, &mut next, divider, &info.pictures, info.screen);
                    if next != self.slots {
                        self.slots = next;
                        preview_changed = true;
                    }
                }
                DragMode::Resize {
                    pane,
                    edges,
                    start_rect,
                    anchor,
                    aspect,
                } if local_cursor != *anchor => {
                    let mut next_rect = apply_resize_drag(
                        &self.slots,
                        ResizeDragArgs {
                            pane: *pane,
                            start: *start_rect,
                            edges: *edges,
                            delta: local_cursor - *anchor,
                            screen: canvas_size,
                            snap: snap_on,
                            mon_count,
                        },
                    );
                    if let Some(a) = *aspect {
                        next_rect = keep_aspect(*start_rect, next_rect, *edges, a, info.screen);
                    }
                    if let Some(slot) = self.slots.get_mut(*pane)
                        && next_rect != slot.rect
                    {
                        slot.rect = next_rect;
                        // Resized freely (Alt held), it's a shape of its own now.
                        slot.keep_picture = aspect.is_some();
                        preview_changed = true;
                    }
                }
                DragMode::Move {
                    pane,
                    start_rect,
                    anchor,
                    swap_target,
                    pane_rect,
                    ..
                } if local_cursor != *anchor => {
                    let next_rect = apply_move_drag(
                        &self.slots,
                        *pane,
                        *start_rect,
                        local_cursor - *anchor,
                        canvas_size,
                        snap_on,
                        mon_count,
                    );
                    if let Some(slot) = self.slots.get_mut(*pane) {
                        slot.keep_picture |= *start_rect != *pane_rect;
                    }
                    *swap_target = find_swap_target(
                        &self.slots,
                        *pane,
                        *start_rect,
                        local_cursor,
                        canvas_size,
                        mon_count,
                    );
                    if let Some(slot) = self.slots.get_mut(*pane)
                        && next_rect != slot.rect
                    {
                        slot.rect = next_rect;
                        preview_changed = true;
                    }
                }
                _ => {}
            }
            self.drag = Some(drag);
            if preview_changed {
                actions.push(StudioAction::Preview(self.slots.clone()));
                self.dirty = true;
            }
        }

        if released_now {
            self.finish_drag(actions);
        }
        hovered_divider
    }
}
