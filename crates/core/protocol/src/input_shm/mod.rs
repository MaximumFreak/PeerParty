//! One copy's virtual input: the session host's input hub writes what the copy's
//! assigned controller, keyboard, mouse and wheel are doing into this block, and the
//! hook's input layer (hook/src/input) answers the game's input calls from it.
//!
//! Layout (little-endian), 256 bytes, one 32-bit word each:
//!
//! | offset | field |
//! |---|---|
//! | 0 | magic `PPIN` |
//! | 4 | sequence: odd while being written, even when complete |
//! | 8 | mode (`InputMode`) |
//! | 12 | flags (`INPUT_FLAG_*`) |
//! | 16 | pad: connected, buttons, left trigger, right trigger, thumbs lx, ly, rx, ry, packet number, real XInput slot + 1 (0: none), HID key low, high |
//! | 64 | mouse: active, cursor x, y, motion x, y, wheel, buttons; 1 reserved |
//! | 96 | keyboard: active, 8 words of keys (bit `vk % 32` of word `vk / 32`); 3 reserved |
//! | 144 | wheel: connected, steer, throttle, brake, clutch, buttons; 2 reserved |
//! | 176 | pane projection: dest x, y, w, h, `uv[4]`, compositor hwnd lo/hi, pointer flags; 9 reserved |
//! | 256 | cursor channel (128 bytes, optional): host->hook coalesced move; hook->host cursor shape, hide, clip |
//!
//! Signed values (thumbs, cursor, motion, steer) are their `i32` bits; narrower ones
//! (triggers, pedals, thumbs) take the word's low bits.
//!
//! The pad's state is what the copy's controller is doing, for every input API the hook
//! answers itself. Where the copy's controller can be reached as it is, the pad also
//! says which one: its XInput slot (the hook's XInput calls go to that slot), or its HID
//! device's key (`hid_key`: the game's reads of that device go through untouched). A
//! device with a serial number of its own is keyed by it; one with none, or whose serial
//! another connected device shares (two identical pads), by where it's plugged in
//! (`hid_instance_key`), so neither is taken for the other.
//!
//! The mouse's motion and wheel are running totals (wrapping), not one event's: a
//! reader that misses a publish loses no motion, it takes the difference from the last
//! snapshot it saw (`VirtualMouse::motion_since`).
//!
//! The sequence lock is `shm`'s: one writer makes the sequence odd, writes the words,
//! then makes it even again; a reader that saw the same even sequence before and after
//! its copy has a whole snapshot.

use std::sync::atomic::{AtomicU32, Ordering};

use crate::shm::{SeqLock, map_at};

mod cursor;
mod fast_path;
mod snapshot;
#[cfg(test)]
mod tests;

pub use cursor::{
    CursorBitmapMeta, CursorBitmapSlot, CursorChannel, CursorFeedback, CursorInputView,
};
pub use fast_path::{FastKeyboardBlock, FastMouseBlock, MultiPadWords, MultiPadsBlock};
pub use snapshot::{
    InputMode, InputSnapshot, PaneProjection, VirtualKeyboard, VirtualMouse, VirtualPad,
    VirtualWheel, hid_instance, hid_instance_key, hid_key, kbm_device_key, wgi_stable_id,
};

