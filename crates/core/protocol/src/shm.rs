//! The overlay's frame block: the launcher draws the overlay into it, and the hook's
//! present hooks (hook/src/present) draw it inside the game's own frames.
//!
//! Layout (little-endian): a 256-byte `FrameHeader`, then premultiplied BGRA pixels,
//! `w * h` of them, rows `w` pixels apart.
//!
//! | offset | field |
//! |---|---|
//! | 0 | magic `LBOV` |
//! | 4 | sequence: odd while being written, even when complete |
//! | 8 | visible (0 or 1) |
//! | 12 | x, 16 y (where the frame's top-left goes, in the game's client pixels) |
//! | 20 | w, 24 h |
//! | 28 | capacity in pixels |
//! | 32 | how many opaque rectangles follow (at most 8) |
//! | 36 | the rectangles: x, y, w, h each (the panel, notifications), for APIs that can only copy, not blend (Vulkan) |
//! | 164 | flags (`FLAG_*`) |
//! | 168 | reserved, zero |
//!
//! Each word is read and written atomically. The writer makes the sequence odd, writes
//! the pixels and the words, then makes it even again; a reader that saw the same even
//! sequence before and after its copy has a whole frame.

use std::sync::atomic::{AtomicU32, Ordering, fence};

/// Byte size of [`FrameHeader`].
pub const HEADER_SIZE: usize = 256;
/// Maximum number of opaque rectangles stored in [`FrameHeader`].
pub const MAX_RECTS: usize = 8;
/// Magic word identifying an overlay frame block (`b"LBOV"`).
pub const MAGIC: u32 = u32::from_le_bytes(*b"LBOV");
/// The least a block holds (a 1920x1200 frame); a bigger frame gets a bigger block.
pub const MIN_CAPACITY: usize = 1920 * 1200;
/// The most: 8K (7680x4320).
pub const MAX_CAPACITY: usize = 7680 * 4320;
/// Reserved for frames going the other way (a game's frame for a compositor).
pub const FLAG_COMPOSITOR_OUT: u32 = 1 << 0;

/// The block's first 256 bytes, as both sides see them.
#[repr(C)]
pub struct FrameHeader {
    /// Magic word ([`MAGIC`]).
    pub magic: AtomicU32,
    /// Sequence lock counter (odd while writing, even when stable).
    pub seq: AtomicU32,
    /// Non-zero when the overlay is visible.
    pub visible: AtomicU32,
    /// An `i32`, as its bits.
    pub x: AtomicU32,
    /// Top offset in client pixels (an `i32`, as its bits).
    pub y: AtomicU32,
    /// Frame width in pixels.
    pub w: AtomicU32,
    /// Frame height in pixels.
    pub h: AtomicU32,
    /// Allocated pixel capacity of the block.
    pub capacity: AtomicU32,
    /// Number of valid entries in `rects` (at most [`MAX_RECTS`]).
    pub rect_count: AtomicU32,
    /// Opaque rectangles (`x, y, w, h`) for copy-only render paths.
    pub rects: [[AtomicU32; 4]; MAX_RECTS],
    /// Frame flag bits (`FLAG_*`).
    pub flags: AtomicU32,
    /// Reserved words, zero-initialized.
    pub reserved: [AtomicU32; 22],
}

const _: () = assert!(std::mem::size_of::<FrameHeader>() == HEADER_SIZE);
const _: () = assert!(std::mem::align_of::<FrameHeader>() == 4);
const _: () = assert!(std::mem::offset_of!(FrameHeader, rects) == 36);
const _: () = assert!(std::mem::offset_of!(FrameHeader, flags) == 164);

/// A block's size in bytes for frames of up to `capacity` pixels (None if that
/// overflows).
pub fn block_size(capacity: usize) -> Option<usize> {
    capacity.checked_mul(4)?.checked_add(HEADER_SIZE)
}

/// A frame's size in pixels clamped to what a block may hold.
pub fn clamp_capacity(pixels: usize) -> usize {
    pixels.clamp(MIN_CAPACITY, MAX_CAPACITY)
}

