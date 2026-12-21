//! A split-screen copy's frames for the session's compositor: the hook copies each frame
//! the game presents into one of `SLOTS` shared GPU textures, and the session window draws
//! the newest finished one in the copy's pane. This block, in shared memory the session
//! makes (`HostMsg::Capture`), says which texture that is and which ones are free.
//!
//! Neither side ever waits for the other on the CPU. Two shared GPU fences do the waiting:
//! the hook's *content* fence reaches `ready[slot]` when its copy into a slot is finished
//! (the compositor's GPU waits for it before sampling), and the compositor's *release*
//! fence reaches `released[slot]` when it has finished sampling (the hook only writes a
//! slot whose release it sees completed, and otherwise skips that frame's copy).
//!
//! Layout (little-endian, 256 bytes; every word atomic):
//!
//! | offset | field |
//! |---|---|
//! | 0 | magic `PPFR` |
//! | 4 | version |
//! | 8 | published: `generation << 32 \| sequence << 8 \| slot` (0: nothing yet) |
//! | 16 | ready: four content-fence values, one per slot (0: complete when published) |
//! | 48 | reading: `generation << 32 \| slot` the compositor samples (`NONE`: none) |
//! | 56 | released: four release-fence values, one per slot |
//! | 88 | presents: how many frames the compositor has shown |
//! | 96 | released_gen: four generations, the one each `released` value is of (0: none) |
//! | 112 | flags: compositor frame-pacing and capture bits (`FLAG_SYNC_WANTED`, `FLAG_COMPOSITOR_LIVE`, `FLAG_HIDDEN`, `FLAG_DMABUF_ACTIVE`) |
//! | 116 | pace_us: minimum frame interval in microseconds (`0`: uncapped / VBlank only) |
//! | 120 | sync_divisor: compositor VSync interval (`0` or `1`: full refresh, `2`: 1/2, `3`: 1/3) |
//! | 124 | pad |
//! | 128 | slot_frame: four packed `(generation << 32 \| sequence << 8 \| slot)` entries, one per slot |
//! | 160 | reserved, zero |
//!
//! A generation is one set of textures (`HookMsg::Surface`): the hook makes a new one when
//! the game's frames change size or format, and a slot only means something within its
//! generation. Each generation has release fences of its own, starting again at 0, so a
//! `released` value only counts for the generation `released_gen` names: a slot last
//! released in another generation is free in this one.
//!
//! Frames can come as pixels instead (`HostMsg::Capture`'s `pixels`): a game under Wine
//! can't hand a native Linux window a Windows shared texture, so its hook reads each
//! frame back and writes it into a file of its own (`SurfaceMsg::pixels`), `SLOTS` slots
//! of `slot_bytes` each. The handshake is the same; there are no fences (a slot is
//! published once its pixels are written, `ready` 0, and the compositor is done with it
//! when it has copied them out, so `released` stays 0), and no frame event: the
//! compositor looks at `published` once a refresh.
//!
//! Choosing and taking a slot is a two-sided handshake on `published` and `reading`, all
//! in sequentially consistent order: the compositor stores `reading`, then reads
//! `published` again and starts over if it moved; the hook stores `published`, and later
//! reads `reading` before choosing. So the hook never picks the slot the compositor is
//! about to sample.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

pub const SLOTS: usize = 3;
pub const BLOCK_SIZE: usize = 256;
pub const MAGIC: u32 = u32::from_le_bytes(*b"PPFR");
pub const VERSION: u32 = 3;
/// `reading` when the compositor samples nothing.
pub const NONE: u64 = u64::MAX;

/// `RingHeader::flags`: the session wants this copy paced to the compositor's refresh.
pub const FLAG_SYNC_WANTED: u32 = 1 << 0;
/// `RingHeader::flags`: the compositor is actively presenting this copy's visible pane
/// right now (cleared when minimized, occluded, hidden, or stopping so a copy never waits).
pub const FLAG_COMPOSITOR_LIVE: u32 = 1 << 1;
/// `RingHeader::flags`: the compositor window is actively presenting, and this copy's
/// pane is hidden (another pane is zoomed full-screen), so the hook throttles this copy
/// to a low background tick rate while keeping its network and simulation alive.
pub const FLAG_HIDDEN: u32 = 1 << 2;
/// `RingHeader::flags`: set by the Linux compositor when a zero-copy DMA-BUF surface is
/// actively imported for this slot, telling the Wine/Proton hook to skip CPU pixel
/// readback.
pub const FLAG_DMABUF_ACTIVE: u32 = 1 << 3;

/// `DXGI_COLOR_SPACE_TYPE`s a frame's values are in (`SurfaceMsg::color_space`).
/// sRGB-encoded, BT.709 primaries: what every SDR frame is.
pub const COLOR_SPACE_SRGB: u32 = 0;
/// Linear light, BT.709 primaries, 1.0 = 80 nits (scRGB, a float frame).
pub const COLOR_SPACE_SCRGB: u32 = 10;
/// HDR10: SMPTE ST 2084 (PQ) encoded, BT.2020 primaries.
pub const COLOR_SPACE_HDR10: u32 = 12;

/// Bytes per pixel of the `DXGI_FORMAT`s frames come in as pixels: BGRA8, RGBA8 (and
/// their sRGB and X twins), R10G10B10A2 and R16G16B16A16_FLOAT. None for others.
pub fn bytes_per_pixel(format: u32) -> Option<u32> {
    match format {
        28 | 29 | 87 | 88 | 91 | 93 | 24 => Some(4),
        10 => Some(8),
        _ => None,
    }
}