/// Magic word identifying an input shared-memory header (`b"PPIN"`).
pub const INPUT_MAGIC: u32 = u32::from_le_bytes(*b"PPIN");
/// The core header block's size in bytes.
pub const INPUT_BLOCK_SIZE: usize = 256;
/// Maximum simultaneous controllers routed to a single split-screen instance
/// (XInput exposes ports 0..3; DirectInput / HID / WGI / GameInput / WinMM / Steam Input expose 0..7).
pub const MAX_PADS_PER_INSTANCE: usize = 8;
/// Total shared-memory mapping size per split-screen instance (32 KiB): holds
/// `InputHeader` (0..256), `CursorChannel` (256..384), `FastMouseBlock` (384..448),
/// `FastKeyboardBlock` (448..512), `MultiPadsBlock` (512..1024), `CursorBitmapSlot`
/// (1024..17472), and reserved tail.
pub const INPUT_SHM_SIZE: usize = 32 * 1024;
/// Byte offset of lock-free `FastMouseBlock` (own 64-byte cache line, zero seqlock spin).
pub const FAST_MOUSE_OFFSET: usize = 384;
/// Byte size of `FastMouseBlock`.
pub const FAST_MOUSE_SIZE: usize = 64;
/// Byte offset of lock-free `FastKeyboardBlock` (own 64-byte cache line, zero seqlock spin).
pub const FAST_KB_OFFSET: usize = 448;
/// Byte size of `FastKeyboardBlock`.
pub const FAST_KB_SIZE: usize = 64;
/// Byte offset of `MultiPadsBlock` (up to 8 controllers per instance with own seqlock).
pub const MULTI_PADS_OFFSET: usize = 512;
/// Byte size of `MultiPadsBlock`.
pub const MULTI_PADS_SIZE: usize = 512;
/// `FastMouseBlock::flags` bit: mouse input is active.
pub const MOUSE_FLAG_ACTIVE: u32 = 1 << 0;
/// This pane renders a virtual GPU cursor (≥2 physical mice active in the session).
pub const MOUSE_FLAG_VIRTUAL_CURSOR: u32 = 1 << 1;
/// `FastKeyboardBlock::flags` bit: keyboard input is active.
pub const KB_FLAG_ACTIVE: u32 = 1 << 0;
/// Byte offset of `CursorBitmapSlot` inside the 32 KiB mapping.
pub const CURSOR_BITMAP_OFFSET: usize = 1024;
/// Maximum cursor bitmap width or height in pixels.
pub const CURSOR_BITMAP_MAX_DIM: usize = 64;
/// Maximum pixel count in a `CursorBitmapSlot`.
pub const CURSOR_BITMAP_PIXELS: usize = CURSOR_BITMAP_MAX_DIM * CURSOR_BITMAP_MAX_DIM;
/// Maximum BGRA8 byte size of a cursor bitmap payload.
pub const CURSOR_BITMAP_BYTES: usize = CURSOR_BITMAP_PIXELS * 4;
/// Total byte size of `CursorBitmapSlot` including its 64-byte header.
pub const CURSOR_BITMAP_SLOT_SIZE: usize = 64 + CURSOR_BITMAP_BYTES;
/// `CursorBitmapSlot::flags` bit: bitmap payload is valid.
pub const CURSOR_BMP_VALID: u32 = 1 << 0;
/// The keyboard's keys: one bit per Win32 virtual-key code.
pub const KEY_WORDS: usize = 8;

/// Mouse button bit: left button (`VirtualMouse::buttons`).
pub const MOUSE_LEFT: u32 = 1 << 0;
/// Mouse button bit: right button.
pub const MOUSE_RIGHT: u32 = 1 << 1;
/// Mouse button bit: middle button.
pub const MOUSE_MIDDLE: u32 = 1 << 2;
/// Mouse button bit: side button X1.
pub const MOUSE_X1: u32 = 1 << 3;
/// Mouse button bit: side button X2.
pub const MOUSE_X2: u32 = 1 << 4;

/// `InputHeader::flags` / `InputSnapshot::flags`: this seat was just claimed by an
/// in-game button press, so the hook may replay that press on the game's first reads
/// of its new controller.
pub const INPUT_FLAG_CLAIM_PRESS: u32 = 1 << 0;
/// `InputHeader::flags` / `InputSnapshot::flags`: buttons from an overlay action
/// (closing or swapping seats) are still held, so the hook blocks input while keeping
/// seat tracking up to date.
pub const INPUT_FLAG_PAD_HELD: u32 = 1 << 1;
/// `InputHeader::flags` / `InputSnapshot::flags`: this copy has an open controller port
/// waiting on a physical controller, so legacy startup-probe APIs (XInput, WinMM, Raw
/// Input device enumeration, DirectInput) report a cloaked standby controller at rest
/// instead of unplugged.
pub const INPUT_FLAG_PAD_STANDBY: u32 = 1 << 2;

