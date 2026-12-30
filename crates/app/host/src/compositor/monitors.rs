use peerparty_protocol::session::LayoutPreset;
use peerparty_rt::display::{MonitorBounds, MonitorInfo};

use super::surface::{CompositorOutput, OutputOpenConfig};
use super::types::CompositorWindow;

impl CompositorWindow {
    /// Seeds stable connector/device names and refresh rates for the currently tracked
    /// monitors from OS `MonitorInfo` so Monitor 0's anchor identity survives dock/undock
    /// origin shifts and per-display refresh rates stay accurate across in-place Hz switches.
    pub fn seed_monitor_names(&mut self, info: &[MonitorInfo]) {
        let mut names = Vec::with_capacity(self.last_enumerated_monitors.len());
        let mut hz = Vec::with_capacity(self.last_enumerated_monitors.len());
        for b in &self.last_enumerated_monitors {
            let m = info
                .iter()
                .find(|m| m.bounds == *b)
                .or_else(|| info.iter().find(|m| m.bounds.x == b.x && m.bounds.y == b.y));
            names.push(m.filter(|m| !m.name.is_empty()).map(|m| m.name.clone()));
            hz.push(m.map_or(60, |m| m.refresh_hz.max(30)));
        }
        self.last_enumerated_names = names;
        self.monitor_refresh_hz = hz;
    }

    /// Opens an output window for monitor `0` and any secondary monitor currently hosting
    /// ≥1 pane; closes secondary outputs (`m > 0`) that no longer host any pane.
    pub(super) fn sync_outputs(&mut self) {
        if !self.open_windows {
            return;
        }
        let n_mon = self.monitors.len();
        if self.outputs.len() < n_mon {
            self.outputs.resize_with(n_mon, || None);
        }
        self.platform.resize_monitors(n_mon);
        let mut needed = vec![false; n_mon];
        if let Some(slot) = needed.first_mut() {
            *slot = true;
        }
        for s in &self.slots {
            let m = usize::from(s.monitor);
            if let Some(slot) = needed.get_mut(m) {
                *slot = true;
            }
        }
        if let Some(m) = self.shell_host_monitor
            && let Some(slot) = needed.get_mut(m)
        {
            *slot = true;
        }
        if let Some(m) = self.stage_host_monitor
            && let Some(slot) = needed.get_mut(m)
        {
            *slot = true;
        }
        let mut bounds_changed = false;
        for m in 0..n_mon {
            // The virtual Companion Screen display never opens a native OS window.
            if self.companion_monitor == Some(m) {
                continue;
            }
            let is_needed = needed.get(m).copied().unwrap_or(false);
            let is_none = self.outputs.get(m).is_some_and(Option::is_none);
            if is_needed && is_none {
                let Some(&mon_bounds) = self.monitors.get(m) else {
                    continue;
                };
                let out_name = self.last_enumerated_names.get(m).and_then(|n| n.as_deref());
                let cfg = OutputOpenConfig {
                    monitor: m,
                    bounds: mon_bounds,
                    out_name,
                    title: &self.title,
                    exe: &self.exe,
                    upscale: self.upscale,
                    sync_interval: self.sync_interval,
                    dwm_mode: self.dwm_mode,
                    refresh_hz: self.monitor_refresh_hz.get(m).copied().unwrap_or(60),
                };
                let w = CompositorOutput::open(&cfg);
                if let Some(win) = w.as_ref()
                    && let Some(b) = win.client_bounds()
                    && let Some(slot) = self.monitors.get_mut(m)
                    && b != *slot
                {
                    *slot = b;
                    bounds_changed = true;
                }
                if let Some(out_slot) = self.outputs.get_mut(m) {
                    *out_slot = w;
                }
                self.platform.reset_monitor_toast(m);
            } else if !is_needed
                && m > 0
                && let Some(out_slot) = self.outputs.get_mut(m)
                && out_slot.is_some()
            {
                *out_slot = None;
                self.platform.reset_monitor_toast(m);
                for owner in &mut self.pane_owner {
                    if *owner == Some(m) {
                        *owner = None;
                    }
                }
            }
        }
        if bounds_changed {
            self.recompute();
        }
    }

