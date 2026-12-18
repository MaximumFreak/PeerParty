use std::sync::atomic::Ordering;

use peerparty_protocol::frame_ring::{FLAG_COMPOSITOR_LIVE, FLAG_HIDDEN};
use windows_sys::Win32::Foundation::{HANDLE, HWND};
use windows_sys::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, SetWaitableTimer,
    TIMER_ALL_ACCESS, WaitForMultipleObjects, WaitForSingleObjectEx,
};

use peerparty_base::com::d3d11::ID3D11FenceExt;

use super::display::*;
use super::draw::{CursorTex, ToastTex};
use super::renderer::Renderer;
use super::*;
pub(super) use crate::frame_plan::{
    CADENCE_REPORT_INTERVAL as SHOWN_EVERY, PresentationCadence as Shown, pack_size_override,
    pipelined_fence_limit, resolve_target_size, unpack_size_override,
};
use crate::frame_plan::{LateLatchAction, decide_late_latch, should_defer_pace};

pub(super) fn client_size(hwnd: HWND) -> (u32, u32) {
    use windows_sys::Win32::UI::WindowsAndMessaging::GetClientRect;
    let mut r = unsafe { std::mem::zeroed() };
    if unsafe { GetClientRect(hwnd, &mut r) } == 0 {
        return (0, 0);
    }
    (
        (r.right - r.left).max(0) as u32,
        (r.bottom - r.top).max(0) as u32,
    )
}

/// Notes once when an external OSD hook DLL (such as RTSS) is loaded in the compositor
/// process so diagnostics immediately show it.
pub(super) fn note_external_osd() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    static NOTED: AtomicBool = AtomicBool::new(false);
    if NOTED.load(Ordering::Relaxed) {
        return;
    }
    for dll in ["RTSSHooks64.dll", "RTSSHooks.dll"] {
        let w = wide(dll);
        if !unsafe { GetModuleHandleW(w.as_ptr()) }.is_null() {
            if !NOTED.swap(true, Ordering::Relaxed) {
                eprintln!(
                    "peerparty: session: {dll} is loaded in the compositor process; pipeline state is rebound every frame"
                );
            }
            return;
        }
    }
}

/// A pane on the drawing thread.
pub(super) struct Pane {
    pub(super) draw: PaneDraw,
    pub(super) opened: Option<Opened>,
    /// The set before `opened`, its last frame shown until `opened` has one of its own
    /// (a copy's new set, after a resize, comes a frame or so before its first frame).
    pub(super) previous: Option<Opened>,
    /// The surface couldn't be opened here (another adapter): not tried again.
    pub(super) failed: Option<Arc<SharedSurface>>,
    /// The adapter that surface's textures are on, when it isn't the device's.
    pub(super) failed_on: Option<Luid>,
    /// How its frames were shown lately (`Shown`).
    pub(super) shown: Shown,
    /// Cached GPU virtual cursor texture for this pane (multi-mouse mode).
    pub(super) cursor_tex: Option<CursorTex>,
    /// Last `FastMouseBlock::generation()` drawn for this pane.
    pub(super) last_cursor_gen: u32,
    /// Cached GPU texture for `draw.toast`.
    pub(super) toast_tex: Option<ToastTex>,
    /// Cached GPU texture for `draw.hud`.
    pub(super) hud_tex: Option<ToastTex>,
}

impl Default for Pane {
    fn default() -> Pane {
        Pane {
            draw: PaneDraw {
                dest: PaneRect {
                    x: 0,
                    y: 0,
                    width: 0,
                    height: 0,
                },
                pane: PaneRect {
                    x: 0,
                    y: 0,
                    width: 0,
                    height: 0,
                },
                uv: FULL_UV,
                z: 0,
                rotation: 0,
                sharpen: false,
                ring: None,
                surface: None,
                input: None,
                accent: [0x5b, 0x8d, 0xef, 0xff],
                toast: None,
                hud: None,
                preview: false,
            },
            opened: None,
            previous: None,
            failed: None,
            failed_on: None,
            shown: Shown::default(),
            cursor_tex: None,
            last_cursor_gen: 0,
            toast_tex: None,
            hud_tex: None,
        }
    }
}

