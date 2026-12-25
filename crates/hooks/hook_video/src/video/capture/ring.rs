//! Ring slot selection, release-fence wait inspection, surface reporting/takeover,
//! rolling frame-time statistics, frame publishing, and retired-handle retention.

use std::sync::atomic::Ordering;

use peerparty_protocol::frame_ring::{RingHeader, SLOTS};
use peerparty_protocol::ipc::{HookMsg, SurfaceMsg};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};

use super::Kind;
use super::link::with_ring;
use super::state::{LinkState, STATE, mono_us, now_ms};
use crate::log;

/// A free slot of `generation` (`RingHeader::pick`), given how far the release fence got.
pub fn pick(generation: u32, release_completed: u64) -> Option<usize> {
    pick_except(generation, release_completed, |_| false)
}

/// `pick`, never a slot `taken` names (a copy into it still under way, not published yet).
pub fn pick_except(
    generation: u32,
    release_completed: u64,
    taken: impl Fn(usize) -> bool,
) -> Option<usize> {
    with_ring(|r| r.pick_except(generation, |v| v <= release_completed, taken)).flatten()
}

/// `pick_except`, also protecting in-flight copies (`ready > content_completed`) and the
/// newest completed frame so pipelined frames cannot starve the compositor.
pub fn pick_ready(
    generation: u32,
    release_completed: u64,
    content_completed: u64,
) -> Option<usize> {
    pick_ready_except(generation, release_completed, content_completed, |_| false)
}

pub fn pick_ready_except(
    generation: u32,
    release_completed: u64,
    content_completed: u64,
    taken: impl Fn(usize) -> bool,
) -> Option<usize> {
    with_ring(|r| {
        r.pick_ready(
            generation,
            |v| v <= release_completed,
            |v| v <= content_completed,
            taken,
        )
    })
    .flatten()
}

/// Read-only check whether a slot of `generation` is free without claiming it.
pub fn has_free_slot(generation: u32, release_completed: u64, content_completed: u64) -> bool {
    with_ring(|r| {
        r.has_free_slot(
            generation,
            |v| v <= release_completed,
            |v| v <= content_completed,
        )
    })
    .unwrap_or(false)
}

/// Returns `true` when `slot` of `generation` is currently sampled by the compositor or
/// still awaiting release-fence completion.
pub(in crate::video) fn is_slot_busy_for(
    generation: u32,
    slot: usize,
    release_completed: u64,
) -> bool {
    if slot >= SLOTS {
        return true;
    }
    with_ring(|r| {
        let reading = r.reading.load(Ordering::SeqCst);
        let sampled = reading != peerparty_protocol::frame_ring::NONE
            && (reading >> 32) as u32 == generation
            && (reading & 0xff) as usize == slot;
        let unreleased = r.released_gen[slot].load(Ordering::SeqCst) == generation
            && r.released[slot].load(Ordering::SeqCst) > release_completed;
        sampled || unreleased
    })
    .unwrap_or(false)
}

/// Summary of compositor release-fence wait state across candidate ring slots.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::video) struct SlotWaitInfo {
    /// Lowest pending `RingHeader::released[slot]` fence value (`> release_completed`)
    /// among eligible slots that are not currently being sampled (`reading`).
    pub(in crate::video) min_release_fence: Option<u64>,
    /// `true` when at least one eligible slot is currently marked in `reading` (so its
    /// release-fence value has not been published yet).
    pub(in crate::video) has_reading_only: bool,
}

/// Inspects `r` for `generation` across eligible slots in `0..slot_pool.min(SLOTS)` to
/// find the lowest pending release-fence value (`> release_completed`) and whether any
/// eligible slot is currently blocked only by `reading`.
pub(super) fn slot_wait_info_in_ring(
    r: &RingHeader,
    generation: u32,
    slot_pool: usize,
    eligible: impl Fn(usize) -> bool,
    release_completed: u64,
) -> SlotWaitInfo {
    let limit = slot_pool.min(SLOTS);
    let reading = r.reading.load(Ordering::SeqCst);
    let reading_slot = (reading != peerparty_protocol::frame_ring::NONE
        && (reading >> 32) as u32 == generation)
        .then_some((reading & 0xff) as usize);
    let mut min_release_fence: Option<u64> = None;
    let mut has_reading_only = false;
    for slot in 0..limit {
        if !eligible(slot) {
            continue;
        }
        if reading_slot == Some(slot) {
            has_reading_only = true;
            continue;
        }
        if r.released_gen[slot].load(Ordering::SeqCst) == generation {
            let val = r.released[slot].load(Ordering::SeqCst);
            if val > release_completed {
                min_release_fence = Some(min_release_fence.map_or(val, |cur| cur.min(val)));
            }
        }
    }
    SlotWaitInfo {
        min_release_fence,
        has_reading_only,
    }
}