    /// Reconciles the session's monitor list against a freshly enumerated display topology
    /// (hotplug, Steam Deck dock/undock, or resolution change). Preserves Monitor 0's anchor
    /// identity when still connected, rescues and re-tiles panes stranded on disconnected
    /// monitors onto Monitor 0, and closes vanished secondary outputs cleanly.
    pub fn reconcile_monitors(&mut self, fresh: Vec<MonitorBounds>) -> bool {
        self.reconcile_monitors_with_names(fresh.into_iter().map(|b| (b, None, None)).collect())
    }

    /// Like `reconcile_monitors`, but preserves Monitor 0's anchor identity and remaps
    /// secondary monitor slots by stable connector/device name (`MonitorInfo::name`, e.g.
    /// `eDP-1` / `HDMI-A-1` / `DISPLAY1`) before falling back to bounds or `(x, y)`.
    pub fn reconcile_monitors_info(&mut self, fresh: Vec<MonitorInfo>) -> bool {
        self.reconcile_monitors_with_names(
            fresh
                .into_iter()
                .map(|m| {
                    (
                        m.bounds,
                        (!m.name.is_empty()).then_some(m.name),
                        Some(m.refresh_hz.max(30)),
                    )
                })
                .collect(),
        )
    }

    fn match_monitor_index(
        target_bounds: MonitorBounds,
        target_name: Option<&str>,
        fresh: &[(MonitorBounds, Option<String>, Option<u32>)],
        used: &[bool],
    ) -> Option<usize> {
        let name_ok = |n: &Option<String>| {
            target_name.is_none() || n.is_none() || target_name == n.as_deref()
        };
        target_name
            .and_then(|name| {
                let mut matches = fresh.iter().enumerate().filter(|(i, (_, n, _))| {
                    !used.get(*i).copied().unwrap_or(false) && n.as_deref() == Some(name)
                });
                let first = matches.next()?;
                if matches.next().is_none() {
                    Some(first.0)
                } else {
                    fresh
                        .iter()
                        .enumerate()
                        .find(|(i, (b, n, _))| {
                            !used.get(*i).copied().unwrap_or(false)
                                && n.as_deref() == Some(name)
                                && *b == target_bounds
                        })
                        .or_else(|| {
                            fresh.iter().enumerate().find(|(i, (b, n, _))| {
                                !used.get(*i).copied().unwrap_or(false)
                                    && n.as_deref() == Some(name)
                                    && b.x == target_bounds.x
                                    && b.y == target_bounds.y
                            })
                        })
                        .map(|(i, _)| i)
                        .or(Some(first.0))
                }
            })
            .or_else(|| {
                fresh
                    .iter()
                    .enumerate()
                    .find(|(i, (b, n, _))| {
                        !used.get(*i).copied().unwrap_or(false) && name_ok(n) && *b == target_bounds
                    })
                    .map(|(i, _)| i)
            })
            .or_else(|| {
                fresh
                    .iter()
                    .enumerate()
                    .find(|(i, (b, n, _))| {
                        !used.get(*i).copied().unwrap_or(false)
                            && name_ok(n)
                            && b.x == target_bounds.x
                            && b.y == target_bounds.y
                    })
                    .map(|(i, _)| i)
            })
    }

    fn update_monitor_refresh_hz(&mut self, fresh_hz: &[Option<u32>]) {
        if !fresh_hz.iter().any(Option::is_some) {
            return;
        }
        let next_hz: Vec<u32> = fresh_hz
            .iter()
            .enumerate()
            .map(|(i, hz)| {
                hz.unwrap_or_else(|| self.monitor_refresh_hz.get(i).copied().unwrap_or(60))
            })
            .collect();
        if next_hz != self.monitor_refresh_hz {
            self.monitor_refresh_hz = next_hz;
            self.refresh_hz_changed = true;
            for (m, win) in self.outputs.iter().enumerate() {
                if let Some(w) = win {
                    w.set_refresh_hz(self.monitor_refresh_hz.get(m).copied().unwrap_or(60));
                }
            }
        }
    }