/// Whether a `w` by `h` frame fits a block mapped at `mapped` bytes: the reader's
/// check, whatever the header says.
pub fn fits(w: u32, h: u32, mapped: usize) -> bool {
    let room = mapped.saturating_sub(HEADER_SIZE) as u64 / 4;
    w != 0 && h != 0 && u64::from(w) * u64::from(h) <= room
}

/// The header's words at one moment (one `FrameHeader::read`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct FrameInfo {
    /// Snapshot sequence number.
    pub seq: u32,
    /// Whether the overlay is visible.
    pub visible: bool,
    /// Left offset in client pixels.
    pub x: i32,
    /// Top offset in client pixels.
    pub y: i32,
    /// Frame width in pixels.
    pub w: u32,
    /// Frame height in pixels.
    pub h: u32,
    /// Allocated pixel capacity of the block.
    pub capacity: u32,
    /// Number of valid opaque rectangles in `rects`.
    pub rect_count: u32,
    /// Opaque rectangles (`x, y, w, h`).
    pub rects: [[u32; 4]; MAX_RECTS],
    /// Frame flag bits (`FLAG_*`).
    pub flags: u32,
}

impl FrameInfo {
    /// Whether the writer was halfway through a frame (the sequence is odd).
    pub fn writing(&self) -> bool {
        self.seq & 1 == 1
    }

    /// The opaque rectangles, at most `MAX_RECTS`.
    pub fn opaque(&self) -> &[[u32; 4]] {
        self.rects
            .get(..(self.rect_count as usize).min(MAX_RECTS))
            .unwrap_or(&self.rects)
    }
}

/// What the writer publishes with a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct FrameWrite<'a> {
    /// Whether the overlay is visible.
    pub visible: bool,
    /// Left offset in client pixels.
    pub x: i32,
    /// Top offset in client pixels.
    pub y: i32,
    /// Frame width in pixels.
    pub w: u32,
    /// Frame height in pixels.
    pub h: u32,
    /// Opaque rectangles (x, y, w, h): only the first `MAX_RECTS` are kept.
    pub rects: &'a [[u32; 4]],
    /// Frame flag bits (`FLAG_*`).
    pub flags: u32,
}

/// Borrows `T` at `offset` bytes from `base` inside a mapped region of `len` bytes.
///
/// # Safety
/// Same requirements as `FrameHeader::from_raw`.
pub(crate) unsafe fn map_at<'a, T>(base: *const u8, len: usize, offset: usize) -> Option<&'a T> {
    let end = offset.checked_add(std::mem::size_of::<T>())?;
    if base.is_null() || len < end {
        return None;
    }
    // SAFETY: `offset <= end <= len` and `base` is valid for `len` bytes.
    let ptr = unsafe { base.add(offset) };
    if ptr.align_offset(std::mem::align_of::<T>()) != 0 {
        return None;
    }
    // SAFETY: caller guarantees `base..base+len` is mapped for `'a` with atomic-only access.
    Some(unsafe { &*(ptr as *const T) })
}

/// Lightweight single-writer / lock-free-reader sequence lock over an `AtomicU32`
/// (odd while being written, even when stable).
pub(crate) struct SeqLock<'a>(pub &'a AtomicU32);

