use peerparty_base::com::d3d11::ID3D11FenceExt;
use windows_sys::Win32::Foundation::{HANDLE, HWND};
use windows_sys::Win32::System::Threading::{SetWaitableTimer, WaitForMultipleObjects};

use super::super::display::*;
use super::super::draw::{CursorTex, ToastTex};
use super::super::renderer::Renderer;
use super::super::*;
pub(in crate::gpu) use crate::frame_plan::{
    CADENCE_REPORT_INTERVAL as SHOWN_EVERY, PresentationCadence as Shown, pack_size_override,
    pipelined_fence_limit, resolve_target_size, unpack_size_override,
};

pub(in crate::gpu) fn client_size(hwnd: HWND) -> (u32, u32) {
    use windows_sys::Win32::UI::WindowsAndMessaging::GetClientRect;
    // SAFETY: `RECT` is a plain-old-data Win32 struct valid when zero-initialized.
    let mut r = unsafe { std::mem::zeroed() };
    // SAFETY: `hwnd` is the compositor window handle and `r` is a valid out-pointer.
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
pub(in crate::gpu) fn note_external_osd() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    static NOTED: AtomicBool = AtomicBool::new(false);
    if NOTED.load(Ordering::Relaxed) {
        return;
    }
    for dll in ["RTSSHooks64.dll", "RTSSHooks.dll"] {
        let w = wide(dll);
        // SAFETY: `w` is a NUL-terminated UTF-16 DLL name passed to `GetModuleHandleW`.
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
pub(in crate::gpu) struct Pane {
    pub(in crate::gpu) draw: PaneDraw,
    pub(in crate::gpu) opened: Option<Opened>,
    /// The set before `opened`, its last frame shown until `opened` has one of its own
    /// (a copy's new set, after a resize, comes a frame or so before its first frame).
    pub(in crate::gpu) previous: Option<Opened>,
    /// The surface couldn't be opened here (another adapter): not tried again.
    pub(in crate::gpu) failed: Option<Arc<SharedSurface>>,
    /// The adapter that surface's textures are on, when it isn't the device's.
    pub(in crate::gpu) failed_on: Option<Luid>,
    /// How its frames were shown lately (`Shown`).
    pub(in crate::gpu) shown: Shown,
    /// Cached GPU virtual cursor texture for this pane (multi-mouse mode).
    pub(in crate::gpu) cursor_tex: Option<CursorTex>,
    /// Last `FastMouseBlock::generation()` drawn for this pane.
    pub(in crate::gpu) last_cursor_gen: u32,
    /// Cached GPU texture for `draw.toast`.
    pub(in crate::gpu) toast_tex: Option<ToastTex>,
    /// Cached GPU texture for `draw.hud`.
    pub(in crate::gpu) hud_tex: Option<ToastTex>,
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
pub(in crate::gpu) fn is_device_lost_hr(hr: i32) -> bool {
    hr == 0x887A_0005_u32 as i32 || hr == 0x887A_0007_u32 as i32
}

/// Unpins `reading` on every owned (non-preview) pane ring when tearing down or
/// replacing the compositor D3D11 device so the capture hook never stays blocked on a
/// slot the old device will never finish drawing.
pub(in crate::gpu) fn stop_reading_owned(panes: &[Pane]) {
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
pub(in crate::gpu) fn reset_gpu(panes: &mut [Pane]) {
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
    pub(in crate::gpu) fn shown(&self) -> Option<&Opened> {
        self.opened
            .as_ref()
            .filter(|o| o.last.is_some())
            .or(self.previous.as_ref())
            .or(self.opened.as_ref())
    }
}

/// Completed value of `o.content`, or `None` when missing / device-removed (`u64::MAX`).
pub(in crate::gpu) fn content_completed(o: &Opened) -> Option<u64> {
    let done = o.content.as_ref()?.completed_value();
    (done != u64::MAX).then_some(done)
}

/// Arms `wake_event` via `ID3D11Fence::SetEventOnCompletion` for `target > done` so
/// `WaitForMultipleObjects` wakes as soon as the GPU finishes without piling up
/// redundant kernel fence callbacks or stalling the compositor CPU thread.
pub(in crate::gpu) fn arm_content_fence(
    o: &mut Opened,
    done: u64,
    target: u64,
    wake_event: HANDLE,
) {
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
pub(in crate::gpu) const STALL_COOLDOWN_PRESENTS: u8 = 60;

/// Marks panes with a pending or just-submitted GPU fence wait into `stall_cooldown`
/// when `r.waitable` times out, returning `true` if any pane had an active GPU wait
/// (so a game GPU hitch is not misattributed to an HWND Independent Flip failure).
///
/// Clears `last_present_waited` once consumed so a subsequent timeout after the game's
/// content fence has already completed is still recognized as a real swap-chain stall.
pub(in crate::gpu) fn note_waitable_timeout_gpu_waits(panes: &mut [Pane]) -> bool {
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

pub(super) fn clear_last_present_waited(panes: &mut [Pane]) {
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
pub(in crate::gpu) fn any_fresh_with_expected(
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
pub(in crate::gpu) fn any_fresh(panes: &mut [Pane], frames: HANDLE) -> bool {
    any_fresh_with_expected(panes, frames, 0).0
}

/// Whether at least one visible non-preview pane is actively paced to the compositor's VSync.
pub(super) fn any_synced_visible_pane(panes: &[Pane]) -> bool {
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
pub(super) fn signal_pace_all(panes: &[Pane]) {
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
pub(super) fn wait_for_events(
    frames: HANDLE,
    wake: HANDLE,
    timer: HANDLE,
    timeout: std::time::Duration,
) {
    if !timer.is_null() && timeout < std::time::Duration::from_millis(50) {
        let due = -((timeout.as_micros().max(1) as i64) * 10);
        // SAFETY: `timer` is a valid waitable timer handle and `due` is a valid relative due time.
        if unsafe { SetWaitableTimer(timer, &due, 0, None, std::ptr::null(), 0) } != 0 {
            let handles = [frames, wake, timer];
            let fallback_ms = (timeout.as_millis() as u32).saturating_add(50);
            // SAFETY: All 3 handles in `handles` are valid and `handles.len() == 3`.
            unsafe { WaitForMultipleObjects(3, handles.as_ptr(), 0, fallback_ms) };
            return;
        }
    }
    let handles = [frames, wake];
    let ms = (timeout.as_millis() as u32).max(1);
    // SAFETY: Both event handles in `handles` are valid and `handles.len() == 2`.
    unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, ms) };
}

/// Writes `line` into every active copy's hook log (once per unique PID).
pub(in crate::gpu) fn note_all(panes: &[Pane], line: &str) {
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
            peerparty_rt::logging::note(pid, line);
        }
    }
}

/// Each pane's newest GPU-completed frame (`RingHeader::take_ready`), its pixels uploaded:
/// whether any is new, what each pane draws (slot and content-fence value), whether
/// that's its current set's frame taken now (only those are released: an old set's fence
/// means nothing to the copy now), and a bitmask of visible synced panes that advanced
/// to a fresh frame on this draw.
pub(in crate::gpu) type TakenFrames = (bool, Vec<Option<(usize, u64)>>, Vec<bool>, u64);

pub(in crate::gpu) fn take_frames_with_mask(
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
pub(in crate::gpu) type TestTakenFrames = (bool, Vec<Option<(usize, u64)>>, Vec<bool>);

#[cfg(test)]
pub(in crate::gpu) fn take_frames(
    r: &mut Renderer,
    panes: &mut [Pane],
    dirty: &mut bool,
    frames: HANDLE,
) -> TestTakenFrames {
    let (fresh, take, taken, _) = take_frames_with_mask(r, panes, dirty, frames);
    (fresh, take, taken)
}
