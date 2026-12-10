use std::sync::atomic::{AtomicI32, AtomicU32, AtomicU64, Ordering, fence};

use super::{
    CURSOR_BITMAP_OFFSET, FAST_KB_OFFSET, FAST_KB_SIZE, FAST_MOUSE_OFFSET, FAST_MOUSE_SIZE,
    KB_FLAG_ACTIVE,
    KEY_WORDS, MAX_PADS_PER_INSTANCE, MOUSE_FLAG_ACTIVE, MOUSE_FLAG_VIRTUAL_CURSOR,
    MULTI_PADS_OFFSET, MULTI_PADS_SIZE, VirtualKeyboard, VirtualMouse, VirtualPad, get, put,
};

/// Cache-line-isolated, 100% lock-free mouse state at offset 384 (64 bytes).
/// Written directly by the dedicated Raw Input thread and read by the hook & GPU
/// compositor with zero seqlock spin/retries even at 8000 Hz.
#[repr(C)]
pub struct FastMouseBlock {
    /// Packed `(cursor_x as u32) | ((cursor_y as u32) << 32)` — single 64-bit atomic load/store.
    pub cursor_packed: AtomicU64,
    pub delta_x: AtomicI32,
    pub delta_y: AtomicI32,
    pub wheel_delta: AtomicI32,
    pub buttons: AtomicU32,
    /// `MOUSE_FLAG_*` bits.
    pub flags: AtomicU32,
    pub device_key_lo: AtomicU32,
    pub device_key_hi: AtomicU32,
    /// Monotonic generation bumped on every write (`0` means legacy header-only writer).
    pub generation: AtomicU32,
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
        if base.is_null() || len < FAST_MOUSE_OFFSET + FAST_MOUSE_SIZE {
            return None;
        }
        let ptr = unsafe { base.add(FAST_MOUSE_OFFSET) };
        if ptr.align_offset(std::mem::align_of::<FastMouseBlock>()) != 0 {
            return None;
        }
        Some(unsafe { &*(ptr as *const FastMouseBlock) })
    }

    pub fn pack_xy(x: i32, y: i32) -> u64 {
        u64::from(x as u32) | (u64::from(y as u32) << 32)
    }

    pub fn unpack_xy(packed: u64) -> (i32, i32) {
        (packed as u32 as i32, (packed >> 32) as u32 as i32)
    }

    pub fn cursor_xy(&self) -> (i32, i32) {
        Self::unpack_xy(self.cursor_packed.load(Ordering::Acquire))
    }

    pub fn generation(&self) -> u32 {
        self.generation.load(Ordering::Acquire)
    }

    pub fn is_virtual_cursor(&self) -> bool {
        let f = self.flags.load(Ordering::Acquire);
        f & (MOUSE_FLAG_ACTIVE | MOUSE_FLAG_VIRTUAL_CURSOR) == (MOUSE_FLAG_ACTIVE | MOUSE_FLAG_VIRTUAL_CURSOR)
    }

    /// Publishes a full `VirtualMouse` lock-free.
    pub fn write(&self, m: &VirtualMouse) {
        self.cursor_packed.store(Self::pack_xy(m.cursor_x, m.cursor_y), Ordering::Release);
        self.delta_x.store(m.delta_x, Ordering::Release);
        self.delta_y.store(m.delta_y, Ordering::Release);
        self.wheel_delta.store(m.wheel_delta, Ordering::Release);
        self.buttons.store(m.buttons, Ordering::Release);
        self.device_key_lo.store(m.device_key as u32, Ordering::Release);
        self.device_key_hi.store((m.device_key >> 32) as u32, Ordering::Release);
        let mut f = 0u32;
        if m.active {
            f |= MOUSE_FLAG_ACTIVE;
        }
        if m.virtual_cursor {
            f |= MOUSE_FLAG_VIRTUAL_CURSOR;
        }
        self.flags.store(f, Ordering::Release);
        self.generation.fetch_add(1, Ordering::Release);
    }

    /// Updates only routing metadata (`device_key` and `flags`) without touching cursor
    /// coordinates, deltas, wheel, or button bits owned by the Raw Input thread.
    pub fn write_meta(&self, active: bool, virtual_cursor: bool, device_key: u64) {
        self.device_key_lo.store(device_key as u32, Ordering::Release);
        self.device_key_hi.store((device_key >> 32) as u32, Ordering::Release);
        let mut f = 0u32;
        if active {
            f |= MOUSE_FLAG_ACTIVE;
        }
        if virtual_cursor {
            f |= MOUSE_FLAG_VIRTUAL_CURSOR;
        }
        self.flags.store(f, Ordering::Release);
        self.generation.fetch_add(1, Ordering::Release);
    }

    /// Updates routing metadata (`device_key` and `flags`) and cursor coordinates without
    /// touching `delta_x`, `delta_y`, `wheel_delta`, or `buttons` owned by the Raw Input thread.
    pub fn write_cursor_and_meta(&self, cx: i32, cy: i32, active: bool, virtual_cursor: bool, device_key: u64) {
        self.cursor_packed.store(Self::pack_xy(cx, cy), Ordering::Release);
        self.write_meta(active, virtual_cursor, device_key);
    }

    /// Lock-free hot-path relative delta update directly from the Raw Input thread
    /// (preserves `cursor_packed` when live OS cursor projection owns cursor position).
    pub fn record_delta(&self, dx: i32, dy: i32) {
        self.delta_x.fetch_add(dx, Ordering::Release);
        self.delta_y.fetch_add(dy, Ordering::Release);
        self.generation.fetch_add(1, Ordering::Release);
    }

    /// Lock-free hot-path motion update directly from the Raw Input thread.
    pub fn record_motion(&self, dx: i32, dy: i32, cx: i32, cy: i32) {
        self.cursor_packed.store(Self::pack_xy(cx, cy), Ordering::Release);
        self.delta_x.fetch_add(dx, Ordering::Release);
        self.delta_y.fetch_add(dy, Ordering::Release);
        self.generation.fetch_add(1, Ordering::Release);
    }

    /// Lock-free hot-path cursor position update (e.g. `SetCursorPos` warp or bounds clamp).
    pub fn set_cursor(&self, cx: i32, cy: i32) {
        self.cursor_packed.store(Self::pack_xy(cx, cy), Ordering::Release);
        self.generation.fetch_add(1, Ordering::Release);
    }

    /// Lock-free hot-path button update directly from the Raw Input thread.
    pub fn record_buttons(&self, down: u32, up: u32) {
        if down != 0 {
            self.buttons.fetch_or(down, Ordering::Release);
        }
        if up != 0 {
            self.buttons.fetch_and(!up, Ordering::Release);
        }
        self.generation.fetch_add(1, Ordering::Release);
    }

    /// Lock-free hot-path wheel update directly from the Raw Input thread.
    pub fn record_wheel(&self, delta: i32) {
        self.wheel_delta.fetch_add(delta, Ordering::Release);
        self.generation.fetch_add(1, Ordering::Release);
    }

    /// Lock-free read (zero spin loops, zero retries). Returns `None` if never written (`generation == 0`).
    pub fn read(&self) -> Option<VirtualMouse> {
        if self.generation.load(Ordering::Acquire) == 0 {
            return None;
        }
        let (cursor_x, cursor_y) = self.cursor_xy();
        let flags = self.flags.load(Ordering::Acquire);
        let device_key = u64::from(self.device_key_lo.load(Ordering::Acquire)) | (u64::from(self.device_key_hi.load(Ordering::Acquire)) << 32);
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
    pub keys: [AtomicU32; KEY_WORDS],
    pub device_key_lo: AtomicU32,
    pub device_key_hi: AtomicU32,
    /// Monotonic generation bumped on every write (`0` means legacy header-only writer).
    pub generation: AtomicU32,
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
        if base.is_null() || len < FAST_KB_OFFSET + FAST_KB_SIZE {
            return None;
        }
        let ptr = unsafe { base.add(FAST_KB_OFFSET) };
        if ptr.align_offset(std::mem::align_of::<FastKeyboardBlock>()) != 0 {
            return None;
        }
        Some(unsafe { &*(ptr as *const FastKeyboardBlock) })
    }

    pub fn write(&self, k: &VirtualKeyboard) {
        for (dst, &src) in self.keys.iter().zip(&k.keys) {
            dst.store(src, Ordering::Release);
        }
        self.device_key_lo.store(k.device_key as u32, Ordering::Release);
        self.device_key_hi.store((k.device_key >> 32) as u32, Ordering::Release);
        self.flags.store(if k.active { KB_FLAG_ACTIVE } else { 0 }, Ordering::Release);
        self.generation.fetch_add(1, Ordering::Release);
    }

    /// Updates only routing metadata (`device_key` and `flags`) without touching key bits
    /// owned by the Raw Input thread.
    pub fn write_meta(&self, active: bool, device_key: u64) {
        self.device_key_lo.store(device_key as u32, Ordering::Release);
        self.device_key_hi.store((device_key >> 32) as u32, Ordering::Release);
        self.flags.store(if active { KB_FLAG_ACTIVE } else { 0 }, Ordering::Release);
        self.generation.fetch_add(1, Ordering::Release);
    }

    /// Clears all held key bits atomically (e.g. when a pinned keyboard pauses or blurs).
    pub fn clear_keys(&self) {
        for dst in &self.keys {
            dst.store(0, Ordering::Release);
        }
        self.generation.fetch_add(1, Ordering::Release);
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
        self.generation.fetch_add(1, Ordering::Release);
    }

    pub fn read(&self) -> Option<VirtualKeyboard> {
        if self.generation.load(Ordering::Acquire) == 0 {
            return None;
        }
        let mut keys = [0u32; KEY_WORDS];
        for (dst, src) in keys.iter_mut().zip(&self.keys) {
            *dst = src.load(Ordering::Acquire);
        }
        let flags = self.flags.load(Ordering::Acquire);
        let device_key = u64::from(self.device_key_lo.load(Ordering::Acquire)) | (u64::from(self.device_key_hi.load(Ordering::Acquire)) << 32);
        Some(VirtualKeyboard { active: flags & KB_FLAG_ACTIVE != 0, keys, device_key })
    }
}