impl SeqLock<'_> {
    pub(crate) fn begin_write(&self) -> u32 {
        let odd = self.0.load(Ordering::Acquire).wrapping_add(1) | 1;
        self.0.store(odd, Ordering::Release);
        fence(Ordering::Release);
        odd
    }

    pub(crate) fn end_write(&self, odd: u32) {
        fence(Ordering::Release);
        let even = odd.wrapping_add(1);
        // Never wrap to 0, which `read_once(true, ..)` and `read_retry` treat as "never written".
        self.0
            .store(if even == 0 { 2 } else { even }, Ordering::Release);
    }

    pub(crate) fn write(&self, f: impl FnOnce()) {
        struct Guard<'a, 'b> {
            lock: &'b SeqLock<'a>,
            odd: u32,
        }
        impl Drop for Guard<'_, '_> {
            fn drop(&mut self) {
                self.lock.end_write(self.odd);
            }
        }
        let _guard = Guard {
            lock: self,
            odd: self.begin_write(),
        };
        f();
    }

    #[cfg(test)]
    pub(crate) fn unchanged(&self, seq: u32) -> bool {
        fence(Ordering::Acquire);
        seq & 1 == 0 && self.0.load(Ordering::Acquire) == seq
    }

    /// Reads once, returning `Some` if `seq` was even (and non-zero when `require_nonzero`)
    /// and unchanged across `f`.
    pub(crate) fn read_once<T>(
        &self,
        require_nonzero: bool,
        f: impl FnOnce(u32) -> T,
    ) -> Option<T> {
        let seq = self.0.load(Ordering::Acquire);
        if (require_nonzero && seq == 0) || seq & 1 != 0 {
            return None;
        }
        let out = f(seq);
        fence(Ordering::Acquire);
        (self.0.load(Ordering::Acquire) == seq).then_some(out)
    }

    /// Spins up to `attempts` times while a writer is active or tears a read.
    pub(crate) fn read_retry<T>(
        &self,
        attempts: usize,
        mut f: impl FnMut(u32) -> Option<T>,
    ) -> Option<T> {
        for _ in 0..attempts {
            let seq = self.0.load(Ordering::Acquire);
            if seq == 0 {
                return None;
            }
            if seq & 1 != 0 {
                std::hint::spin_loop();
                continue;
            }
            let out = f(seq);
            fence(Ordering::Acquire);
            if self.0.load(Ordering::Acquire) == seq {
                return out;
            }
        }
        None
    }
}

impl FrameHeader {
    /// A zeroed header, for a block that isn't shared memory (tests, one process).
    pub fn new() -> FrameHeader {
        // SAFETY: every field is an AtomicU32, for which all-zero bytes are valid.
        unsafe { std::mem::zeroed() }
    }

    /// The header at the start of a mapped block.
    ///
    /// # Safety
    /// `base` must point to at least `len` bytes that stay mapped, readable and (for a
    /// writer) writable for `'a`, and that other processes touch only through atomic
    /// word accesses (this layout). None when `len` is too short or `base` misaligned.
    pub unsafe fn from_raw<'a>(base: *const u8, len: usize) -> Option<&'a FrameHeader> {
        // SAFETY: Caller upholds `map_at`'s validity, lifetime, and atomic-only access invariants.
        unsafe { map_at(base, len, 0) }
    }

    /// The writer's start on a new block: its magic and capacity.
    pub fn init(&self, capacity: u32) {
        self.capacity.store(capacity, Ordering::Release);
        self.magic.store(MAGIC, Ordering::Release);
    }

    /// Returns `true` if the block header contains [`MAGIC`].
    pub fn valid_magic(&self) -> bool {
        self.magic.load(Ordering::Acquire) == MAGIC
    }

    /// Whether the overlay shows: the one load a present makes while it doesn't.
    pub fn is_visible(&self) -> bool {
        self.visible.load(Ordering::Acquire) != 0
    }

    /// Marks a frame as being written; returns the sequence to give `end_write`.
    pub fn begin_write(&self) -> u32 {
        let seq = self.seq.load(Ordering::Acquire);
        self.seq.store(seq.wrapping_add(1) | 1, Ordering::Release);
        fence(Ordering::Release);
        seq
    }

    /// Marks the frame begun at `seq` as complete, skipping `0` on wrap so readers
    /// treating `seq == 0` as "never written" never discard a live frame.
    pub fn end_write(&self, seq: u32) {
        let odd = seq.wrapping_add(1) | 1;
        let next = odd.wrapping_add(1);
        self.seq
            .store(if next == 0 { 2 } else { next }, Ordering::Release);
    }

