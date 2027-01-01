use std::sync::atomic::{AtomicI32, AtomicU32, AtomicU64, Ordering, fence};

use crate::shm::{SeqLock, map_at};

use super::{
    CURSOR_BITMAP_OFFSET, FAST_KB_OFFSET, FAST_KB_SIZE, FAST_MOUSE_OFFSET, FAST_MOUSE_SIZE,
    KB_FLAG_ACTIVE, KEY_WORDS, MAX_PADS_PER_INSTANCE, MOUSE_FLAG_ACTIVE, MOUSE_FLAG_VIRTUAL_CURSOR,
    MULTI_PADS_OFFSET, MULTI_PADS_SIZE, PadWords, VirtualKeyboard, VirtualMouse, VirtualPad, get,
    put,
};

/// Maximum lock-free retries when a concurrent writer bumps `generation` mid-read.
const READ_RETRIES: usize = 4;

/// Advances a fast-path generation counter while skipping `0` (the "never written" sentinel)
/// without ever publishing `0` to concurrent lock-free readers.
fn bump_generation(counter: &AtomicU32) {
    let mut cur = counter.load(Ordering::Relaxed);
    loop {
        let next = cur.wrapping_add(1).max(1);
        match counter.compare_exchange_weak(cur, next, Ordering::Release, Ordering::Relaxed) {
            Ok(_) => return,
            Err(observed) => cur = observed,
        }
    }
}

/// Marks the start of a multi-field fast-path update in `_pad[0]` (`write_begin`).
/// Paired with [`end_write`] in `_pad[1]` (`write_end`), readers detect any overlapping
/// writer even when two writers run concurrently or a reader starts mid-write.
fn begin_write(pad: &[AtomicU32]) {
    if let [write_begin, _, ..] = pad {
        write_begin.fetch_add(1, Ordering::SeqCst);
    }
}

/// Marks the completion of a multi-field fast-path update in `_pad[1]` (`write_end`).
fn end_write(pad: &[AtomicU32]) {
    if let [_, write_end, ..] = pad {
        write_end.fetch_add(1, Ordering::SeqCst);
    }
}

/// Reads a snapshot of `(write_begin, write_end)` when quiescent (`begin == end`).
fn read_quiescent_bracket(pad: &[AtomicU32]) -> Option<(u32, u32)> {
    let [write_begin, write_end, ..] = pad else {
        return None;
    };
    let e0 = write_end.load(Ordering::SeqCst);
    let b0 = write_begin.load(Ordering::SeqCst);
    if b0 == e0 { Some((b0, e0)) } else { None }
}

/// Returns `true` if no writer started or finished since `bracket` was captured.
fn bracket_unchanged(pad: &[AtomicU32], bracket: (u32, u32)) -> bool {
    let [write_begin, write_end, ..] = pad else {
        return false;
    };
    let b1 = write_begin.load(Ordering::SeqCst);
    let e1 = write_end.load(Ordering::SeqCst);
    b1 == bracket.0 && e1 == bracket.1
}

/// Cache-line-isolated, 100% lock-free mouse state at offset 384 (64 bytes).
/// Written directly by the dedicated Raw Input thread and read by the hook & GPU
/// compositor with zero seqlock spin/retries even at 8000 Hz.
#[repr(C)]
pub struct FastMouseBlock {
    /// Packed `(cursor_x as u32) | ((cursor_y as u32) << 32)` — single 64-bit atomic load/store.
    pub cursor_packed: AtomicU64,
    /// Cumulative relative X delta (wrapping).
    pub delta_x: AtomicI32,
    /// Cumulative relative Y delta (wrapping).
    pub delta_y: AtomicI32,
    /// Cumulative wheel delta (wrapping).
    pub wheel_delta: AtomicI32,
    /// `MOUSE_*` button bitmask.
    pub buttons: AtomicU32,
    /// `MOUSE_FLAG_*` bits.
    pub flags: AtomicU32,
    /// Low 32 bits of the pinned mouse device key.
    pub device_key_lo: AtomicU32,
    /// High 32 bits of the pinned mouse device key.
    pub device_key_hi: AtomicU32,
    /// Monotonic generation bumped on every write (`0` means legacy header-only writer).
    pub generation: AtomicU32,
    /// Sequence-bracket counters (`_pad[0]` = `write_begin`, `_pad[1]` = `write_end`,
    /// updated with `SeqCst`) and cache-line padding (`_pad[2..6]`) to 64 bytes.
    pub _pad: [AtomicU32; 6],
}