/// One controller port inside `MultiPadsBlock` (56 bytes, includes `wgi_id` for >4 Xbox/GIP).
#[repr(C)]
pub struct MultiPadWords {
    pub connected: AtomicU32,
    pub buttons: AtomicU32,
    pub left_trigger: AtomicU32,
    pub right_trigger: AtomicU32,
    pub thumb_lx: AtomicU32,
    pub thumb_ly: AtomicU32,
    pub thumb_rx: AtomicU32,
    pub thumb_ry: AtomicU32,
    pub packet_number: AtomicU32,
    /// `xinput_slot + 1`, 0 for none (HID or WGI #5..#16 overflow).
    pub xinput_slot: AtomicU32,
    pub hid_key_lo: AtomicU32,
    pub hid_key_hi: AtomicU32,
    pub wgi_id_lo: AtomicU32,
    pub wgi_id_hi: AtomicU32,
}

const _: () = assert!(std::mem::size_of::<MultiPadWords>() == 56);

/// Multi-controller block (up to 8 controllers per copy) with its own `pad_seq` seqlock,
/// completely decoupled from mouse/keyboard traffic. Sits at offset 512 (512 bytes).
#[repr(C)]
pub struct MultiPadsBlock {
    /// Odd while writing, even when stable (`0` = never written; fall back to `InputHeader.pad`).
    pub pad_seq: AtomicU32,
    pub pad_count: AtomicU32,
    /// Bit `port` is set when port `port` carries a first-use claim press.
    pub claim_mask: AtomicU32,
    pub _hdr_pad: AtomicU32,
    pub pads: [MultiPadWords; MAX_PADS_PER_INSTANCE],
    pub _tail_pad: [AtomicU32; 12],
}