    fn reconcile_monitors_with_names(
        &mut self,
        mut fresh: Vec<(MonitorBounds, Option<String>, Option<u32>)>,
    ) -> bool {
        if fresh.is_empty() {
            return false;
        }
        // Preserve an attached virtual Companion Screen display across physical hotplugs.
        let virtual_companion = self.companion_monitor.and_then(|cm| {
            let b = self.monitors.get(cm).copied()?;
            let hz = self.monitor_refresh_hz.get(cm).copied().unwrap_or(60);
            Some((b, Some("Companion Screen".to_string()), Some(hz)))
        });
        if let Some(vc) = virtual_companion {
            fresh.push(vc);
        }
        // Keep the session's anchor monitor at index 0 if it is still connected: match by
        // stable connector/device name first (disambiguating duplicate model names), then
        // exact bounds, then (x, y) origin.
        if let Some(anchor) = self
            .last_enumerated_monitors
            .first()
            .copied()
            .or_else(|| self.monitors.first().copied())
        {
            let anchor_name = self
                .last_enumerated_names
                .first()
                .and_then(|n| n.as_deref());
            let none_used = vec![false; fresh.len()];
            if let Some(idx) = Self::match_monitor_index(anchor, anchor_name, &fresh, &none_used)
                && idx > 0
            {
                let m = fresh.remove(idx);
                fresh.insert(0, m);
            }
        }
        let fresh_bounds: Vec<MonitorBounds> = fresh.iter().map(|(b, _, _)| *b).collect();
        let fresh_names: Vec<Option<String>> = fresh.iter().map(|(_, n, _)| n.clone()).collect();
        let fresh_hz: Vec<Option<u32>> = fresh.iter().map(|(_, _, hz)| *hz).collect();
        if fresh_bounds == self.last_enumerated_monitors {
            if fresh_names.iter().any(Option::is_some) {
                self.last_enumerated_names = fresh_names;
            }
            self.update_monitor_refresh_hz(&fresh_hz);
            return false;
        }
        // Map every previous monitor index to its new index by connector name (then bounds /
        // origin) so disconnecting a middle monitor in a 3+ monitor setup keeps surviving
        // secondary monitors' panes pinned to their physical display instead of shifting.
        let mut used = vec![false; fresh.len()];
        let mut remap: Vec<Option<usize>> = vec![None; self.last_enumerated_monitors.len()];
        for (old_m, old_b) in self.last_enumerated_monitors.iter().copied().enumerate() {
            let old_name = self
                .last_enumerated_names
                .get(old_m)
                .and_then(Option::as_deref);
            if let Some(new_m) = Self::match_monitor_index(old_b, old_name, &fresh, &used) {
                if let Some(u) = used.get_mut(new_m) {
                    *u = true;
                }
                if let Some(r) = remap.get_mut(old_m) {
                    *r = Some(new_m);
                }
            }
        }
        // Second pass: if a monitor wasn't matched by name/bounds/origin (e.g. unnamed
        // secondary monitor whose origin shifted when Monitor 0 changed resolution), keep
        // its same index when that slot is still unclaimed and connector names don't conflict.
        for (old_m, slot) in remap.iter_mut().enumerate() {
            if slot.is_none()
                && let Some(fresh_entry) = fresh.get(old_m)
                && let Some(u) = used.get_mut(old_m)
                && !*u
            {
                let old_name = self
                    .last_enumerated_names
                    .get(old_m)
                    .and_then(Option::as_deref);
                let new_name = fresh_entry.1.as_deref();
                if old_name.is_none() || new_name.is_none() || old_name == new_name {
                    *u = true;
                    *slot = Some(old_m);
                }
            }
        }
        self.last_enumerated_monitors = fresh_bounds.clone();
        self.last_enumerated_names = fresh_names;
        self.monitor_refresh_hz = fresh_hz
            .iter()
            .enumerate()
            .map(|(i, hz)| {
                hz.unwrap_or_else(|| self.monitor_refresh_hz.get(i).copied().unwrap_or(60))
            })
            .collect();
        let old_monitors = std::mem::replace(&mut self.monitors, fresh_bounds);
        let new_len = self.monitors.len();
        // Remap custom slots onto their surviving physical monitor; rescue only slots whose
        // monitor genuinely vanished onto Monitor 0 and re-tile Monitor 0 when panes from
        // multiple previous monitors collide there so rescued panes never stack invisibly.
        if let LayoutPreset::Slots(ref mut slots) = self.layout {
            let mut rescued = false;
            let mut zero_sources: Vec<usize> = Vec::new();
            for s in slots.iter_mut() {
                let old_m = usize::from(s.monitor);
                match remap.get(old_m).copied().flatten() {
                    Some(new_m) if new_m < new_len => s.monitor = new_m as u8,
                    _ => {
                        s.monitor = 0;
                        rescued = true;
                    }
                }
                if s.monitor == 0 && !zero_sources.contains(&old_m) {
                    zero_sources.push(old_m);
                }
            }
            if rescued && zero_sources.len() > 1 {
                Self::retile_zero_monitor_slots(slots, false);
            }
        }
        let remap_mon = |m: usize| remap.get(m).copied().flatten().filter(|&nm| nm < new_len);
        self.companion_monitor = self.companion_monitor.and_then(remap_mon);
        self.shell_host_monitor = self.shell_host_monitor.and_then(remap_mon);
        let prev_stage_host = self.stage_host_monitor;
        let prev_stage_mon = self.stage_monitor;
        let next_stage_host = prev_stage_host.and_then(remap_mon);
        let next_stage_mon = prev_stage_mon.and_then(remap_mon);
        if next_stage_host.is_some()
            && next_stage_mon.is_some()
            && next_stage_host != next_stage_mon
        {
            self.stage_host_monitor = next_stage_host;
            self.stage_monitor = next_stage_mon;
        } else if prev_stage_host.is_some() || prev_stage_mon.is_some() {
            self.stage_host_monitor = None;
            self.stage_monitor = None;
            if let Some(prev_hm) = prev_stage_host {
                self.clear_stage_preview_host(prev_hm);
            }
        }
        // Reposition Monitor 0 if its bounds changed (clearing stale overlay/stage/cursor
        // state and marking index 0 recreated if a different physical display took slot 0),
        // and close/reopen any secondary output that vanished, changed geometry, or changed
        // physical monitor identity so no window is stranded or carries stale overlays while
        // DPI-only updates keep same-identity secondary outputs alive.
        for m in 0..self.outputs.len() {
            let same_identity = remap.get(m).copied().flatten() == Some(m);
            let geom_shifted = match (old_monitors.get(m), self.monitors.get(m)) {
                (Some(a), Some(b)) => {
                    (a.x, a.y, a.width, a.height) != (b.x, b.y, b.width, b.height)
                }
                (None, None) => false,
                _ => true,
            };
            if m == 0 {
                if let Some(&mon0) = self.monitors.first()
                    && let Some(w) = self.outputs.first_mut().and_then(Option::as_mut)
                {
                    w.reconcile_primary_bounds(
                        old_monitors.first().copied(),
                        mon0,
                        geom_shifted,
                        self.monitor_refresh_hz.first().copied().unwrap_or(60),
                    );
                }
                if !same_identity {
                    self.clear_overlay_ui(0);
                    self.set_stage_transform(0, None);
                    self.set_shell_cursor_on(0, None);
                    self.platform
                        .clear_monitor_toast(0, self.outputs.first().and_then(Option::as_ref));
                    if !self.recreated_outputs.contains(&0) {
                        self.recreated_outputs.push(0);
                    }
                }
                continue;
            }
            if m >= new_len || geom_shifted || !same_identity {
                if let Some(old_w) = self.outputs.get_mut(m).and_then(Option::as_mut) {
                    for (i, owner) in self.pane_owner.iter_mut().enumerate() {
                        if *owner == Some(m) {
                            old_w.release_pane_on_teardown(i);
                            *owner = None;
                        }
                    }
                }
                if let Some(slot) = self.outputs.get_mut(m) {
                    *slot = None;
                }
                self.platform.reset_monitor_toast(m);
                if !self.recreated_outputs.contains(&m) {
                    self.recreated_outputs.push(m);
                }
            } else if let Some(w) = self.outputs.get(m).and_then(Option::as_ref)
                && let Some(&mon_bounds) = self.monitors.get(m)
            {
                w.reconcile_kept_secondary_bounds(
                    old_monitors.get(m).copied(),
                    mon_bounds,
                    self.monitor_refresh_hz.get(m).copied().unwrap_or(60),
                );
            }
        }
        if self.outputs.len() > new_len {
            self.outputs.truncate(new_len);
        }
        self.platform.truncate_monitors(new_len);
        self.last_monitor_remap = Some(match self.last_monitor_remap.take() {
            Some(prev) => prev.into_iter().map(|m| m.and_then(remap_mon)).collect(),
            None => remap,
        });
        self.recompute();
        self.sync_outputs();
        true
    }