/// The bytes one slot of a pixel file takes: `stride x height`, whole pages. None for an
/// empty frame, or one too big to address (in a 32-bit process).
pub fn slot_bytes(stride: u32, height: u32) -> Option<usize> {
    if stride == 0 || height == 0 {
        return None;
    }
    let bytes = usize::try_from(u64::from(stride) * u64::from(height)).ok()?;
    bytes.checked_next_multiple_of(4096)
}

/// The size of a pixel file of `SLOTS` such slots (None as for `slot_bytes`).
pub fn pixels_size(stride: u32, height: u32) -> Option<usize> {
    slot_bytes(stride, height)?.checked_mul(SLOTS)
}

/// Shared-memory frame-ring header (256 bytes, 4 cache lines).
///
/// Hook-written fields (`published`, `ready`, `slot_frame`) occupy cache lines 0–1
/// (offsets 0..128) while compositor-written fields (`reading`, `released`, `presents`,
/// `released_gen`, `flags`, `pace_us`, `sync_divisor`) occupy cache lines 2–3
/// (offsets 128..256), eliminating cross-core MESI false sharing on every frame.
#[repr(C)]
pub struct RingHeader {
    // --- Cache line 0 (0..64): static header + hook hot writes ---
    pub magic: AtomicU32,
    pub version: AtomicU32,
    pub published: AtomicU64,
    pub ready: [AtomicU64; 4],
    pub _pad_hook0: [AtomicU64; 2],
    // --- Cache line 1 (64..128): hook slot frame metadata ---
    pub slot_frame: [AtomicU64; 4],
    /// Packed hook-side frame-time telemetry summary (updated at ~4 Hz on cache line 1):
    /// bits 0..16 = avg (0.1 ms), bits 16..32 = p99 (0.1 ms, for 1% low FPS),
    /// bits 32..48 = max spike (0.1 ms), bits 48..64 = pacing jitter stddev (0.1 ms).
    /// Zero when not yet populated (e.g. older hook or before first frame window).
    pub perf_summary: AtomicU64,
    pub _pad_hook1: [AtomicU64; 3],
    // --- Cache line 2 (128..192): compositor hot writes ---
    pub reading: AtomicU64,
    pub released: [AtomicU64; 4],
    pub presents: AtomicU64,
    /// Monotonic cross-process futex wake sequence incremented on Linux whenever the
    /// compositor presents a frame or changes pacing/visibility/live state.
    pub pace_seq: AtomicU32,
    pub _pad_comp0_u32: AtomicU32,
    pub _pad_comp0: AtomicU64,
    // --- Cache line 3 (192..256): compositor generations & pacing flags ---
    pub released_gen: [AtomicU32; 4],
    pub flags: AtomicU32,
    pub pace_us: AtomicU32,
    pub sync_divisor: AtomicU32,
    pub _pad: AtomicU32,
    pub reserved: [AtomicU64; 4],
}

const _: () = assert!(std::mem::size_of::<RingHeader>() == BLOCK_SIZE);
const _: () = assert!(std::mem::offset_of!(RingHeader, published) == 8);
const _: () = assert!(std::mem::offset_of!(RingHeader, ready) == 16);
const _: () = assert!(std::mem::offset_of!(RingHeader, slot_frame) == 64);
const _: () = assert!(std::mem::offset_of!(RingHeader, reading) == 128);
const _: () = assert!(std::mem::offset_of!(RingHeader, released) == 136);
const _: () = assert!(std::mem::offset_of!(RingHeader, presents) == 168);
const _: () = assert!(std::mem::offset_of!(RingHeader, pace_seq) == 176);
const _: () = assert!(std::mem::offset_of!(RingHeader, released_gen) == 192);
const _: () = assert!(std::mem::offset_of!(RingHeader, flags) == 208);
const _: () = assert!(std::mem::offset_of!(RingHeader, pace_us) == 212);
const _: () = assert!(std::mem::offset_of!(RingHeader, sync_divisor) == 216);

/// A frame the hook published: which generation and slot, its sequence number (24 bits,
/// wrapping), and the content-fence value it is finished at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Published {
    pub generation: u32,
    pub seq: u32,
    pub slot: usize,
    pub ready: u64,
}

/// Compact hook-side frame-time distribution snapshot (0.1 ms resolution) written lazily
/// into `RingHeader::perf_summary` at ~4 Hz with zero per-frame host/game contention.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RingPerfSummary {
    pub avg_ms: f32,
    pub p99_ms: f32,
    pub max_ms: f32,
    pub jitter_ms: f32,
}

impl RingPerfSummary {
    pub fn pack_us(avg_us: u32, p99_us: u32, max_us: u32, jitter_us: u32) -> u64 {
        let to_tenth_ms =
            |us: u32| -> u64 { u64::from(((us.saturating_add(50)) / 100).min(0xffff)) };
        let avg = to_tenth_ms(avg_us).max(1);
        let p99 = to_tenth_ms(p99_us).max(avg);
        let max = to_tenth_ms(max_us).max(p99);
        let jit = to_tenth_ms(jitter_us);
        avg | (p99 << 16) | (max << 32) | (jit << 48)
    }

    pub fn unpack(raw: u64) -> Option<Self> {
        if raw == 0 {
            return None;
        }
        let avg = (raw & 0xffff) as f32 * 0.1;
        let p99 = ((raw >> 16) & 0xffff) as f32 * 0.1;
        let max = ((raw >> 32) & 0xffff) as f32 * 0.1;
        let jit = ((raw >> 48) & 0xffff) as f32 * 0.1;
        (avg > 0.0).then_some(Self {
            avg_ms: avg,
            p99_ms: p99,
            max_ms: max,
            jitter_ms: jit,
        })
    }
}

