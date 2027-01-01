use peerparty_protocol::ipc::HostMsg;

use crate::{LayoutPreset, PaneSlot, SessionHost, StudioAction, StudioSync};

/// When a Layout Studio `Commit` or `Save` moves a pane onto the single-stream Companion
/// Screen (`cm`) while another pane was already there, swaps the previous Companion pane(s)
/// onto the newly moved pane's old monitor so moving any pane (including higher indices)
/// succeeds cleanly instead of being evicted back by `enforce_single_companion_pane`.
fn resolve_companion_commit_slots(
    old_slots: &[PaneSlot],
    slots: &mut [PaneSlot],
    cm: usize,
    mon_count: usize,
) {
    if mon_count < 2 || cm >= mon_count {
        return;
    }
    let newly_on_cm: Vec<usize> = (0..slots.len())
        .filter(|&i| {
            slots
                .get(i)
                .is_some_and(|s| usize::from(s.monitor).min(mon_count - 1) == cm)
                && old_slots
                    .get(i)
                    .is_some_and(|o| usize::from(o.monitor).min(mon_count - 1) != cm)
        })
        .collect();
    let Some(&moved) = newly_on_cm.first() else {
        return;
    };
    let old_mon = old_slots
        .get(moved)
        .map_or(0, |o| usize::from(o.monitor).min(mon_count - 1));
    let evict_dest = if old_mon != cm { old_mon } else { 0 };
    let prev_on_cm: Vec<usize> = (0..slots.len())
        .filter(|&i| {
            i != moved
                && slots
                    .get(i)
                    .is_some_and(|s| usize::from(s.monitor).min(mon_count - 1) == cm)
        })
        .collect();
    for other in prev_on_cm {
        let dest = if newly_on_cm.contains(&other) {
            old_slots
                .get(other)
                .map(|o| usize::from(o.monitor).min(mon_count - 1))
                .filter(|&m| m != cm)
                .unwrap_or(evict_dest)
        } else {
            evict_dest
        };
        peerparty_layout::move_pane_to_monitor(slots, other, dest, mon_count);
    }
}

/// Syncs post-enforcement compositor slots back into Layout Studio UI state whenever the
/// compositor adjusted them (e.g. Companion single-pane enforcement on `Commit`/`Preset`).
fn sync_studio_slots_from_compositor(host: &mut SessionHost) {
    let Some(c) = host.compositor.as_ref() else {
        return;
    };
    let slots = c.slots();
    let mon_count = c.monitors().len();
    let ui_diff = host.shell.ui.studio.slots != slots;
    let overlay_diff = host.shell.studio.active && host.shell.studio.slots != slots;
    if !ui_diff && !overlay_diff {
        return;
    }
    let synced = slots.to_vec();
    if ui_diff && overlay_diff {
        host.shell.ui.studio.set_slots(synced.clone());
        host.shell.ui.studio.sync_selected_to_monitor(mon_count);
        host.shell.ui.mark_dirty();
        host.shell.studio.set_slots(synced);
        host.shell.studio.sync_selected_to_monitor(mon_count);
    } else if ui_diff {
        host.shell.ui.studio.set_slots(synced);
        host.shell.ui.studio.sync_selected_to_monitor(mon_count);
        host.shell.ui.mark_dirty();
    } else {
        host.shell.studio.set_slots(synced);
        host.shell.studio.sync_selected_to_monitor(mon_count);
    }
}

fn apply_studio_slots(
    c: &mut crate::CompositorWindow,
    mut slots: Vec<PaneSlot>,
) -> (Vec<PaneSlot>, usize) {
    let old_slots = c.slots().to_vec();
    let mon_count = c.monitors().len();
    if let Some(cm) = c.companion_monitor() {
        resolve_companion_commit_slots(&old_slots, &mut slots, cm, mon_count);
    }
    c.set_zoomed(false);
    c.set_layout(LayoutPreset::Slots(slots));
    (old_slots, mon_count)
}