/// Inspects the active session ring for `generation` across eligible slots in
/// `0..slot_pool.min(SLOTS)` to find the lowest pending release-fence value
/// (`> release_completed`) and whether any eligible slot is currently in `reading`.
pub(in crate::video) fn slot_wait_info_for(
    generation: u32,
    slot_pool: usize,
    eligible: impl Fn(usize) -> bool,
    release_completed: u64,
) -> SlotWaitInfo {
    with_ring(|r| slot_wait_info_in_ring(r, generation, slot_pool, eligible, release_completed))
        .unwrap_or_default()
}

const KEEP_REPORTED: usize = 8;
/// How long the set the session draws may go without a frame before another set the game
/// presents is drawn instead.
pub(super) const TAKE_OVER_MS: u64 = 250;

fn record_reported(m: SurfaceMsg) {
    let cur = STATE.atomics.current.load(Ordering::Acquire);
    let mut r = crate::sys::lock(&STATE.reported);
    r.retain(|s| s.generation != m.generation);
    if r.len() >= KEEP_REPORTED {
        if let Some(idx) = r.iter().position(|s| s.generation != cur) {
            r.remove(idx);
        } else {
            r.remove(0);
        }
    }
    r.push(m);
}

/// Sends a set's `surface`, and makes it the set the session draws.
pub(super) fn send_surface(m: SurfaceMsg) {
    STATE.atomics.current.store(m.generation, Ordering::Release);
    STATE.atomics.current_at.store(now_ms(), Ordering::Release);
    record_reported(m.clone());
    if crate::ipc::connected() {
        crate::ipc::send(HookMsg::Surface(m));
    }
}

/// Announces a newly created capture surface, keeping the currently active surface if it
/// is still presenting and strictly larger than `m` (unless `replacing == Some(cur)`,
/// which indicates the active swap chain itself was resized or recreated).
///
/// The deferred surface is still recorded in `STATE.reported` so `take_over` can promote
/// it if the active surface stops presenting or is cleared.
pub(in crate::video) fn announce_surface(m: SurfaceMsg, replacing: Option<u32>) {
    let cur = STATE.atomics.current.load(Ordering::Acquire);
    let defer = if cur != 0 && cur != m.generation && replacing != Some(cur) {
        let quiet = now_ms().saturating_sub(STATE.atomics.current_at.load(Ordering::Acquire));
        if quiet < TAKE_OVER_MS {
            let cur_area = crate::sys::lock(&STATE.reported)
                .iter()
                .find(|s| s.generation == cur)
                .map(|s| u64::from(s.width) * u64::from(s.height));
            let new_area = u64::from(m.width) * u64::from(m.height);
            cur_area.is_some_and(|a| new_area < a)
        } else {
            false
        }
    } else {
        false
    };
    if defer {
        log!(
            "video: keeping active set {cur} over smaller set {} ({}x{}); will switch if set {cur} stops presenting",
            m.generation,
            m.width,
            m.height
        );
        record_reported(m);
        return;
    }
    send_surface(m);
}

