use std::sync::Arc;
use std::sync::atomic::Ordering;

use peerparty_protocol::frame_ring::{FLAG_COMPOSITOR_LIVE, FLAG_HIDDEN};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND};
use windows_sys::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, TIMER_ALL_ACCESS,
    WaitForMultipleObjects, WaitForSingleObjectEx,
};

use super::display::*;
use super::draw::DrawLayeredArgs;
use super::renderer::Renderer;
use super::types::{Shared, StageTransform, WakeHandle};
use crate::frame_plan::{LateLatchAction, decide_late_latch, should_defer_pace};

mod frame_sync;
mod sync;

pub(super) use frame_sync::{
    Pane, STALL_COOLDOWN_PRESENTS, any_fresh_with_expected, is_device_lost_hr, note_all,
    note_waitable_timeout_gpu_waits, pack_size_override, reset_gpu, stop_reading_owned,
    take_frames_with_mask, unpack_size_override,
};
#[cfg(test)]
pub(super) use frame_sync::{
    SHOWN_EVERY, Shown, any_fresh, content_completed, pipelined_fence_limit, take_frames,
};
use frame_sync::{
    any_synced_visible_pane, clear_last_present_waited, client_size, signal_pace_all,
    wait_for_events,
};
#[cfg(test)]
pub(super) use sync::{ReleaseFenceOutcome, publish_release_fence, set_failed};
pub(super) use sync::{
    SyncSharedUiArgs, set_failed_with_uninit, set_live, sync_shared_ui, sync_shared_want,
};
use sync::{open_pane_surfaces, signal_post_present};

struct LoopState {
    hwnd: HWND,
    pause_on_occluded: bool,
    panes: Vec<Pane>,
    seen: u64,
    ui_seen: u64,
    stage_seen: u64,
    override_seen: u64,
    stage: Option<StageTransform>,
    underlay: Option<Arc<crate::gpu_egui::EguiLayer>>,
    overlay: Option<Arc<crate::gpu_egui::EguiLayer>>,
    underlay_cache: crate::gpu_egui::EguiTextureCache,
    overlay_cache: crate::gpu_egui::EguiTextureCache,
    gpu: Option<Renderer>,
    // The adapter no device could be made on, so it isn't retried every frame.
    failed_luid: Option<Luid>,
    // The adapter the next device goes on, when a copy's frames moved to another one.
    prefer: Option<Luid>,
    // How many times the device was given up (logged the first few).
    lost: u32,
    wait_timeouts: u32,
    stall_logs: u32,
    hwnd_flip_stalls: u32,
    dirty: bool,
    // Whether `r.waitable` has already been consumed for the upcoming `Present()`.
    waitable_ready: bool,
    // After a VSync late-latch `Present(interval, 0)` succeeds, wait for `r.waitable`
    // first and signal `pace` right at VBlank so games render during the upcoming refresh
    // and latch into the same VBlank (cutting 2-VBlank pipeline latency to 1 VBlank).
    waiting_for_vblank: bool,
    // Timestamp of the VBlank we signaled `pace` for; cleared once presented or idle.
    vblank_at: Option<std::time::Instant>,
    // Bitmask of visible synced panes that produced a fresh frame on the previous present.
    expected_mask: u64,
    // Since when Present has said the window can't be seen (DXGI_STATUS_OCCLUDED: the
    // screen locked, another window full screen over it): nothing is drawn meanwhile,
    // and a test present every OCCLUDED_RETRY says when it can be again.
    occluded: Option<std::time::Instant>,
    // Reusable scratch buffers for `take_frames_with_mask` to avoid per-frame `Vec` allocations.
    take_scratch: Vec<Option<(usize, u64)>>,
    taken_scratch: Vec<bool>,
    // Locally cached last-published live/failed state to skip mutex locks on unchanged frames.
    live_cache: Option<Vec<bool>>,
    failed_cache: Option<Vec<bool>>,
    device_failed_cache: Option<bool>,
}