fn pack(generation: u32, seq: u32, slot: usize) -> u64 {
    u64::from(generation) << 32 | u64::from(seq & 0xff_ffff) << 8 | (slot as u64 & 0xff)
}

fn unpack(v: u64) -> Option<(u32, u32, usize)> {
    let generation = (v >> 32) as u32;
    let slot = (v & 0xff) as usize;
    (generation != 0 && slot < SLOTS).then_some((generation, ((v >> 8) & 0xff_ffff) as u32, slot))
}

/// Whether 24-bit wrapping sequence number `a` is strictly newer than `b`.
fn seq_newer(a: u32, b: u32) -> bool {
    a != b && (a.wrapping_sub(b) & 0xff_ffff) < 0x80_0000
}

type ReadySlot = (u64, u32, usize, u64);

impl RingHeader {
    /// The header of the block at `ptr`, `len` bytes long (None if too short or misaligned).
    /// # Safety
    /// `ptr` must stay valid for `len` bytes for as long as the returned reference.
    pub unsafe fn from_raw<'a>(ptr: *const u8, len: usize) -> Option<&'a RingHeader> {
        if ptr.is_null() || len < BLOCK_SIZE || !(ptr as usize).is_multiple_of(8) {
            return None;
        }
        // SAFETY: `ptr` is non-null, 8-byte aligned, `len >= BLOCK_SIZE`, and valid for `'a`.
        Some(unsafe { &*(ptr as *const RingHeader) })
    }

    /// A fresh block (the compositor's side, once, before the hook is told of it).
    pub fn init(&self) {
        self.published.store(0, Ordering::SeqCst);
        self.reading.store(NONE, Ordering::SeqCst);
        for i in 0..4 {
            self.ready[i].store(0, Ordering::SeqCst);
            self.released[i].store(0, Ordering::SeqCst);
            self.released_gen[i].store(0, Ordering::SeqCst);
            self.slot_frame[i].store(0, Ordering::SeqCst);
        }
        self.perf_summary.store(0, Ordering::SeqCst);
        self.presents.store(0, Ordering::SeqCst);
        self.pace_seq.store(0, Ordering::SeqCst);
        self.flags.store(0, Ordering::SeqCst);
        self.pace_us.store(0, Ordering::SeqCst);
        self.sync_divisor.store(1, Ordering::SeqCst);
        self.version.store(VERSION, Ordering::SeqCst);
        self.magic.store(MAGIC, Ordering::SeqCst);
    }

    /// Sets or clears one bit in `flags`; returns whether the bit was previously set.
    pub fn set_flag(&self, bit: u32, on: bool) -> bool {
        // Set every frame, changed rarely: a read-modify-write on a line the game's
        // process reads too is skipped when the bit is already so.
        if (self.flags.load(Ordering::Acquire) & bit != 0) == on {
            return on;
        }
        let prev = if on {
            self.flags.fetch_or(bit, Ordering::AcqRel)
        } else {
            self.flags.fetch_and(!bit, Ordering::AcqRel)
        };
        prev & bit != 0
    }

    /// Whether compositor-locked frame pacing is both wanted by the session and live on
    /// the compositor right now.
    pub fn sync_active(&self) -> bool {
        const BOTH: u32 = FLAG_SYNC_WANTED | FLAG_COMPOSITOR_LIVE;
        self.flags.load(Ordering::Acquire) & BOTH == BOTH
    }

    /// Whether this copy's pane is hidden behind another zoomed pane while the session
    /// window is actively presenting.
    pub fn hidden(&self) -> bool {
        self.flags.load(Ordering::Acquire) & FLAG_HIDDEN != 0
    }

    /// Whether the Linux compositor currently has a zero-copy DMA-BUF surface actively
    /// imported for this slot (so the Wine/Proton hook can skip CPU pixel readback).
    pub fn dmabuf_active(&self) -> bool {
        self.flags.load(Ordering::Acquire) & FLAG_DMABUF_ACTIVE != 0
    }

    /// Target minimum frame interval in microseconds (`0`: no explicit FPS cap).
    pub fn pace_us(&self) -> u32 {
        self.pace_us.load(Ordering::Acquire)
    }

    /// Sets the target minimum frame interval in microseconds (`0` clears the cap).
    pub fn set_pace_us(&self, us: u32) {
        self.pace_us.store(us, Ordering::Release);
    }

    /// Compositor VSync divisor (`1` = full refresh, `2` = 1/2, `3` = 1/3). A zero-initialised
    /// block reads as `1`.
    pub fn sync_divisor(&self) -> u8 {
        self.sync_divisor.load(Ordering::Acquire).clamp(1, 4) as u8
    }

    /// Sets the compositor VSync divisor (`1..=4`).
    pub fn set_sync_divisor(&self, divisor: u8) {
        self.sync_divisor
            .store(u32::from(divisor.clamp(1, 4)), Ordering::Release);
    }

    /// Whether any form of hook-side frame pacing is active (compositor sync, hidden-pane
    /// throttling, or an explicit FPS cap).
    pub fn pace_active(&self) -> bool {
        self.sync_active() || self.hidden() || self.pace_us() > 0
    }

    pub fn valid(&self) -> bool {
        self.magic.load(Ordering::SeqCst) == MAGIC && self.version.load(Ordering::SeqCst) == VERSION
    }

    /// The newest frame published, if any.
    pub fn published(&self) -> Option<Published> {
        let (generation, seq, slot) = unpack(self.published.load(Ordering::SeqCst))?;
        Some(Published {
            generation,
            seq,
            slot,
            ready: self.ready[slot].load(Ordering::SeqCst),
        })
    }