/// Whether `IDXGISwapChain::Present` returned `DXGI_ERROR_DEVICE_REMOVED` or
/// `DXGI_ERROR_DEVICE_RESET`.
pub(super) fn is_device_lost_hr(hr: i32) -> bool {
    hr == 0x887A_0005_u32 as i32 || hr == 0x887A_0007_u32 as i32
}

/// Unpins `reading` on every owned (non-preview) pane ring when tearing down or
/// replacing the compositor D3D11 device so the capture hook never stays blocked on a
/// slot the old device will never finish drawing.
pub(super) fn stop_reading_owned(panes: &[Pane]) {
    for p in panes {
        if !p.draw.preview
            && let Some(ring) = &p.draw.ring
        {
            ring.header().stop_reading();
        }
    }
}

/// Forgets everything opened on the window's device (it's lost, or being replaced): the
/// copies' textures are opened again on the next one. Nothing of the old device may be
/// drawn or signalled on a new one.
pub(super) fn reset_gpu(panes: &mut [Pane]) {
    for p in panes {
        p.opened = None;
        p.previous = None;
        p.failed = None;
        p.failed_on = None;
        p.cursor_tex = None;
        p.toast_tex = None;
        p.hud_tex = None;
    }
}

impl Pane {
    /// The set drawn: the newest one with a frame (the previous one until the new one
    /// has its first).
    pub(super) fn shown(&self) -> Option<&Opened> {
        self.opened
            .as_ref()
            .filter(|o| o.last.is_some())
            .or(self.previous.as_ref())
            .or(self.opened.as_ref())
    }
}

/// Completed value of `o.content`, or `None` when missing / device-removed (`u64::MAX`).
pub(super) fn content_completed(o: &Opened) -> Option<u64> {
    let done = o.content.as_ref()?.completed_value();
    (done != u64::MAX).then_some(done)
}

/// Arms `wake_event` via `ID3D11Fence::SetEventOnCompletion` for `target > done` so
/// `WaitForMultipleObjects` wakes as soon as the GPU finishes without piling up
/// redundant kernel fence callbacks or stalling the compositor CPU thread.
pub(super) fn arm_content_fence(o: &mut Opened, done: u64, target: u64, wake_event: HANDLE) {
    if target <= done || wake_event.is_null() {
        return;
    }
    let Some(content) = o.content.as_ref() else {
        return;
    };
    if (o.armed_fence <= done || o.armed_fence > target)
        && content.set_event_on_completion(target, wake_event) >= 0
    {
        o.armed_fence = target;
    }
}

/// Remaining presents during which a pane uses strict CPU-completed fence gating
/// after a `Present` or waitable stall occurred while it had an active GPU fence wait.
pub(super) const STALL_COOLDOWN_PRESENTS: u8 = 60;

/// Marks panes with a pending or just-submitted GPU fence wait into `stall_cooldown`
/// when `r.waitable` times out, returning `true` if any pane had an active GPU wait
/// (so a game GPU hitch is not misattributed to an HWND Independent Flip failure).
///
/// Clears `last_present_waited` once consumed so a subsequent timeout after the game's
/// content fence has already completed is still recognized as a real swap-chain stall.
pub(super) fn note_waitable_timeout_gpu_waits(panes: &mut [Pane]) -> bool {
    let mut any_gpu_wait = false;
    for p in panes {
        if let Some(o) = p.opened.as_mut() {
            let pending =
                !o.pixels && content_completed(o).is_some_and(|done| o.last_submitted_fence > done);
            if pending || o.last_present_waited {
                o.stall_cooldown = STALL_COOLDOWN_PRESENTS;
                o.last_present_waited = false;
                any_gpu_wait = true;
            }
        }
    }
    any_gpu_wait
}

fn clear_last_present_waited(panes: &mut [Pane]) {
    for p in panes {
        if let Some(o) = p.opened.as_mut() {
            o.last_present_waited = false;
        }
    }
}

