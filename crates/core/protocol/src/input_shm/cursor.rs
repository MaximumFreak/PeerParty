use std::sync::atomic::{AtomicU32, Ordering};

use crate::shm::{SeqLock, map_at};

use super::{
    CURSOR_BITMAP_MAX_DIM, CURSOR_BITMAP_OFFSET, CURSOR_BITMAP_PIXELS, CURSOR_BITMAP_SLOT_SIZE,
    CURSOR_BMP_VALID, CURSOR_CHANNEL_OFFSET, CURSOR_CHANNEL_SIZE, CURSOR_CLIPPED,
    CURSOR_COALESCING, CURSOR_HAS_CLIP_RECT, CURSOR_HAS_SHAPE, CURSOR_HIDDEN_SHAPE,
    CURSOR_HIDDEN_SHOW, CURSOR_RECENTERING, FastMouseBlock, INPUT_SHM_SIZE, get, put,
};

/// Read-only view over a copy's input shared-memory cursor channels.
pub trait CursorInputView: Send + Sync {
    /// Returns the lock-free fast mouse block, if present.
    fn fast_mouse(&self) -> Option<&FastMouseBlock>;
    /// Returns the bidirectional cursor and coalesced-move channel, if present.
    fn cursor_channel(&self) -> Option<&CursorChannel>;
    /// Returns the shared BGRA cursor bitmap slot, if present.
    fn cursor_bitmap(&self) -> Option<&CursorBitmapSlot>;
}

/// Hook -> Host cursor state published lock-free in `CursorChannel` (sub-millisecond,
/// bypassing the JSON pipe and host tick).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct CursorFeedback {
    /// Monotonic version (seqlock-even); changes on every shape/hide/clip update.
    pub seq: u32,
    /// Current `HCURSOR` handle (0 if hidden via `SetCursor(NULL)` or unset).
    pub handle: u64,
    /// `CURSOR_*` flags.
    pub flags: u32,
    /// Normalized `[left, top, right, bottom]` in `0.0..=1.0` of game client rect (`f32::to_bits`).
    pub clip_bits: [u32; 4],
}

impl CursorFeedback {
    /// Returns the normalized clip rect if [`CURSOR_HAS_CLIP_RECT`] is set.
    pub fn clip_norm(&self) -> Option<[f32; 4]> {
        (self.flags & CURSOR_HAS_CLIP_RECT != 0).then(|| self.clip_bits.map(f32::from_bits))
    }

    /// Returns `true` if [`CURSOR_HAS_SHAPE`] is set.
    pub fn has_shape(&self) -> bool {
        self.flags & CURSOR_HAS_SHAPE != 0
    }

    /// Returns `true` if [`CURSOR_HIDDEN_SHOW`] is set.
    pub fn hidden_show(&self) -> bool {
        self.flags & CURSOR_HIDDEN_SHOW != 0
    }

    /// Returns `true` if [`CURSOR_HIDDEN_SHAPE`] is set.
    pub fn hidden_shape(&self) -> bool {
        self.flags & CURSOR_HIDDEN_SHAPE != 0
    }

    /// Returns `true` if [`CURSOR_CLIPPED`] is set.
    pub fn clipped(&self) -> bool {
        self.flags & CURSOR_CLIPPED != 0
    }

    /// Returns `true` if [`CURSOR_RECENTERING`] is set.
    pub fn recentering(&self) -> bool {
        self.flags & CURSOR_RECENTERING != 0
    }

    /// Returns `true` if [`CURSOR_COALESCING`] is set.
    pub fn coalescing(&self) -> bool {
        self.flags & CURSOR_COALESCING != 0
    }
}