/// `PaneProjection::flags`: this copy is driven by the real OS pointer, so the hook can
/// project the live hardware cursor directly in-process instead of waiting on host IPC.
pub const POINTER_LIVE_OS: u32 = 1 << 0;
/// `PaneProjection::flags`: the session's compositor window currently holds the
/// foreground (no overlay or Layout Studio open), so a one-shot visible `SetCursorPos`
/// from the game may move the real pointer into its pane.
pub const POINTER_COMPOSITOR_FRONT: u32 = 1 << 1;
/// `PaneProjection::flags`: bit shift for 2-bit clockwise quarter-turn rotation (`0..=3` for 0°/90°/180°/270°).
pub const POINTER_ROTATION_SHIFT: u32 = 2;
/// `PaneProjection::flags`: bit mask for the 2-bit clockwise quarter-turn rotation field.
pub const POINTER_ROTATION_MASK: u32 = 0b11 << POINTER_ROTATION_SHIFT;

/// Byte offset of the bidirectional `CursorChannel` inside the mapped 32 KiB SHM region,
/// past `InputHeader` (`INPUT_BLOCK_SIZE`, 256 bytes).
pub const CURSOR_CHANNEL_OFFSET: usize = 256;
/// Byte size of `CursorChannel`.
pub const CURSOR_CHANNEL_SIZE: usize = 128;

/// Window message (`WM_APP + 0x43`) posted by the hook to `PaneProjection::compositor_hwnd`
/// whenever cursor shape, visibility, or confinement changes, waking the session host at
/// once instead of waiting for the next host tick.
pub const WM_APP_CURSOR: u32 = 0x8043;

/// `CursorFeedback::flags` bit: cursor shape handle is present.
pub const CURSOR_HAS_SHAPE: u32 = 1 << 0;
/// `CursorFeedback::flags` bit: cursor hidden via `ShowCursor`.
pub const CURSOR_HIDDEN_SHOW: u32 = 1 << 1;
/// `CursorFeedback::flags` bit: cursor hidden via `SetCursor(NULL)`.
pub const CURSOR_HIDDEN_SHAPE: u32 = 1 << 2;
/// `CursorFeedback::flags` bit: cursor is clipped by the game.
pub const CURSOR_CLIPPED: u32 = 1 << 3;
/// `CursorFeedback::flags` bit: game is recentering the cursor (relative look mode).
pub const CURSOR_RECENTERING: u32 = 1 << 4;
/// `CursorFeedback::flags` bit: normalized clip rectangle is populated.
pub const CURSOR_HAS_CLIP_RECT: u32 = 1 << 5;
/// `CursorFeedback::flags` bit: hook is coalescing `WM_MOUSEMOVE` via `CursorChannel`.
pub const CURSOR_COALESCING: u32 = 1 << 6;

/// The pad's words, at 16.
#[repr(C)]
pub struct PadWords {
    /// Non-zero when connected.
    pub connected: AtomicU32,
    /// Button bitmask (XInput low 16 bits, extended high 16 bits).
    pub buttons: AtomicU32,
    /// Left trigger axis (`0..=255`).
    pub left_trigger: AtomicU32,
    /// Right trigger axis (`0..=255`).
    pub right_trigger: AtomicU32,
    /// Left stick X (`i16` stored in low bits as `i32`).
    pub thumb_lx: AtomicU32,
    /// Left stick Y (`i16` stored in low bits as `i32`).
    pub thumb_ly: AtomicU32,
    /// Right stick X (`i16` stored in low bits as `i32`).
    pub thumb_rx: AtomicU32,
    /// Right stick Y (`i16` stored in low bits as `i32`).
    pub thumb_ry: AtomicU32,
    /// XInput `dwPacketNumber`.
    pub packet_number: AtomicU32,
    /// `xinput_slot + 1`, 0 for none.
    pub xinput_slot: AtomicU32,
    /// Low 32 bits of the HID device key.
    pub hid_key_lo: AtomicU32,
    /// High 32 bits of the HID device key.
    pub hid_key_hi: AtomicU32,
}