/// Whether `take_frames` would find something new to draw: a pane's copy has published a
/// GPU-completed (or healthy single-frame-in-flight GPU-pipelined) frame not drawn yet, a
/// pane has moved on from its previous set, or a virtual cursor moved. Checks all visible
/// panes without short-circuiting so any pane with a pending content fence arms `frames`
/// for wake-up. Also reports whether every pane marked in `expected_mask` has a fresh
/// frame ready (used by VBlank-aligned late-latch compositing to present early once all
/// active synced panes submit/finish rendering).
pub(super) fn any_fresh_with_expected(
    panes: &mut [Pane],
    frames: HANDLE,
    expected_mask: u64,
) -> (bool, bool) {
    let mut fresh = false;
    let mut all_expected = expected_mask != 0;
    for (i, p) in panes.iter_mut().enumerate() {
        let visible = p.draw.dest.width > 0 && p.draw.dest.height > 0;
        if !visible {
            continue;
        }
        let mut pane_fresh = false;
        if let (Some(o), Some(ring)) = (p.opened.as_mut(), p.draw.ring.as_ref()) {
            if o.last.is_some() && p.previous.is_some() {
                pane_fresh = true;
            } else if o.pixels {
                if ring
                    .header()
                    .peek(o.surface.generation)
                    .is_some_and(|f| o.last != Some(f))
                {
                    pane_fresh = true;
                }
            } else if let Some(done) = content_completed(o) {
                let generation = o.surface.generation;
                if o.last_submitted_fence > done {
                    arm_content_fence(o, done, o.last_submitted_fence, frames);
                } else {
                    let (newest_completed, earliest_pending) =
                        ring.header().inspect_slots(generation, done);
                    let has_fresh_completed = newest_completed.is_some_and(|f| o.last != Some(f));
                    let pub_ready = ring
                        .header()
                        .published()
                        .filter(|pub_f| pub_f.generation == generation)
                        .map(|pub_f| pub_f.ready);
                    let limit = pipelined_fence_limit(
                        !p.draw.preview,
                        done,
                        o.last_submitted_fence,
                        o.stall_cooldown,
                        has_fresh_completed,
                        pub_ready,
                    );
                    if limit > done {
                        let (newest_pipe, next_pending) =
                            ring.header().inspect_slots(generation, limit);
                        if newest_pipe.is_some_and(|f| o.last != Some(f)) {
                            pane_fresh = true;
                        }
                        if let Some(pending) = next_pending {
                            arm_content_fence(o, done, pending, frames);
                        }
                    } else {
                        if let Some(pending) = earliest_pending {
                            arm_content_fence(o, done, pending, frames);
                        }
                        if has_fresh_completed {
                            pane_fresh = true;
                        }
                    }
                }
            }
        }
        if pane_fresh {
            fresh = true;
        } else if i < 64 && (expected_mask & (1u64 << i)) != 0 {
            all_expected = false;
        }
        if p.draw
            .input
            .as_ref()
            .and_then(|m| m.fast_mouse())
            .is_some_and(|fm| fm.is_virtual_cursor() && fm.generation() != p.last_cursor_gen)
        {
            fresh = true;
        }
    }
    (fresh, all_expected)
}

#[cfg(test)]
pub(super) fn any_fresh(panes: &mut [Pane], frames: HANDLE) -> bool {
    any_fresh_with_expected(panes, frames, 0).0
}

/// Whether at least one visible non-preview pane is actively paced to the compositor's VSync.
fn any_synced_visible_pane(panes: &[Pane]) -> bool {
    panes.iter().any(|p| {
        !p.draw.preview
            && p.draw.dest.width > 0
            && p.draw.dest.height > 0
            && p.opened.is_some()
            && p.draw
                .ring
                .as_ref()
                .is_some_and(|r| r.header().sync_active())
    })
}