    /// Writes a lazily computed hook-side frame-time summary (`~4 Hz`, relaxed ordering).
    pub fn set_perf_summary(&self, avg_us: u32, p99_us: u32, max_us: u32, jitter_us: u32) {
        self.perf_summary.store(
            RingPerfSummary::pack_us(avg_us, p99_us, max_us, jitter_us),
            Ordering::Relaxed,
        );
    }

    /// Reads the latest hook-side frame-time summary, or `None` if not yet populated.
    pub fn perf_summary(&self) -> Option<RingPerfSummary> {
        RingPerfSummary::unpack(self.perf_summary.load(Ordering::Relaxed))
    }

    // --- The hook's side ----------------------------------------------------------------

    /// A slot of `generation` the hook may copy the next frame into: not the newest one
    /// (the compositor may take it any moment), not the one it samples, and one whose
    /// release `released_done` says the compositor's GPU has passed. A release noted in
    /// another generation (other fences) doesn't hold a slot of this one. None: skip this
    /// frame's copy (the compositor still shows the one before).
    pub fn pick(&self, generation: u32, released_done: impl Fn(u64) -> bool) -> Option<usize> {
        self.pick_ready(generation, released_done, |_| true, |_| false)
    }

    /// `pick`, never a slot `taken` names: one the hook's copy into is still under way,
    /// though not published yet (a copy whose slot is published later, by another thread).
    pub fn pick_except(
        &self,
        generation: u32,
        released_done: impl Fn(u64) -> bool,
        taken: impl Fn(usize) -> bool,
    ) -> Option<usize> {
        self.pick_ready(generation, released_done, |_| true, taken)
    }

    /// Read-only check whether a slot of `generation` is currently free without claiming
    /// or invalidating `slot_frame`.
    pub fn has_free_slot(
        &self,
        generation: u32,
        released_done: impl Fn(u64) -> bool,
        content_done: impl Fn(u64) -> bool,
    ) -> bool {
        self.find_free_slot(generation, &released_done, &content_done, &|_| false, 0)
            .is_some()
    }

    /// `pick_except`, also protecting any slot whose GPU copy is still in flight
    /// (`!content_done(ready[s])`) and the newest completed slot of `generation` (so an
    /// unready newer frame cannot cause the hook to overwrite the completed frame waiting
    /// for the compositor). Invalidates `slot_frame[s]` with Dekker re-check against
    /// `reading` so `take_ready` can never race on a reused slot.
    pub fn pick_ready(
        &self,
        generation: u32,
        released_done: impl Fn(u64) -> bool,
        content_done: impl Fn(u64) -> bool,
        taken: impl Fn(usize) -> bool,
    ) -> Option<usize> {
        let mut skip_mask = 0u8;
        loop {
            let s =
                self.find_free_slot(generation, &released_done, &content_done, &taken, skip_mask)?;
            if self.slot_frame[s].load(Ordering::SeqCst) != 0 {
                self.slot_frame[s].store(0, Ordering::SeqCst);
                let r = self.reading.load(Ordering::SeqCst);
                if r != NONE && (r >> 32) as u32 == generation && (r & 0xff) as usize == s {
                    skip_mask |= 1 << s;
                    continue;
                }
            }
            return Some(s);
        }
    }

    fn find_free_slot(
        &self,
        generation: u32,
        released_done: &dyn Fn(u64) -> bool,
        content_done: &dyn Fn(u64) -> bool,
        taken: &dyn Fn(usize) -> bool,
        skip_mask: u8,
    ) -> Option<usize> {
        let newest = unpack(self.published.load(Ordering::SeqCst))
            .filter(|p| p.0 == generation)
            .map(|p| p.2);
        let reading = self.reading.load(Ordering::SeqCst);
        let sampled = (reading != NONE && (reading >> 32) as u32 == generation)
            .then_some((reading & 0xff) as usize);
        let mut in_flight = [false; SLOTS];
        let mut newest_completed: Option<(usize, u32)> = None;
        for s in 0..SLOTS {
            let raw = self.slot_frame[s].load(Ordering::SeqCst);
            let Some((_, seq, _)) = unpack(raw).filter(|p| p.0 == generation && p.2 == s) else {
                continue;
            };
            let rdy = self.ready[s].load(Ordering::SeqCst);
            if rdy > 0 && !content_done(rdy) {
                in_flight[s] = true;
            } else if newest_completed.is_none_or(|(_, bseq)| seq_newer(seq, bseq)) {
                newest_completed = Some((s, seq));
            }
        }
        let protected_completed = newest_completed.map(|(s, _)| s);
        let start = newest.map_or(0, |n| n + 1);
        let free = |s: usize| {
            self.released_gen[s].load(Ordering::SeqCst) != generation
                || released_done(self.released[s].load(Ordering::SeqCst))
        };
        (0..SLOTS).map(|i| (start + i) % SLOTS).find(|&s| {
            (skip_mask & (1 << s)) == 0
                && Some(s) != newest
                && Some(s) != sampled
                && Some(s) != protected_completed
                && !in_flight[s]
                && !taken(s)
                && free(s)
        })
    }

    /// The copy into `slot` of `generation` is submitted: finished when the content fence
    /// reaches `ready` (0: it already is). Returns the frame's sequence number.
    pub fn publish(&self, generation: u32, slot: usize, ready: u64) -> u32 {
        let s = slot % SLOTS;
        let seq = unpack(self.published.load(Ordering::SeqCst)).map_or(0, |p| p.1.wrapping_add(1));
        let packed = pack(generation, seq, s);
        self.ready[s].store(ready, Ordering::SeqCst);
        self.slot_frame[s].store(packed, Ordering::SeqCst);
        self.published.store(packed, Ordering::SeqCst);
        seq & 0xff_ffff
    }