impl LoopState {
    fn new(hwnd: HWND, pause_on_occluded: bool) -> Self {
        Self {
            hwnd,
            pause_on_occluded,
            panes: Vec::new(),
            seen: u64::MAX,
            ui_seen: 0,
            stage_seen: 0,
            override_seen: 0,
            stage: None,
            underlay: None,
            overlay: None,
            underlay_cache: crate::gpu_egui::EguiTextureCache::default(),
            overlay_cache: crate::gpu_egui::EguiTextureCache::default(),
            gpu: None,
            failed_luid: None,
            prefer: None,
            lost: 0,
            wait_timeouts: 0,
            stall_logs: 0,
            hwnd_flip_stalls: 0,
            dirty: true,
            waitable_ready: false,
            waiting_for_vblank: false,
            vblank_at: None,
            expected_mask: 0,
            occluded: None,
            take_scratch: Vec::new(),
            taken_scratch: Vec::new(),
            live_cache: None,
            failed_cache: None,
            device_failed_cache: None,
        }
    }

    fn set_live(&mut self, shared: &Shared, presenting: bool) {
        set_live(shared, &self.panes, presenting, &mut self.live_cache);
    }

    fn set_failed(&mut self, shared: &Shared, device_failed: bool, uninit_gpu: bool) {
        set_failed_with_uninit(
            shared,
            &self.panes,
            device_failed,
            uninit_gpu,
            &mut self.failed_cache,
            &mut self.device_failed_cache,
        );
    }

    fn reset_pacing(&mut self, clear_waitable_ready: bool) {
        if self.waiting_for_vblank {
            signal_pace_all(&self.panes);
        }
        self.waiting_for_vblank = false;
        self.vblank_at = None;
        if clear_waitable_ready {
            self.waitable_ready = false;
        }
    }

    fn drop_device(&mut self, shared: &Shared) {
        self.reset_pacing(true);
        shared.composition_active.store(false, Ordering::Release);
        self.set_live(shared, false);
        stop_reading_owned(&self.panes);
        reset_gpu(&mut self.panes);
        self.gpu = None;
        self.failed_luid = None;
        self.set_failed(shared, false, false);
    }

    fn handle_waitable_timeout(&mut self, shared: &Shared, rc: u32, check_sync_fallback: bool) {
        let any_gpu_wait = note_waitable_timeout_gpu_waits(&mut self.panes);
        self.wait_timeouts += 1;
        // Release frame pacing right away so copies aren't throttled while the
        // swap chain isn't signalling its latency waitable.
        self.set_live(shared, false);
        if self.wait_timeouts == 1 || self.wait_timeouts == MAX_WAIT_TIMEOUTS {
            let msg = format!(
                "session: compositor frame waitable timed out (rc={rc:#x}, count={})",
                self.wait_timeouts
            );
            peerparty_rt::logging::shell_note(&msg);
            note_all(&self.panes, &msg);
        }
        if !any_gpu_wait
            && check_sync_fallback
            && let Some(r) = self.gpu.as_mut()
            && !r.composition
            && self.wait_timeouts >= 2
            && !r.fallbacks.dcomp_failed
        {
            r.fallbacks.hwnd_flip_failed = true;
            note_all(
                &self.panes,
                "session: compositor HWND flip waitable timed out under VSync; falling back to DirectComposition",
            );
        }
        if self.wait_timeouts >= MAX_WAIT_TIMEOUTS {
            self.drop_device(shared);
            self.wait_timeouts = 0;
        }
    }