/// Bidirectional lock-free cursor & coalesced-move channel sitting at offset 256 of the
/// 32 KiB `InputBlock` mapping (past the 256-byte `INPUT_BLOCK_SIZE` header). Split across
/// two 64-byte cache lines so host writes and hook writes never false-share.
#[repr(C)]
pub struct CursorChannel {
    // --- Cache line 0 (offset 256..320): Host writes, Hook reads ---
    /// Sequence number incremented by the host on each coalesced move.
    pub move_seq: AtomicU32,
    /// `WPARAM` associated with the coalesced `WM_MOUSEMOVE`.
    pub move_wparam: AtomicU32,
    /// Client X coordinate of the latest move (`i32` bits).
    pub move_client_x: AtomicU32,
    /// Client Y coordinate of the latest move (`i32` bits).
    pub move_client_y: AtomicU32,
    /// Cache-line padding after host-written fields.
    pub _host_pad: [AtomicU32; 12],
    // --- Cache line 1 (offset 320..384): Hook writes, Host reads ---
    /// Last `move_seq` acknowledged by the hook.
    pub move_acked: AtomicU32,
    /// Odd while hook is writing `cursor_*` fields, even when stable (seqlock).
    pub cursor_seq: AtomicU32,
    /// Low 32 bits of the current `HCURSOR` handle.
    pub cursor_handle_lo: AtomicU32,
    /// High 32 bits of the current `HCURSOR` handle.
    pub cursor_handle_hi: AtomicU32,
    /// `CURSOR_*` flags.
    pub cursor_flags: AtomicU32,
    /// Normalized clip rect `[left, top, right, bottom]` (`f32::to_bits`).
    pub clip_bits: [AtomicU32; 4],
    /// Monotonic generation bumped when `SetCursor` sets a new shape (even if handle
    /// value was reused after `DestroyCursor`).
    pub shape_gen: AtomicU32,
    /// Separate atomic bit set once `focus_proc` starts acknowledging coalesced moves
    /// (written without touching `cursor_seq`).
    pub coalescing: AtomicU32,
    /// Monotonic sequence bumped whenever the hook captures virtual-pad rumble (`XInputSetState`).
    pub rumble_seq: AtomicU32,
    /// Packed `(left_u16 << 16) | right_u16` motor strengths for the copy's virtual pad.
    pub rumble_motors: AtomicU32,
    /// Cache-line padding after hook-written fields.
    pub _hook_pad: [AtomicU32; 3],
}

const _: () = assert!(std::mem::size_of::<CursorChannel>() == CURSOR_CHANNEL_SIZE);
const _: () = assert!(std::mem::offset_of!(CursorChannel, move_acked) == 64);

impl CursorChannel {
    /// A zeroed channel (tests).
    pub fn new() -> CursorChannel {
        // SAFETY: `CursorChannel` is `#[repr(C)]` containing only `AtomicU32` fields, for which
        // all-zero bytes are a valid initialized bit pattern.
        unsafe { std::mem::zeroed() }
    }

    /// Borrows the channel from the base of a 32 KiB `InputBlock` mapping.
    ///
    /// # Safety
    /// Same requirements as `InputHeader::from_raw`.
    pub unsafe fn from_mapping<'a>(base: *const u8, len: usize) -> Option<&'a CursorChannel> {
        // SAFETY: Caller upholds `map_at`'s validity, lifetime, and atomic-only access invariants.
        unsafe { map_at(base, len, CURSOR_CHANNEL_OFFSET) }
    }

    /// Hook: publishes virtual-pad vibration motor strengths (`XInputSetState` on a virtual pad)
    /// lock-free so the host can forward haptics to a remote Companion controller. Deduplicates
    /// identical consecutive `(left, right)` values so games polling `(0, 0)` every frame do not
    /// spam idle packets.
    pub fn record_virtual_rumble(&self, left: u16, right: u16) {
        let packed = (u32::from(left) << 16) | u32::from(right);
        if self.rumble_motors.swap(packed, Ordering::Relaxed) != packed {
            self.rumble_seq.fetch_add(1, Ordering::Release);
        }
    }