/// Tells the session that the active capture surface is gone when it belongs to one
/// of `generations` (the swap chains owned by a destroyed window), without disturbing
/// surviving swap chains on other windows.
pub(in crate::video) fn clear_surface_for(generations: &[u32]) {
    if generations.is_empty() {
        return;
    }
    crate::sys::lock(&STATE.reported).retain(|s| !generations.contains(&s.generation));
    let cur = STATE.atomics.current.load(Ordering::Acquire);
    if cur != 0 && generations.contains(&cur) {
        // Send `SurfaceCleared` before clearing `current` to 0 so a surviving swap chain's
        // `take_over` cannot race ahead, send `Surface(g2)`, and then get wiped out by a
        // late `SurfaceCleared` arriving afterwards.
        let sent = crate::ipc::connected();
        if sent {
            crate::ipc::send(HookMsg::SurfaceCleared);
        }
        match STATE
            .atomics
            .current
            .compare_exchange(cur, 0, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(_) => {
                STATE.atomics.current_at.store(0, Ordering::Release);
            }
            Err(new_cur) if sent && new_cur != 0 && !generations.contains(&new_cur) => {
                // A concurrent `send_surface(new_cur)` landed while we sent
                // `SurfaceCleared`; re-send `new_cur` so the host never stays cleared.
                let again = crate::sys::lock(&STATE.reported)
                    .iter()
                    .find(|m| m.generation == new_cur)
                    .cloned();
                if let Some(m) = again
                    && crate::ipc::connected()
                {
                    crate::ipc::send(HookMsg::Surface(m));
                }
            }
            Err(_) => {}
        }
    }
}

/// Whether a frame of `generation` goes to the session. A game with two swap chains (one
/// made for a fullscreen switch, say) can go back to presenting the first, whose set was
/// reported before the other's and isn't made again: the session draws only the set
/// reported last, so it kept the other's last frame for good. Once the set it draws has
/// had no frame for `TAKE_OVER_MS`, a set still presenting is reported again and drawn.
pub(super) fn take_over(generation: u32) -> bool {
    let now = now_ms();
    let cur = STATE.atomics.current.load(Ordering::Acquire);
    if cur == generation {
        STATE.atomics.current_at.store(now, Ordering::Release);
        return true;
    }
    if cur == 0 {
        let again = crate::sys::lock(&STATE.reported)
            .iter()
            .find(|m| m.generation == generation)
            .cloned();
        if let Some(m) = again {
            // A previous window's surface was cleared while this swap chain survived:
            // re-announce its surface so the compositor re-opens it immediately.
            send_surface(m);
        } else {
            STATE.atomics.current_at.store(now, Ordering::Release);
        }
        return true;
    }
    let quiet = now.saturating_sub(STATE.atomics.current_at.load(Ordering::Acquire));
    if quiet < TAKE_OVER_MS {
        return false;
    }
    let again = crate::sys::lock(&STATE.reported)
        .iter()
        .find(|m| m.generation == generation)
        .cloned();
    let Some(m) = again else {
        crate::log_throttled!(4, |_| log!(
            "gap: video: set {generation} presents but its report is gone (set {cur} is drawn): its frames aren't shown"
        ));
        return false;
    };
    crate::log_throttled!(8, |n| {
        log!(
            "video: the game presents set {generation} ({}x{}) again and set {cur} had no frame for {quiet} ms: the session's window draws set {generation} (switch {n})",
            m.width,
            m.height
        )
    });
    send_surface(m);
    true
}

/// Process-local rolling frame-interval window (120 frames ≈ 2 s at 60 FPS) used to
/// compute true 1% Low FPS, worst frame spike, and pacing jitter with ~10 ns per-frame
/// overhead and a single relaxed atomic write to `RingHeader::perf_summary` every 250 ms.
pub(super) struct FrameTimeWindow {
    samples: [u32; 120],
    len: usize,
    cursor: usize,
    last_us: u64,
    last_flush_us: u64,
}

impl FrameTimeWindow {
    pub(super) const fn new() -> Self {
        Self {
            samples: [0; 120],
            len: 0,
            cursor: 0,
            last_us: 0,
            last_flush_us: 0,
        }
    }

    pub(super) fn reset(&mut self) {
        self.len = 0;
        self.cursor = 0;
        self.last_us = 0;
        self.last_flush_us = 0;
    }