    // --- The compositor's side ----------------------------------------------------------

    /// Takes the newest frame of `generation` for sampling (marks it `reading`), or keeps
    /// sampling the slot it already had when the newest is of another generation. None:
    /// no frame of that generation yet.
    /// The frame `take` would give now, as (slot, seq), without taking it: nothing is
    /// marked as read, so the hook may still publish a newer one over it.
    pub fn peek(&self, generation: u32) -> Option<(usize, u32)> {
        unpack(self.published.load(Ordering::SeqCst))
            .filter(|p| p.0 == generation)
            .map(|(_, seq, slot)| (slot, seq))
    }

    /// Scans all slots of `generation` for the newest ready slot (`is_ready(ready)`) and
    /// the smallest pending content-fence value among slots that are not yet ready.
    fn best_ready_slot(
        &self,
        generation: u32,
        mut is_ready: impl FnMut(u64) -> bool,
    ) -> (Option<ReadySlot>, Option<u64>) {
        let mut best: Option<ReadySlot> = None;
        let mut earliest_pending: Option<u64> = None;
        for s in 0..SLOTS {
            let raw = self.slot_frame[s].load(Ordering::SeqCst);
            let Some((_, seq, slot)) = unpack(raw).filter(|p| p.0 == generation && p.2 == s) else {
                continue;
            };
            let ready = self.ready[s].load(Ordering::SeqCst);
            if self.slot_frame[s].load(Ordering::SeqCst) != raw {
                continue;
            }
            if is_ready(ready) {
                if best.is_none_or(|(_, bseq, _, _)| seq_newer(seq, bseq)) {
                    best = Some((raw, seq, slot, ready));
                }
            } else {
                earliest_pending = Some(earliest_pending.map_or(ready, |e| e.min(ready)));
            }
        }
        (best, earliest_pending)
    }

    /// Inspects all slots of `generation` (returning `(None, None)` once `published` has
    /// moved to another generation): returns `(newest_ready, earliest_pending)` where
    /// `newest_ready` is the newest `(slot, seq)` whose content fence is `<= content_done`,
    /// and `earliest_pending` is the smallest content-fence value `> content_done` still
    /// in flight across the slots (so the compositor can arm `SetEventOnCompletion` for
    /// the next frame that will finish).
    pub fn inspect_slots(
        &self,
        generation: u32,
        content_done: u64,
    ) -> (Option<(usize, u32)>, Option<u64>) {
        if !unpack(self.published.load(Ordering::SeqCst)).is_some_and(|p| p.0 == generation) {
            return (None, None);
        }
        let (best, earliest_pending) =
            self.best_ready_slot(generation, |ready| ready == 0 || ready <= content_done);
        (best.map(|(_, seq, slot, _)| (slot, seq)), earliest_pending)
    }

    pub fn take(&self, generation: u32) -> Option<Published> {
        self.take_ready(generation, |_| true)
    }

    /// Non-owning read of the newest published slot for `generation` (never mutates
    /// `reading`, so secondary preview outputs cannot race with the owning monitor).
    pub fn peek_published(&self, generation: u32) -> Option<Published> {
        self.peek_ready(generation, |_| true)
    }

    /// Like `take_ready`, but strictly read-only: scans all slots of `generation` and
    /// returns the newest slot where `is_ready(ready)` is true without touching `reading`.
    pub fn peek_ready(
        &self,
        generation: u32,
        is_ready: impl FnMut(u64) -> bool,
    ) -> Option<Published> {
        if !unpack(self.published.load(Ordering::SeqCst)).is_some_and(|p| p.0 == generation) {
            return None;
        }
        self.best_ready_slot(generation, is_ready)
            .0
            .map(|(_, seq, slot, ready)| Published {
                generation,
                seq,
                slot,
                ready,
            })
    }

    /// Like `take`, but scans all slots of `generation` and atomically claims the newest
    /// slot for which `is_ready(ready)` returns `true` (so a pipelined in-flight newer
    /// frame never starves an already-completed frame in another slot). If no slot is
    /// ready, `reading` stays pinned on its previous slot and `None` is returned.
    pub fn take_ready(
        &self,
        generation: u32,
        mut is_ready: impl FnMut(u64) -> bool,
    ) -> Option<Published> {
        let mut touched = false;
        loop {
            if !unpack(self.published.load(Ordering::SeqCst)).is_some_and(|p| p.0 == generation) {
                if touched {
                    self.reading.store(NONE, Ordering::SeqCst);
                }
                return None;
            }
            let Some((raw, seq, slot, ready)) = self.best_ready_slot(generation, &mut is_ready).0
            else {
                if touched {
                    self.reading.store(NONE, Ordering::SeqCst);
                }
                return None;
            };
            let want = u64::from(generation) << 32 | slot as u64;
            if self.reading.load(Ordering::SeqCst) == want {
                return Some(Published {
                    generation,
                    seq,
                    slot,
                    ready,
                });
            }
            self.reading.store(want, Ordering::SeqCst);
            touched = true;
            if self.slot_frame[slot].load(Ordering::SeqCst) == raw {
                return Some(Published {
                    generation,
                    seq,
                    slot,
                    ready,
                });
            }
        }
    }

    /// The compositor's GPU is done with `slot` of `generation` once that generation's
    /// release fence reaches `value`. (The slot is still `reading` while both words are
    /// written, so the hook never acts on half of them.)
    pub fn release(&self, generation: u32, slot: usize, value: u64) {
        self.released[slot % SLOTS].store(value, Ordering::SeqCst);
        self.released_gen[slot % SLOTS].store(generation, Ordering::SeqCst);
    }

