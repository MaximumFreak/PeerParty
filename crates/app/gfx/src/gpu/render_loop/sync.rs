use std::sync::Arc;
use std::sync::atomic::Ordering;

use peerparty_protocol::frame_ring::{FLAG_COMPOSITOR_LIVE, FLAG_HIDDEN};

use super::super::display::*;
use super::super::renderer::Renderer;
use super::super::types::{RingBlock, Shared};
use super::frame_sync::{Pane, SHOWN_EVERY, Shown, is_device_lost_hr};

fn release_ring(r: &RingBlock) {
    let wake_copy =
        r.header().set_flag(FLAG_COMPOSITOR_LIVE, false) | r.header().set_flag(FLAG_HIDDEN, false);
    if wake_copy {
        r.signal_pace();
    }
    r.header().stop_reading();
}

pub(in crate::gpu) fn sync_shared_want(
    shared: &Shared,
    panes: &mut Vec<Pane>,
    seen: &mut u64,
    dirty: &mut bool,
) {
    if shared.want_rev.load(Ordering::Acquire) == *seen {
        return;
    }
    let w = shared.want.lock();
    if w.0 == *seen {
        return;
    }
    *seen = w.0;
    let still_owned = |ring: &Arc<RingBlock>| {
        w.1.iter()
            .any(|x| !x.preview && x.ring.as_ref().is_some_and(|r| Arc::ptr_eq(r, ring)))
    };
    if w.1.len() < panes.len() {
        for p in panes.drain(w.1.len()..) {
            if !p.draw.preview
                && let Some(r) = &p.draw.ring
                && !still_owned(r)
            {
                release_ring(r);
            }
        }
    }
    panes.resize_with(w.1.len(), Pane::default);
    for (p, d) in panes.iter_mut().zip(w.1.iter()) {
        let same_ring = match (&p.draw.ring, &d.ring) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        let same_surface = match (&p.draw.surface, &d.surface) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if !same_ring {
            if !p.draw.preview
                && let Some(r) = &p.draw.ring
                && !still_owned(r)
            {
                release_ring(r);
            }
            p.opened = None;
            p.previous = None;
            p.failed = None;
            p.failed_on = None;
            p.shown = Shown::default();
            p.cursor_tex = None;
            p.last_cursor_gen = 0;
        } else if !same_surface {
            // A new set: the old one's last frame stays up meanwhile.
            let old = p.opened.take().filter(|o| o.last.is_some());
            p.previous = if d.surface.is_some() {
                old.or(p.previous.take())
            } else {
                None
            };
            p.failed = None;
            p.failed_on = None;
            if !p.draw.preview
                && (d.surface.is_none()
                    || (d.preview && p.draw.ring.as_ref().is_none_or(|r| !still_owned(r))))
                && let Some(r) = &p.draw.ring
            {
                release_ring(r);
            }
        } else if !p.draw.preview
            && d.preview
            && let Some(r) = &p.draw.ring
            && !still_owned(r)
        {
            release_ring(r);
        }
        if d.toast.is_none() {
            p.toast_tex = None;
        }
        if d.hud.is_none() {
            p.hud_tex = None;
        }
        p.draw = d.clone();
    }
    *dirty = true;
}

/// Split-borrowed UI layer and texture-cache state updated by [`sync_shared_ui`].
pub(in crate::gpu) struct SyncSharedUiArgs<'a> {
    pub(in crate::gpu) shared: &'a Shared,
    pub(in crate::gpu) gpu: Option<&'a mut Renderer>,
    pub(in crate::gpu) ui_seen: &'a mut u64,
    pub(in crate::gpu) underlay: &'a mut Option<Arc<crate::gpu_egui::EguiLayer>>,
    pub(in crate::gpu) overlay: &'a mut Option<Arc<crate::gpu_egui::EguiLayer>>,
    pub(in crate::gpu) underlay_cache: &'a mut crate::gpu_egui::EguiTextureCache,
    pub(in crate::gpu) overlay_cache: &'a mut crate::gpu_egui::EguiTextureCache,
    pub(in crate::gpu) dirty: &'a mut bool,
}