/// The mouse's words, at 64.
#[repr(C)]
pub struct MouseWords {
    /// Non-zero when virtual mouse input is active.
    pub active: AtomicU32,
    /// Cursor X position in client pixels (`i32` bits).
    pub cursor_x: AtomicU32,
    /// Cursor Y position in client pixels (`i32` bits).
    pub cursor_y: AtomicU32,
    /// Wrapping cumulative X delta (`i32` bits).
    pub delta_x: AtomicU32,
    /// Wrapping cumulative Y delta (`i32` bits).
    pub delta_y: AtomicU32,
    /// Wrapping cumulative wheel delta (`i32` bits).
    pub wheel_delta: AtomicU32,
    /// `MOUSE_*` button bitmask.
    pub buttons: AtomicU32,
    /// Reserved alignment padding.
    pub reserved: [AtomicU32; 1],
}

/// The keyboard's words, at 96.
#[repr(C)]
pub struct KeyboardWords {
    /// Non-zero when virtual keyboard input is active.
    pub active: AtomicU32,
    /// Bitmask of pressed Win32 virtual-key codes.
    pub keys: [AtomicU32; KEY_WORDS],
    /// Reserved alignment padding.
    pub reserved: [AtomicU32; 3],
}

/// The wheel's words, at 144.
#[repr(C)]
pub struct WheelWords {
    /// Non-zero when connected.
    pub connected: AtomicU32,
    /// Steering axis (`i32` bits; left negative, right positive).
    pub steer: AtomicU32,
    /// Throttle pedal (`0..=u16::MAX`).
    pub throttle: AtomicU32,
    /// Brake pedal (`0..=u16::MAX`).
    pub brake: AtomicU32,
    /// Clutch pedal (`0..=u16::MAX`).
    pub clutch: AtomicU32,
    /// Wheel button bitmask.
    pub buttons: AtomicU32,
    /// Reserved alignment padding.
    pub reserved: [AtomicU32; 2],
}

/// The pane projection's words, at 176 (44 bytes).
#[repr(C)]
pub struct PaneWords {
    /// Pane left coordinate in compositor pixels (`i32` bits).
    pub dest_x: AtomicU32,
    /// Pane top coordinate in compositor pixels (`i32` bits).
    pub dest_y: AtomicU32,
    /// Pane width in compositor pixels.
    pub dest_w: AtomicU32,
    /// Pane height in compositor pixels.
    pub dest_h: AtomicU32,
    /// Source UV crop `[u0, v0, u1, v1]` encoded as `f32::to_bits`.
    pub uv_bits: [AtomicU32; 4],
    /// Low 32 bits of compositor `HWND`.
    pub compositor_hwnd_lo: AtomicU32,
    /// High 32 bits of compositor `HWND`.
    pub compositor_hwnd_hi: AtomicU32,
    /// `POINTER_*` flags.
    pub flags: AtomicU32,
}

/// The whole block, as both sides see it.
#[repr(C)]
pub struct InputHeader {
    /// Magic word ([`INPUT_MAGIC`]).
    pub magic: AtomicU32,
    /// Sequence lock counter (odd while writing, even when stable).
    pub seq: AtomicU32,
    /// An `InputMode`.
    pub mode: AtomicU32,
    /// `INPUT_FLAG_*` bits.
    pub flags: AtomicU32,
    /// Primary controller state.
    pub pad: PadWords,
    /// Mouse state.
    pub mouse: MouseWords,
    /// Keyboard state.
    pub keyboard: KeyboardWords,
    /// Racing wheel state.
    pub wheel: WheelWords,
    /// Compositor pane projection metadata.
    pub pane: PaneWords,
    /// Reserved words, zero-initialized.
    pub reserved: [AtomicU32; 8],
    /// Primary pad's `non_xinput_slot + 1` (0 for none).
    pub pad_non_xinput_slot: AtomicU32,
}