/// Signals compositor VBlank pacing (`presents` + `pace` event) for every visible
/// non-preview pane that has a ring block.
fn signal_pace_all(panes: &[Pane]) {
    for p in panes {
        if p.draw.preview || p.draw.dest.width == 0 || p.draw.dest.height == 0 {
            continue;
        }
        if let Some(ring) = p.draw.ring.as_ref() {
            ring.header().presented();
            ring.signal_pace();
        }
    }
}

/// Waits for `frames`, `wake`, or `timeout` using a high-resolution waitable timer when
/// available so late-latch VSync deadlines aren't quantized to Windows' 15.6 ms timer tick.
fn wait_for_events(frames: HANDLE, wake: HANDLE, timer: HANDLE, timeout: std::time::Duration) {
    if !timer.is_null() && timeout < std::time::Duration::from_millis(50) {
        let due = -((timeout.as_micros().max(1) as i64) * 10);
        if unsafe { SetWaitableTimer(timer, &due, 0, None, std::ptr::null(), 0) } != 0 {
            let handles = [frames, wake, timer];
            let fallback_ms = (timeout.as_millis() as u32).saturating_add(50);
            unsafe { WaitForMultipleObjects(3, handles.as_ptr(), 0, fallback_ms) };
            return;
        }
    }
    let handles = [frames, wake];
    let ms = (timeout.as_millis() as u32).max(1);
    unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, ms) };
}

/// Writes `line` into every active copy's hook log (once per unique PID).
pub(super) fn note_all(panes: &[Pane], line: &str) {
    let mut seen = Vec::new();
    for p in panes {
        let pid = p
            .opened
            .as_ref()
            .map(|o| o.surface.pid)
            .or_else(|| p.draw.surface.as_ref().map(|s| s.pid))
            .unwrap_or(0);
        if pid != 0 && !seen.contains(&pid) {
            seen.push(pid);
            peerparty_launcher_rt::logging::note(pid, line);
        }
    }
}

/// Each pane's newest GPU-completed frame (`RingHeader::take_ready`), its pixels uploaded:
/// whether any is new, what each pane draws (slot and content-fence value), whether
/// that's its current set's frame taken now (only those are released: an old set's fence
/// means nothing to the copy now), and a bitmask of visible synced panes that advanced
/// to a fresh frame on this draw.
pub(super) type TakenFrames = (bool, Vec<Option<(usize, u64)>>, Vec<bool>, u64);