    /// Drains monitor indices whose output window was dropped/recreated during monitor
    /// reconciliation so `SessionHost` can reset per-monitor overlay ownership and force
    /// a fresh font-atlas / texture snapshot on the new `Gpu` or `LinuxWindow`.
    pub fn take_recreated_outputs(&mut self) -> Vec<usize> {
        std::mem::take(&mut self.recreated_outputs)
    }

    /// Drains the `old_m -> Option<new_m>` remap table from the most recent monitor
    /// reconciliation so `SessionHost` can remap `shell_monitor`, `active_monitor`, and
    /// per-monitor overlay ownership across 3+ monitor hotplug events.
    pub fn take_monitor_remap(&mut self) -> Option<Vec<Option<usize>>> {
        self.last_monitor_remap.take()
    }

    /// Drains whether any monitor's refresh rate changed in place (without a bounds or
    /// topology change) during the most recent monitor reconciliation (e.g. Steam Deck
    /// Quick Access Menu 90 Hz -> 40 Hz or Windows Display Settings refresh rate switch).
    pub fn take_refresh_hz_changed(&mut self) -> bool {
        std::mem::take(&mut self.refresh_hz_changed)
    }

    /// Attaches a virtual Companion Screen display as an extra monitor slot (no OS window
    /// created) and returns its 0-based monitor index.
    pub fn attach_companion_monitor(&mut self, bounds: MonitorBounds, refresh_hz: u32) -> usize {
        if let Some(idx) = self.companion_monitor {
            self.update_companion_monitor(bounds, refresh_hz);
            return idx;
        }
        let idx = self.monitors.len();
        self.monitors.push(bounds);
        self.last_enumerated_monitors.push(bounds);
        self.last_enumerated_names
            .push(Some("Companion Screen".to_string()));
        self.monitor_refresh_hz.push(refresh_hz.clamp(30, 240));
        self.outputs.push(None);
        self.platform.resize_monitors(self.monitors.len());
        self.companion_monitor = Some(idx);
        // Remap any saved custom slots that targeted an out-of-range monitor index
        // (e.g., Companion saved at `connected_drm = 2` on a docked Steam Deck while
        // Gamescope only exposes 1 physical display, placing Companion at `idx = 1`)
        // onto `idx` before `recompute()` clamps out-of-range indices to Monitor 0.
        if let LayoutPreset::Slots(ref mut raw_slots) = self.layout {
            for s in raw_slots.iter_mut() {
                if usize::from(s.monitor) >= idx {
                    s.monitor = idx as u8;
                }
            }
        }
        self.recompute();
        idx
    }

