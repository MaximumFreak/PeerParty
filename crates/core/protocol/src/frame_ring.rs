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
//! | 48 | `_pad_hook0`: padding completing cache line 0 |
//! | 64 | slot_frame: four packed `(generation << 32 \| sequence << 8 \| slot)` entries, one per slot |
//! | 96 | perf_summary: packed hook-side frame-time telemetry summary (0.1 ms resolution) |
//! | 104 | `_pad_hook1`: padding completing cache line 1 |
//! | 128 | reading: `generation << 32 \| slot` the compositor samples (`NONE`: none) |
//! | 136 | released: four release-fence values, one per slot |
//! | 168 | presents: how many frames the compositor has shown |
//! | 176 | pace_seq: monotonic cross-process futex wake sequence |
//! | 180 | `_pad_comp0_u32` + `_pad_comp0`: padding completing cache line 2 |
//! | 192 | released_gen: four generations, the one each `released` value is of (0: none) |
//! | 208 | flags: compositor frame-pacing and capture bits (`FLAG_SYNC_WANTED`, `FLAG_COMPOSITOR_LIVE`, `FLAG_HIDDEN`, `FLAG_DMABUF_ACTIVE`) |
//! | 212 | pace_us: minimum frame interval in microseconds (`0`: uncapped / VBlank only) |
//! | 216 | sync_divisor: compositor VSync interval (`0` or `1`: full refresh, `2`: 1/2, `3`: 1/3) |
//! | 220 | `_pad`: alignment padding |
//! | 224 | reserved: four words, zero-initialized |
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

#[cfg(loom)]
use loom::sync::atomic::{AtomicU32, AtomicU64, Ordering};
#[cfg(not(loom))]
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// Number of shared texture slots in the frame ring.
pub const SLOTS: usize = 3;
/// Byte size of [`RingHeader`].
pub const BLOCK_SIZE: usize = 256;
/// Magic word identifying a frame-ring header (`b"PPFR"`).
pub const MAGIC: u32 = u32::from_le_bytes(*b"PPFR");
/// Frame-ring wire layout version.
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
    /// Magic word ([`MAGIC`]).
    pub magic: AtomicU32,
    /// Layout version ([`VERSION`]).
    pub version: AtomicU32,
    /// Latest published frame `(generation << 32 | sequence << 8 | slot)`.
    pub published: AtomicU64,
    /// Per-slot content-fence target values (`0` when ready on publish).
    pub ready: [AtomicU64; 4],
    /// Padding separating cache-line 0 fields.
    pub _pad_hook0: [AtomicU64; 2],
    // --- Cache line 1 (64..128): hook slot frame metadata ---
    /// Per-slot packed `(generation << 32 | sequence << 8 | slot)` entries.
    pub slot_frame: [AtomicU64; 4],
    /// Packed hook-side frame-time telemetry summary (updated at ~4 Hz on cache line 1):
    /// bits 0..16 = avg (0.1 ms), bits 16..32 = p99 (0.1 ms, for 1% low FPS),
    /// bits 32..48 = max spike (0.1 ms), bits 48..64 = pacing jitter stddev (0.1 ms).
    /// Zero when not yet populated (e.g. older hook or before first frame window).
    pub perf_summary: AtomicU64,
    /// Padding separating cache-line 1 fields.
    pub _pad_hook1: [AtomicU64; 3],
    // --- Cache line 2 (128..192): compositor hot writes ---
    /// Slot currently sampled by the compositor (`generation << 32 | slot`, or [`NONE`]).
    pub reading: AtomicU64,
    /// Per-slot compositor release-fence values.
    pub released: [AtomicU64; 4],
    /// Total frames presented by the compositor.
    pub presents: AtomicU64,
    /// Monotonic cross-process futex wake sequence incremented on Linux whenever the
    /// compositor presents a frame or changes pacing/visibility/live state.
    pub pace_seq: AtomicU32,
    /// Alignment padding for `pace_seq`.
    pub _pad_comp0_u32: AtomicU32,
    /// Padding completing cache line 2.
    pub _pad_comp0: AtomicU64,
    // --- Cache line 3 (192..256): compositor generations & pacing flags ---
    /// Generation corresponding to each entry in `released` (`0` for none).
    pub released_gen: [AtomicU32; 4],
    /// Compositor pacing and capture flag bits (`FLAG_*`).
    pub flags: AtomicU32,
    /// Minimum target frame interval in microseconds (`0`: uncapped).
    pub pace_us: AtomicU32,
    /// Compositor VSync divisor (`0` or `1`: full refresh, `2`: 1/2, `3`: 1/3).
    pub sync_divisor: AtomicU32,
    /// Alignment padding.
    pub _pad: AtomicU32,
    /// Reserved words, zero-initialized.
    pub reserved: [AtomicU64; 4],
}