    /// Host: polls for a newer virtual-pad rumble update since `last_seq`.
    pub fn read_virtual_rumble(&self, last_seq: &mut u32) -> Option<(u16, u16)> {
        let seq = self.rumble_seq.load(Ordering::Acquire);
        if seq == *last_seq {
            return None;
        }
        *last_seq = seq;
        let packed = self.rumble_motors.load(Ordering::Relaxed);
        Some(((packed >> 16) as u16, (packed & 0xFFFF) as u16))
    }

    /// Host: records the latest `WM_MOUSEMOVE` and bumps `move_seq`, returning the new
    /// sequence number. Uses `SeqCst` so the paired `move_acked` check cannot miss an ack.
    pub fn record_move(&self, wparam: u32, cx: i32, cy: i32) -> u32 {
        self.move_wparam.store(wparam, Ordering::Relaxed);
        self.move_client_x.store(cx as u32, Ordering::Relaxed);
        self.move_client_y.store(cy as u32, Ordering::Relaxed);
        self.move_seq.fetch_add(1, Ordering::SeqCst).wrapping_add(1)
    }

    /// Host: whether `posted_seq` has been acknowledged by the hook (wrapping comparison).
    pub fn is_move_acked(&self, posted_seq: u32) -> bool {
        let acked = self.move_acked.load(Ordering::SeqCst);
        acked.wrapping_sub(posted_seq) < 0x8000_0000
    }

    /// Host: whether the hook's `focus_proc` is actively acknowledging coalesced moves.
    pub fn coalescing_active(&self) -> bool {
        self.coalescing.load(Ordering::Acquire) != 0
    }

    /// Hook: acknowledges the latest host `move_seq` before reading live cursor coordinates.
    pub fn ack_latest_move(&self) -> u32 {
        if self.coalescing.load(Ordering::Relaxed) == 0 {
            self.coalescing.store(1, Ordering::Release);
        }
        let seq = self.move_seq.load(Ordering::SeqCst);
        self.move_acked.store(seq, Ordering::SeqCst);
        seq
    }

    /// Hook: latest fallback client coordinates written by the host.
    pub fn latest_move_xy(&self) -> (i32, i32) {
        (
            self.move_client_x.load(Ordering::Relaxed) as i32,
            self.move_client_y.load(Ordering::Relaxed) as i32,
        )
    }

    /// Hook: publishes cursor state (`handle`, `flags`, `clip_bits`, `shape_gen`) via
    /// seqlock on `cursor_seq`. Single writer (serialized by the hook's cursor mutex).
    pub fn publish_feedback(&self, fb: &CursorFeedback, shape_gen: u32) {
        SeqLock(&self.cursor_seq).write(|| {
            put(&self.cursor_handle_lo, fb.handle as u32);
            put(&self.cursor_handle_hi, (fb.handle >> 32) as u32);
            put(&self.cursor_flags, fb.flags);
            for (dst, src) in self.clip_bits.iter().zip(fb.clip_bits) {
                put(dst, src);
            }
            put(&self.shape_gen, shape_gen);
        });
    }

    /// Host: reads a tear-free cursor feedback snapshot and its shape generation, or
    /// `None` if never published (`seq == 0`) or torn mid-write.
    pub fn read_feedback(&self) -> Option<(CursorFeedback, u32)> {
        SeqLock(&self.cursor_seq).read_retry(8, |seq| {
            let handle = u64::from(get(&self.cursor_handle_lo))
                | (u64::from(get(&self.cursor_handle_hi)) << 32);
            let mut flags = get(&self.cursor_flags);
            if self.coalescing.load(Ordering::Relaxed) != 0 {
                flags |= CURSOR_COALESCING;
            }
            let clip_bits = [
                get(&self.clip_bits[0]),
                get(&self.clip_bits[1]),
                get(&self.clip_bits[2]),
                get(&self.clip_bits[3]),
            ];
            let shape_gen = get(&self.shape_gen);
            Some((
                CursorFeedback {
                    seq,
                    handle,
                    flags,
                    clip_bits,
                },
                shape_gen,
            ))
        })
    }
}