    /// Updates the virtual Companion Screen display's dimensions and refresh rate when a
    /// tablet, phone, or laptop connects or rotates. Returns `true` if geometry/Hz changed.
    pub fn update_companion_monitor(&mut self, bounds: MonitorBounds, refresh_hz: u32) -> bool {
        let Some(idx) = self.companion_monitor else {
            return false;
        };
        let hz = refresh_hz.clamp(30, 240);
        let geom_changed = self.monitors.get(idx).copied() != Some(bounds);
        let hz_changed = self.monitor_refresh_hz.get(idx).copied() != Some(hz);
        if !geom_changed && !hz_changed {
            return false;
        }
        if let Some(m) = self.monitors.get_mut(idx) {
            *m = bounds;
        }
        if let Some(m) = self.last_enumerated_monitors.get_mut(idx) {
            *m = bounds;
        }
        if let Some(r) = self.monitor_refresh_hz.get_mut(idx) {
            *r = hz;
        }
        if hz_changed {
            self.refresh_hz_changed = true;
        }
        if geom_changed {
            self.recompute();
        }
        true
    }

    fn clear_stage_preview_host(&mut self, prev_hm: usize) {
        let clear_count = self.cached_panes.len().max(self.count);
        if let Some(w) = self.outputs.get_mut(prev_hm).and_then(Option::as_mut) {
            w.clear_stage_preview_frames(clear_count);
        }
        for owner in &mut self.pane_owner {
            if *owner == Some(prev_hm) {
                *owner = None;
            }
        }
    }