#[cfg(not(loom))]
const _: () = {
    assert!(std::mem::size_of::<RingHeader>() == BLOCK_SIZE);
    assert!(std::mem::offset_of!(RingHeader, published) == 8);
    assert!(std::mem::offset_of!(RingHeader, ready) == 16);
    assert!(std::mem::offset_of!(RingHeader, slot_frame) == 64);
    assert!(std::mem::offset_of!(RingHeader, reading) == 128);
    assert!(std::mem::offset_of!(RingHeader, released) == 136);
    assert!(std::mem::offset_of!(RingHeader, presents) == 168);
    assert!(std::mem::offset_of!(RingHeader, pace_seq) == 176);
    assert!(std::mem::offset_of!(RingHeader, released_gen) == 192);
    assert!(std::mem::offset_of!(RingHeader, flags) == 208);
    assert!(std::mem::offset_of!(RingHeader, pace_us) == 212);
    assert!(std::mem::offset_of!(RingHeader, sync_divisor) == 216);
};

/// A frame the hook published: which generation and slot, its sequence number (24 bits,
/// wrapping), and the content-fence value it is finished at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Published {
    /// Texture generation identifier.
    pub generation: u32,
    /// 24-bit wrapping frame sequence number.
    pub seq: u32,
    /// Ring slot index (`0..SLOTS`).
    pub slot: usize,
    /// Content-fence value at which the frame is complete (`0` if immediate).
    pub ready: u64,
}

/// Compact hook-side frame-time distribution snapshot (0.1 ms resolution) written lazily
/// into `RingHeader::perf_summary` at ~4 Hz with zero per-frame host/game contention.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RingPerfSummary {
    /// Average frame time in milliseconds.
    pub avg_ms: f32,
    /// 99th-percentile frame time in milliseconds.
    pub p99_ms: f32,
    /// Maximum frame-time spike in milliseconds.
    pub max_ms: f32,
    /// Frame-pacing jitter standard deviation in milliseconds.
    pub jitter_ms: f32,
}

impl RingPerfSummary {
    /// Packs microsecond telemetry metrics into a single 0.1 ms-resolution `u64`.
    pub fn pack_us(avg_us: u32, p99_us: u32, max_us: u32, jitter_us: u32) -> u64 {
        let to_tenth_ms =
            |us: u32| -> u64 { u64::from(((us.saturating_add(50)) / 100).min(0xffff)) };
        let avg = to_tenth_ms(avg_us).max(1);
        let p99 = to_tenth_ms(p99_us).max(avg);
        let max = to_tenth_ms(max_us).max(p99);
        let jit = to_tenth_ms(jitter_us);
        avg | (p99 << 16) | (max << 32) | (jit << 48)
    }

    /// Unpacks a `RingHeader::perf_summary` word, returning `None` if zero.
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
        for slot in &self.ready {
            slot.store(0, Ordering::SeqCst);
        }
        for slot in &self.released {
            slot.store(0, Ordering::SeqCst);
        }
        for slot in &self.released_gen {
            slot.store(0, Ordering::SeqCst);
        }
        for slot in &self.slot_frame {
            slot.store(0, Ordering::SeqCst);
        }
        for slot in &self.reserved {
            slot.store(0, Ordering::SeqCst);
        }
        for p in &self._pad_hook0 {
            p.store(0, Ordering::SeqCst);
        }
        for p in &self._pad_hook1 {
            p.store(0, Ordering::SeqCst);
        }
        self._pad_comp0_u32.store(0, Ordering::SeqCst);
        self._pad_comp0.store(0, Ordering::SeqCst);
        self._pad.store(0, Ordering::SeqCst);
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