pub(in crate::gpu) fn sync_shared_ui(args: SyncSharedUiArgs<'_>) {
    let SyncSharedUiArgs {
        shared,
        gpu,
        ui_seen,
        underlay,
        overlay,
        underlay_cache,
        overlay_cache,
        dirty,
    } = args;
    if shared.ui_rev.load(Ordering::Acquire) == *ui_seen {
        return;
    }
    let (
        evict_underlay,
        evict_overlay,
        next_underlay,
        next_overlay,
        underlay_deltas,
        overlay_deltas,
    ) = {
        let mut ui = shared.ui.lock();
        if ui.rev == *ui_seen {
            return;
        }
        *ui_seen = ui.rev;
        let evict_underlay = std::mem::take(&mut ui.evict_underlay);
        let evict_overlay = std::mem::take(&mut ui.evict_overlay);
        let next_underlay = ui.underlay.clone();
        let next_overlay = ui.overlay.clone();
        let underlay_deltas = std::mem::take(&mut ui.underlay_deltas);
        let overlay_deltas = std::mem::take(&mut ui.overlay_deltas);
        (
            evict_underlay,
            evict_overlay,
            next_underlay,
            next_overlay,
            underlay_deltas,
            overlay_deltas,
        )
    };
    let mut gpu = gpu;
    if evict_underlay {
        underlay_cache.clear();
        if let Some(e) = gpu.as_deref_mut().and_then(|r| r.egui.as_mut()) {
            e.evict_slot(0);
        }
    }
    if evict_overlay {
        overlay_cache.clear();
        if let Some(e) = gpu.and_then(|r| r.egui.as_mut()) {
            e.evict_slot(1);
        }
    }
    *underlay = next_underlay;
    *overlay = next_overlay;
    for d in underlay_deltas {
        underlay_cache.apply_delta(d);
    }
    for d in overlay_deltas {
        overlay_cache.apply_delta(d);
    }
    *dirty = true;
}

pub(super) fn open_pane_surfaces(
    r: &mut Renderer,
    panes: &mut [Pane],
    dirty: &mut bool,
) -> Option<i32> {
    for (i, p) in panes.iter_mut().enumerate() {
        if p.opened.is_none()
            && let Some(s) = p.draw.surface.clone()
            && p.failed.as_ref().is_none_or(|f| !Arc::ptr_eq(f, &s))
        {
            p.opened = r.open(&s);
            if p.opened.is_none() {
                let removed = r.dev.get_device_removed_reason();
                if removed != 0 {
                    return Some(removed);
                }
                let on = if s.pixels.is_some() {
                    None
                } else {
                    luid_of(s.textures[0]).filter(|l| *l != r.luid)
                };
                eprintln!(
                    "peerparty: session: copy {}'s frames (set {}, format {}) can't be drawn by the window's device{}; its window is shown instead",
                    i + 1,
                    s.generation,
                    s.format,
                    if on.is_some() {
                        " (they're on another graphics adapter)"
                    } else {
                        ""
                    }
                );
                p.failed = Some(s);
                p.failed_on = on;
                // Not the old set's last frame forever: the thumbnail takes over.
                if p.previous.take().is_some() {
                    *dirty = true;
                }
                if !p.draw.preview
                    && let Some(ring) = &p.draw.ring
                {
                    if ring.header().set_flag(FLAG_COMPOSITOR_LIVE, false) {
                        ring.signal_pace();
                    }
                    ring.header().stop_reading();
                }
            }
        }
    }
    None
}

/// Outcome of advancing and signalling a pane's release fence after `Present`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::gpu) enum ReleaseFenceOutcome {
    Signalled,
    Overflow,
    SignalFailed(i32),
}