const _: () = assert!(std::mem::size_of::<MultiPadsBlock>() == MULTI_PADS_SIZE);
const _: () = assert!(MULTI_PADS_OFFSET + MULTI_PADS_SIZE <= CURSOR_BITMAP_OFFSET);

impl MultiPadsBlock {
    /// Borrows `MultiPadsBlock` from the base of a 32 KiB `InputBlock` mapping.
    ///
    /// # Safety
    /// Same requirements as `InputHeader::from_raw`.
    pub unsafe fn from_mapping<'a>(base: *const u8, len: usize) -> Option<&'a MultiPadsBlock> {
        if base.is_null() || len < MULTI_PADS_OFFSET + MULTI_PADS_SIZE {
            return None;
        }
        let ptr = unsafe { base.add(MULTI_PADS_OFFSET) };
        if ptr.align_offset(std::mem::align_of::<MultiPadsBlock>()) != 0 {
            return None;
        }
        Some(unsafe { &*(ptr as *const MultiPadsBlock) })
    }

    pub fn publish(&self, pads: &[VirtualPad], claim_mask: u32) {
        let n = pads.len().min(MAX_PADS_PER_INSTANCE);
        let odd = self.pad_seq.load(Ordering::Acquire).wrapping_add(1) | 1;
        self.pad_seq.store(odd, Ordering::Release);
        fence(Ordering::Release);
        put(&self.pad_count, n as u32);
        put(&self.claim_mask, claim_mask);
        for (i, dst) in self.pads.iter().enumerate() {
            let p = pads.get(i).copied().unwrap_or_default();
            put(&dst.connected, u32::from(p.connected));
            put(&dst.buttons, p.buttons);
            put(&dst.left_trigger, p.left_trigger.into());
            put(&dst.right_trigger, p.right_trigger.into());
            put(&dst.thumb_lx, i32::from(p.thumb_lx) as u32);
            put(&dst.thumb_ly, i32::from(p.thumb_ly) as u32);
            put(&dst.thumb_rx, i32::from(p.thumb_rx) as u32);
            put(&dst.thumb_ry, i32::from(p.thumb_ry) as u32);
            put(&dst.packet_number, p.packet_number);
            put(&dst.xinput_slot, p.xinput_slot.map_or(0, |k| u32::from(k) + 1));
            put(&dst.hid_key_lo, p.hid_key as u32);
            put(&dst.hid_key_hi, (p.hid_key >> 32) as u32);
            put(&dst.wgi_id_lo, p.wgi_id as u32);
            put(&dst.wgi_id_hi, (p.wgi_id >> 32) as u32);
        }
        fence(Ordering::Release);
        self.pad_seq.store(odd.wrapping_add(1), Ordering::Release);
    }

