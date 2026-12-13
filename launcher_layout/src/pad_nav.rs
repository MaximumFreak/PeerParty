use std::time::Instant;

use super::geometry::*;
use super::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ToolbarItem {
    Monitor(usize),
    Preset(LayoutPreset),
    FitPictures,
    Snap,
    Reset,
}

impl LayoutStudio {
    pub(super) fn toolbar_items(&self, info: &StudioInfo) -> Vec<ToolbarItem> {
        let count = self.slots.len();
        let mon_count = info.monitor_count.max(1);
        let active_mon = self.active_monitor.min(mon_count - 1);
        let mut items = Vec::new();
        if mon_count > 1 {
            for m in 0..mon_count {
                items.push(ToolbarItem::Monitor(m));
            }
        }
        for (_, preset, _) in preset_list(count, mon_count) {
            items.push(ToolbarItem::Preset(preset));
        }
        if fit_pictures_on(
            &self.slots,
            &info.pictures,
            info.screen,
            active_mon,
            mon_count,
        )
        .is_some_and(|f| f != self.slots)
        {
            items.push(ToolbarItem::FitPictures);
        }
        items.push(ToolbarItem::Snap);
        if self.slots != self.initial {
            items.push(ToolbarItem::Reset);
        }
        items
    }

    pub(super) fn focused_toolbar_item(&self, info: &StudioInfo) -> Option<ToolbarItem> {
        if !self.pad.using_pad {
            return None;
        }
        let PadMode::Toolbar { index } = self.pad.mode else {
            return None;
        };
        let items = self.toolbar_items(info);
        if items.is_empty() {
            None
        } else {
            Some(items[index.min(items.len() - 1)].clone())
        }
    }

    pub(super) fn leave_pad_mode(&mut self, actions: &mut Vec<StudioAction>) {
        self.pad.using_pad = false;
        if self.pad.mode != PadMode::Browse {
            self.pad.mode = PadMode::Browse;
            if self.pad.moving {
                self.pad.moving = false;
                actions.push(StudioAction::Commit(self.slots.clone()));
            }
        }
        self.dirty = true;
    }

    /// Returns `Some(self.selected)` only when `self.selected` is a valid slot currently
    /// hosted on `self.active_monitor`, preventing controller and keyboard actions from
    /// silently mutating off-screen panes while viewing an empty monitor.
    pub fn selected_on_active_monitor(&self, mon_count: usize) -> Option<usize> {
        let mc = mon_count.max(1);
        let active = self.active_monitor.min(mc - 1);
        self.slots
            .get(self.selected)
            .is_some_and(|s| slot_monitor(s, mc) == active)
            .then_some(self.selected)
    }

    pub(super) fn select_dir(&mut self, dx: i32, dy: i32, mon_count: usize) -> bool {
        let Some(cur) = self.selected_on_active_monitor(mon_count) else {
            return false;
        };
        if let Some(next) = select_pane_dir(&self.slots, cur, dx, dy, mon_count)
            && next != cur
        {
            self.selected = next;
            self.dirty = true;
            return true;
        }
        false
    }

    /// Ensures `selected` points to a pane on `active_monitor` (when any pane exists there)
    /// so switching monitors never leaves controller/keyboard edits targeting an off-screen pane.
    pub fn sync_selected_to_monitor(&mut self, mon_count: usize) {
        let mc = mon_count.max(1);
        self.active_monitor = self.active_monitor.min(mc - 1);
        let on_active = self
            .slots
            .get(self.selected)
            .is_some_and(|s| slot_monitor(s, mc) == self.active_monitor);
        if !on_active
            && let Some(first_on) = self
                .slots
                .iter()
                .position(|s| slot_monitor(s, mc) == self.active_monitor)
        {
            self.selected = first_on;
            self.dirty = true;
        }
    }

    /// Switches `active_monitor` to `mon` and keeps `selected` synchronized to a pane on it.
    pub fn set_active_monitor(&mut self, mon: usize, mon_count: usize) {
        let mc = mon_count.max(1);
        self.active_monitor = mon.min(mc - 1);
        self.sync_selected_to_monitor(mc);
        self.drag = None;
        self.dirty = true;
    }