impl ReleaseFenceOutcome {
    /// Returns the device-lost HRESULT if `Signal` failed due to device removal or reset.
    pub(in crate::gpu) fn device_lost_hr(self) -> Option<i32> {
        match self {
            Self::SignalFailed(hr) if is_device_lost_hr(hr) => Some(hr),
            _ => None,
        }
    }
}

/// Advances and signals a pane's release fence after `Present`, updating `ring`'s
/// `released[slot]` only if `signal_fn` succeeded (`>= 0`). When the fence is saturated
/// (`u64::MAX`) or `Signal` fails (e.g. device removed right after `Present`), unpins
/// `reading` instead of publishing an unreachable fence value that would permanently
/// pin `slot` in a live capture hook.
pub(in crate::gpu) fn publish_release_fence(
    released: &mut u64,
    ring: &RingBlock,
    generation: u32,
    slot: usize,
    signal_fn: impl FnOnce(u64) -> i32,
) -> ReleaseFenceOutcome {
    let Some(next) = released.checked_add(1) else {
        ring.header().stop_reading();
        return ReleaseFenceOutcome::Overflow;
    };
    let hr = signal_fn(next);
    if hr < 0 {
        ring.header().stop_reading();
        return ReleaseFenceOutcome::SignalFailed(hr);
    }
    *released = next;
    ring.header().release(generation, slot, next);
    ReleaseFenceOutcome::Signalled
}

pub(super) fn signal_post_present(
    r: &Renderer,
    panes: &mut [Pane],
    take: &[Option<(usize, u64)>],
    taken: &[bool],
    defer_pace: bool,
) -> Option<i32> {
    let mut device_lost_hr: Option<i32> = None;
    let mut any_fence_signalled = false;
    // Signal pace and release fences for every visible pane that produced a frame —
    // including panes occluded by full-screen shell tabs (such as Library's 1x1 stage)
    // whose quads were skipped — so running games keep their exact native framerate.
    for (i, slot_opt) in take.iter().enumerate() {
        let Some(&(slot, _)) = slot_opt.as_ref() else {
            continue;
        };
        let Some(p) = panes.get_mut(i) else {
            continue;
        };
        if p.draw.preview || p.draw.dest.width == 0 || p.draw.dest.height == 0 {
            continue;
        }
        let Some(ring) = p.draw.ring.as_ref() else {
            continue;
        };
        if !defer_pace {
            ring.header().presented();
            ring.signal_pace();
        }
        // The previous set's frame (drawn while the new one has none), or the last
        // frame of a set the copy has moved on from, isn't released.
        let Some(o) = p
            .opened
            .as_mut()
            .filter(|o| !o.pixels && taken.get(i).copied().unwrap_or(false))
        else {
            continue;
        };
        if let Some(release_fence) = o.release.as_ref() {
            let outcome =
                publish_release_fence(&mut o.released, ring, o.surface.generation, slot, |val| {
                    r.ctx4.signal(release_fence, val)
                });
            if matches!(outcome, ReleaseFenceOutcome::Signalled) {
                any_fence_signalled = true;
            }
            if device_lost_hr.is_none() {
                device_lost_hr = outcome.device_lost_hr();
            }
        } else {
            ring.header().stop_reading();
        }
    }
    if any_fence_signalled {
        r.ctx.flush();
    }
    // Each pane's frames as shown, in its copy's log now and then.
    let now = std::time::Instant::now();
    for (i, p) in panes.iter_mut().enumerate() {
        if p.draw.preview {
            continue;
        }
        let Some(o) = p.opened.as_ref() else { continue };
        p.shown.presented(o.last.map(|(_, seq)| seq));
        if let Some(line) = p.shown.report(now) {
            peerparty_rt::logging::note(
                o.surface.pid,
                &format!(
                    "session: player {}'s pane over the last {} s: {line}",
                    i + 1,
                    SHOWN_EVERY.as_secs()
                ),
            );
        }
    }
    device_lost_hr
}