    /// Reads a tear-free multi-pad snapshot `(pad_seq, pad_count, pads, claim_mask)`.
    /// Returns `None` if never published (`pad_seq == 0`) or torn mid-write.
    pub fn read_stable(&self) -> Option<(u32, u8, [VirtualPad; MAX_PADS_PER_INSTANCE], u32)> {
        let seq = self.pad_seq.load(Ordering::Acquire);
        if seq == 0 || seq & 1 != 0 {
            return None;
        }
        let count = (get(&self.pad_count) as usize).min(MAX_PADS_PER_INSTANCE) as u8;
        let claim_mask = get(&self.claim_mask);
        let mut out = [VirtualPad::default(); MAX_PADS_PER_INSTANCE];
        for (dst, src) in out.iter_mut().take(usize::from(count)).zip(&self.pads) {
            *dst = VirtualPad {
                connected: get(&src.connected) != 0,
                buttons: get(&src.buttons),
                left_trigger: get(&src.left_trigger) as u8,
                right_trigger: get(&src.right_trigger) as u8,
                thumb_lx: get(&src.thumb_lx) as i16,
                thumb_ly: get(&src.thumb_ly) as i16,
                thumb_rx: get(&src.thumb_rx) as i16,
                thumb_ry: get(&src.thumb_ry) as i16,
                packet_number: get(&src.packet_number),
                xinput_slot: get(&src.xinput_slot).checked_sub(1).and_then(|k| u8::try_from(k).ok()),
                hid_key: u64::from(get(&src.hid_key_lo)) | (u64::from(get(&src.hid_key_hi)) << 32),
                wgi_id: u64::from(get(&src.wgi_id_lo)) | (u64::from(get(&src.wgi_id_hi)) << 32),
            };
        }
        fence(Ordering::Acquire);
        (self.pad_seq.load(Ordering::Acquire) == seq).then_some((seq, count, out, claim_mask))
    }
}