const _: () = assert!(std::mem::size_of::<FastMouseBlock>() == FAST_MOUSE_SIZE);
const _: () = assert!(FAST_MOUSE_OFFSET + FAST_MOUSE_SIZE <= FAST_KB_OFFSET);

impl FastMouseBlock {
    /// Borrows `FastMouseBlock` from the base of a 32 KiB `InputBlock` mapping.
    ///
    /// # Safety
    /// Same requirements as `InputHeader::from_raw`.
    pub unsafe fn from_mapping<'a>(base: *const u8, len: usize) -> Option<&'a FastMouseBlock> {
        // SAFETY: Caller upholds `map_at`'s validity, lifetime, and atomic-only access invariants.
        unsafe { map_at(base, len, FAST_MOUSE_OFFSET) }
    }

    /// Packs signed `(x, y)` coordinates into a single `u64`.
    pub fn pack_xy(x: i32, y: i32) -> u64 {
        u64::from(x as u32) | (u64::from(y as u32) << 32)
    }

    /// Unpacks a `u64` created by [`Self::pack_xy`] into `(x, y)`.
    pub fn unpack_xy(packed: u64) -> (i32, i32) {
        (packed as u32 as i32, (packed >> 32) as u32 as i32)
    }

    /// Reads the current cursor position `(x, y)`.
    pub fn cursor_xy(&self) -> (i32, i32) {
        Self::unpack_xy(self.cursor_packed.load(Ordering::Acquire))
    }

    /// Returns the monotonic write generation (`0` if never written).
    pub fn generation(&self) -> u32 {
        self.generation.load(Ordering::Acquire)
    }

    /// Returns `true` when both `MOUSE_FLAG_ACTIVE` and `MOUSE_FLAG_VIRTUAL_CURSOR` are set.
    pub fn is_virtual_cursor(&self) -> bool {
        let f = self.flags.load(Ordering::Acquire);
        f & (MOUSE_FLAG_ACTIVE | MOUSE_FLAG_VIRTUAL_CURSOR)
            == (MOUSE_FLAG_ACTIVE | MOUSE_FLAG_VIRTUAL_CURSOR)
    }

    /// Publishes a full `VirtualMouse` lock-free.
    pub fn write(&self, m: &VirtualMouse) {
        begin_write(&self._pad);
        self.cursor_packed
            .store(Self::pack_xy(m.cursor_x, m.cursor_y), Ordering::Release);
        self.delta_x.store(m.delta_x, Ordering::Release);
        self.delta_y.store(m.delta_y, Ordering::Release);
        self.wheel_delta.store(m.wheel_delta, Ordering::Release);
        self.buttons.store(m.buttons, Ordering::Release);
        self.write_meta_inner(m.active, m.virtual_cursor, m.device_key);
    }

    /// Updates only routing metadata (`device_key` and `flags`) without touching cursor
    /// coordinates, deltas, wheel, or button bits owned by the Raw Input thread.
    pub fn write_meta(&self, active: bool, virtual_cursor: bool, device_key: u64) {
        begin_write(&self._pad);
        self.write_meta_inner(active, virtual_cursor, device_key);
    }

    fn write_meta_inner(&self, active: bool, virtual_cursor: bool, device_key: u64) {
        self.device_key_lo
            .store(device_key as u32, Ordering::Release);
        self.device_key_hi
            .store((device_key >> 32) as u32, Ordering::Release);
        let mut f = 0u32;
        if active {
            f |= MOUSE_FLAG_ACTIVE;
        }
        if virtual_cursor {
            f |= MOUSE_FLAG_VIRTUAL_CURSOR;
        }
        self.flags.store(f, Ordering::Release);
        end_write(&self._pad);
        bump_generation(&self.generation);
    }