    fn wait_next_cycle(
        &mut self,
        shared: &Shared,
        frames: HANDLE,
        wake: HANDLE,
        deadline_timer: HANDLE,
    ) {
        let vblank_waitable = if self.waiting_for_vblank {
            self.gpu
                .as_ref()
                .map(|r| r.waitable)
                .filter(|h| !h.is_null())
        } else {
            None
        };
        if let Some(w_handle) = vblank_waitable {
            let sync_now = shared.sync_interval.load(Ordering::Acquire).clamp(1, 4);
            let handles = [w_handle, wake];
            // SAFETY: Both `w_handle` (swapchain frame latency waitable) and `wake` are valid handles.
            let rc = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, 100 * sync_now) };
            if rc == WAIT_OBJECT_0 {
                self.waiting_for_vblank = false;
                self.waitable_ready = true;
                self.wait_timeouts = 0;
                clear_last_present_waited(&mut self.panes);
                self.vblank_at = Some(std::time::Instant::now());
                signal_pace_all(&self.panes);
            } else if rc != WAIT_OBJECT_0 + 1 {
                self.waiting_for_vblank = false;
                self.vblank_at = None;
                signal_pace_all(&self.panes);
                self.handle_waitable_timeout(shared, rc, true);
            }
        } else if let Some(vb) = self.vblank_at {
            let sync_now = shared.sync_interval.load(Ordering::Acquire).clamp(1, 4);
            let hz = self.gpu.as_ref().map_or(60, |r| r.display.refresh_hz);
            let deadline = vb + late_latch_window(hz, sync_now);
            if let Some(rem) = deadline.checked_duration_since(std::time::Instant::now())
                && !rem.is_zero()
            {
                wait_for_events(frames, wake, deadline_timer, rem);
            }
        } else {
            let timeout_ms = if self.occluded.is_some() {
                OCCLUDED_RETRY.as_millis() as u32
            } else if self.panes.is_empty() {
                windows_sys::Win32::System::Threading::INFINITE
            } else {
                1000
            };
            let events = [frames, wake];
            // SAFETY: Both `frames` and `wake` are valid Win32 event handles owned for the loop lifetime.
            unsafe { WaitForMultipleObjects(2, events.as_ptr(), 0, timeout_ms) };
        }
    }

    fn sync_shared_state(&mut self, shared: &Shared) -> Option<(u32, u32)> {
        sync_shared_want(shared, &mut self.panes, &mut self.seen, &mut self.dirty);
        sync_shared_ui(SyncSharedUiArgs {
            shared,
            gpu: self.gpu.as_mut(),
            ui_seen: &mut self.ui_seen,
            underlay: &mut self.underlay,
            overlay: &mut self.overlay,
            underlay_cache: &mut self.underlay_cache,
            overlay_cache: &mut self.overlay_cache,
            dirty: &mut self.dirty,
        });
        // Optional GPU stage zoom transform (zoom-out shell frame).
        if shared.stage_rev.load(Ordering::Acquire) != self.stage_seen {
            let s = shared.stage.lock();
            if s.0 != self.stage_seen {
                self.stage_seen = s.0;
                self.stage = s.1;
                self.dirty = true;
            }
        }
        // Optional DirectComposition target-size override (pre-render before SetWindowPos).
        let override_packed = shared.target_size_override.load(Ordering::Acquire);
        if override_packed != self.override_seen {
            self.override_seen = override_packed;
            if override_packed != 0
                || self
                    .gpu
                    .as_ref()
                    .is_some_and(|r| r.size != client_size(self.hwnd))
            {
                self.dirty = true;
            }
        }
        unpack_size_override(override_packed)
    }

    fn ensure_device(&mut self, shared: &Shared, wake: &Arc<WakeHandle>) -> bool {
        let has_ui = self.underlay.is_some()
            || self.overlay.is_some()
            || self
                .panes
                .iter()
                .any(|p| p.draw.toast.is_some() || p.draw.hud.is_some());
        // A device on the copies' adapter (or default adapter when GPU UI is active).
        if self.gpu.is_none()
            && let Some(luid) = self.prefer.take().or_else(|| {
                if let Some(s) = self.panes.iter().find_map(|p| p.draw.surface.clone()) {
                    if s.pixels.is_some() {
                        default_luid()
                    } else {
                        luid_of(s.textures[0])
                    }
                } else if has_ui {
                    default_luid()
                } else {
                    None
                }
            })
            && self.failed_luid != Some(luid)
        {
            // Always start in DirectComposition; the check below switches to HWND flip
            // only once the display HDR state and sync interval permit it.
            self.gpu = Renderer::new_with_mode_and_wake(self.hwnd, luid, true, Some(wake.clone()));
            self.wait_timeouts = 0;
            self.hwnd_flip_stalls = 0;
            self.waitable_ready = false;
            self.waiting_for_vblank = false;
            self.vblank_at = None;
            self.expected_mask = 0;
            if let Some(r) = &self.gpu {
                let mode = r.swap_mode_desc();
                note_all(
                    &self.panes,
                    &format!(
                        "session: compositor swap chain ready ({mode}, 3 buffers, {})",
                        if r.display.hdr { "HDR scRGB" } else { "SDR" }
                    ),
                );
            } else {
                self.failed_luid = Some(luid);
            }
            self.dirty = true;
        }
        let Some(r) = self.gpu.as_ref() else {
            shared.composition_active.store(false, Ordering::Release);
            self.set_live(shared, false);
            self.set_failed(shared, self.failed_luid.is_some(), true);
            return false;
        };
        shared
            .composition_active
            .store(r.composition && r.dcomp_dev.is_some(), Ordering::Release);
        true
    }

    fn reconcile_swap_chain(
        &mut self,
        shared: &Shared,
        size_override: Option<(u32, u32)>,
        sync_interval: u32,
    ) -> bool {
        if sync_interval == 0 && (self.waiting_for_vblank || self.vblank_at.is_some()) {
            self.reset_pacing(false);
        }
        let Some(r) = self.gpu.as_mut() else {
            return false;
        };
        if shared.display_changed.swap(false, Ordering::AcqRel) {
            r.probe.notify_change();
        }
        if r.check_display() {
            self.dirty = true;
        }
        let want_comp = size_override.is_some()
            || r.fallbacks.hwnd_flip_failed
            || want_composition(
                shared.need_transparency.load(Ordering::Acquire),
                sync_interval,
                r.allow_tearing,
                r.display.hdr,
            );
        if r.composition == want_comp
            || if want_comp {
                r.fallbacks.dcomp_failed
            } else {
                r.fallbacks.hwnd_flip_failed
            }
        {
            return true;
        }
        if r.switch_swap_chain_for(want_comp, sync_interval > 0) {
            let mode = r.swap_mode_desc();
            note_all(
                &self.panes,
                &format!("session: compositor swap chain switched to {mode}"),
            );
            let comp_active = r.composition && r.dcomp_dev.is_some();
            self.reset_pacing(true);
            self.hwnd_flip_stalls = 0;
            shared
                .composition_active
                .store(comp_active, Ordering::Release);
            self.dirty = true;
            true
        } else if r.swap.is_none() {
            note_all(
                &self.panes,
                "session: compositor swap chain switch lost the swap chain; making a new device",
            );
            self.drop_device(shared);
            false
        } else {
            if want_comp {
                r.fallbacks.dcomp_failed = true;
                note_all(
                    &self.panes,
                    "session: compositor DirectComposition swap chain unavailable; staying on HWND flip",
                );
            } else {
                r.fallbacks.hwnd_flip_failed = true;
                note_all(
                    &self.panes,
                    "session: compositor HWND flip swap chain unavailable; staying on DirectComposition",
                );
            }
            // `switch_swap_chain_for` already tore down and recreated the fallback swap
            // chain (with a fresh waitable handle), so reset VBlank pacing state and redraw.
            let comp_active = r.composition && r.dcomp_dev.is_some();
            self.reset_pacing(true);
            self.hwnd_flip_stalls = 0;
            shared
                .composition_active
                .store(comp_active, Ordering::Release);
            self.dirty = true;
            true
        }
    }

    fn maybe_migrate_adapter(&mut self, shared: &Shared) -> bool {
        // The copies' frames moved to another adapter (a splash screen on one GPU, the
        // game on the other): with nothing drawn from this device, move to that one.
        if self
            .panes
            .iter()
            .all(|p| p.opened.is_none() && p.previous.is_none())
            && let Some(other) = self
                .panes
                .iter()
                .find_map(|p| p.failed_on)
                .filter(|l| self.failed_luid != Some(*l))
        {
            peerparty_rt::logging::shell_note(
                "session: the copies' frames are on another graphics adapter now; the window's device moves there",
            );
            reset_gpu(&mut self.panes);
            self.gpu = None;
            self.prefer = Some(other);
            self.reset_pacing(true);
            self.set_live(shared, false);
            stop_reading_owned(&self.panes);
            self.set_failed(shared, false, false);
            return true;
        }
        false
    }

    fn check_occluded_or_minimized(&mut self, shared: &Shared) -> bool {
        // Minimized: nothing is shown, so nothing is taken, uploaded or presented.
        // SAFETY: `self.hwnd` is the compositor window handle checked for iconic state.
        if unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsIconic(self.hwnd) } != 0 {
            if let Some(r) = self.gpu.as_ref() {
                r.probe.set_paused(true);
            }
            self.reset_pacing(false);
            self.set_live(shared, false);
            return true;
        }
        // Not seen: as minimized, until a test present (DXGI_PRESENT_TEST, nothing shown)
        // says it is again. Without vsync to wait on, drawing would only spin.
        if let Some(since) = self.occluded {
            self.reset_pacing(false);
            let still_occluded = since.elapsed() < OCCLUDED_RETRY
                || self
                    .gpu
                    .as_ref()
                    .and_then(|r| r.swap.as_ref())
                    .is_none_or(|s| s.present(0, DXGI_PRESENT_TEST) == DXGI_STATUS_OCCLUDED);
            if still_occluded {
                if let Some(r) = self.gpu.as_ref() {
                    r.probe.set_paused(true);
                }
                if since.elapsed() >= OCCLUDED_RETRY {
                    self.occluded = Some(std::time::Instant::now());
                }
                self.set_live(shared, false);
                return true;
            }
            peerparty_rt::logging::shell_note(
                "session: the window can be seen again; drawing resumes",
            );
            note_all(
                &self.panes,
                "session: the window can be seen again; drawing resumes",
            );
            self.occluded = None;
            self.dirty = true;
        }
        if let Some(r) = self.gpu.as_ref() {
            r.probe.set_paused(false);
        }
        false
    }

    fn should_present_now(
        &mut self,
        shared: &Shared,
        frames: HANDLE,
        sync_interval: u32,
    ) -> Option<bool> {
        let r = self.gpu.as_ref()?;
        let waitable_null = r.waitable.is_null();
        let refresh_hz = r.display.refresh_hz;
        if self.waiting_for_vblank {
            if waitable_null {
                self.waiting_for_vblank = false;
                signal_pace_all(&self.panes);
            } else {
                // `wake` interrupted our VBlank wait for a state/UI update: return to wait
                // for `r.waitable` so we keep VBlank phase and consume the semaphore once.
                return None;
            }
        }
        let (fresh, all_expected) =
            any_fresh_with_expected(&mut self.panes, frames, self.expected_mask);
        self.set_live(shared, true);
        let late_latch =
            sync_interval > 0 && !waitable_null && any_synced_visible_pane(&self.panes);
        if let Some(vb) = self.vblank_at {
            let deadline = vb + late_latch_window(refresh_hz, sync_interval.max(1));
            let past_deadline = std::time::Instant::now() >= deadline;
            match decide_late_latch(self.dirty, fresh, all_expected, past_deadline) {
                LateLatchAction::Wait => return None,
                LateLatchAction::SkipIdle => {
                    // Deadline arrived with no new frame from any pane: skip redundant present
                    // and keep `waitable_ready` armed so the next frame presents immediately.
                    self.vblank_at = None;
                    return None;
                }
                LateLatchAction::Present => {}
            }
        } else if !fresh && !self.dirty {
            return None;
        }
        Some(late_latch)
    }

    fn acquire_waitable(&mut self, shared: &Shared, sync_interval: u32) -> bool {
        let waitable = self
            .gpu
            .as_ref()
            .map(|r| r.waitable)
            .unwrap_or(std::ptr::null_mut());
        if !self.waitable_ready && !waitable.is_null() {
            // SAFETY: `waitable` is the active swapchain's non-null frame latency waitable handle.
            let rc = unsafe { WaitForSingleObjectEx(waitable, 100 * sync_interval.max(1), 1) };
            if rc != WAIT_OBJECT_0 {
                self.handle_waitable_timeout(shared, rc, sync_interval > 0);
                return false;
            }
            self.wait_timeouts = 0;
            self.waitable_ready = true;
            clear_last_present_waited(&mut self.panes);
        }
        true
    }

    fn record_present_timing(&mut self, hr: i32, present_ms: u128, sync_interval: u32) {
        let any_gpu_wait = self.take_scratch.iter().enumerate().any(|(i, t)| {
            t.is_some_and(|(_, ready)| ready > 0)
                || self
                    .panes
                    .get(i)
                    .and_then(|p| p.opened.as_ref())
                    .is_some_and(|o| o.last_present_waited)
        });
        if present_ms >= PRESENT_STALL_MS {
            for (i, slot_opt) in self.take_scratch.iter().enumerate() {
                if let Some(o) = self.panes.get_mut(i).and_then(|p| p.opened.as_mut())
                    && (slot_opt.is_some_and(|(_, ready)| ready > 0) || o.last_present_waited)
                {
                    o.stall_cooldown = STALL_COOLDOWN_PRESENTS;
                }
            }
            self.stall_logs += 1;
            if self.stall_logs <= 5 {
                let msg =
                    format!("session: compositor Present stalled for {present_ms} ms (hr={hr:#x})");
                peerparty_rt::logging::shell_note(&msg);
                note_all(&self.panes, &msg);
            }
            if !any_gpu_wait
                && sync_interval > 0
                && let Some(r) = self.gpu.as_mut()
                && !r.composition
            {
                self.hwnd_flip_stalls += 1;
                if self.hwnd_flip_stalls >= 2 && !r.fallbacks.dcomp_failed {
                    r.fallbacks.hwnd_flip_failed = true;
                    note_all(
                        &self.panes,
                        "session: compositor HWND flip stalled repeatedly under VSync; falling back to DirectComposition",
                    );
                }
            }
        } else {
            if sync_interval > 0 && self.gpu.as_ref().is_some_and(|r| !r.composition) {
                self.hwnd_flip_stalls = 0;
            }
            if hr >= 0 {
                for p in &mut self.panes {
                    if p.draw.dest.width > 0
                        && p.draw.dest.height > 0
                        && let Some(o) = p.opened.as_mut()
                        && o.stall_cooldown > 0
                    {
                        o.stall_cooldown -= 1;
                    }
                }
            }
        }
        for (i, slot_opt) in self.take_scratch.iter().enumerate() {
            if let Some(o) = self.panes.get_mut(i).and_then(|p| p.opened.as_mut()) {
                o.last_present_waited = hr >= 0 && slot_opt.is_some_and(|(_, ready)| ready > 0);
            }
        }
    }

    fn present_and_finish(
        &mut self,
        shared: &Shared,
        frames: HANDLE,
        size_override: Option<(u32, u32)>,
        sync_interval: u32,
        late_latch: bool,
    ) {
        let Some(r) = self.gpu.as_mut() else {
            return;
        };
        // Taken once there's room (only looked at before the wait): the frame event woke
        // this for one copy's frame, and another copy's of this same refresh, published
        // while waiting, is drawn now. Taken only before the wait, the copy that published
        // second each refresh had its frame drawn a refresh late, shown twice and skipped
        // as the games' timing drifted; taken both times, each frame was copied twice.
        let (_, new_expected_mask) = take_frames_with_mask(
            r,
            &mut self.panes,
            &mut self.dirty,
            frames,
            &mut self.take_scratch,
            &mut self.taken_scratch,
        );
        if new_expected_mask != 0 {
            self.expected_mask = new_expected_mask;
        }
        let Some(rtv) = r.target(size_override) else {
            self.lost += 1;
            if self.lost <= 5 {
                let msg = format!(
                    "session: the window's swap chain couldn't be resized; making a new device (time {})",
                    self.lost
                );
                peerparty_rt::logging::shell_note(&msg);
                note_all(&self.panes, &msg);
            }
            self.drop_device(shared);
            return;
        };
        let _drawn = r.draw_layered(DrawLayeredArgs {
            rtv: &rtv,
            panes: &mut self.panes,
            take: &self.take_scratch,
            underlay: self.underlay.as_deref(),
            underlay_cache: &self.underlay_cache,
            overlay: self.overlay.as_deref(),
            overlay_cache: &self.overlay_cache,
            ui_rev: self.ui_seen,
            stage: self.stage,
        });
        // IDXGISwapChain::Present (8): 0 = immediate/tearing, 1 = full, 2 = 1/2, 3 = 1/3.
        // A one-shot `instant_present` on DirectComposition uses `Present(0, 0)` (legal and
        // tear-free under DComp) so a VSync-aligned morph finishes `ResizeBuffers` + `Commit`
        // and `SetWindowPos` within the same DWM frame.
        let instant = shared.instant_present.swap(false, Ordering::AcqRel);
        let (interval, flags) = if instant && r.composition {
            (0, 0)
        } else {
            present_args(sync_interval, r.composition, r.allow_tearing)
        };
        let present_at = std::time::Instant::now();
        let hr = match r.swap.as_ref() {
            Some(swap) => swap.present(interval, flags),
            None => -1,
        };
        if hr >= 0 {
            self.waitable_ready = false;
            if r.needs_dcomp_commit
                && let Some(dcomp_dev) = r.dcomp_dev.as_ref()
            {
                dcomp_dev.commit();
                r.needs_dcomp_commit = false;
            }
            if hr != DXGI_STATUS_OCCLUDED {
                shared.presented_size.store(
                    ((r.size.0 as u64) << 32) | (r.size.1 as u64),
                    Ordering::Release,
                );
                shared.presented_rev.fetch_add(1, Ordering::Release);
            }
        }
        self.vblank_at = None;
        let present_ms = present_at.elapsed().as_millis();
        self.record_present_timing(hr, present_ms, sync_interval);
        if hr < 0 {
            self.set_live(shared, false);
        }
        if self.pause_on_occluded && hr == DXGI_STATUS_OCCLUDED && self.occluded.is_none() {
            let msg = "session: the window can't be seen (the screen is locked, or a full-screen window covers it); nothing is drawn until it can";
            peerparty_rt::logging::shell_note(msg);
            note_all(&self.panes, msg);
            self.occluded = Some(std::time::Instant::now());
            self.set_live(shared, false);
        }
        // DXGI_ERROR_DEVICE_REMOVED / DEVICE_RESET: tear down before signalling release
        // fences so a removed D3D11 context (whose Signal() is discarded) never writes an
        // unreachable fence value into `RingHeader::released[slot]`.
        if is_device_lost_hr(hr) {
            let msg = format!(
                "session: the window's graphics device was lost ({hr:#x}); making a new one"
            );
            peerparty_rt::logging::shell_note(&msg);
            note_all(&self.panes, &msg);
            self.dirty = false;
            self.drop_device(shared);
            return;
        }
        // When VBlank-aligned late-latch compositing is active on a live VSync present,
        // defer `signal_pace` until `r.waitable` unblocks at the upcoming VBlank so games
        // sample input at VBlank and land their frame in the same refresh (1-VBlank latency).
        // Release fences always signal immediately so GPU slots free without delay.
        let defer_pace = should_defer_pace(late_latch, hr == 0, instant);
        let signal_lost = self.gpu.as_ref().and_then(|r| {
            signal_post_present(
                r,
                &mut self.panes,
                &self.take_scratch,
                &self.taken_scratch,
                defer_pace,
            )
        });
        if let Some(lost_hr) = signal_lost {
            let msg = format!(
                "session: the window's graphics device was lost signalling release fence ({lost_hr:#x}); making a new one"
            );
            peerparty_rt::logging::shell_note(&msg);
            note_all(&self.panes, &msg);
            self.dirty = false;
            self.drop_device(shared);
            return;
        }
        if defer_pace {
            self.waiting_for_vblank = true;
        }
        self.dirty = false;
    }

    fn shutdown(mut self) {
        for p in &self.panes {
            if !p.draw.preview
                && let Some(r) = &p.draw.ring
            {
                r.header().set_flag(FLAG_COMPOSITOR_LIVE, false);
                r.header().set_flag(FLAG_HIDDEN, false);
                r.signal_pace();
                r.header().stop_reading();
            }
        }
        self.panes.clear();
        self.gpu = None;
    }
}