const _: () = assert!(std::mem::size_of::<InputHeader>() == INPUT_BLOCK_SIZE);
const _: () = assert!(std::mem::align_of::<InputHeader>() == 4);
const _: () = assert!(std::mem::offset_of!(InputHeader, mode) == 8);
const _: () = assert!(std::mem::offset_of!(InputHeader, flags) == 12);
const _: () = assert!(std::mem::offset_of!(InputHeader, pad) == 16);
const _: () = assert!(std::mem::offset_of!(InputHeader, pad.packet_number) == 48);
const _: () = assert!(std::mem::offset_of!(InputHeader, mouse) == 64);
const _: () = assert!(std::mem::offset_of!(InputHeader, mouse.buttons) == 88);
const _: () = assert!(std::mem::offset_of!(InputHeader, keyboard) == 96);
const _: () = assert!(std::mem::offset_of!(InputHeader, keyboard.keys) == 100);
const _: () = assert!(std::mem::offset_of!(InputHeader, wheel) == 144);
const _: () = assert!(std::mem::offset_of!(InputHeader, wheel.buttons) == 164);
const _: () = assert!(std::mem::offset_of!(InputHeader, pane) == 176);
const _: () = assert!(std::mem::offset_of!(InputHeader, reserved) == 220);
const _: () = assert!(std::mem::offset_of!(InputHeader, pad_non_xinput_slot) == 252);

/// Payload word helpers used strictly inside fenced seqlock write/read regions.
fn put(word: &AtomicU32, v: u32) {
    word.store(v, Ordering::Relaxed);
}

fn get(word: &AtomicU32) -> u32 {
    word.load(Ordering::Relaxed)
}

impl PadWords {
    pub(crate) fn write(&self, p: &VirtualPad) {
        put(&self.connected, u32::from(p.connected));
        put(&self.buttons, p.buttons);
        put(&self.left_trigger, p.left_trigger.into());
        put(&self.right_trigger, p.right_trigger.into());
        put(&self.thumb_lx, i32::from(p.thumb_lx) as u32);
        put(&self.thumb_ly, i32::from(p.thumb_ly) as u32);
        put(&self.thumb_rx, i32::from(p.thumb_rx) as u32);
        put(&self.thumb_ry, i32::from(p.thumb_ry) as u32);
        put(&self.packet_number, p.packet_number);
        put(
            &self.xinput_slot,
            p.xinput_slot.map_or(0, |k| u32::from(k) + 1),
        );
        put(&self.hid_key_lo, p.hid_key as u32);
        put(&self.hid_key_hi, (p.hid_key >> 32) as u32);
    }

    pub(crate) fn read(&self, wgi_id: u64) -> VirtualPad {
        VirtualPad {
            connected: get(&self.connected) != 0,
            buttons: get(&self.buttons),
            left_trigger: get(&self.left_trigger) as u8,
            right_trigger: get(&self.right_trigger) as u8,
            thumb_lx: get(&self.thumb_lx) as i16,
            thumb_ly: get(&self.thumb_ly) as i16,
            thumb_rx: get(&self.thumb_rx) as i16,
            thumb_ry: get(&self.thumb_ry) as i16,
            packet_number: get(&self.packet_number),
            xinput_slot: get(&self.xinput_slot)
                .checked_sub(1)
                .and_then(|k| u8::try_from(k).ok()),
            non_xinput_slot: None,
            hid_key: u64::from(get(&self.hid_key_lo)) | (u64::from(get(&self.hid_key_hi)) << 32),
            wgi_id,
        }
    }
}