    /// Updates routing metadata (`device_key` and `flags`) and cursor coordinates without
    /// touching `delta_x`, `delta_y`, `wheel_delta`, or `buttons` owned by the Raw Input thread.
    pub fn write_cursor_and_meta(
        &self,
        cx: i32,
        cy: i32,
        active: bool,
        virtual_cursor: bool,
        device_key: u64,
    ) {
        begin_write(&self._pad);
        self.cursor_packed
            .store(Self::pack_xy(cx, cy), Ordering::Release);
        self.write_meta_inner(active, virtual_cursor, device_key);
    }

    /// Lock-free hot-path relative delta update directly from the Raw Input thread
    /// (preserves `cursor_packed` when live OS cursor projection owns cursor position).
    pub fn record_delta(&self, dx: i32, dy: i32) {
        begin_write(&self._pad);
        self.delta_x.fetch_add(dx, Ordering::Release);
        self.delta_y.fetch_add(dy, Ordering::Release);
        end_write(&self._pad);
        bump_generation(&self.generation);
    }

    /// Lock-free hot-path motion update directly from the Raw Input thread.
    pub fn record_motion(&self, dx: i32, dy: i32, cx: i32, cy: i32) {
        begin_write(&self._pad);
        self.cursor_packed
            .store(Self::pack_xy(cx, cy), Ordering::Release);
        self.delta_x.fetch_add(dx, Ordering::Release);
        self.delta_y.fetch_add(dy, Ordering::Release);
        end_write(&self._pad);
        bump_generation(&self.generation);
    }

    /// Lock-free hot-path cursor position update (e.g. `SetCursorPos` warp or bounds clamp).
    pub fn set_cursor(&self, cx: i32, cy: i32) {
        self.cursor_packed
            .store(Self::pack_xy(cx, cy), Ordering::Release);
        bump_generation(&self.generation);
    }

    /// Lock-free hot-path button update directly from the Raw Input thread.
    pub fn record_buttons(&self, down: u32, up: u32) {
        if down == 0 && up == 0 {
            bump_generation(&self.generation);
            return;
        }
        begin_write(&self._pad);
        if down != 0 {
            self.buttons.fetch_or(down, Ordering::Release);
        }
        if up != 0 {
            self.buttons.fetch_and(!up, Ordering::Release);
        }
        end_write(&self._pad);
        bump_generation(&self.generation);
    }

    /// Lock-free hot-path wheel update directly from the Raw Input thread.
    pub fn record_wheel(&self, delta: i32) {
        self.wheel_delta.fetch_add(delta, Ordering::Release);
        bump_generation(&self.generation);
    }

    /// Lock-free read with bounded bracket re-check so paired fields and 64-bit
    /// `device_key` halves never tear. Returns `None` if never written (`generation == 0`)
    /// or if a concurrent writer overlapped all retries.
    pub fn read(&self) -> Option<VirtualMouse> {
        if self.generation.load(Ordering::Acquire) == 0 {
            return None;
        }
        for _ in 0..READ_RETRIES {
            let Some(bracket) = read_quiescent_bracket(&self._pad) else {
                std::hint::spin_loop();
                continue;
            };
            let (cursor_x, cursor_y) = self.cursor_xy();
            let flags = self.flags.load(Ordering::Acquire);
            let device_key = u64::from(self.device_key_lo.load(Ordering::Acquire))
                | (u64::from(self.device_key_hi.load(Ordering::Acquire)) << 32);
            let delta_x = self.delta_x.load(Ordering::Acquire);
            let delta_y = self.delta_y.load(Ordering::Acquire);
            let wheel_delta = self.wheel_delta.load(Ordering::Acquire);
            let buttons = self.buttons.load(Ordering::Acquire);
            fence(Ordering::Acquire);
            if bracket_unchanged(&self._pad, bracket) {
                return Some(VirtualMouse {
                    active: flags & MOUSE_FLAG_ACTIVE != 0,
                    cursor_x,
                    cursor_y,
                    delta_x,
                    delta_y,
                    wheel_delta,
                    buttons,
                    device_key,
                    virtual_cursor: flags & MOUSE_FLAG_VIRTUAL_CURSOR != 0,
                });
            }
            std::hint::spin_loop();
        }
        None
    }
}