pub(super) fn take_frames_with_mask(
    r: &mut Renderer,
    panes: &mut [Pane],
    dirty: &mut bool,
    frames: HANDLE,
) -> TakenFrames {
    let mut fresh = false;
    let mut synced_fresh_mask = 0u64;
    let mut take: Vec<Option<(usize, u64)>> = Vec::with_capacity(panes.len());
    let mut taken: Vec<bool> = Vec::with_capacity(panes.len());
    for (i, p) in panes.iter_mut().enumerate() {
        let mut t = None;
        let mut now = false;
        let mut pane_fresh = false;
        let visible = p.draw.dest.width > 0 && p.draw.dest.height > 0;
        if let (Some(o), Some(ring), true) = (p.opened.as_mut(), p.draw.ring.as_ref(), visible) {
            let preview = p.draw.preview;
            if o.pixels {
                let frame = if preview {
                    ring.header().peek_published(o.surface.generation)
                } else {
                    ring.header().take(o.surface.generation)
                };
                match frame {
                    Some(f) => {
                        if o.last != Some((f.slot, f.seq)) {
                            fresh = true;
                            pane_fresh = true;
                        }
                        o.last = Some((f.slot, f.seq));
                        t = Some((f.slot, 0));
                        now = !preview;
                        // Pixels are copied out now: the hook may write the slot once
                        // it's no longer the one taken.
                        r.upload(o, f.slot, f.seq);
                    }
                    // A newer generation's surface hasn't come yet: the last frame again.
                    None => t = o.last.map(|(slot, _)| (slot, 0)),
                }
            } else if let Some(done) = content_completed(o) {
                let generation = o.surface.generation;
                if o.last_submitted_fence > done {
                    // Previous GPU-pipelined frame for this pane is still in flight on the GPU:
                    // keep `reading` pinned on `o.last` (never regressing to an older slot) and
                    // arm `frames` so we wake immediately once it finishes.
                    arm_content_fence(o, done, o.last_submitted_fence, frames);
                    if let Some((slot, _)) = o.last {
                        t = Some((slot, o.last_submitted_fence));
                        now = !preview
                            && ring
                                .header()
                                .published()
                                .is_some_and(|p| p.generation == generation);
                    }
                } else {
                    let (newest_completed, earliest_pending) =
                        ring.header().inspect_slots(generation, done);
                    let has_fresh_completed = newest_completed.is_some_and(|f| o.last != Some(f));
                    let pub_ready = ring
                        .header()
                        .published()
                        .filter(|pub_f| pub_f.generation == generation)
                        .map(|pub_f| pub_f.ready);
                    let limit = pipelined_fence_limit(
                        !preview,
                        done,
                        o.last_submitted_fence,
                        o.stall_cooldown,
                        has_fresh_completed,
                        pub_ready,
                    );
                    let frame = if preview {
                        ring.header()
                            .peek_ready(generation, |ready| ready == 0 || ready <= limit)
                    } else {
                        ring.header()
                            .take_ready(generation, |ready| ready == 0 || ready <= limit)
                    };
                    if let Some(f) = frame {
                        let wait_fence = if f.ready > done { f.ready } else { 0 };
                        if o.last != Some((f.slot, f.seq)) {
                            fresh = true;
                            pane_fresh = true;
                        }
                        o.last = Some((f.slot, f.seq));
                        if f.ready > o.last_submitted_fence {
                            o.last_submitted_fence = f.ready;
                        }
                        t = Some((f.slot, wait_fence));
                        now = !preview;
                        if let Some(pending) = earliest_pending.filter(|&p| p > f.ready) {
                            arm_content_fence(o, done, pending, frames);
                        }
                    } else {
                        if let Some(pending) = earliest_pending {
                            arm_content_fence(o, done, pending, frames);
                        }
                        if let Some((slot, _)) = o.last {
                            t = Some((slot, 0));
                            // Signal release only if this generation is still active in the ring.
                            now = !preview
                                && ring
                                    .header()
                                    .published()
                                    .is_some_and(|p| p.generation == generation);
                        }
                    }
                }
            }
            if pane_fresh && !preview && i < 64 && ring.header().sync_active() {
                synced_fresh_mask |= 1u64 << i;
            }
            if o.last.is_some() && p.previous.take().is_some() {
                *dirty = true;
            }
        }
        if t.is_none()
            && let Some(prev) = p.previous.as_ref()
        {
            // Neither waited on nor released: that set is done with — unless its last
            // pipelined frame is still in flight on the GPU, in which case wait on it.
            let wait_fence = if !prev.pixels
                && content_completed(prev).is_some_and(|done| prev.last_submitted_fence > done)
            {
                prev.last_submitted_fence
            } else {
                0
            };
            t = prev.last.map(|(slot, _)| (slot, wait_fence));
        }
        take.push(t);
        taken.push(now);
    }
    (fresh, take, taken, synced_fresh_mask)
}

#[cfg(test)]
pub(super) type TestTakenFrames = (bool, Vec<Option<(usize, u64)>>, Vec<bool>);