    /// Writes the header's words for a frame. Call between `begin_write` and
    /// `end_write`, after the pixels.
    pub fn set_frame(&self, f: &FrameWrite<'_>) {
        self.x.store(f.x as u32, Ordering::Release);
        self.y.store(f.y as u32, Ordering::Release);
        self.w.store(f.w, Ordering::Release);
        self.h.store(f.h, Ordering::Release);
        let n = f.rects.len().min(MAX_RECTS);
        self.rect_count.store(n as u32, Ordering::Release);
        for (slot, r) in self.rects.iter().zip(f.rects.iter().take(n)) {
            for (word, v) in slot.iter().zip(r) {
                word.store(*v, Ordering::Release);
            }
        }
        self.flags.store(f.flags, Ordering::Release);
        self.visible.store(u32::from(f.visible), Ordering::Release);
    }

    /// Publishes a frame whose pixels `pixels` writes (it runs while the sequence is
    /// odd, so no reader takes a half-written frame). Always restores an even sequence
    /// number even if `pixels` unwinds.
    pub fn publish(&self, f: &FrameWrite<'_>, pixels: impl FnOnce()) {
        struct Guard<'a> {
            header: &'a FrameHeader,
            seq: u32,
        }
        impl Drop for Guard<'_> {
            fn drop(&mut self) {
                self.header.end_write(self.seq);
            }
        }
        let _guard = Guard {
            header: self,
            seq: self.begin_write(),
        };
        pixels();
        self.set_frame(f);
    }

    /// Hides the frame (nothing to write when it's hidden already).
    pub fn hide(&self) {
        if self.is_visible() {
            let seq = self.begin_write();
            self.visible.store(0, Ordering::Release);
            self.end_write(seq);
        }
    }

    /// Fast path for hook present threads: reads only `seq`, `w`, and `h` (3 atomic loads
    /// instead of 41 including all 32 dirty-rect words).
    pub fn read_dims(&self) -> (u32, u32, u32) {
        (
            self.seq.load(Ordering::Acquire),
            self.w.load(Ordering::Acquire),
            self.h.load(Ordering::Acquire),
        )
    }

    /// The header's words now (`writing` says whether they're mid-change).
    pub fn read(&self) -> FrameInfo {
        let seq = self.seq.load(Ordering::Acquire);
        let mut rects = [[0u32; 4]; MAX_RECTS];
        for (out, slot) in rects.iter_mut().zip(&self.rects) {
            for (v, word) in out.iter_mut().zip(slot) {
                *v = word.load(Ordering::Acquire);
            }
        }
        FrameInfo {
            seq,
            visible: self.visible.load(Ordering::Acquire) != 0,
            x: self.x.load(Ordering::Acquire) as i32,
            y: self.y.load(Ordering::Acquire) as i32,
            w: self.w.load(Ordering::Acquire),
            h: self.h.load(Ordering::Acquire),
            capacity: self.capacity.load(Ordering::Acquire),
            rect_count: self.rect_count.load(Ordering::Acquire),
            rects,
            flags: self.flags.load(Ordering::Acquire),
        }
    }

    /// Whether nothing was written since `info` was read: a copy taken in between is
    /// whole.
    pub fn unchanged_since(&self, info: &FrameInfo) -> bool {
        fence(Ordering::Acquire);
        !info.writing() && self.seq.load(Ordering::Acquire) == info.seq
    }

    /// Reads a complete frame: `copy` takes its header and copies the pixels out; the
    /// result counts only if the writer didn't touch the block meanwhile. None while
    /// it's being written, or when it was rewritten during the copy (keep the last).
    pub fn read_stable<R>(&self, copy: impl FnOnce(&FrameInfo) -> R) -> Option<R> {
        let info = self.read();
        if info.writing() {
            return None;
        }
        let out = copy(&info);
        self.unchanged_since(&info).then_some(out)
    }
}