/// Cache-line-isolated, 100% lock-free keyboard state at offset 448 (64 bytes).
/// Written directly by the dedicated Raw Input thread with zero seqlock spin/retries.
#[repr(C)]
pub struct FastKeyboardBlock {
    /// `KB_FLAG_*` bits.
    pub flags: AtomicU32,
    /// Pressed Win32 virtual-key bitmask.
    pub keys: [AtomicU32; KEY_WORDS],
    /// Low 32 bits of the pinned keyboard device key.
    pub device_key_lo: AtomicU32,
    /// High 32 bits of the pinned keyboard device key.
    pub device_key_hi: AtomicU32,
    /// Monotonic generation bumped on every write (`0` means legacy header-only writer).
    pub generation: AtomicU32,
    /// Cache-line padding to 64 bytes.
    pub _pad: [AtomicU32; 4],
}

const _: () = assert!(std::mem::size_of::<FastKeyboardBlock>() == FAST_KB_SIZE);
const _: () = assert!(FAST_KB_OFFSET + FAST_KB_SIZE <= MULTI_PADS_OFFSET);

impl FastKeyboardBlock {
    /// Borrows `FastKeyboardBlock` from the base of a 32 KiB `InputBlock` mapping.
    ///
    /// # Safety
    /// Same requirements as `InputHeader::from_raw`.
    pub unsafe fn from_mapping<'a>(base: *const u8, len: usize) -> Option<&'a FastKeyboardBlock> {
        // SAFETY: Caller upholds `map_at`'s validity, lifetime, and atomic-only access invariants.
        unsafe { map_at(base, len, FAST_KB_OFFSET) }
    }

    /// Publishes a full [`VirtualKeyboard`] lock-free.
    pub fn write(&self, k: &VirtualKeyboard) {
        begin_write(&self._pad);
        for (dst, &src) in self.keys.iter().zip(&k.keys) {
            dst.store(src, Ordering::Release);
        }
        self.write_meta_inner(k.active, k.device_key);
    }

    /// Updates only routing metadata (`device_key` and `flags`) without touching key bits
    /// owned by the Raw Input thread.
    pub fn write_meta(&self, active: bool, device_key: u64) {
        begin_write(&self._pad);
        self.write_meta_inner(active, device_key);
    }

    fn write_meta_inner(&self, active: bool, device_key: u64) {
        self.device_key_lo
            .store(device_key as u32, Ordering::Release);
        self.device_key_hi
            .store((device_key >> 32) as u32, Ordering::Release);
        self.flags
            .store(if active { KB_FLAG_ACTIVE } else { 0 }, Ordering::Release);
        end_write(&self._pad);
        bump_generation(&self.generation);
    }

    /// Clears all held key bits atomically (e.g. when a pinned keyboard pauses or blurs).
    pub fn clear_keys(&self) {
        begin_write(&self._pad);
        for dst in &self.keys {
            dst.store(0, Ordering::Release);
        }
        end_write(&self._pad);
        bump_generation(&self.generation);
    }

    /// Lock-free hot-path single-key update directly from the Raw Input thread.
    pub fn set_key(&self, vk: u8, down: bool) {
        let Some(word) = self.keys.get(usize::from(vk >> 5)) else {
            return;
        };
        let bit = 1u32 << (vk & 31);
        if down {
            word.fetch_or(bit, Ordering::Release);
        } else {
            word.fetch_and(!bit, Ordering::Release);
        }
        bump_generation(&self.generation);
    }

    /// Reads the current keyboard state with bounded bracket re-check so paired fields
    /// and 64-bit `device_key` halves never tear. Returns `None` if never written
    /// (`generation == 0`) or if a concurrent writer overlapped all retries.
    pub fn read(&self) -> Option<VirtualKeyboard> {
        if self.generation.load(Ordering::Acquire) == 0 {
            return None;
        }
        for _ in 0..READ_RETRIES {
            let Some(bracket) = read_quiescent_bracket(&self._pad) else {
                std::hint::spin_loop();
                continue;
            };
            let mut keys = [0u32; KEY_WORDS];
            for (dst, src) in keys.iter_mut().zip(&self.keys) {
                *dst = src.load(Ordering::Acquire);
            }
            let flags = self.flags.load(Ordering::Acquire);
            let device_key = u64::from(self.device_key_lo.load(Ordering::Acquire))
                | (u64::from(self.device_key_hi.load(Ordering::Acquire)) << 32);
            fence(Ordering::Acquire);
            if bracket_unchanged(&self._pad, bracket) {
                return Some(VirtualKeyboard {
                    active: flags & KB_FLAG_ACTIVE != 0,
                    keys,
                    device_key,
                });
            }
            std::hint::spin_loop();
        }
        None
    }
}