pub(in crate::gpu) fn set_live(
    shared: &Shared,
    panes: &[Pane],
    presenting: bool,
    last_live: &mut Option<Vec<bool>>,
) {
    let has_frame = |p: &Pane| p.shown().is_some_and(|o| o.last.is_some());
    let any_visible = shared.session_any_visible.load(Ordering::Acquire)
        || panes
            .iter()
            .any(|p| p.draw.dest.width > 0 && p.draw.dest.height > 0);
    let mut unchanged = last_live
        .as_ref()
        .is_some_and(|prev| prev.len() == panes.len());
    for (i, p) in panes.iter().enumerate() {
        let has_frame = has_frame(p);
        if !p.draw.preview
            && let Some(ring) = &p.draw.ring
        {
            let visible = p.draw.dest.width > 0 && p.draw.dest.height > 0;
            let active = presenting && has_frame && visible;
            // Throttle only panes explicitly hidden while another pane is zoomed on screen
            // (never while the whole session window is minimized or occluded).
            let hidden = presenting && any_visible && !visible;
            let was_live = ring.header().set_flag(FLAG_COMPOSITOR_LIVE, active);
            let was_hidden = ring.header().set_flag(FLAG_HIDDEN, hidden);
            if (was_live && !active) || (was_hidden && !hidden) {
                ring.signal_pace();
            }
        }
        if unchanged && last_live.as_ref().and_then(|prev| prev.get(i)) != Some(&has_frame) {
            unchanged = false;
        }
    }
    if unchanged {
        return;
    }
    let cache = last_live.get_or_insert_with(Vec::new);
    cache.clear();
    cache.extend(panes.iter().map(has_frame));
    // Called every frame: lock only when the locally cached state changed.
    let mut l = shared.live.lock();
    if *l != *cache {
        l.clear();
        l.extend_from_slice(cache);
        shared.state_rev.fetch_add(1, Ordering::Release);
    }
}

#[cfg(test)]
pub(in crate::gpu) fn set_failed(shared: &Shared, panes: &[Pane], device_failed: bool) {
    set_failed_with_uninit(shared, panes, device_failed, false, &mut None, &mut None);
}

pub(in crate::gpu) fn set_failed_with_uninit(
    shared: &Shared,
    panes: &[Pane],
    device_failed: bool,
    uninit_gpu: bool,
    last_failed: &mut Option<Vec<bool>>,
    last_device_failed: &mut Option<bool>,
) {
    let dev_changed = *last_device_failed != Some(device_failed);
    let is_failed = |p: &Pane| {
        p.opened.is_none()
            && p.previous.is_none()
            && (p.failed.is_some()
                || (uninit_gpu
                    && p.draw
                        .surface
                        .as_ref()
                        .is_some_and(|s| s.pixels.is_none() && luid_of(s.textures[0]).is_none())))
    };
    let panes_unchanged = last_failed.as_ref().is_some_and(|prev| {
        prev.len() == panes.len() && prev.iter().zip(panes).all(|(&was, p)| was == is_failed(p))
    });
    if !dev_changed && panes_unchanged {
        return;
    }
    let mut changed = false;
    if dev_changed {
        *last_device_failed = Some(device_failed);
        if shared.device_failed.load(Ordering::Acquire) != device_failed {
            shared.device_failed.store(device_failed, Ordering::Release);
            changed = true;
        }
    }
    if !panes_unchanged {
        let cache = last_failed.get_or_insert_with(Vec::new);
        cache.clear();
        cache.extend(panes.iter().map(is_failed));
        let mut f = shared.failed.lock();
        if *f != *cache {
            f.clear();
            f.extend_from_slice(cache);
            changed = true;
        }
    }
    if changed {
        shared.state_rev.fetch_add(1, Ordering::Release);
    }
}