/// Matches `slots` against built-in layout presets (accounting for single-pane Companion
/// enforcement so 4P+ `Across screens` still recognizes `"monitors"` instead of `"custom"`).
pub(crate) fn match_named_layout_preset(
    slots: &[PaneSlot],
    monitors: usize,
    companion_mon: Option<usize>,
) -> Option<&'static str> {
    let count = slots.len();
    [
        (
            "monitors",
            LayoutPreset::MultiMonitor,
            monitors >= 2 && count >= 2,
        ),
        ("horizontal", LayoutPreset::Horizontal, true),
        ("vertical", LayoutPreset::Vertical, true),
        ("grid", LayoutPreset::Grid2x2, count >= 3),
        ("top2", LayoutPreset::TopTwo, count == 3),
        ("bottom2", LayoutPreset::BottomTwo, count == 3),
    ]
    .into_iter()
    .find(|(_, p, ok)| {
        if !*ok {
            return false;
        }
        let mut expected = p.to_slots_for(count, monitors);
        if let Some(cm) = companion_mon {
            crate::CompositorWindow::enforce_single_companion_pane(&mut expected, cm, monitors);
        }
        expected == slots
    })
    .map(|(name, _, _)| name)
}

/// Saves the chosen split-screen layout for this game in `ui.json` (using a clean
/// preset name when it matches a built-in preset, else `"custom"` + `slots:...`).
fn save_custom_layout(
    slots: &[PaneSlot],
    prefs_key: &str,
    compositor: Option<&crate::CompositorWindow>,
    cur: &crate::InstanceConn,
) {
    let monitors = compositor.map_or(1, |c| c.monitors().len());
    let companion_mon = compositor.and_then(crate::CompositorWindow::companion_monitor);
    let named = match_named_layout_preset(slots, monitors, companion_mon).map(str::to_string);
    let encoded = LayoutPreset::format_slots(slots);
    let key = prefs_key.to_string();
    let uses_companion =
        companion_mon.is_some_and(|cm| slots.iter().any(|s| usize::from(s.monitor) == cm));
    let mut skipped_transient = false;
    peerparty_rt::store::Settings::update(|s| {
        let o = s.games.entry(key).or_default();
        // When Companion Screen was enabled only transiently mid-session (`split_companion == false`
        // in `ui.json`), avoid overwriting the game's saved desktop layout with virtual Companion
        // monitor assignments.
        if uses_companion && !o.split_companion {
            skipped_transient = true;
            return;
        }
        match named.clone() {
            Some(preset) => o.split_layout = preset,
            None => {
                o.split_custom_layout = encoded;
                o.split_layout = "custom".into();
            }
        }
    });
    if skipped_transient {
        cur.send(&HostMsg::Note {
            text: "session: skipped saving transient Companion Screen layout to game options"
                .into(),
        });
    } else {
        let what = named.unwrap_or_else(|| "custom".into());
        cur.send(&HostMsg::Note {
            text: format!("session: saved {what} split-screen layout for this game"),
        });
    }
}