/// One controller port inside `MultiPadsBlock` (56 bytes, includes `wgi_id` for >4 Xbox/GIP).
#[repr(C)]
pub struct MultiPadWords {
    /// Core controller state words.
    pub base: PadWords,
    /// Low 32 bits of the stable `Windows.Gaming.Input` device identifier.
    pub wgi_id_lo: AtomicU32,
    /// High 32 bits of the stable `Windows.Gaming.Input` device identifier.
    pub wgi_id_hi: AtomicU32,
}

const _: () = assert!(std::mem::size_of::<MultiPadWords>() == 56);
const _: () = assert!(std::mem::offset_of!(MultiPadWords, base) == 0);
const _: () = assert!(std::mem::offset_of!(MultiPadWords, wgi_id_lo) == 48);

/// Multi-controller block (up to 8 controllers per copy) with its own `pad_seq` seqlock,
/// completely decoupled from mouse/keyboard traffic. Sits at offset 512 (512 bytes).
#[repr(C)]
pub struct MultiPadsBlock {
    /// Odd while writing, even when stable (`0` = never written; fall back to `InputHeader.pad`).
    pub pad_seq: AtomicU32,
    /// Number of populated entries in `pads`.
    pub pad_count: AtomicU32,
    /// Bit `port` is set when port `port` carries a first-use claim press.
    pub claim_mask: AtomicU32,
    /// Header alignment padding.
    pub _hdr_pad: AtomicU32,
    /// Per-port controller state slots.
    pub pads: [MultiPadWords; MAX_PADS_PER_INSTANCE],
    /// Per-port `non_xinput_slot + 1` (0 for none), stored in former tail padding to
    /// preserve `MultiPadWords` and `MultiPadsBlock` sizes and offsets.
    pub non_xinput_slots: [AtomicU32; MAX_PADS_PER_INSTANCE],
    /// Tail padding to 512 bytes.
    pub _tail_pad: [AtomicU32; 4],
}

const _: () = assert!(std::mem::size_of::<MultiPadsBlock>() == MULTI_PADS_SIZE);
const _: () = assert!(MULTI_PADS_OFFSET + MULTI_PADS_SIZE <= CURSOR_BITMAP_OFFSET);

impl MultiPadsBlock {
    /// Borrows `MultiPadsBlock` from the base of a 32 KiB `InputBlock` mapping.
    ///
    /// # Safety
    /// Same requirements as `InputHeader::from_raw`.
    pub unsafe fn from_mapping<'a>(base: *const u8, len: usize) -> Option<&'a MultiPadsBlock> {
        // SAFETY: Caller upholds `map_at`'s validity, lifetime, and atomic-only access invariants.
        unsafe { map_at(base, len, MULTI_PADS_OFFSET) }
    }

    /// Publishes up to [`MAX_PADS_PER_INSTANCE`] controller snapshots under the seqlock.
    pub fn publish(&self, pads: &[VirtualPad], claim_mask: u32) {
        let n = pads.len().min(MAX_PADS_PER_INSTANCE);
        SeqLock(&self.pad_seq).write(|| {
            put(&self.pad_count, n as u32);
            put(&self.claim_mask, claim_mask);
            for (i, (dst, slot_dst)) in self.pads.iter().zip(&self.non_xinput_slots).enumerate() {
                let p = pads.get(i).copied().unwrap_or_default();
                dst.base.write(&p);
                put(&dst.wgi_id_lo, p.wgi_id as u32);
                put(&dst.wgi_id_hi, (p.wgi_id >> 32) as u32);
                put(slot_dst, p.non_xinput_slot.map_or(0, |k| u32::from(k) + 1));
            }
        });
    }