impl Default for FrameHeader {
    fn default() -> FrameHeader {
        FrameHeader::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_layout_is_the_one_both_sides_used() {
        assert_eq!(std::mem::size_of::<FrameHeader>(), 256);
        let h = FrameHeader::new();
        let base = &h as *const FrameHeader as usize;
        let at = |p: &AtomicU32| p as *const AtomicU32 as usize - base;
        assert_eq!(
            [
                at(&h.magic),
                at(&h.seq),
                at(&h.visible),
                at(&h.x),
                at(&h.y),
                at(&h.w),
                at(&h.h),
                at(&h.capacity),
                at(&h.rect_count)
            ],
            [0, 4, 8, 12, 16, 20, 24, 28, 32]
        );
        assert_eq!(at(&h.rects[1][2]), 36 + 16 + 8);
        assert_eq!(at(&h.flags), 164);
        assert_eq!(MAGIC.to_le_bytes(), *b"LBOV");
        assert_eq!(block_size(MIN_CAPACITY), Some(256 + 1920 * 1200 * 4));
        assert_eq!(block_size(usize::MAX), None);
        assert_eq!(clamp_capacity(10), MIN_CAPACITY);
        assert_eq!(clamp_capacity(usize::MAX), MAX_CAPACITY);
        assert!(fits(1920, 1200, block_size(MIN_CAPACITY).unwrap()));
        assert!(!fits(1920, 1201, block_size(MIN_CAPACITY).unwrap()));
        assert!(!fits(0, 10, 1 << 20));
        assert!(!fits(u32::MAX, u32::MAX, usize::MAX));
        assert!(!fits(1, 1, 10), "a block shorter than its header");
    }

    /// The words as the launcher wrote them: magic and capacity, then a frame between
    /// an odd and an even sequence; hiding is one step.
    #[test]
    fn frames_publish_and_hide() {
        let h = FrameHeader::new();
        assert!(!h.valid_magic());
        h.init(MIN_CAPACITY as u32);
        assert!(h.valid_magic());
        let rects: Vec<[u32; 4]> = (0..10).map(|i| [i, i + 1, i + 2, i + 3]).collect();
        let mut seen_odd = false;
        h.publish(
            &FrameWrite {
                visible: true,
                x: -5,
                y: 7,
                w: 640,
                h: 480,
                rects: &rects,
                flags: FLAG_COMPOSITOR_OUT,
            },
            || {
                seen_odd = h.read().writing();
            },
        );
        assert!(seen_odd, "odd while the pixels are written");
        let f = h.read();
        assert_eq!(
            (f.seq, f.visible, f.x, f.y, f.w, f.h, f.capacity, f.flags),
            (
                2,
                true,
                -5,
                7,
                640,
                480,
                MIN_CAPACITY as u32,
                FLAG_COMPOSITOR_OUT
            )
        );
        assert_eq!(f.opaque().len(), MAX_RECTS, "the rest are dropped");
        assert_eq!(f.opaque()[7], [7, 8, 9, 10]);
        h.hide();
        let f = h.read();
        assert_eq!((f.seq, f.visible), (4, false));
        h.hide();
        assert_eq!(h.read().seq, 4, "nothing to hide");
    }

    #[test]
    fn a_frame_rewritten_during_its_copy_is_not_taken() {
        let h = FrameHeader::new();
        h.init(1);
        let frame = FrameWrite {
            visible: true,
            w: 1,
            h: 1,
            ..Default::default()
        };
        h.publish(&frame, || {});
        assert_eq!(h.read_stable(|f| f.w), Some(1));
        // The writer starts another frame during the copy.
        assert_eq!(h.read_stable(|_| h.publish(&frame, || {})), None);
        // Or is halfway through when the reader looks.
        let seq = h.begin_write();
        assert_eq!(h.read_stable(|_| ()), None);
        h.end_write(seq);
        assert_eq!(h.read_stable(|f| f.seq), Some(seq + 2));
        // The sequence wraps without ever reading as complete mid-write.
        h.seq.store(u32::MAX - 1, Ordering::Relaxed);
        let seq = h.begin_write();
        assert!(h.read().writing());
        h.end_write(seq);
        assert!(!h.read().writing());
    }

    #[test]
    fn a_header_over_raw_memory() {
        let words: Vec<AtomicU32> = (0..64 + 4).map(|_| AtomicU32::new(0)).collect();
        let base = words.as_ptr() as *const u8;
        // SAFETY: the vector lives through the test, and only atomics touch it.
        let h = unsafe { FrameHeader::from_raw(base, words.len() * 4) }.unwrap();
        h.init(4);
        assert_eq!(words[0].load(Ordering::Acquire), MAGIC);
        assert_eq!(words[7].load(Ordering::Acquire), 4, "capacity at 28");
        assert!(
            // SAFETY: `from_raw` checks `len < BLOCK_SIZE` before dereferencing.
            unsafe { FrameHeader::from_raw(base, 255) }.is_none(),
            "too short"
        );
        assert!(
            // SAFETY: `from_raw` checks pointer alignment before dereferencing.
            unsafe { FrameHeader::from_raw(base.wrapping_add(1), 512) }.is_none(),
            "misaligned"
        );
        // SAFETY: `from_raw` rejects null pointers before dereferencing.
        assert!(unsafe { FrameHeader::from_raw(std::ptr::null(), 512) }.is_none());
        // A writer and a reader on two threads: the reader only ever takes whole frames.
        let shared = std::sync::Arc::new(FrameHeader::new());
        shared.init(2);
        let pixels = std::sync::Arc::new([AtomicU32::new(0), AtomicU32::new(0)]);
        let (w, p) = (shared.clone(), pixels.clone());
        let writes: u32 = if cfg!(miri) { 64 } else { 20_000 };
        let writer = std::thread::spawn(move || {
            for i in 1..=writes {
                w.publish(
                    &FrameWrite {
                        visible: true,
                        w: i,
                        h: 1,
                        ..Default::default()
                    },
                    || {
                        p[0].store(i, Ordering::Relaxed);
                        p[1].store(i, Ordering::Relaxed);
                    },
                );
            }
        });
        let read = || {
            shared.read_stable(|f| {
                (
                    pixels[0].load(Ordering::Relaxed),
                    pixels[1].load(Ordering::Relaxed),
                    f.w,
                )
            })
        };
        while !writer.is_finished() {
            if let Some((a, b, w)) = read() {
                assert_eq!((a, b), (w, w), "a frame from one write");
            }
        }
        writer.join().unwrap();
        assert_eq!(read(), Some((writes, writes, writes)));
    }

    #[test]
    fn seqlock_wrap_skips_zero_sentinel() {
        let seq = AtomicU32::new(u32::MAX - 1);
        let lock = SeqLock(&seq);
        lock.write(|| {});
        let after = seq.load(Ordering::Acquire);
        assert_ne!(after, 0, "wrapped seqlock must not collide with zero");
        assert_eq!(after & 1, 0, "wrapped seqlock must remain even");
        assert_eq!(lock.read_once(true, |s| s), Some(after));
        assert_eq!(lock.read_retry(2, Some), Some(after));
    }

    #[test]
    fn frame_header_end_write_wrap_skips_zero_sentinel() {
        let header = FrameHeader::new();
        header.seq.store(u32::MAX - 1, Ordering::Release);
        let seq = header.begin_write();
        assert_eq!(header.seq.load(Ordering::Acquire), u32::MAX);
        header.end_write(seq);
        assert_eq!(header.seq.load(Ordering::Acquire), 2);
    }

    #[test]
    fn seqlock_write_and_frame_publish_restore_even_seq_on_panic() {
        let seq = AtomicU32::new(0);
        let lock = SeqLock(&seq);
        let r1 = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            lock.write(|| panic!("shm seqlock boom"));
        }));
        assert!(r1.is_err());
        assert_eq!(seq.load(Ordering::Acquire) & 1, 0);
        assert!(lock.read_once(true, |s| s).is_some());

        let header = FrameHeader::new();
        let r2 = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            header.publish(
                &FrameWrite {
                    visible: true,
                    w: 128,
                    h: 64,
                    ..Default::default()
                },
                || panic!("pixel writer boom"),
            );
        }));
        assert!(r2.is_err());
        let info = header.read();
        assert!(!info.writing());
        assert!(!info.visible);
        assert_eq!(header.read_stable(|f| f.w), Some(0));
    }
}