#[cfg(test)]
pub(super) fn take_frames(
    r: &mut Renderer,
    panes: &mut [Pane],
    dirty: &mut bool,
    frames: HANDLE,
) -> TestTakenFrames {
    let (fresh, take, taken, _) = take_frames_with_mask(r, panes, dirty, frames);
    (fresh, take, taken)
}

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
        }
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
        set_live(shared, &self.panes, false);
        stop_reading_owned(&self.panes);
        reset_gpu(&mut self.panes);
        self.gpu = None;
        self.failed_luid = None;
        set_failed(shared, &self.panes, false);
    }

    fn handle_waitable_timeout(&mut self, shared: &Shared, rc: u32, check_sync_fallback: bool) {
        let any_gpu_wait = note_waitable_timeout_gpu_waits(&mut self.panes);
        self.wait_timeouts += 1;
        // Release frame pacing right away so copies aren't throttled while the
        // swap chain isn't signalling its latency waitable.
        set_live(shared, &self.panes, false);
        if self.wait_timeouts == 1 || self.wait_timeouts == MAX_WAIT_TIMEOUTS {
            let msg = format!(
                "session: compositor frame waitable timed out (rc={rc:#x}, count={})",
                self.wait_timeouts
            );
            eprintln!("peerparty: {msg}");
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
            let events = [frames, wake];
            unsafe { WaitForMultipleObjects(2, events.as_ptr(), 0, 250) };
        }
    }

    fn sync_shared_state(&mut self, shared: &Shared) -> Option<(u32, u32)> {
        sync_shared_want(shared, &mut self.panes, &mut self.seen, &mut self.dirty);
        sync_shared_ui(
            shared,
            self.gpu.as_mut(),
            &mut self.ui_seen,
            &mut self.underlay,
            &mut self.overlay,
            &mut self.underlay_cache,
            &mut self.overlay_cache,
            &mut self.dirty,
        );
        // Optional GPU stage zoom transform (zoom-out shell frame).
        {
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

    fn ensure_device(&mut self, shared: &Shared) -> bool {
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
            self.gpu = Renderer::new_with_mode(self.hwnd, luid, true);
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
            set_live(shared, &self.panes, false);
            set_failed_with_uninit(shared, &self.panes, self.failed_luid.is_some(), true);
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
            eprintln!(
                "peerparty: session: the copies' frames are on another graphics adapter now; the window's device moves there"
            );
            reset_gpu(&mut self.panes);
            self.gpu = None;
            self.prefer = Some(other);
            self.reset_pacing(true);
            set_live(shared, &self.panes, false);
            stop_reading_owned(&self.panes);
            set_failed(shared, &self.panes, false);
            return true;
        }
        false
    }

    fn check_occluded_or_minimized(&mut self, shared: &Shared) -> bool {
        // Minimized: nothing is shown, so nothing is taken, uploaded or presented.
        if unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsIconic(self.hwnd) } != 0 {
            self.reset_pacing(false);
            set_live(shared, &self.panes, false);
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
                if since.elapsed() >= OCCLUDED_RETRY {
                    self.occluded = Some(std::time::Instant::now());
                }
                set_live(shared, &self.panes, false);
                return true;
            }
            eprintln!("peerparty: session: the window can be seen again; drawing resumes");
            note_all(
                &self.panes,
                "session: the window can be seen again; drawing resumes",
            );
            self.occluded = None;
            self.dirty = true;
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
        set_live(shared, &self.panes, true);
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

    fn record_present_timing(
        &mut self,
        hr: i32,
        present_ms: u128,
        take: &[Option<(usize, u64)>],
        sync_interval: u32,
    ) {
        let any_gpu_wait = take.iter().enumerate().any(|(i, t)| {
            t.is_some_and(|(_, ready)| ready > 0)
                || self
                    .panes
                    .get(i)
                    .and_then(|p| p.opened.as_ref())
                    .is_some_and(|o| o.last_present_waited)
        });
        if present_ms >= PRESENT_STALL_MS {
            for (i, slot_opt) in take.iter().enumerate() {
                if let Some(o) = self.panes[i].opened.as_mut()
                    && (slot_opt.is_some_and(|(_, ready)| ready > 0) || o.last_present_waited)
                {
                    o.stall_cooldown = STALL_COOLDOWN_PRESENTS;
                }
            }
            self.stall_logs += 1;
            if self.stall_logs <= 5 {
                let msg =
                    format!("session: compositor Present stalled for {present_ms} ms (hr={hr:#x})");
                eprintln!("peerparty: {msg}");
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
        for (i, slot_opt) in take.iter().enumerate() {
            if let Some(o) = self.panes[i].opened.as_mut() {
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
        let (_, take, taken, new_expected_mask) =
            take_frames_with_mask(r, &mut self.panes, &mut self.dirty, frames);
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
                eprintln!("peerparty: {msg}");
                note_all(&self.panes, &msg);
            }
            self.drop_device(shared);
            return;
        };
        let _drawn = r.draw_layered(
            &rtv,
            &mut self.panes,
            &take,
            self.underlay.as_deref(),
            &self.underlay_cache,
            self.overlay.as_deref(),
            &self.overlay_cache,
            self.ui_seen,
            self.stage,
        );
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
            shared.presented_size.store(
                ((r.size.0 as u64) << 32) | (r.size.1 as u64),
                Ordering::Release,
            );
            shared.presented_rev.fetch_add(1, Ordering::Release);
        }
        self.vblank_at = None;
        let present_ms = present_at.elapsed().as_millis();
        self.record_present_timing(hr, present_ms, &take, sync_interval);
        if hr < 0 {
            set_live(shared, &self.panes, false);
        }
        if self.pause_on_occluded && hr == DXGI_STATUS_OCCLUDED && self.occluded.is_none() {
            let msg = "session: the window can't be seen (the screen is locked, or a full-screen window covers it); nothing is drawn until it can";
            eprintln!("peerparty: {msg}");
            note_all(&self.panes, msg);
            self.occluded = Some(std::time::Instant::now());
            set_live(shared, &self.panes, false);
        }
        // DXGI_ERROR_DEVICE_REMOVED / DEVICE_RESET: tear down before signalling release
        // fences so a removed D3D11 context (whose Signal() is discarded) never writes an
        // unreachable fence value into `RingHeader::released[slot]`.
        if is_device_lost_hr(hr) {
            let msg = format!(
                "session: the window's graphics device was lost ({hr:#x}); making a new one"
            );
            eprintln!("peerparty: {msg}");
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
        let signal_lost = self
            .gpu
            .as_ref()
            .and_then(|r| signal_post_present(r, &mut self.panes, &take, &taken, defer_pace));
        if let Some(lost_hr) = signal_lost {
            let msg = format!(
                "session: the window's graphics device was lost signalling release fence ({lost_hr:#x}); making a new one"
            );
            eprintln!("peerparty: {msg}");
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
    wake: HANDLE,
    pause_on_occluded: bool,
) {
    let mut state = LoopState::new(hwnd as HWND, pause_on_occluded);
    // High-resolution timer for VBlank-aligned late-latch compositing deadlines.
    let deadline_timer = unsafe {
        CreateWaitableTimerExW(
            std::ptr::null(),
            std::ptr::null(),
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
            TIMER_ALL_ACCESS,
        )
    };
    loop {
        state.wait_next_cycle(shared, frames, wake, deadline_timer);
        if shared.quit.load(Ordering::Acquire) {
            break;
        }
        let size_override = state.sync_shared_state(shared);
        if !state.ensure_device(shared) {
            continue;
        }
        if shared.hold_frame.load(Ordering::Acquire) && state.panes.is_empty() {
            state.waiting_for_vblank = false;
            state.vblank_at = None;
            set_live(shared, &state.panes, false);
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
            eprintln!("peerparty: {msg}");
            note_all(&state.panes, &msg);
            state.drop_device(shared);
            continue;
        }
        if state.maybe_migrate_adapter(shared) {
            continue;
        }
        set_failed(shared, &state.panes, false);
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
        unsafe { CloseHandle(deadline_timer) };
    }
    state.shutdown();
}

fn release_ring(r: &RingBlock) {
    let wake_copy =
        r.header().set_flag(FLAG_COMPOSITOR_LIVE, false) | r.header().set_flag(FLAG_HIDDEN, false);
    if wake_copy {
        r.signal_pace();
    }
    r.header().stop_reading();
}

pub(super) fn sync_shared_want(
    shared: &Shared,
    panes: &mut Vec<Pane>,
    seen: &mut u64,
    dirty: &mut bool,
) {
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

pub(super) fn sync_shared_ui(
    shared: &Shared,
    gpu: Option<&mut Renderer>,
    ui_seen: &mut u64,
    underlay: &mut Option<Arc<crate::gpu_egui::EguiLayer>>,
    overlay: &mut Option<Arc<crate::gpu_egui::EguiLayer>>,
    underlay_cache: &mut crate::gpu_egui::EguiTextureCache,
    overlay_cache: &mut crate::gpu_egui::EguiTextureCache,
    dirty: &mut bool,
) {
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

fn open_pane_surfaces(r: &mut Renderer, panes: &mut [Pane], dirty: &mut bool) -> Option<i32> {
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
pub(super) enum ReleaseFenceOutcome {
    Signalled,
    Overflow,
    SignalFailed(i32),
}

impl ReleaseFenceOutcome {
    /// Returns the device-lost HRESULT if `Signal` failed due to device removal or reset.
    pub(super) fn device_lost_hr(self) -> Option<i32> {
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
pub(super) fn publish_release_fence(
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

fn signal_post_present(
    r: &Renderer,
    panes: &mut [Pane],
    take: &[Option<(usize, u64)>],
    taken: &[bool],
    defer_pace: bool,
) -> Option<i32> {
    let mut device_lost_hr: Option<i32> = None;
    // Signal pace and release fences for every visible pane that produced a frame —
    // including panes occluded by full-screen shell tabs (such as Library's 1x1 stage)
    // whose quads were skipped — so running games keep their exact native framerate.
    for (i, slot_opt) in take.iter().enumerate() {
        let Some(&(slot, _)) = slot_opt.as_ref() else {
            continue;
        };
        let p = &mut panes[i];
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
        let Some(o) = p.opened.as_mut().filter(|o| !o.pixels && taken[i]) else {
            continue;
        };
        if let Some(release_fence) = o.release.as_ref() {
            let outcome =
                publish_release_fence(&mut o.released, ring, o.surface.generation, slot, |val| {
                    r.ctx4.signal(release_fence, val)
                });
            if device_lost_hr.is_none() {
                device_lost_hr = outcome.device_lost_hr();
            }
        } else {
            ring.header().stop_reading();
        }
    }
    r.ctx.flush();
    // Each pane's frames as shown, in its copy's log now and then.
    let now = std::time::Instant::now();
    for (i, p) in panes.iter_mut().enumerate() {
        if p.draw.preview {
            continue;
        }
        let Some(o) = p.opened.as_ref() else { continue };
        p.shown.presented(o.last.map(|(_, seq)| seq));
        if let Some(line) = p.shown.report(now) {
            peerparty_launcher_rt::logging::note(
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

pub(super) fn set_live(shared: &Shared, panes: &[Pane], presenting: bool) {
    let has_frame = |p: &Pane| p.shown().is_some_and(|o| o.last.is_some());
    let any_visible = shared.session_any_visible.load(Ordering::Acquire)
        || panes
            .iter()
            .any(|p| p.draw.dest.width > 0 && p.draw.dest.height > 0);
    for p in panes {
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
    }
    // Called every frame: the list is made again only when it changed.
    let mut l = shared.live.lock();
    if l.len() != panes.len() || l.iter().zip(panes).any(|(&was, p)| was != has_frame(p)) {
        *l = panes.iter().map(has_frame).collect();
        shared.state_rev.fetch_add(1, Ordering::Release);
    }
}

pub(super) fn set_failed(shared: &Shared, panes: &[Pane], device_failed: bool) {
    set_failed_with_uninit(shared, panes, device_failed, false);
}

pub(super) fn set_failed_with_uninit(
    shared: &Shared,
    panes: &[Pane],
    device_failed: bool,
    uninit_gpu: bool,
) {
    let mut changed = false;
    if shared.device_failed.load(Ordering::Acquire) != device_failed {
        shared.device_failed.store(device_failed, Ordering::Release);
        changed = true;
    }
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
    let mut f = shared.failed.lock();
    if f.len() != panes.len() || f.iter().zip(panes).any(|(&was, p)| was != is_failed(p)) {
        *f = panes.iter().map(is_failed).collect();
        changed = true;
    }
    if changed {
        shared.state_rev.fetch_add(1, Ordering::Release);
    }
}