    /// The compositor samples nothing of this copy any more.
    pub fn stop_reading(&self) {
        self.reading.store(NONE, Ordering::SeqCst);
    }

    /// The compositor showed a frame.
    pub fn presented(&self) {
        self.presents.fetch_add(1, Ordering::SeqCst);
    }

    /// Current cross-process futex wake sequence.
    pub fn pace_seq(&self) -> u32 {
        self.pace_seq.load(Ordering::Acquire)
    }

    /// Increments the cross-process futex wake sequence and returns the new value.
    pub fn bump_pace_seq(&self) -> u32 {
        self.pace_seq
            .fetch_add(1, Ordering::Release)
            .wrapping_add(1)
    }

    /// Pointer to the 32-bit futex word (`pace_seq`) for Linux `SYS_futex` wait/wake.
    pub fn pace_seq_ptr(&self) -> *const u32 {
        self.pace_seq.as_ptr().cast_const()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn block() -> Box<RingHeader> {
        // SAFETY: `RingHeader` contains only atomic integer fields; all-zero bytes are valid.
        let b: Box<RingHeader> = Box::new(unsafe { std::mem::zeroed() });
        b.init();
        b
    }

    #[test]
    fn nothing_until_published() {
        let r = block();
        assert!(r.valid());
        assert_eq!(r.published(), None);
        assert_eq!(r.take(1), None);
        assert_eq!(r.reading.load(Ordering::SeqCst), NONE);
        assert_eq!(r.pick(1, |_| true), Some(0));
        assert!(!r.sync_active());
        assert!(!r.set_flag(FLAG_SYNC_WANTED, true));
        assert!(!r.sync_active(), "needs compositor live too");
        assert!(!r.set_flag(FLAG_COMPOSITOR_LIVE, true));
        assert!(r.sync_active());
        assert!(r.pace_active());
        assert!(r.set_flag(FLAG_COMPOSITOR_LIVE, false));
        assert!(!r.sync_active());
        assert!(!r.pace_active());
        assert!(!r.hidden());
        assert!(!r.set_flag(FLAG_HIDDEN, true));
        assert!(r.hidden() && r.pace_active());
        assert!(r.set_flag(FLAG_HIDDEN, false));
        assert!(!r.pace_active());
        r.set_pace_us(16_667);
        assert_eq!(r.pace_us(), 16_667);
        assert!(r.pace_active());
        r.set_pace_us(0);
        assert!(!r.pace_active());
        assert_eq!(r.sync_divisor(), 1);
        r.set_sync_divisor(2);
        assert_eq!(r.sync_divisor(), 2);
        r.set_sync_divisor(3);
        assert_eq!(r.sync_divisor(), 3);
        r.set_sync_divisor(0);
        assert_eq!(r.sync_divisor(), 1);
    }

    /// The hook never writes the slot published last or the one sampled, and moves on to
    /// the free one.
    #[test]
    fn the_hook_writes_around_the_compositor() {
        let r = block();
        assert_eq!(r.publish(1, 0, 10), 0);
        assert_eq!(r.pick(1, |_| true), Some(1), "not the newest");
        let p = r.take(1).unwrap();
        assert_eq!((p.slot, p.seq, p.ready), (0, 0, 10));
        assert_eq!(r.publish(1, 1, 11), 1);
        // Slot 0 is sampled, slot 1 is newest: slot 2 is the one left.
        assert_eq!(r.pick(1, |_| true), Some(2));
        r.release(1, 0, 5);
        let p = r.take(1).unwrap();
        assert_eq!(p.slot, 1);
        // Slot 0's release isn't done on the compositor's GPU yet: slot 2.
        assert_eq!(r.pick(1, |v| v < 5), Some(2));
        r.publish(1, 2, 12);
        // 1 sampled, 2 newest, 0 still in use on the GPU: skip the frame.
        assert_eq!(r.pick(1, |v| v < 5), None);
        assert_eq!(r.pick(1, |v| v <= 5), Some(0));
    }

    /// A new generation's slots don't collide with the old one's sampling.
    #[test]
    fn generations_stand_apart() {
        let r = block();
        r.publish(1, 2, 0);
        r.take(1).unwrap();
        assert_eq!(r.take(2), None, "no frame of generation 2 yet");
        // Generation 2: the compositor samples slot 2 of generation 1, which is free here.
        assert_eq!(r.pick(2, |_| true), Some(0));
        r.publish(2, 0, 3);
        assert_eq!(r.pick(2, |_| true), Some(1));
        assert_eq!(
            r.take(2).map(|p| (p.generation, p.slot, p.ready)),
            Some((2, 0, 3))
        );
        assert_eq!(r.take(1), None, "the newest is generation 2's");
    }

    /// A resize makes a new set whose release fence starts again at 0: the old set's high
    /// release values don't hold its slots (they did, forever: the pane froze on the old
    /// set's last frame).
    #[test]
    fn a_new_generation_isnt_held_by_the_old_ones_releases() {
        let r = block();
        for (slot, value) in [(0, 598), (1, 599), (2, 600)] {
            r.publish(1, slot, 0);
            r.take(1).unwrap();
            r.release(1, slot, value);
        }
        assert_eq!(
            r.pick(1, |v| v == 0),
            None,
            "generation 1 still waits on its own fence"
        );
        assert_eq!(
            r.pick(2, |v| v == 0),
            Some(0),
            "generation 2 isn't held by generation 1's values"
        );
        r.publish(2, 0, 1);
        r.take(2).unwrap();
        r.release(2, 0, 1);
        r.publish(2, 1, 2);
        r.take(2).unwrap();
        r.release(2, 1, 2);
        // Slot 0 waits on generation 2's fence now (value 1), slot 1 is sampled, slot 2
        // only holds a generation-1 release.
        assert_eq!(r.pick(2, |v| v == 0), Some(2));
        r.publish(2, 2, 3);
        r.take(2).unwrap();
        r.release(2, 2, 3);
        assert_eq!(
            r.pick(2, |v| v == 0),
            None,
            "both other slots wait on generation 2's fence"
        );
        assert_eq!(r.pick(2, |v| v <= 1), Some(0));
    }

    /// A copy published later (by another thread) still holds its slot: the next frame
    /// doesn't pick it again while it's being written.
    #[test]
    fn a_slot_still_being_copied_isnt_picked_again() {
        let r = block();
        assert_eq!(r.pick(1, |_| true), Some(0));
        assert_eq!(
            r.pick(1, |_| true),
            Some(0),
            "plain pick doesn't know the copy is under way"
        );
        assert_eq!(r.pick_except(1, |_| true, |s| s == 0), Some(1));
        assert_eq!(r.pick_except(1, |_| true, |s| s <= 1), Some(2));
        r.publish(1, 0, 0);
        assert_eq!(
            r.pick_except(1, |_| true, |s| s == 1),
            Some(2),
            "not the newest, not the one in flight"
        );
        assert_eq!(
            r.pick_except(1, |_| true, |s| s >= 1),
            None,
            "every slot busy: the frame isn't copied"
        );
    }

    #[test]
    fn pixel_files_are_whole_pages_per_slot() {
        assert_eq!(slot_bytes(1920 * 4, 1080), Some(1920 * 4 * 1080));
        assert_eq!(slot_bytes(64 * 4, 3), Some(4096));
        assert_eq!(pixels_size(64 * 4, 17), Some(3 * 8192));
        assert_eq!(slot_bytes(0, 1080), None, "an empty frame");
        assert_eq!(slot_bytes(64, 0), None);
        if usize::BITS == 32 {
            assert_eq!(slot_bytes(u32::MAX, 2), None, "too big to address");
        } else {
            assert_eq!(pixels_size(u32::MAX, u32::MAX), None, "too big to address");
        }
        assert_eq!(bytes_per_pixel(87), Some(4));
        assert_eq!(bytes_per_pixel(10), Some(8));
        assert_eq!(bytes_per_pixel(90), None, "pixels are typed");
    }

    #[test]
    fn sequences_wrap_in_24_bits() {
        let r = block();
        r.published.store(pack(7, 0xff_ffff, 1), Ordering::SeqCst);
        assert_eq!(r.publish(7, 2, 0), 0);
        assert_eq!(unpack(pack(u32::MAX, 5, 2)), Some((u32::MAX, 5, 2)));
        assert_eq!(unpack(pack(0, 5, 2)), None, "generation 0 is nothing");
        assert_eq!(unpack(pack(1, 5, 3)), None, "slot out of the ring");
    }

    /// Both sides racing on real threads: while the compositor holds a slot it took, the
    /// hook never writes into it (each write bumps that slot's counter, which the
    /// compositor checks stayed put until it lets the slot go).
    #[test]
    fn racing_sides_never_share_a_slot() {
        use std::sync::Arc;
        use std::sync::atomic::AtomicBool;
        let r: Arc<Box<RingHeader>> = Arc::new(block());
        let writes: Arc<[AtomicU64; SLOTS]> = Arc::new(Default::default());
        let stop = Arc::new(AtomicBool::new(false));
        let (r2, w2, s2) = (r.clone(), writes.clone(), stop.clone());
        let compositor = std::thread::spawn(move || {
            let mut frames = 0u32;
            while !s2.load(Ordering::SeqCst) {
                let Some(p) = r2.take(1) else { continue };
                let before = w2[p.slot].load(Ordering::SeqCst);
                for _ in 0..50 {
                    std::hint::spin_loop();
                }
                assert_eq!(
                    w2[p.slot].load(Ordering::SeqCst),
                    before,
                    "slot {} written while sampled",
                    p.slot
                );
                frames += 1;
            }
            frames
        });
        let mut written = 0u32;
        for _ in 0..if cfg!(miri) { 64 } else { 200_000 } {
            if let Some(s) = r.pick(1, |_| true) {
                writes[s].fetch_add(1, Ordering::SeqCst);
                r.publish(1, s, 0);
                written += 1;
            }
        }
        stop.store(true, Ordering::SeqCst);
        assert!(compositor.join().unwrap() > 0);
        assert!(written > 0);
    }

    #[test]
    fn take_ready_keeps_previous_reading_slot_pinned_when_unready() {
        let r = block();
        r.publish(1, 0, 1);
        let first = r
            .take_ready(1, |ready| ready <= 1)
            .expect("ready frame taken");
        assert_eq!(first.slot, 0);
        assert_eq!(r.reading.load(Ordering::SeqCst), 1 << 32);

        r.publish(1, 1, 2);
        let still = r
            .take_ready(1, |ready| ready <= 1)
            .expect("keeps already-ready slot 0");
        assert_eq!(still.slot, 0);
        assert_eq!(
            r.reading.load(Ordering::SeqCst),
            1 << 32,
            "unready frame must not unpin slot 0"
        );
        assert_ne!(
            r.pick(1, |_| true),
            Some(0),
            "hook must not overwrite still-pinned slot 0"
        );

        let second = r
            .take_ready(1, |ready| ready <= 2)
            .expect("now-ready frame taken");
        assert_eq!(second.slot, 1);
        assert_eq!(r.reading.load(Ordering::SeqCst), (1 << 32) | 1);
    }

    #[test]
    fn pipelined_in_flight_frame_does_not_starve_completed_slot() {
        let r = block();
        // Frame 1 in slot 0 completes and is taken by the compositor.
        assert_eq!(r.pick_ready(1, |_| true, |v| v == 0, |_| false), Some(0));
        r.publish(1, 0, 1);
        let f1 = r.take_ready(1, |v| v <= 1).expect("frame 1");
        assert_eq!((f1.slot, f1.seq), (0, 0));

        // Frame 2 in slot 1 and Frame 3 in slot 2 are both pipelined in flight (done == 1).
        assert_eq!(r.pick_ready(1, |_| true, |v| v <= 1, |_| false), Some(1));
        r.publish(1, 1, 2);
        assert_eq!(r.pick_ready(1, |_| true, |v| v <= 1, |_| false), Some(2));
        r.publish(1, 2, 3);
        // All 3 slots are busy (slot 0 displayed, slots 1 & 2 in flight).
        assert_eq!(r.pick_ready(1, |_| true, |v| v <= 1, |_| false), None);
        assert_eq!(
            r.inspect_slots(1, 1),
            (Some((0, 0)), Some(2)),
            "earliest pending is 2, not 3"
        );

        // Frame 2 finishes while Frame 3 is STILL in flight (done == 2):
        // hook protects slot 1 until compositor takes it, and compositor takes slot 1!
        assert_eq!(r.pick_ready(1, |_| true, |v| v <= 2, |_| false), None);
        assert_eq!(r.inspect_slots(1, 2), (Some((1, 1)), Some(3)));
        let f2 = r
            .take_ready(1, |v| v <= 2)
            .expect("frame 2 taken despite frame 3 in flight");
        assert_eq!((f2.slot, f2.seq, f2.ready), (1, 1, 2));
        assert_eq!(r.reading.load(Ordering::SeqCst), (1 << 32) | 1);

        // Old slot 0 is now free for Frame 4!
        assert_eq!(r.pick_ready(1, |_| true, |v| v <= 2, |_| false), Some(0));

        // Frame 3 finishes (done == 3) -> compositor takes slot 2.
        assert_eq!(r.inspect_slots(1, 3), (Some((2, 2)), None));
        let f3 = r.take_ready(1, |v| v <= 3).expect("frame 3 taken");
        assert_eq!((f3.slot, f3.seq, f3.ready), (2, 2, 3));
    }

    #[test]
    fn peek_and_peek_ready_do_not_mutate_reading() {
        let r = block();
        r.publish(1, 0, 1);
        let owner = r.take_ready(1, |v| v <= 1).expect("owner took slot 0");
        assert_eq!((owner.slot, owner.seq), (0, 0));
        let pinned = r.reading.load(Ordering::SeqCst);
        assert_eq!(pinned, 1 << 32);

        // Newer frame published in slot 1 (ready = 2).
        r.publish(1, 1, 2);
        let p_ready = r.peek_ready(1, |v| v <= 1).expect("peek_ready sees slot 0");
        assert_eq!((p_ready.slot, p_ready.seq), (0, 0));
        assert_eq!(
            r.reading.load(Ordering::SeqCst),
            pinned,
            "peek_ready must not mutate reading"
        );

        let p_latest = r
            .peek_published(1)
            .expect("peek_published sees newest slot 1");
        assert_eq!((p_latest.slot, p_latest.seq), (1, 1));
        assert_eq!(
            r.reading.load(Ordering::SeqCst),
            pinned,
            "peek_published must not mutate reading"
        );
    }

    #[test]
    fn perf_summary_packs_and_unpacks_with_zero_default() {
        let r = block();
        assert_eq!(r.perf_summary(), None);
        r.set_perf_summary(16_667, 22_400, 31_800, 1_250);
        let s = r.perf_summary().expect("summary populated");
        assert!((s.avg_ms - 16.7).abs() < 0.15, "{s:?}");
        assert!((s.p99_ms - 22.4).abs() < 0.15, "{s:?}");
        assert!((s.max_ms - 31.8).abs() < 0.15, "{s:?}");
        assert!((s.jitter_ms - 1.3).abs() < 0.15, "{s:?}");
    }

    #[test]
    fn dmabuf_active_flag_round_trips() {
        let r = block();
        assert!(!r.dmabuf_active());
        assert!(!r.set_flag(FLAG_DMABUF_ACTIVE, true));
        assert!(r.dmabuf_active());
        assert!(
            !r.pace_active(),
            "DMA-BUF capture flag does not enable pacing"
        );
        assert!(r.set_flag(FLAG_DMABUF_ACTIVE, true));
        assert!(r.set_flag(FLAG_DMABUF_ACTIVE, false));
        assert!(!r.dmabuf_active());
    }

    #[test]
    fn take_ready_does_not_repin_previous_slot_after_unpinning_on_race() {
        let r = block();
        r.publish(1, 0, 1);
        let f0 = r.take_ready(1, |v| v <= 1).expect("slot 0 taken");
        assert_eq!(f0.slot, 0);
        r.publish(1, 1, 2);

        // Simulate a concurrent resize (generation 2) happening right as `take_ready`
        // switches `reading` from slot 0 to slot 1: `take_ready` must clear `reading`
        // to `NONE` rather than re-pinning the unpinned previous slot.
        let mut fired = false;
        let got = r.take_ready(1, |v| {
            if v == 2 && !fired {
                fired = true;
                // Invalidate slot 1 and advance to generation 2 before the Dekker re-check.
                r.slot_frame[1].store(0, Ordering::SeqCst);
                r.publish(2, 0, 1);
            }
            v <= 2
        });
        assert_eq!(got, None);
        assert_eq!(r.reading.load(Ordering::SeqCst), NONE);
    }
}