pub(crate) fn apply_studio_action(host: &mut SessionHost, action: StudioAction) -> bool {
    let mut close_studio = false;
    match action {
        StudioAction::Preview(slots) => {
            if let Some(c) = host.compositor.as_mut() {
                c.preview_slots(slots, &host.instances);
            }
        }
        StudioAction::Commit(slots) => {
            let host_mon = host.shell.monitor.unwrap_or(0);
            let mut affected = Vec::new();
            if let Some(c) = host.compositor.as_mut() {
                let (old_slots, mon_count) = apply_studio_slots(c, slots);
                let final_slots = c.slots();
                if mon_count > 1 {
                    for (i, inst) in host
                        .instances
                        .iter()
                        .take(host.overlay.panes.len())
                        .enumerate()
                    {
                        if inst.is_gone() {
                            continue;
                        }
                        let old_s = old_slots.get(i).copied();
                        let new_s = final_slots.get(i).copied();
                        if old_s != new_s
                            && (old_s.is_some_and(|s| s.monitor as usize != host_mon)
                                || new_s.is_some_and(|s| s.monitor as usize != host_mon))
                        {
                            affected.push(i);
                        }
                    }
                }
            }
            sync_studio_slots_from_compositor(host);
            host.reconcile_pane_overlay_monitors();
            host.update_capture();
            if host.prefs.ui.toasts {
                for i in affected {
                    if let Some(pane) = host.overlay.panes.get_mut(i) {
                        pane.overlay
                            .toast("Layout updated", "Pane arrangement changed");
                    }
                }
            }
            host.sync_audio_monitors();
            host.lifecycle.panes_stale = true;
        }
        StudioAction::Preset(preset) => {
            if let Some(c) = host.compositor.as_mut() {
                c.set_zoomed(false);
                c.set_layout(preset);
            }
            sync_studio_slots_from_compositor(host);
            host.reconcile_pane_overlay_monitors();
            host.update_capture();
            host.sync_audio_monitors();
            host.lifecycle.panes_stale = true;
        }
        StudioAction::ToggleMute(i) => apply_studio_toggle_mute(host, i),
        StudioAction::ToggleZoom(i) => {
            if host.instances.get(i).is_some_and(|inst| !inst.is_gone()) {
                host.set_focus(i);
                if let Some(c) = host.compositor.as_mut() {
                    let same = c.zoomed() && c.focused() == i;
                    c.focus_pane(i);
                    c.set_zoomed(!same);
                }
                host.lifecycle.panes_stale = true;
                close_studio = true;
            }
        }
        StudioAction::SetSync(mode) => apply_studio_sync(host, mode),
        StudioAction::Save(slots) => {
            let saved_slots = if let Some(c) = host.compositor.as_mut() {
                apply_studio_slots(c, slots);
                c.slots().to_vec()
            } else {
                slots
            };
            sync_studio_slots_from_compositor(host);
            host.reconcile_pane_overlay_monitors();
            host.update_capture();
            if let Some(cur) = host.cur() {
                save_custom_layout(&saved_slots, &host.prefs.key, host.compositor.as_ref(), cur);
            }
            host.sync_audio_monitors();
            host.lifecycle.panes_stale = true;
        }
        StudioAction::Close => close_studio = true,
    }
    close_studio
}

fn apply_studio_toggle_mute(host: &mut SessionHost, i: usize) {
    if let Some(inst) = host.instances.get(i) {
        let muted = host.audio.get_mut().toggle_slot(i, inst.pid);
        let msg = if muted {
            format!("session: muted player {}'s game audio", i + 1)
        } else {
            format!("session: unmuted player {}'s game audio", i + 1)
        };
        inst.send(&HostMsg::Note { text: msg });
        host.shell.studio.dirty = true;
    }
}

fn apply_studio_sync(host: &mut SessionHost, mode: StudioSync) {
    if let Some(cur) = host.instances.get(*host.focus) {
        let short = host
            .perf
            .apply_sync_mode(mode, &host.instances, host.compositor.as_mut(), cur);
        host.overlay.toast_other_monitors(
            &host.prefs,
            host.shell.monitor,
            &host.instances,
            host.compositor.as_ref(),
            "VSync updated",
            short,
        );
    }
    host.shell.studio.dirty = true;
}

#[cfg(test)]
mod tests {
    use super::*;
    use peerparty_protocol::session::NormRect;

    fn slot_on(monitor: u8) -> PaneSlot {
        PaneSlot {
            monitor,
            ..PaneSlot::new(NormRect::clamped(0, 0, 10_000, 10_000))
        }
    }

    #[test]
    fn resolve_companion_commit_slots_evicts_extra_newly_moved_to_own_old_monitor() {
        let old_slots = vec![slot_on(0), slot_on(1), slot_on(0)];
        let mut slots = vec![slot_on(2), slot_on(2), slot_on(2)];
        resolve_companion_commit_slots(&old_slots, &mut slots, 2, 3);
        // Pane 0 stays on companion monitor 2; pane 1 returns to its own old monitor 1; pane 2 returns to monitor 0.
        assert_eq!(slots.first().map(|s| s.monitor), Some(2));
        assert_eq!(slots.get(1).map(|s| s.monitor), Some(1));
        assert_eq!(slots.get(2).map(|s| s.monitor), Some(0));
    }
}