pub(super) fn run(
    hwnd: usize,
    shared: &Shared,
    frames: HANDLE,
    wake: Arc<WakeHandle>,
    pause_on_occluded: bool,
) {
    let mut state = LoopState::new(hwnd as HWND, pause_on_occluded);
    // High-resolution timer for VBlank-aligned late-latch compositing deadlines.
    // SAFETY: Creating an unnamed high-resolution waitable timer with default security attributes.
    let deadline_timer = unsafe {
        CreateWaitableTimerExW(
            std::ptr::null(),
            std::ptr::null(),
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
            TIMER_ALL_ACCESS,
        )
    };
    loop {
        state.wait_next_cycle(shared, frames, wake.0, deadline_timer);
        if shared.quit.load(Ordering::Acquire) {
            break;
        }
        let size_override = state.sync_shared_state(shared);
        if !state.ensure_device(shared, &wake) {
            continue;
        }
        if shared.hold_frame.load(Ordering::Acquire) && state.panes.is_empty() {
            state.waiting_for_vblank = false;
            state.vblank_at = None;
            state.set_live(shared, false);
            state.dirty = false;
            continue;
        }
        let sync_interval = shared.sync_interval.load(Ordering::Acquire).min(4);
        if !state.reconcile_swap_chain(shared, size_override, sync_interval) {
            continue;
        }
        if let Some(r) = state.gpu.as_mut()
            && let Some(removed_hr) = open_pane_surfaces(r, &mut state.panes, &mut state.dirty)
        {
            let msg = format!(
                "session: the window's graphics device was lost opening pane surfaces ({removed_hr:#x}); making a new one"
            );
            peerparty_rt::logging::shell_note(&msg);
            note_all(&state.panes, &msg);
            state.drop_device(shared);
            continue;
        }
        if state.maybe_migrate_adapter(shared) {
            continue;
        }
        state.set_failed(shared, false, false);
        if state.check_occluded_or_minimized(shared) {
            continue;
        }
        let Some(late_latch) = state.should_present_now(shared, frames, sync_interval) else {
            continue;
        };
        if !state.acquire_waitable(shared, sync_interval) {
            continue;
        }
        state.present_and_finish(shared, frames, size_override, sync_interval, late_latch);
    }
    if !deadline_timer.is_null() {
        // SAFETY: `deadline_timer` was created above and is closed once before returning.
        unsafe { CloseHandle(deadline_timer) };
    }
    state.shutdown();
}