impl InputHeader {
    /// A zeroed block, for one that isn't shared memory (tests, one process).
    pub fn new() -> InputHeader {
        // SAFETY: every field is an AtomicU32, for which all-zero bytes are valid.
        unsafe { std::mem::zeroed() }
    }

    /// The block at the start of a mapping.
    ///
    /// # Safety
    /// `base` must point to at least `len` bytes that stay mapped, readable and (for a
    /// writer) writable for `'a`, and that other processes touch only through atomic
    /// word accesses (this layout). None when `len` is too short or `base` misaligned.
    pub unsafe fn from_raw<'a>(base: *const u8, len: usize) -> Option<&'a InputHeader> {
        // SAFETY: Caller upholds `map_at`'s validity, lifetime, and atomic-only access invariants.
        unsafe { map_at(base, len, 0) }
    }

    /// The writer's start on a new block: its magic, after everything else is zero.
    pub fn init(&self) {
        self.magic.store(INPUT_MAGIC, Ordering::Release);
    }

    /// The writer's start on a new block in `mode` (set before `magic` so a reader that
    /// maps the block at process start never observes an uninitialized `PassThrough`).
    pub fn init_mode(&self, mode: InputMode) {
        put(&self.mode, mode.as_u32());
        self.magic.store(INPUT_MAGIC, Ordering::Release);
    }

    /// Whether `magic` matches [`INPUT_MAGIC`].
    pub fn valid_magic(&self) -> bool {
        self.magic.load(Ordering::Acquire) == INPUT_MAGIC
    }

    /// The mode now: the one load an input call makes while it passes through. A mode
    /// this build doesn't know passes through (the game keeps its input).
    pub fn mode(&self) -> InputMode {
        InputMode::from_u32(self.mode.load(Ordering::Acquire)).unwrap_or_default()
    }

    /// Writes a snapshot's words (its `seq` aside). Call inside `SeqLock::write`.
    fn set_words(&self, s: &InputSnapshot) {
        put(&self.flags, s.flags);
        self.pad.write(&s.pad);
        put(
            &self.pad_non_xinput_slot,
            s.pad.non_xinput_slot.map_or(0, |k| u32::from(k) + 1),
        );
        let (m, w) = (&s.mouse, &self.mouse);
        put(&w.active, u32::from(m.active));
        put(&w.cursor_x, m.cursor_x as u32);
        put(&w.cursor_y, m.cursor_y as u32);
        put(&w.delta_x, m.delta_x as u32);
        put(&w.delta_y, m.delta_y as u32);
        put(&w.wheel_delta, m.wheel_delta as u32);
        put(&w.buttons, m.buttons);
        let (k, w) = (&s.keyboard, &self.keyboard);
        put(&w.active, u32::from(k.active));
        for (word, v) in w.keys.iter().zip(k.keys) {
            put(word, v);
        }
        let (r, w) = (&s.wheel, &self.wheel);
        put(&w.connected, u32::from(r.connected));
        put(&w.steer, r.steer as u32);
        put(&w.throttle, r.throttle.into());
        put(&w.brake, r.brake.into());
        put(&w.clutch, r.clutch.into());
        put(&w.buttons, r.buttons);
        let (pn, pw) = (&s.pane, &self.pane);
        put(&pw.dest_x, pn.dest_x as u32);
        put(&pw.dest_y, pn.dest_y as u32);
        put(&pw.dest_w, pn.dest_w);
        put(&pw.dest_h, pn.dest_h);
        for (dst, src) in pw.uv_bits.iter().zip(pn.uv_bits) {
            put(dst, src);
        }
        put(&pw.compositor_hwnd_lo, pn.compositor_hwnd as u32);
        put(&pw.compositor_hwnd_hi, (pn.compositor_hwnd >> 32) as u32);
        put(&pw.flags, pn.flags);
        // The mode last with Release: a reader that only checks `mode()` sees the new
        // devices' state with it.
        self.mode.store(s.mode.as_u32(), Ordering::Release);
    }

