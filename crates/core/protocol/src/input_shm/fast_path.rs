use std::sync::atomic::{AtomicI32, AtomicU32, AtomicU64, Ordering};

use crate::shm::{SeqLock, map_at};

use super::{
    CURSOR_BITMAP_OFFSET, FAST_KB_OFFSET, FAST_KB_SIZE, FAST_MOUSE_OFFSET, FAST_MOUSE_SIZE,
    KB_FLAG_ACTIVE, KEY_WORDS, MAX_PADS_PER_INSTANCE, MOUSE_FLAG_ACTIVE, MOUSE_FLAG_VIRTUAL_CURSOR,
    MULTI_PADS_OFFSET, MULTI_PADS_SIZE, PadWords, VirtualKeyboard, VirtualMouse, VirtualPad, get,
    put,
};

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
    /// Cache-line padding to 64 bytes.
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
        self.cursor_packed
            .store(Self::pack_xy(m.cursor_x, m.cursor_y), Ordering::Release);
        self.delta_x.store(m.delta_x, Ordering::Release);
        self.delta_y.store(m.delta_y, Ordering::Release);
        self.wheel_delta.store(m.wheel_delta, Ordering::Release);
        self.buttons.store(m.buttons, Ordering::Release);
        self.device_key_lo
            .store(m.device_key as u32, Ordering::Release);
        self.device_key_hi
            .store((m.device_key >> 32) as u32, Ordering::Release);
        let mut f = 0u32;
        if m.active {
            f |= MOUSE_FLAG_ACTIVE;
        }
        if m.virtual_cursor {
            f |= MOUSE_FLAG_VIRTUAL_CURSOR;
        }
        self.flags.store(f, Ordering::Release);
        bump_generation(&self.generation);
    }

    /// Updates only routing metadata (`device_key` and `flags`) without touching cursor
    /// coordinates, deltas, wheel, or button bits owned by the Raw Input thread.
    pub fn write_meta(&self, active: bool, virtual_cursor: bool, device_key: u64) {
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
        self.cursor_packed
            .store(Self::pack_xy(cx, cy), Ordering::Release);
        self.write_meta(active, virtual_cursor, device_key);
    }

    /// Lock-free hot-path relative delta update directly from the Raw Input thread
    /// (preserves `cursor_packed` when live OS cursor projection owns cursor position).
    pub fn record_delta(&self, dx: i32, dy: i32) {
        self.delta_x.fetch_add(dx, Ordering::Release);
        self.delta_y.fetch_add(dy, Ordering::Release);
        bump_generation(&self.generation);
    }

    /// Lock-free hot-path motion update directly from the Raw Input thread.
    pub fn record_motion(&self, dx: i32, dy: i32, cx: i32, cy: i32) {
        self.cursor_packed
            .store(Self::pack_xy(cx, cy), Ordering::Release);
        self.delta_x.fetch_add(dx, Ordering::Release);
        self.delta_y.fetch_add(dy, Ordering::Release);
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
        if down != 0 {
            self.buttons.fetch_or(down, Ordering::Release);
        }
        if up != 0 {
            self.buttons.fetch_and(!up, Ordering::Release);
        }
        bump_generation(&self.generation);
    }

    /// Lock-free hot-path wheel update directly from the Raw Input thread.
    pub fn record_wheel(&self, delta: i32) {
        self.wheel_delta.fetch_add(delta, Ordering::Release);
        bump_generation(&self.generation);
    }

    /// Lock-free read (zero spin loops, zero retries). Returns `None` if never written (`generation == 0`).
    pub fn read(&self) -> Option<VirtualMouse> {
        if self.generation.load(Ordering::Acquire) == 0 {
            return None;
        }
        let (cursor_x, cursor_y) = self.cursor_xy();
        let flags = self.flags.load(Ordering::Acquire);
        let device_key = u64::from(self.device_key_lo.load(Ordering::Acquire))
            | (u64::from(self.device_key_hi.load(Ordering::Acquire)) << 32);
        Some(VirtualMouse {
            active: flags & MOUSE_FLAG_ACTIVE != 0,
            cursor_x,
            cursor_y,
            delta_x: self.delta_x.load(Ordering::Acquire),
            delta_y: self.delta_y.load(Ordering::Acquire),
            wheel_delta: self.wheel_delta.load(Ordering::Acquire),
            buttons: self.buttons.load(Ordering::Acquire),
            device_key,
            virtual_cursor: flags & MOUSE_FLAG_VIRTUAL_CURSOR != 0,
        })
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
        for (dst, &src) in self.keys.iter().zip(&k.keys) {
            dst.store(src, Ordering::Release);
        }
        self.device_key_lo
            .store(k.device_key as u32, Ordering::Release);
        self.device_key_hi
            .store((k.device_key >> 32) as u32, Ordering::Release);
        self.flags
            .store(if k.active { KB_FLAG_ACTIVE } else { 0 }, Ordering::Release);
        bump_generation(&self.generation);
    }

    /// Updates only routing metadata (`device_key` and `flags`) without touching key bits
    /// owned by the Raw Input thread.
    pub fn write_meta(&self, active: bool, device_key: u64) {
        self.device_key_lo
            .store(device_key as u32, Ordering::Release);
        self.device_key_hi
            .store((device_key >> 32) as u32, Ordering::Release);
        self.flags
            .store(if active { KB_FLAG_ACTIVE } else { 0 }, Ordering::Release);
        bump_generation(&self.generation);
    }

    /// Clears all held key bits atomically (e.g. when a pinned keyboard pauses or blurs).
    pub fn clear_keys(&self) {
        for dst in &self.keys {
            dst.store(0, Ordering::Release);
        }
        bump_generation(&self.generation);
    }

    /// Lock-free hot-path single-key update directly from the Raw Input thread.
    pub fn set_key(&self, vk: u8, down: bool) {
        let word = &self.keys[usize::from(vk >> 5)];
        let bit = 1u32 << (vk & 31);
        if down {
            word.fetch_or(bit, Ordering::Release);
        } else {
            word.fetch_and(!bit, Ordering::Release);
        }
        bump_generation(&self.generation);
    }

    /// Reads the current keyboard state, or `None` if never written (`generation == 0`).
    pub fn read(&self) -> Option<VirtualKeyboard> {
        if self.generation.load(Ordering::Acquire) == 0 {
            return None;
        }
        let mut keys = [0u32; KEY_WORDS];
        for (dst, src) in keys.iter_mut().zip(&self.keys) {
            *dst = src.load(Ordering::Acquire);
        }
        let flags = self.flags.load(Ordering::Acquire);
        let device_key = u64::from(self.device_key_lo.load(Ordering::Acquire))
            | (u64::from(self.device_key_hi.load(Ordering::Acquire)) << 32);
        Some(VirtualKeyboard {
            active: flags & KB_FLAG_ACTIVE != 0,
            keys,
            device_key,
        })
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
            for (i, dst) in self.pads.iter().enumerate() {
                let p = pads.get(i).copied().unwrap_or_default();
                dst.base.write(&p);
                put(&dst.wgi_id_lo, p.wgi_id as u32);
                put(&dst.wgi_id_hi, (p.wgi_id >> 32) as u32);
                put(
                    &self.non_xinput_slots[i],
                    p.non_xinput_slot.map_or(0, |k| u32::from(k) + 1),
                );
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
            for (i, (dst, src)) in out
                .iter_mut()
                .take(usize::from(count))
                .zip(&self.pads)
                .enumerate()
            {
                let wgi_id =
                    u64::from(get(&src.wgi_id_lo)) | (u64::from(get(&src.wgi_id_hi)) << 32);
                let non_xinput_slot = get(&self.non_xinput_slots[i])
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