    /// Reads a tear-free multi-pad snapshot `(pad_seq, pad_count, pads, claim_mask)`.
    /// Returns `None` if never published (`pad_seq == 0`) or torn mid-write.
    pub fn read_stable(&self) -> Option<(u32, u8, [VirtualPad; MAX_PADS_PER_INSTANCE], u32)> {
        SeqLock(&self.pad_seq).read_once(true, |seq| {
            let count = (get(&self.pad_count) as usize).min(MAX_PADS_PER_INSTANCE) as u8;
            let claim_mask = get(&self.claim_mask);
            let mut out = [VirtualPad::default(); MAX_PADS_PER_INSTANCE];
            for ((dst, src), slot_src) in out
                .iter_mut()
                .take(usize::from(count))
                .zip(&self.pads)
                .zip(&self.non_xinput_slots)
            {
                let wgi_id =
                    u64::from(get(&src.wgi_id_lo)) | (u64::from(get(&src.wgi_id_hi)) << 32);
                let non_xinput_slot = get(slot_src)
                    .checked_sub(1)
                    .and_then(|k| u8::try_from(k).ok());
                let mut pad = src.base.read(wgi_id);
                pad.non_xinput_slot = non_xinput_slot;
                *dst = pad;
            }
            (seq, count, out, claim_mask)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn fast_mouse_and_keyboard_reads_never_tear_device_key() {
        let iters = if cfg!(miri) { 64u64 } else { 20_000u64 };
        let k0 = 0x1111_2222_3333_4444u64;
        let k1 = 0xAAAA_BBBB_CCCC_DDDDu64;
        // SAFETY: Both blocks contain only atomic integer fields; zero bytes are valid.
        let mouse: Arc<FastMouseBlock> = Arc::new(unsafe { std::mem::zeroed() });
        assert!(mouse.read().is_none());
        let stop = Arc::new(AtomicBool::new(false));
        let (mw, sw) = (Arc::clone(&mouse), Arc::clone(&stop));
        let writer = std::thread::spawn(move || {
            for i in 0..iters {
                let key = if i & 1 == 0 { k0 } else { k1 };
                mw.write_meta(i & 1 == 0, i & 1 == 0, key);
            }
            sw.store(true, Ordering::Release);
        });
        while !stop.load(Ordering::Acquire) {
            if let Some(m) = mouse.read() {
                assert!(
                    m.device_key == k0 || m.device_key == k1,
                    "torn mouse device_key: {:#x}",
                    m.device_key
                );
            }
        }
        if let Err(e) = writer.join() {
            std::panic::resume_unwind(e);
        }

        // SAFETY: `FastKeyboardBlock` contains only atomic integer fields; zero bytes are valid.
        let kb: Arc<FastKeyboardBlock> = Arc::new(unsafe { std::mem::zeroed() });
        assert!(kb.read().is_none());
        let stop_kb = Arc::new(AtomicBool::new(false));
        let (kw, skw) = (Arc::clone(&kb), Arc::clone(&stop_kb));
        let kb_writer = std::thread::spawn(move || {
            for i in 0..iters {
                let key = if i & 1 == 0 { k0 } else { k1 };
                kw.write_meta(i & 1 == 0, key);
            }
            skw.store(true, Ordering::Release);
        });
        while !stop_kb.load(Ordering::Acquire) {
            if let Some(k) = kb.read() {
                assert!(
                    k.device_key == k0 || k.device_key == k1,
                    "torn keyboard device_key: {:#x}",
                    k.device_key
                );
            }
        }
        if let Err(e) = kb_writer.join() {
            std::panic::resume_unwind(e);
        }
    }

    #[test]
    fn record_buttons_brackets_write_sequence() {
        // SAFETY: `FastMouseBlock` contains only atomic integer fields; zero bytes are valid.
        let mouse: FastMouseBlock = unsafe { std::mem::zeroed() };
        mouse.record_buttons(0b0101, 0);
        assert_eq!(read_quiescent_bracket(&mouse._pad), Some((1, 1)));
        assert_eq!(mouse.buttons.load(Ordering::Acquire), 0b0101);
        assert_eq!(mouse.generation(), 1);

        mouse.record_buttons(0b0010, 0b0001);
        assert_eq!(read_quiescent_bracket(&mouse._pad), Some((2, 2)));
        assert_eq!(mouse.buttons.load(Ordering::Acquire), 0b0110);
        assert_eq!(mouse.generation(), 2);

        // No-op button update skips the sequence bracket while still bumping generation.
        mouse.record_buttons(0, 0);
        assert_eq!(read_quiescent_bracket(&mouse._pad), Some((2, 2)));
        assert_eq!(mouse.generation(), 3);
    }
}