    /// Records one frame present at monotonic timestamp `now_us` and returns
    /// `Some((avg_us, p99_us, max_us, jitter_us))` once every ~250 ms.
    pub(super) fn record(&mut self, now_us: u64) -> Option<(u32, u32, u32, u32)> {
        let prev = self.last_us;
        self.last_us = now_us;
        if prev == 0 || now_us <= prev {
            return None;
        }
        let dt = now_us - prev;
        // Ignore multi-second stalls (loading screen / alt-tab) from polluting steady pacing.
        if !(100..=1_000_000).contains(&dt) {
            return None;
        }
        self.samples[self.cursor] = dt as u32;
        self.cursor = (self.cursor + 1) % self.samples.len();
        if self.len < self.samples.len() {
            self.len += 1;
        }
        if self.len < 4 || now_us.saturating_sub(self.last_flush_us) < 250_000 {
            return None;
        }
        self.last_flush_us = now_us;
        let n = self.len;
        let mut sorted = [0u32; 120];
        sorted[..n].copy_from_slice(&self.samples[..n]);
        sorted[..n].sort_unstable();
        let sum: u64 = sorted[..n].iter().map(|&v| u64::from(v)).sum();
        let avg = (sum / n as u64) as u32;
        // True 1% low = average of worst 1% (at least 1 frame) or 99th percentile.
        let p99_idx = ((n * 99) / 100).min(n - 1);
        let p99 = sorted[p99_idx];
        let max = sorted[n - 1];
        // Mean absolute deviation from average (fast, overflow-free, correlates directly with stutter).
        let mad_sum: u64 = sorted[..n]
            .iter()
            .map(|&v| u64::from(v.abs_diff(avg)))
            .sum();
        let jitter = (mad_sum / n as u64) as u32;
        Some((avg, p99, max, jitter))
    }
}

/// The copy into `slot` is submitted, finished at content-fence value `ready`: the
/// session is told. The event is set while the link is held: a `HostMsg::Capture` closing
/// it meanwhile would leave a handle that may already be another object's.
pub fn publish(generation: u32, slot: usize, ready: u64) {
    if !take_over(generation) {
        return;
    }
    let mut state = crate::sys::lock(&STATE.link);
    let LinkState { link, frame_window } = &mut *state;
    let Some(link) = link.as_ref() else { return };
    if let Some(h) =
        // SAFETY: `link.view` stays mapped for the duration of the `STATE.link` lock.
        unsafe {
            RingHeader::from_raw(link.view, peerparty_protocol::frame_ring::BLOCK_SIZE)
        }
    {
        h.publish(generation, slot, ready);
        if let Some((avg, p99, max, jit)) = frame_window.record(mono_us()) {
            h.set_perf_summary(avg, p99, max, jit);
        }
    }
    if !link.event.is_null() {
        // SAFETY: `link.event` is a valid non-null event handle kept alive under `STATE.link`.
        unsafe { windows_sys::Win32::System::Threading::SetEvent(link.event) };
    }
}

/// Lets go of a generation's handles, two generations later.
pub(in crate::video) fn retire(handles: Vec<HANDLE>) {
    if handles.is_empty() {
        return;
    }
    let mut r = crate::sys::lock(&STATE.retired);
    r.push(handles.into_iter().map(|h| h as usize).collect());
    while r.len() > 2 {
        for h in r.remove(0) {
            // SAFETY: Closing retired NT handles after two generations have elapsed.
            unsafe { CloseHandle(h as HANDLE) };
        }
    }
}

/// Tells the session about a new set of textures, optionally naming the previous
/// generation of the same swap chain being replaced so a downward resize of the active
/// swap chain still takes over immediately.
pub(in crate::video) fn report_replacing(
    replacing: Option<u32>,
    generation: u32,
    textures: &[HANDLE],
    content: HANDLE,
    release: HANDLE,
    k: Kind,
    api: &str,
) {
    let Kind {
        width,
        height,
        format,
        color_space,
    } = k;
    log!(
        "video: frames for the session's window in {width}x{height} textures (format {format}, colour space {color_space}, {api}, set {generation})"
    );
    announce_surface(
        SurfaceMsg {
            pid: std::process::id(),
            generation,
            textures: textures.iter().map(|h| *h as usize as u64).collect(),
            content: content as usize as u64,
            release: release as usize as u64,
            width,
            height,
            format,
            api: api.to_string(),
            color_space,
            pixels: None,
            stride: 0,
        },
        replacing,
    );
}