    /// Reads the snapshot words for `seq`. Call inside `SeqLock::read_once`.
    fn read_words(&self, seq: u32) -> InputSnapshot {
        let (m, k, r, pn) = (&self.mouse, &self.keyboard, &self.wheel, &self.pane);
        let mut keys = [0u32; KEY_WORDS];
        for (v, word) in keys.iter_mut().zip(&k.keys) {
            *v = get(word);
        }
        let mut pad = self.pad.read(0);
        pad.non_xinput_slot = get(&self.pad_non_xinput_slot)
            .checked_sub(1)
            .and_then(|k| u8::try_from(k).ok());
        InputSnapshot {
            seq,
            mode: InputMode::from_u32(get(&self.mode)).unwrap_or_default(),
            flags: get(&self.flags),
            pad,
            pads: [VirtualPad::default(); MAX_PADS_PER_INSTANCE],
            pad_count: 0,
            pad_claim_mask: 0,
            mouse: VirtualMouse {
                active: get(&m.active) != 0,
                cursor_x: get(&m.cursor_x) as i32,
                cursor_y: get(&m.cursor_y) as i32,
                delta_x: get(&m.delta_x) as i32,
                delta_y: get(&m.delta_y) as i32,
                wheel_delta: get(&m.wheel_delta) as i32,
                buttons: get(&m.buttons),
                device_key: 0,
                virtual_cursor: false,
            },
            keyboard: VirtualKeyboard {
                active: get(&k.active) != 0,
                keys,
                device_key: 0,
            },
            wheel: VirtualWheel {
                connected: get(&r.connected) != 0,
                steer: get(&r.steer) as i32,
                throttle: get(&r.throttle) as u16,
                brake: get(&r.brake) as u16,
                clutch: get(&r.clutch) as u16,
                buttons: get(&r.buttons),
            },
            pane: PaneProjection {
                dest_x: get(&pn.dest_x) as i32,
                dest_y: get(&pn.dest_y) as i32,
                dest_w: get(&pn.dest_w),
                dest_h: get(&pn.dest_h),
                uv_bits: [
                    get(&pn.uv_bits[0]),
                    get(&pn.uv_bits[1]),
                    get(&pn.uv_bits[2]),
                    get(&pn.uv_bits[3]),
                ],
                compositor_hwnd: u64::from(get(&pn.compositor_hwnd_lo))
                    | (u64::from(get(&pn.compositor_hwnd_hi)) << 32),
                flags: get(&pn.flags),
            },
        }
    }

    /// Publishes a snapshot (its `seq` is ignored: the block keeps its own). One writer
    /// at a time.
    pub fn publish(&self, snapshot: &InputSnapshot) {
        SeqLock(&self.seq).write(|| self.set_words(snapshot));
    }

    /// A whole snapshot, or None while one is being written or when one was written
    /// during the copy (keep the last, or try again).
    pub fn read_stable(&self) -> Option<InputSnapshot> {
        SeqLock(&self.seq).read_once(false, |seq| self.read_words(seq))
    }

    #[cfg(test)]
    pub(super) fn begin_write(&self) -> u32 {
        SeqLock(&self.seq).begin_write()
    }

    #[cfg(test)]
    pub(super) fn end_write(&self, odd: u32) {
        SeqLock(&self.seq).end_write(odd);
    }

    #[cfg(test)]
    pub(super) fn read(&self) -> InputSnapshot {
        self.read_words(self.seq.load(Ordering::Acquire))
    }

    #[cfg(test)]
    pub(super) fn unchanged_since(&self, snap: &InputSnapshot) -> bool {
        SeqLock(&self.seq).unchanged(snap.seq)
    }
}

impl Default for InputHeader {
    fn default() -> InputHeader {
        InputHeader::new()
    }
}
