//! Ring slot selection, release-fence wait inspection, surface reporting/takeover,
//! rolling frame-time statistics, frame publishing, and retired-handle retention.

use std::sync::atomic::Ordering;

use peerparty_protocol::frame_ring::{FLAG_COMPOSITOR_LIVE, RingHeader, SLOTS};
use peerparty_protocol::ipc::{HookMsg, SurfaceMsg};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};

use super::link::{with_link_and_ring, with_ring};
use super::state::{Kind, LinkState, STATE, enabled, mono_us, now_ms, pixels};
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

const _: () = assert!(SLOTS <= 8);

/// Read-only snapshot of compositor liveness, per-slot busy state, and frame-pacing
/// demand captured under a single `STATE.link` lock.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::video) struct RingSlotSnapshot {
    /// Whether the Windows GPU compositor is currently presenting this copy's shared textures.
    pub(in crate::video) compositor_live: bool,
    /// Bitmask of busy slots (`(busy_mask & (1u8 << slot)) != 0`) for the queried generation.
    pub(in crate::video) busy_mask: u8,
    /// Whether compositor-locked sync or any other frame pacing is currently active.
    pub(in crate::video) pacing_wanted: bool,
}

impl RingSlotSnapshot {
    /// Returns `true` when `slot` is marked busy in this snapshot (or out of range).
    #[inline]
    pub(in crate::video) fn is_slot_busy(self, slot: usize) -> bool {
        slot >= SLOTS || (self.busy_mask & (1u8 << slot)) != 0
    }
}

/// Captures `compositor_live`, per-slot busy bits for `(generation, release_completed)`,
/// and `pacing_wanted` under a single `STATE.link` lock.
pub(in crate::video) fn ring_slot_snapshot(
    generation: u32,
    release_completed: u64,
) -> RingSlotSnapshot {
    if !enabled() {
        return RingSlotSnapshot::default();
    }
    let is_pixels = pixels();
    with_link_and_ring(|link, r| {
        let compositor_live =
            !is_pixels && (r.flags.load(Ordering::Acquire) & FLAG_COMPOSITOR_LIVE) != 0;
        let pacing_wanted = (!link.pace.is_null() && r.sync_active()) || r.pace_active();
        let reading = r.reading.load(Ordering::SeqCst);
        let reading_slot = (reading != peerparty_protocol::frame_ring::NONE
            && (reading >> 32) as u32 == generation)
            .then_some((reading & 0xff) as usize);
        let mut busy_mask = 0u8;
        for slot in 0..SLOTS.min(8) {
            let sampled = reading_slot == Some(slot);
            let unreleased = !sampled
                && r.released_gen
                    .get(slot)
                    .is_some_and(|g| g.load(Ordering::SeqCst) == generation)
                && r.released
                    .get(slot)
                    .is_some_and(|v| v.load(Ordering::SeqCst) > release_completed);
            if sampled || unreleased {
                busy_mask |= 1u8 << slot;
            }
        }
        RingSlotSnapshot {
            compositor_live,
            busy_mask,
            pacing_wanted,
        }
    })
    .unwrap_or_default()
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
        let unreleased = r
            .released_gen
            .get(slot)
            .is_some_and(|g| g.load(Ordering::SeqCst) == generation)
            && r.released
                .get(slot)
                .is_some_and(|v| v.load(Ordering::SeqCst) > release_completed);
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
        if let (Some(gen_atom), Some(rel_atom)) = (r.released_gen.get(slot), r.released.get(slot))
            && gen_atom.load(Ordering::SeqCst) == generation
        {
            let val = rel_atom.load(Ordering::SeqCst);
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

#[cfg(test)]
pub(super) fn take_over(generation: u32) -> bool {
    take_over_at(generation, now_ms())
}

/// Whether a frame of `generation` goes to the session at monotonic timestamp `now` (ms).
/// A game with two swap chains (one made for a fullscreen switch, say) can go back to
/// presenting the first, whose set was reported before the other's and isn't made again:
/// the session draws only the set reported last, so it kept the other's last frame for
/// good. Once the set it draws has had no frame for `TAKE_OVER_MS`, a set still
/// presenting is reported again and drawn.
pub(super) fn take_over_at(generation: u32, now: u64) -> bool {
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
        );
    });
    send_surface(m);
    true
}

/// The copy into `slot` is submitted, finished at content-fence value `ready`: the
/// session is told. The event is set while the link is held: a `HostMsg::Capture` closing
/// it meanwhile would leave a handle that may already be another object's.
pub fn publish(generation: u32, slot: usize, ready: u64) {
    let now = mono_us();
    // Derive integer ms from the same monotonic sample to avoid a second QPC syscall per frame.
    if !take_over_at(generation, now.saturating_sub(1) / 1000) {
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
        if let Some((avg, p99, max, jit)) = frame_window.record(now) {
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

/// Reports a ring's packed handle slice (`SLOTS` textures, content fence, release fence).
pub(in crate::video) fn report_ring_handles(
    replacing: Option<u32>,
    generation: u32,
    handles: &[HANDLE],
    kind: Kind,
    api: &str,
) {
    let (Some(tex), Some(&content), Some(&release)) = (
        handles.get(..SLOTS),
        handles.get(SLOTS),
        handles.get(SLOTS + 1),
    ) else {
        return;
    };
    report_replacing(replacing, generation, tex, content, release, kind, api);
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