impl Default for CursorChannel {
    fn default() -> CursorChannel {
        CursorChannel::new()
    }
}

/// Metadata for a captured RGBA/BGRA game cursor bitmap in `CursorBitmapSlot`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct CursorBitmapMeta {
    /// Monotonic shape generation matching [`CursorChannel::shape_gen`].
    pub shape_gen: u32,
    /// Bitmap width in pixels (`1..=CURSOR_BITMAP_MAX_DIM`).
    pub width: u32,
    /// Bitmap height in pixels (`1..=CURSOR_BITMAP_MAX_DIM`).
    pub height: u32,
    /// Cursor hotspot X coordinate in pixels.
    pub hotspot_x: i32,
    /// Cursor hotspot Y coordinate in pixels.
    pub hotspot_y: i32,
    /// `CURSOR_BMP_*` flag bits.
    pub flags: u32,
}

impl CursorBitmapMeta {
    /// Returns `true` if `CURSOR_BMP_VALID` is set and dimensions are in bounds.
    pub fn valid(&self) -> bool {
        self.flags & CURSOR_BMP_VALID != 0
            && self.width > 0
            && self.width <= CURSOR_BITMAP_MAX_DIM as u32
            && self.height > 0
            && self.height <= CURSOR_BITMAP_MAX_DIM as u32
    }
}

/// In-process captured BGRA8 cursor bitmap written by the hook on `SetCursor` shape
/// changes and read lock-free by the GPU compositor (automatic fallback when cross-process
/// `CopyIcon` fails, and primary source for multi-mouse GPU virtual cursors).
///
/// Sits at `CURSOR_BITMAP_OFFSET` (1024) inside the 32 KiB input mapping.
#[repr(C)]
pub struct CursorBitmapSlot {
    /// Odd while the hook is writing pixels, even when stable (seqlock).
    pub bmp_seq: AtomicU32,
    /// Monotonic shape generation matching [`CursorChannel::shape_gen`].
    pub shape_gen: AtomicU32,
    /// Bitmap width in pixels.
    pub width: AtomicU32,
    /// Bitmap height in pixels.
    pub height: AtomicU32,
    /// Cursor hotspot X coordinate (`i32` bits).
    pub hotspot_x: AtomicU32,
    /// Cursor hotspot Y coordinate (`i32` bits).
    pub hotspot_y: AtomicU32,
    /// `CURSOR_BMP_*` flag bits.
    pub flags: AtomicU32,
    /// Header padding to 64 bytes.
    pub _pad: [AtomicU32; 9],
    /// Up to `64 * 64` straight-alpha BGRA8 pixels (`B, G, R, A` in little-endian bytes).
    pub pixels: [AtomicU32; CURSOR_BITMAP_PIXELS],
}

const _: () = assert!(std::mem::size_of::<CursorBitmapSlot>() == CURSOR_BITMAP_SLOT_SIZE);
const _: () = assert!(std::mem::offset_of!(CursorBitmapSlot, pixels) == 64);
const _: () = assert!(CURSOR_BITMAP_OFFSET + CURSOR_BITMAP_SLOT_SIZE <= INPUT_SHM_SIZE);

impl CursorBitmapSlot {
    /// Borrows the bitmap slot from the base of a 32 KiB `InputBlock` mapping.
    ///
    /// # Safety
    /// Same requirements as `InputHeader::from_raw`.
    pub unsafe fn from_mapping<'a>(base: *const u8, len: usize) -> Option<&'a CursorBitmapSlot> {
        // SAFETY: Caller upholds `map_at`'s validity, lifetime, and atomic-only access invariants.
        unsafe { map_at(base, len, CURSOR_BITMAP_OFFSET) }
    }

    /// Fast lock-free check of the last published `shape_gen` (0 when none/cleared).
    pub fn current_shape_gen(&self) -> u32 {
        self.shape_gen.load(Ordering::Acquire)
    }