    fn retile_zero_monitor_slots(
        slots: &mut [peerparty_protocol::session::PaneSlot],
        copy_z: bool,
    ) {
        let on_zero: Vec<usize> = slots
            .iter()
            .enumerate()
            .filter_map(|(i, s)| (s.monitor == 0).then_some(i))
            .collect();
        let preset = match on_zero.len() {
            0 | 1 => LayoutPreset::Single,
            2 => LayoutPreset::Horizontal,
            _ => LayoutPreset::Grid2x2,
        };
        let tiled = preset.to_slots_for(on_zero.len(), 1);
        for (idx, tile) in on_zero.into_iter().zip(tiled) {
            if let Some(slot) = slots.get_mut(idx) {
                slot.rect = tile.rect;
                if copy_z {
                    slot.z = tile.z;
                }
            }
        }
    }

    /// Removes the virtual Companion Screen display and rescues any panes hosted on it
    /// cleanly back onto Monitor 0 with automatic re-tiling.
    pub fn detach_companion_monitor(&mut self) -> bool {
        let Some(cm) = self.companion_monitor.take() else {
            return false;
        };
        // If a physical monitor was showing a Live Stage preview of the Companion display,
        // or if the Companion display itself was recorded as `stage_host_monitor`, clear
        // both fields and reset `pane_owner` BEFORE removing `cm` so neither side is left
        // dangling or black.
        if self.stage_monitor == Some(cm) || self.stage_host_monitor == Some(cm) {
            self.stage_monitor = None;
            if let Some(prev_hm) = self.stage_host_monitor.take() {
                self.clear_stage_preview_host(prev_hm);
            }
        }
        if cm < self.monitors.len() {
            self.monitors.remove(cm);
        }
        if cm < self.last_enumerated_monitors.len() {
            self.last_enumerated_monitors.remove(cm);
        }
        if cm < self.last_enumerated_names.len() {
            self.last_enumerated_names.remove(cm);
        }
        if cm < self.monitor_refresh_hz.len() {
            self.monitor_refresh_hz.remove(cm);
        }
        if cm < self.outputs.len() {
            self.outputs.remove(cm);
        }
        let new_len = self.monitors.len().max(1);
        self.platform.truncate_monitors(new_len);
        let shift_after_remove = |m: usize| match m.cmp(&cm) {
            std::cmp::Ordering::Less => Some(m),
            std::cmp::Ordering::Equal => None,
            std::cmp::Ordering::Greater => Some(m - 1),
        };
        self.shell_host_monitor = self.shell_host_monitor.and_then(shift_after_remove);
        self.stage_host_monitor = self.stage_host_monitor.and_then(shift_after_remove);
        self.stage_monitor = self.stage_monitor.and_then(shift_after_remove);
        for owner in &mut self.pane_owner {
            *owner = owner.and_then(shift_after_remove);
        }
        self.recreated_outputs = self
            .recreated_outputs
            .drain(..)
            .filter_map(shift_after_remove)
            .collect();
        self.last_monitor_remap = self.last_monitor_remap.take().map(|remap| {
            remap
                .into_iter()
                .map(|m| m.and_then(shift_after_remove))
                .collect()
        });
        if let LayoutPreset::Slots(ref mut slots) = self.layout {
            let mut rescued = false;
            for s in slots.iter_mut() {
                let m = usize::from(s.monitor);
                if m == cm {
                    s.monitor = 0;
                    rescued = true;
                } else if m > cm {
                    s.monitor = (m - 1) as u8;
                }
            }
            if rescued {
                Self::retile_zero_monitor_slots(slots, true);
            }
        }
        self.recompute();
        self.sync_outputs();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detach_companion_clears_stage_monitor_when_host_is_companion() {
        let mon0 = MonitorBounds {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            dpi: 96,
        };
        let mut c = CompositorWindow::new(LayoutPreset::Horizontal, mon0, 2);
        let cm = c.attach_companion_monitor(
            MonitorBounds {
                x: 16_384,
                y: 0,
                width: 1280,
                height: 720,
                dpi: 96,
            },
            60,
        );
        c.stage_host_monitor = Some(cm);
        c.stage_monitor = Some(0);
        assert!(c.detach_companion_monitor());
        assert_eq!(c.stage_host_monitor, None);
        assert_eq!(
            c.stage_monitor, None,
            "stage_monitor must not stay dangling when stage_host_monitor is detached"
        );
    }
}