    /// Processes controller buttons, sticks and triggers for Layout Studio.
    /// Returns `true` if the controller asked to save and close Studio.
    pub fn handle_pad(
        &mut self,
        pad: StudioPad,
        info: &StudioInfo,
        actions: &mut Vec<StudioAction>,
    ) -> bool {
        let now = Instant::now();
        let dt = now
            .saturating_duration_since(self.pad.last_move_tick)
            .as_secs_f32()
            .clamp(0.0, 0.05);
        self.pad.last_move_tick = now;

        if pad.style != self.pad.style || pad.connected != self.pad.connected {
            self.pad.style = pad.style;
            self.pad.connected = pad.connected;
            self.dirty = true;
        }

        let pressed_pad = pad.buttons & !self.pad.prev;
        self.pad.prev = pad.buttons;
        let lt_pressed = pad.lt && !self.pad.lt_prev;
        self.pad.lt_prev = pad.lt;
        let rt_pressed = pad.rt && !self.pad.rt_prev;
        self.pad.rt_prev = pad.rt;

        let dirs = pad.buttons & (pad::UP | pad::DOWN | pad::LEFT | pad::RIGHT);
        let fire = pressed_pad | self.repeat.step(dirs, now);
        let stick_active = pad.rx != 0.0 || pad.ry != 0.0;
        if (pressed_pad != 0 || fire != 0 || lt_pressed || rt_pressed || stick_active)
            && !self.pad.using_pad
        {
            self.pad.using_pad = true;
            self.drag = None;
            self.dirty = true;
        }

        if pressed_pad & pad::START != 0 {
            return true;
        }

        match self.pad.mode {
            PadMode::Browse => {
                if pressed_pad & pad::EAST != 0 {
                    return true;
                }
                if !self.slots.is_empty() {
                    let mon_count = info.monitor_count.max(1);
                    let selected = self.selected_on_active_monitor(mon_count);
                    if fire & pad::LEFT != 0 {
                        self.select_dir(-1, 0, mon_count);
                    } else if fire & pad::RIGHT != 0 {
                        self.select_dir(1, 0, mon_count);
                    } else if fire & pad::UP != 0 {
                        let has_above = selected.is_some_and(|cur| {
                            let cur_mon = slot_monitor(&self.slots[cur], mon_count);
                            let c = self.slots[cur].rect;
                            let cy = f32::from(c.y) + f32::from(c.h) * 0.5;
                            self.slots.iter().enumerate().any(|(i, s)| {
                                i != cur
                                    && slot_monitor(s, mon_count) == cur_mon
                                    && (f32::from(s.rect.y) + f32::from(s.rect.h) * 0.5) < cy - 10.0
                            })
                        });
                        if has_above {
                            self.select_dir(0, -1, mon_count);
                        } else {
                            let items = self.toolbar_items(info);
                            if !items.is_empty() {
                                let count = self.slots.len();
                                let default_idx = items
                                    .iter()
                                    .position(|it| matches!(it, ToolbarItem::Preset(p) if p.to_slots_for(count, mon_count) == self.slots))
                                    .unwrap_or(0);
                                self.pad.mode = PadMode::Toolbar { index: default_idx };
                                self.dirty = true;
                            }
                        }
                    } else if fire & pad::DOWN != 0 {
                        self.select_dir(0, 1, mon_count);
                    }
                    if pressed_pad & pad::SOUTH != 0
                        && let Some(i) = selected
                    {
                        self.pad.mode = PadMode::Adjust;
                        self.pad.moving = false;
                        // Edited by its picture, as a mouse grab is (`picture_rect`).
                        if let Some(pic) = picture_rect(
                            &self.slots[i],
                            info.pictures.get(i).copied().flatten(),
                            info.screen,
                        ) {
                            self.slots[i].rect = pic;
                            self.slots[i].keep_picture = true;
                            actions.push(StudioAction::Commit(self.slots.clone()));
                        }
                        self.dirty = true;
                    }
                    if pressed_pad & pad::LSTICK != 0
                        && let Some(f) = fit_pictures_on(
                            &self.slots,
                            &info.pictures,
                            info.screen,
                            self.active_monitor,
                            mon_count,
                        )
                        .filter(|f| *f != self.slots)
                    {
                        self.slots = f;
                        actions.push(StudioAction::Commit(self.slots.clone()));
                        self.dirty = true;
                    }
                    if pressed_pad & pad::NORTH != 0
                        && let Some(i) = selected
                    {
                        self.slots[i].fit = self.slots[i].fit.next();
                        actions.push(StudioAction::Commit(self.slots.clone()));
                        self.dirty = true;
                    }
                    if pressed_pad & pad::WEST != 0
                        && let Some(i) = selected
                    {
                        self.slots[i].aspect = self.slots[i].aspect.next();
                        actions.push(StudioAction::Commit(self.slots.clone()));
                        self.dirty = true;
                    }
                    if lt_pressed && let Some(i) = selected {
                        actions.push(StudioAction::ToggleMute(i));
                        self.dirty = true;
                    }
                    if rt_pressed && let Some(i) = selected {
                        actions.push(StudioAction::ToggleZoom(i));
                        self.dirty = true;
                    }
                    if pressed_pad & (pad::LB | pad::RB) != 0 {
                        let presets = preset_list(self.slots.len(), mon_count);
                        let cur_slots = self.slots.clone();
                        let cur_idx = presets
                            .iter()
                            .position(|(_, p, _)| {
                                p.to_slots_for(self.slots.len(), mon_count) == cur_slots
                            })
                            .unwrap_or(0) as i32;
                        let step = if pressed_pad & pad::RB != 0 { 1 } else { -1 };
                        let next = presets
                            [(cur_idx + step).rem_euclid(presets.len() as i32) as usize]
                            .1
                            .clone();
                        self.slots = next.to_slots_for(self.slots.len(), mon_count);
                        self.active_monitor = self
                            .slots
                            .get(self.selected)
                            .map_or(0, |s| slot_monitor(s, mon_count));
                        actions.push(StudioAction::Preset(next));
                        self.dirty = true;
                    }
                    if pressed_pad & pad::BACK != 0 {
                        self.rotate_selected(mon_count, actions);
                    }
                    if pressed_pad & pad::RSTICK != 0 && self.slots != self.initial {
                        self.slots = self.initial.clone();
                        self.drag = None;
                        self.sync_selected_to_monitor(mon_count);
                        actions.push(StudioAction::Commit(self.slots.clone()));
                        self.dirty = true;
                    }
                }
            }
            PadMode::Toolbar { index } => {
                let items = self.toolbar_items(info);
                if items.is_empty() || fire & pad::DOWN != 0 || pressed_pad & pad::EAST != 0 {
                    self.pad.mode = PadMode::Browse;
                    self.dirty = true;
                    return false;
                }
                let mut idx = index.min(items.len() - 1);
                if fire & pad::LEFT != 0 {
                    idx = idx.saturating_sub(1);
                    self.pad.mode = PadMode::Toolbar { index: idx };
                    self.dirty = true;
                } else if fire & pad::RIGHT != 0 {
                    idx = (idx + 1).min(items.len() - 1);
                    self.pad.mode = PadMode::Toolbar { index: idx };
                    self.dirty = true;
                }
                if pressed_pad & pad::SOUTH != 0 {
                    let mon_count = info.monitor_count.max(1);
                    match items[idx].clone() {
                        ToolbarItem::Monitor(m) => {
                            self.set_active_monitor(m, mon_count);
                        }
                        ToolbarItem::Preset(preset) => {
                            self.slots = preset.to_slots_for(self.slots.len(), mon_count);
                            self.active_monitor = self
                                .slots
                                .get(self.selected)
                                .map_or(0, |s| slot_monitor(s, mon_count));
                            self.drag = None;
                            actions.push(StudioAction::Preset(preset));
                            self.dirty = true;
                        }
                        ToolbarItem::FitPictures => {
                            if let Some(f) = fit_pictures_on(
                                &self.slots,
                                &info.pictures,
                                info.screen,
                                self.active_monitor,
                                mon_count,
                            )
                            .filter(|f| *f != self.slots)
                            {
                                self.slots = f;
                                self.drag = None;
                                actions.push(StudioAction::Commit(self.slots.clone()));
                                self.dirty = true;
                            }
                        }
                        ToolbarItem::Snap => {
                            self.snap = !self.snap;
                            self.dirty = true;
                        }
                        ToolbarItem::Reset => {
                            if self.slots != self.initial {
                                self.slots = self.initial.clone();
                                self.drag = None;
                                self.sync_selected_to_monitor(mon_count);
                                actions.push(StudioAction::Commit(self.slots.clone()));
                                self.dirty = true;
                            }
                        }
                    }
                    let new_len = self.toolbar_items(info).len();
                    if new_len == 0 {
                        self.pad.mode = PadMode::Browse;
                    } else {
                        self.pad.mode = PadMode::Toolbar {
                            index: idx.min(new_len - 1),
                        };
                    }
                }
            }
            PadMode::Adjust => {
                if pressed_pad & (pad::SOUTH | pad::EAST) != 0 {
                    if self.pad.moving {
                        self.pad.moving = false;
                        actions.push(StudioAction::Commit(self.slots.clone()));
                    }
                    self.pad.mode = PadMode::Browse;
                    self.dirty = true;
                    return false;
                }
                if !self.slots.is_empty() {
                    let mon_count = info.monitor_count.max(1);
                    let Some(i) = self.selected_on_active_monitor(mon_count) else {
                        if self.pad.moving {
                            self.pad.moving = false;
                            actions.push(StudioAction::Commit(self.slots.clone()));
                        }
                        self.pad.mode = PadMode::Browse;
                        self.dirty = true;
                        return false;
                    };
                    let fine = pad.lt;
                    let dx = if fire & pad::RIGHT != 0 {
                        1
                    } else if fire & pad::LEFT != 0 {
                        -1
                    } else {
                        0
                    };
                    let dy = if fire & pad::DOWN != 0 {
                        1
                    } else if fire & pad::UP != 0 {
                        -1
                    } else {
                        0
                    };
                    if (dx != 0 || dy != 0)
                        && resize_pane_step(
                            &mut self.slots,
                            i,
                            dx,
                            dy,
                            self.snap && !fine,
                            fine,
                            &info.pictures,
                            info.screen,
                            mon_count,
                        )
                    {
                        actions.push(StudioAction::Commit(self.slots.clone()));
                        self.dirty = true;
                    }
                    if stick_active {
                        let speed = if fine { 1_500.0 } else { 4_500.0 };
                        let mx = (pad.rx * speed * dt).round() as i32;
                        let my = (-pad.ry * speed * dt).round() as i32;
                        if mx != 0 || my != 0 {
                            bring_to_front(&mut self.slots, i, mon_count);
                            let cur = self.slots[i].rect;
                            let next = move_rect_by(
                                &self.slots,
                                i,
                                cur,
                                mx,
                                my,
                                self.snap && !fine,
                                mon_count,
                            );
                            if next != cur {
                                self.slots[i].rect = next;
                                self.pad.moving = true;
                                actions.push(StudioAction::Preview(self.slots.clone()));
                                self.dirty = true;
                            }
                        }
                    } else if self.pad.moving {
                        self.pad.moving = false;
                        actions.push(StudioAction::Commit(self.slots.clone()));
                        self.dirty = true;
                    }
                    if pressed_pad & pad::WEST != 0 && self.slots.len() > 1 {
                        self.active_monitor = swap_next_visual(&mut self.slots, i, mon_count);
                        actions.push(StudioAction::Commit(self.slots.clone()));
                        self.dirty = true;
                    }
                    if mon_count > 1 && pressed_pad & (pad::LB | pad::RB) != 0 {
                        self.move_selected_monitor(mon_count, actions);
                    }
                    if pressed_pad & pad::NORTH != 0 {
                        self.snap = !self.snap;
                        self.dirty = true;
                    }
                    if rt_pressed {
                        self.rotate_selected(mon_count, actions);
                    }
                }
            }
        }
        false
    }