    /// Whether `magic` and `version` match [`MAGIC`] and [`VERSION`].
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
            ready: self.ready.get(slot)?.load(Ordering::SeqCst),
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
            let sf = self.slot_frame.get(s)?;
            let prev = sf.load(Ordering::SeqCst);
            if prev != 0 {
                sf.store(0, Ordering::SeqCst);
                let r = self.reading.load(Ordering::SeqCst);
                if r != NONE && (r >> 32) as u32 == generation && (r & 0xff) as usize == s {
                    let _ = sf.compare_exchange(0, prev, Ordering::SeqCst, Ordering::SeqCst);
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
        for (s, ((sf, rdy_atom), flight)) in self
            .slot_frame
            .iter()
            .zip(&self.ready)
            .zip(&mut in_flight)
            .enumerate()
        {
            let raw = sf.load(Ordering::SeqCst);
            let Some((_, seq, _)) = unpack(raw).filter(|p| p.0 == generation && p.2 == s) else {
                continue;
            };
            let rdy = rdy_atom.load(Ordering::SeqCst);
            if rdy > 0 && !content_done(rdy) {
                *flight = true;
            } else if newest_completed.is_none_or(|(_, bseq)| seq_newer(seq, bseq)) {
                newest_completed = Some((s, seq));
            }
        }
        let protected_completed = newest_completed.map(|(s, _)| s);
        let start = newest.map_or(0, |n| n + 1);
        let free = |s: usize| {
            self.released_gen
                .get(s)
                .is_none_or(|rg| rg.load(Ordering::SeqCst) != generation)
                || self
                    .released
                    .get(s)
                    .is_some_and(|r| released_done(r.load(Ordering::SeqCst)))
        };
        (0..SLOTS).map(|i| (start + i) % SLOTS).find(|&s| {
            (skip_mask & (1 << s)) == 0
                && Some(s) != newest
                && Some(s) != sampled
                && Some(s) != protected_completed
                && !in_flight.get(s).copied().unwrap_or(false)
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
        if let Some(rdy) = self.ready.get(s) {
            rdy.store(ready, Ordering::SeqCst);
        }
        if let Some(sf) = self.slot_frame.get(s) {
            sf.store(packed, Ordering::SeqCst);
        }
        self.published.store(packed, Ordering::SeqCst);
        seq & 0xff_ffff
    }

    // --- The compositor's side ----------------------------------------------------------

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
        for (s, (sf, rdy_atom)) in self.slot_frame.iter().zip(&self.ready).enumerate() {
            let raw = sf.load(Ordering::SeqCst);
            let Some((_, seq, slot)) = unpack(raw).filter(|p| p.0 == generation && p.2 == s) else {
                continue;
            };
            let ready = rdy_atom.load(Ordering::SeqCst);
            if sf.load(Ordering::SeqCst) != raw {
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

    /// Atomically claims the newest published slot of `generation` for sampling.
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
            if self
                .slot_frame
                .get(slot)
                .map(|sf| sf.load(Ordering::SeqCst))
                == Some(raw)
            {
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
        let s = slot % SLOTS;
        if let Some(r) = self.released.get(s) {
            r.store(value, Ordering::SeqCst);
        }
        if let Some(rg) = self.released_gen.get(s) {
            rg.store(generation, Ordering::SeqCst);
        }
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

    /// Constructs a fresh initialized [`RingHeader`] backed by `loom` atomics.
    #[cfg(loom)]
    pub fn new_for_loom() -> Self {
        Self {
            magic: AtomicU32::new(MAGIC),
            version: AtomicU32::new(VERSION),
            published: AtomicU64::new(0),
            ready: std::array::from_fn(|_| AtomicU64::new(0)),
            _pad_hook0: std::array::from_fn(|_| AtomicU64::new(0)),
            slot_frame: std::array::from_fn(|_| AtomicU64::new(0)),
            perf_summary: AtomicU64::new(0),
            _pad_hook1: std::array::from_fn(|_| AtomicU64::new(0)),
            reading: AtomicU64::new(NONE),
            released: std::array::from_fn(|_| AtomicU64::new(0)),
            presents: AtomicU64::new(0),
            pace_seq: AtomicU32::new(0),
            _pad_comp0_u32: AtomicU32::new(0),
            _pad_comp0: AtomicU64::new(0),
            released_gen: std::array::from_fn(|_| AtomicU32::new(0)),
            flags: AtomicU32::new(0),
            pace_us: AtomicU32::new(0),
            sync_divisor: AtomicU32::new(1),
            _pad: AtomicU32::new(0),
            reserved: std::array::from_fn(|_| AtomicU64::new(0)),
        }
    }

    /// Pointer to the 32-bit futex word (`pace_seq`) for Linux `SYS_futex` wait/wake.
    #[cfg(not(loom))]
    pub fn pace_seq_ptr(&self) -> *const u32 {
        self.pace_seq.as_ptr().cast_const()
    }
}

#[cfg(test)]
mod init_tests {
    use super::*;

    #[test]
    fn init_zeroes_padding_and_reserved_on_dirty_memory() {
        let raw = [0xffu8; BLOCK_SIZE];
        // SAFETY: `raw` is `BLOCK_SIZE` bytes; align through a `Box<RingHeader>`.
        let mut header: Box<RingHeader> = Box::new(unsafe { std::mem::zeroed() });
        // SAFETY: `RingHeader` is composed solely of atomics and `BLOCK_SIZE` bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(
                raw.as_ptr(),
                (&mut *header as *mut RingHeader).cast::<u8>(),
                BLOCK_SIZE,
            );
        }
        header.init();
        assert!(
            header
                ._pad_hook0
                .iter()
                .all(|w| w.load(Ordering::SeqCst) == 0)
        );
        assert!(
            header
                ._pad_hook1
                .iter()
                .all(|w| w.load(Ordering::SeqCst) == 0)
        );
        assert_eq!(header._pad_comp0_u32.load(Ordering::SeqCst), 0);
        assert_eq!(header._pad_comp0.load(Ordering::SeqCst), 0);
        assert_eq!(header._pad.load(Ordering::SeqCst), 0);
        assert!(
            header
                .reserved
                .iter()
                .all(|w| w.load(Ordering::SeqCst) == 0)
        );
    }
}

#[cfg(test)]
mod tests;