    /// Hook: publishes a `width x height` BGRA8 cursor bitmap (clamped to 64x64) via
    /// seqlock. Single writer (serialized by the hook's cursor state).
    pub fn publish(
        &self,
        shape_gen: u32,
        width: u32,
        height: u32,
        hotspot_x: i32,
        hotspot_y: i32,
        bgra: &[u8],
    ) {
        let count = (width as usize).saturating_mul(height as usize);
        if width == 0
            || height == 0
            || width as usize > CURSOR_BITMAP_MAX_DIM
            || height as usize > CURSOR_BITMAP_MAX_DIM
            || bgra.len() < count * 4
        {
            self.clear(shape_gen);
            return;
        }
        SeqLock(&self.bmp_seq).write(|| {
            put(&self.width, width);
            put(&self.height, height);
            put(&self.hotspot_x, hotspot_x as u32);
            put(&self.hotspot_y, hotspot_y as u32);
            put(&self.flags, CURSOR_BMP_VALID);
            for (dst, chunk) in self.pixels.iter().take(count).zip(bgra.as_chunks::<4>().0) {
                let word = u32::from_le_bytes(*chunk);
                dst.store(word, Ordering::Relaxed);
            }
            put(&self.shape_gen, shape_gen);
        });
    }

    /// Hook: marks the bitmap slot empty (e.g., `SetCursor(NULL)`).
    pub fn clear(&self, shape_gen: u32) {
        SeqLock(&self.bmp_seq).write(|| {
            put(&self.width, 0);
            put(&self.height, 0);
            put(&self.hotspot_x, 0);
            put(&self.hotspot_y, 0);
            put(&self.flags, 0);
            put(&self.shape_gen, shape_gen);
        });
    }

    /// Host: reads a tear-free cursor bitmap into `out` (BGRA8 bytes, `width * height * 4`).
    /// Returns `None` if never published, cleared/invalid, or mid-write.
    pub fn read_into(&self, out: &mut Vec<u8>) -> Option<CursorBitmapMeta> {
        let res = SeqLock(&self.bmp_seq).read_retry(8, |_| {
            let meta = CursorBitmapMeta {
                shape_gen: get(&self.shape_gen),
                width: get(&self.width),
                height: get(&self.height),
                hotspot_x: get(&self.hotspot_x) as i32,
                hotspot_y: get(&self.hotspot_y) as i32,
                flags: get(&self.flags),
            };
            if !meta.valid() {
                out.clear();
                return None;
            }
            let count = (meta.width as usize) * (meta.height as usize);
            out.clear();
            out.reserve(count * 4);
            for src in self.pixels.iter().take(count) {
                out.extend_from_slice(&src.load(Ordering::Relaxed).to_le_bytes());
            }
            Some(meta)
        });
        if res.is_none() {
            out.clear();
        }
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn virtual_rumble_deduplicates_unchanged_motor_values() {
        let ch = CursorChannel::new();
        let mut seq = 0u32;
        assert_eq!(ch.read_virtual_rumble(&mut seq), None);
        // Repeated idle (0, 0) writes do not advance rumble_seq.
        ch.record_virtual_rumble(0, 0);
        assert_eq!(ch.read_virtual_rumble(&mut seq), None);
        // Non-zero update publishes once; duplicate identical write is skipped.
        ch.record_virtual_rumble(30_000, 12_000);
        assert_eq!(ch.read_virtual_rumble(&mut seq), Some((30_000, 12_000)));
        ch.record_virtual_rumble(30_000, 12_000);
        assert_eq!(ch.read_virtual_rumble(&mut seq), None);
        // Return to (0, 0) publishes once.
        ch.record_virtual_rumble(0, 0);
        assert_eq!(ch.read_virtual_rumble(&mut seq), Some((0, 0)));
        ch.record_virtual_rumble(0, 0);
        assert_eq!(ch.read_virtual_rumble(&mut seq), None);
    }
}