    /// Rotates the currently selected pane 90° clockwise (when it resides on `active_monitor`)
    /// and returns a commit action.
    pub fn rotate_selected(&mut self, monitor_count: usize, actions: &mut Vec<StudioAction>) {
        let Some(i) = self.selected_on_active_monitor(monitor_count) else {
            return;
        };
        self.slots[i].rotate_cw();
        actions.push(StudioAction::Commit(self.slots.clone()));
        self.dirty = true;
    }

    /// Moves the currently selected pane to the next monitor (when 2+ monitors exist and
    /// `selected` resides on `active_monitor`).
    pub fn move_selected_monitor(&mut self, monitor_count: usize, actions: &mut Vec<StudioAction>) {
        let mon_count = monitor_count.max(1);
        if mon_count <= 1 {
            return;
        }
        let Some(i) = self.selected_on_active_monitor(mon_count) else {
            return;
        };
        let cur_m = slot_monitor(&self.slots[i], mon_count);
        let next_m = (cur_m + 1) % mon_count;
        move_pane_to_monitor(&mut self.slots, i, next_m, mon_count);
        self.active_monitor = next_m;
        actions.push(StudioAction::Commit(self.slots.clone()));
        self.dirty = true;
    }

    /// Saves modified slots and returns the persistence actions (used when
    /// closing the unified shell's Layout tab).
    pub fn save_actions(&self, _info: &StudioInfo) -> Vec<StudioAction> {
        let mut out = Vec::new();
        if self.slots != self.initial {
            out.push(StudioAction::Save(self.slots.clone()));
        }
        out
    }
}
