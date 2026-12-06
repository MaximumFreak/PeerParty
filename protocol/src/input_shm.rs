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
//! | 176 | pane projection: dest x, y, w, h, uv[4], compositor hwnd lo/hi, pointer flags; 9 reserved |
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

use std::sync::atomic::{AtomicI32, AtomicU32, AtomicU64, Ordering, fence};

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
/// Offset and size of lock-free `FastMouseBlock` (own 64-byte cache line, zero seqlock spin).
pub const FAST_MOUSE_OFFSET: usize = 384;
pub const FAST_MOUSE_SIZE: usize = 64;
/// Offset and size of lock-free `FastKeyboardBlock` (own 64-byte cache line, zero seqlock spin).
pub const FAST_KB_OFFSET: usize = 448;
pub const FAST_KB_SIZE: usize = 64;
/// Offset and size of `MultiPadsBlock` (up to 8 controllers per instance with own seqlock).
pub const MULTI_PADS_OFFSET: usize = 512;
pub const MULTI_PADS_SIZE: usize = 512;
/// `FastMouseBlock::flags` bits.
pub const MOUSE_FLAG_ACTIVE: u32 = 1 << 0;
/// This pane renders a virtual GPU cursor (≥2 physical mice active in the session).
pub const MOUSE_FLAG_VIRTUAL_CURSOR: u32 = 1 << 1;
/// `FastKeyboardBlock::flags` bits.
pub const KB_FLAG_ACTIVE: u32 = 1 << 0;
/// Offset and dimensions of `CursorBitmapSlot` inside the 32 KiB mapping.
pub const CURSOR_BITMAP_OFFSET: usize = 1024;
pub const CURSOR_BITMAP_MAX_DIM: usize = 64;
pub const CURSOR_BITMAP_PIXELS: usize = CURSOR_BITMAP_MAX_DIM * CURSOR_BITMAP_MAX_DIM;
pub const CURSOR_BITMAP_BYTES: usize = CURSOR_BITMAP_PIXELS * 4;
pub const CURSOR_BITMAP_SLOT_SIZE: usize = 64 + CURSOR_BITMAP_BYTES;
/// `CursorBitmapSlot::flags` bits.
pub const CURSOR_BMP_VALID: u32 = 1 << 0;
/// The keyboard's keys: one bit per Win32 virtual-key code.
pub const KEY_WORDS: usize = 8;

/// The mouse's buttons (`VirtualMouse::buttons`).
pub const MOUSE_LEFT: u32 = 1 << 0;
pub const MOUSE_RIGHT: u32 = 1 << 1;
pub const MOUSE_MIDDLE: u32 = 1 << 2;
pub const MOUSE_X1: u32 = 1 << 3;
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

/// Offset and size of the bidirectional `CursorChannel` inside the mapped 4 KiB page,
/// past `InputHeader` (256 bytes).
pub const CURSOR_CHANNEL_OFFSET: usize = 256;
pub const CURSOR_CHANNEL_SIZE: usize = 128;

/// Window message (`WM_APP + 0x43`) posted by the hook to `PaneProjection::compositor_hwnd`
/// whenever cursor shape, visibility, or confinement changes, waking the session host at
/// once instead of waiting for the next host tick.
pub const WM_APP_CURSOR: u32 = 0x8043;

/// `CursorFeedback::flags` bits.
pub const CURSOR_HAS_SHAPE: u32 = 1 << 0;
pub const CURSOR_HIDDEN_SHOW: u32 = 1 << 1;
pub const CURSOR_HIDDEN_SHAPE: u32 = 1 << 2;
pub const CURSOR_CLIPPED: u32 = 1 << 3;
pub const CURSOR_RECENTERING: u32 = 1 << 4;
pub const CURSOR_HAS_CLIP_RECT: u32 = 1 << 5;
pub const CURSOR_COALESCING: u32 = 1 << 6;

/// What the hook does with the game's input calls.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum InputMode {
    /// The game sees the real devices (one copy alone, or no hub yet).
    #[default]
    PassThrough = 0,
    /// The game sees nothing (a copy that's only watched, or the overlay is open).
    BlockAll = 1,
    /// The game sees only this block's devices.
    Virtual = 2,
}

impl InputMode {
    /// The mode a word names, or None for one this build doesn't know.
    pub fn from_u32(v: u32) -> Option<InputMode> {
        Some(match v {
            0 => InputMode::PassThrough,
            1 => InputMode::BlockAll,
            2 => InputMode::Virtual,
            _ => return None,
        })
    }

    pub fn as_u32(self) -> u32 {
        self as u32
    }
}

/// The copy's controller, as XInput describes one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct VirtualPad {
    pub connected: bool,
    /// XInput's `wButtons` in the low 16 bits; buttons XInput has no bit for (the guide
    /// button's own, paddles, a touchpad press) in the high 16.
    pub buttons: u32,
    pub left_trigger: u8,
    pub right_trigger: u8,
    pub thumb_lx: i16,
    pub thumb_ly: i16,
    pub thumb_rx: i16,
    pub thumb_ry: i16,
    /// XInput's `dwPacketNumber`: changes whenever the state does.
    pub packet_number: u32,
    /// The real XInput slot this controller is (system-wide), when it is one.
    pub xinput_slot: Option<u8>,
    /// Its HID device's key (`hid_key`), 0 when it isn't one or can't be told apart.
    pub hid_key: u64,
    /// Stable `Windows.Gaming.Input` device identifier (`wgi_stable_id`, 0 when none).
    /// Enables deterministic matching for Xbox / GIP controllers #1..#16 (including >4
    /// XInput overflow pads).
    pub wgi_id: u64,
}

/// A HID device's key, the same in the launcher and in the game: its vendor, product and
/// serial number (case aside). Never 0, which means none.
pub fn hid_key(vid: u16, pid: u16, serial: &str) -> u64 {
    // FNV-1a, 64-bit.
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let text = format!("{vid:04x}:{pid:04x}:{}", serial.trim().to_lowercase());
    for b in text.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h.max(1)
}

/// The part of a HID device interface path (`\\?\HID#VID_054C&PID_0CE6&MI_03&Col01#8&3a1b2c&0&0001#{guid}`)
/// that names the physical device where it's plugged in, the same for each of its
/// top-level collections and whoever reads the path (the session's own scan, Raw Input,
/// DirectInput, the game's CreateFile): the device id without its collection, and (only
/// when the path carries a `&ColNN` multi-collection suffix) the instance id without the
/// trailing collection ordinal, lower case. Single-collection devices (such as XInput
/// `&IG_XX` interfaces) keep their full instance id so identical pads on shared hubs or
/// wireless receivers never collapse to the same key. None for a path that isn't a HID one.
pub fn hid_instance(path: &str) -> Option<String> {
    let lower = path.trim_end_matches('\0').to_ascii_lowercase();
    let rest = lower.strip_prefix(r"\\?\").or_else(|| lower.strip_prefix(r"\\.\")).unwrap_or(&lower);
    let mut parts = rest.split('#');
    if parts.next()? != "hid" {
        return None;
    }
    let raw_device: Vec<&str> = parts.next()?.split('&').filter(|p| !p.is_empty()).collect();
    let has_col = raw_device.iter().any(|p| p.starts_with("col"));
    let device: Vec<&str> = raw_device.into_iter().filter(|p| !p.starts_with("col")).collect();
    let mut instance: Vec<&str> = parts.next()?.split('&').collect();
    if device.is_empty() || instance.iter().all(|p| p.is_empty()) {
        return None;
    }
    if has_col && instance.len() > 1 {
        instance.pop();
    }
    Some(format!("{}#{}", device.join("&"), instance.join("&")))
}

/// Stable 64-bit FNV-1a identifier for a `Windows.Gaming.Input` device (shared between
/// launcher `WgiPads` and hook `wgi.rs`, never 0). Uses `IRawGameController2::NonRoamableId`
/// when available, falling back to `(vid, pid, ordinal)`.
pub fn wgi_stable_id(non_roamable_id: &str, vid: u16, pid: u16, ordinal: usize) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let feed = |h: &mut u64, bytes: &[u8]| {
        for &b in bytes {
            *h ^= u64::from(b);
            *h = h.wrapping_mul(0x0100_0000_01b3);
        }
    };
    let trimmed = non_roamable_id.trim();
    if !trimmed.is_empty() {
        feed(&mut h, b"wgi:");
        feed(&mut h, trimmed.as_bytes());
    } else {
        feed(&mut h, b"wgi-ord:");
        feed(&mut h, &vid.to_le_bytes());
        feed(&mut h, &pid.to_le_bytes());
        feed(&mut h, &(ordinal as u32).to_le_bytes());
    }
    if h == 0 { 1 } else { h }
}

/// Stable 64-bit FNV-1a key for a Raw Input keyboard or mouse device interface path
/// (`RIDI_DEVICENAME`), identical in launcher and hook (never 0 for a non-empty path).
/// Normalizes prefix (`\\?\` / `\\.\`), ASCII case, and trailing NULs; strips the
/// trailing interface GUID so the same physical port hashes consistently.
pub fn kbm_device_key(path: &str) -> u64 {
    let trimmed = path.trim_end_matches('\0').trim();
    if trimmed.is_empty() {
        return 0;
    }
    let lower = trimmed.to_ascii_lowercase();
    let rest = lower.strip_prefix(r"\\?\").or_else(|| lower.strip_prefix(r"\\.\")).unwrap_or(&lower);
    let core = match rest.rfind("#{") {
        Some(at) => &rest[..at],
        None => rest,
    };
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in b"kbm:".iter().chain(core.as_bytes()) {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h.max(1)
}

/// A HID device's key by where it's plugged in (`hid_instance`), for one without a
/// serial number of its own: never equal to a serial one (`hid_key`), never 0.
pub fn hid_instance_key(vid: u16, pid: u16, path: &str) -> Option<u64> {
    let instance = hid_instance(path)?;
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in format!("{vid:04x}:{pid:04x}@{instance}").bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    Some(h.max(1))
}

impl VirtualPad {
    /// The buttons XInput knows (`XINPUT_GAMEPAD::wButtons`).
    pub fn xinput_buttons(&self) -> u16 {
        self.buttons as u16
    }

    /// The buttons XInput has no bit for.
    pub fn extra_buttons(&self) -> u16 {
        (self.buttons >> 16) as u16
    }
}

/// The copy's mouse.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct VirtualMouse {
    pub active: bool,
    /// Where the copy's cursor is, in its client pixels.
    pub cursor_x: i32,
    pub cursor_y: i32,
    /// Motion and wheel so far, running totals that wrap (`motion_since`).
    pub delta_x: i32,
    pub delta_y: i32,
    pub wheel_delta: i32,
    /// `MOUSE_*`.
    pub buttons: u32,
    /// Pinned physical mouse key (`kbm_device_key`), or `0` for shared/any mouse.
    pub device_key: u64,
    /// Whether this mouse uses a compositor-rendered virtual cursor (≥2 mice active).
    pub virtual_cursor: bool,
}

impl VirtualMouse {
    /// The motion (x, y) and wheel between an earlier snapshot and this one.
    pub fn motion_since(&self, earlier: &VirtualMouse) -> (i32, i32, i32) {
        (self.delta_x.wrapping_sub(earlier.delta_x), self.delta_y.wrapping_sub(earlier.delta_y), self.wheel_delta.wrapping_sub(earlier.wheel_delta))
    }

    pub fn is_down(&self, button: u32) -> bool {
        self.buttons & button != 0
    }
}

/// The copy's keyboard: which keys are down.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct VirtualKeyboard {
    pub active: bool,
    /// Bit `vk % 32` of word `vk / 32` for each Win32 virtual-key code.
    pub keys: [u32; KEY_WORDS],
    /// Pinned physical keyboard key (`kbm_device_key`), or `0` for shared/any keyboard.
    pub device_key: u64,
}

impl VirtualKeyboard {
    pub fn is_down(&self, vk: u8) -> bool {
        self.keys[usize::from(vk >> 5)] & (1 << (vk & 31)) != 0
    }

    pub fn set(&mut self, vk: u8, down: bool) {
        let (word, bit) = (&mut self.keys[usize::from(vk >> 5)], 1u32 << (vk & 31));
        if down {
            *word |= bit;
        } else {
            *word &= !bit;
        }
    }
}

/// The copy's wheel and pedals.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct VirtualWheel {
    pub connected: bool,
    /// Left negative, right positive.
    pub steer: i32,
    /// Pedals, 0 released to `u16::MAX` pressed all the way.
    pub throttle: u16,
    pub brake: u16,
    pub clutch: u16,
    pub buttons: u32,
}

/// Where this copy's frames sit on screen (compositor physical pixels) and which UV
/// sub-rect they sample, so the hook can map between the live OS hardware pointer and
/// the game's client pixels in-process with zero IPC latency.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct PaneProjection {
    pub dest_x: i32,
    pub dest_y: i32,
    pub dest_w: u32,
    pub dest_h: u32,
    /// `f32::to_bits` of `[u0, v0, u1, v1]`; all-zero means `[0.0, 0.0, 1.0, 1.0]`.
    pub uv_bits: [u32; 4],
    /// Session compositor HWND (`0` when none), for instant `WM_APP_CURSOR` wakeups.
    pub compositor_hwnd: u64,
    /// `POINTER_*` flags.
    pub flags: u32,
}

impl PaneProjection {
    pub fn uv_to_bits(uv: [f32; 4]) -> [u32; 4] {
        [uv[0].to_bits(), uv[1].to_bits(), uv[2].to_bits(), uv[3].to_bits()]
    }

    /// Source UV sub-rectangle `[u0, v0, u1, v1]` in `0.0..=1.0`.
    pub fn uv(&self) -> [f32; 4] {
        if self.uv_bits == [0; 4] {
            [0.0, 0.0, 1.0, 1.0]
        } else {
            self.uv_bits.map(f32::from_bits)
        }
    }

    pub fn live_os(&self) -> bool {
        self.flags & POINTER_LIVE_OS != 0 && self.dest_w > 0 && self.dest_h > 0
    }

    pub fn compositor_front(&self) -> bool {
        self.flags & POINTER_COMPOSITOR_FRONT != 0
    }

    /// Projects a physical screen point `(sx, sy)` on the compositor into game client
    /// pixels `(0..cw, 0..ch)`.
    pub fn project_to_client(&self, sx: i32, sy: i32, cw: u32, ch: u32) -> Option<(i32, i32)> {
        if self.dest_w == 0 || self.dest_h == 0 || cw == 0 || ch == 0 {
            return None;
        }
        let uv = self.uv();
        if !uv.iter().all(|v| v.is_finite()) {
            return None;
        }
        let rx = ((f64::from(sx) - f64::from(self.dest_x)) / f64::from(self.dest_w)).clamp(0.0, 1.0);
        let ry = ((f64::from(sy) - f64::from(self.dest_y)) / f64::from(self.dest_h)).clamp(0.0, 1.0);
        let u = f64::from(uv[0]) + rx * f64::from(uv[2] - uv[0]);
        let v = f64::from(uv[1]) + ry * f64::from(uv[3] - uv[1]);
        let gx = (u * f64::from(cw)).floor().clamp(0.0, f64::from(cw - 1)) as i32;
        let gy = (v * f64::from(ch)).floor().clamp(0.0, f64::from(ch - 1)) as i32;
        Some((gx, gy))
    }

    /// Inverse of `project_to_client`: maps a game client pixel `(gx, gy)` back to
    /// physical screen coordinates inside the compositor's drawn frame rect.
    pub fn unproject_from_client(&self, gx: i32, gy: i32, cw: u32, ch: u32) -> Option<(i32, i32)> {
        if self.dest_w == 0 || self.dest_h == 0 || cw == 0 || ch == 0 {
            return None;
        }
        let uv = self.uv();
        if !uv.iter().all(|v| v.is_finite()) {
            return None;
        }
        let uw = f64::from(uv[2] - uv[0]);
        let vh = f64::from(uv[3] - uv[1]);
        if !(uw > 1e-6 && vh > 1e-6) {
            return None;
        }
        let u = (f64::from(gx) + 0.5) / f64::from(cw);
        let v = (f64::from(gy) + 0.5) / f64::from(ch);
        let rx = ((u - f64::from(uv[0])) / uw).clamp(0.0, 1.0);
        let ry = ((v - f64::from(uv[1])) / vh).clamp(0.0, 1.0);
        let max_x = f64::from(self.dest_w - 1);
        let max_y = f64::from(self.dest_h - 1);
        let sx = self.dest_x.saturating_add((rx * f64::from(self.dest_w)).floor().clamp(0.0, max_x) as i32);
        let sy = self.dest_y.saturating_add((ry * f64::from(self.dest_h)).floor().clamp(0.0, max_y) as i32);
        Some((sx, sy))
    }

    /// Maps a normalized game client clip rect `[left, top, right, bottom]` in `0.0..=1.0`
    /// to a physical screen rect `[left, top, right, bottom]` clamped inside `dest`.
    pub fn project_clip_rect(&self, norm: [f32; 4]) -> Option<[i32; 4]> {
        if self.dest_w == 0 || self.dest_h == 0 || !norm.iter().all(|v| v.is_finite()) {
            return None;
        }
        let uv = self.uv();
        if !uv.iter().all(|v| v.is_finite()) {
            return None;
        }
        let uw = f64::from(uv[2] - uv[0]);
        let vh = f64::from(uv[3] - uv[1]);
        if !(uw > 1e-6 && vh > 1e-6) {
            return None;
        }
        let max_r = (i64::from(self.dest_x) + i64::from(self.dest_w)).min(i64::from(i32::MAX)) as i32;
        let max_b = (i64::from(self.dest_y) + i64::from(self.dest_h)).min(i64::from(i32::MAX)) as i32;
        if max_r <= self.dest_x || max_b <= self.dest_y {
            return None;
        }
        let map_x = |u: f32| {
            let rx = ((f64::from(u) - f64::from(uv[0])) / uw).clamp(0.0, 1.0);
            self.dest_x.saturating_add((rx * f64::from(self.dest_w)).round() as i32)
        };
        let map_y = |v: f32| {
            let ry = ((f64::from(v) - f64::from(uv[1])) / vh).clamp(0.0, 1.0);
            self.dest_y.saturating_add((ry * f64::from(self.dest_h)).round() as i32)
        };
        let l = map_x(norm[0].min(norm[2]));
        let t = map_y(norm[1].min(norm[3]));
        let r = map_x(norm[0].max(norm[2])).max(l.saturating_add(1));
        let b = map_y(norm[1].max(norm[3])).max(t.saturating_add(1));
        Some([l.clamp(self.dest_x, max_r - 1), t.clamp(self.dest_y, max_b - 1), r.clamp(self.dest_x + 1, max_r), b.clamp(self.dest_y + 1, max_b)])
    }
}

/// The block's words at one moment (one `InputHeader::read_stable`), or what a writer
/// publishes (its `seq` is the block's own, and ignored).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct InputSnapshot {
    pub seq: u32,
    pub mode: InputMode,
    pub flags: u32,
    /// Primary controller (port 0), kept in sync with `pads[0]` for single-pad callers.
    pub pad: VirtualPad,
    /// All controller ports routed to this copy (`0..pad_count`, up to 8).
    pub pads: [VirtualPad; MAX_PADS_PER_INSTANCE],
    /// Number of active ports in `pads` (`0..=8`; 0 falls back to `pad` for legacy tests).
    pub pad_count: u8,
    /// Bit `port` is set when port `port` is carrying a first-use claim press.
    pub pad_claim_mask: u32,
    pub mouse: VirtualMouse,
    pub keyboard: VirtualKeyboard,
    pub wheel: VirtualWheel,
    pub pane: PaneProjection,
}

impl InputSnapshot {
    /// Populates `pads`, `pad_count`, and mirrors `pads[0]` into `pad`.
    pub fn with_pads(mut self, list: &[VirtualPad]) -> Self {
        let n = list.len().min(MAX_PADS_PER_INSTANCE);
        self.pads = [VirtualPad::default(); MAX_PADS_PER_INSTANCE];
        for (dst, src) in self.pads.iter_mut().zip(list.iter().take(n)) {
            *dst = *src;
        }
        self.pad_count = n as u8;
        self.pad = if n > 0 { self.pads[0] } else { VirtualPad::default() };
        self
    }

    /// Number of controller ports configured on this copy (honors legacy single-`pad` snapshots).
    pub fn effective_pad_count(&self) -> usize {
        let n = usize::from(self.pad_count).min(MAX_PADS_PER_INSTANCE);
        if n > 0 { n } else { usize::from(self.pad.connected) }
    }

    /// Controller at in-game `port` (`0..MAX_PADS_PER_INSTANCE`), if present.
    pub fn pad_at(&self, port: usize) -> Option<&VirtualPad> {
        if port >= MAX_PADS_PER_INSTANCE {
            return None;
        }
        let n = usize::from(self.pad_count).min(MAX_PADS_PER_INSTANCE);
        if n > 0 {
            (port < n).then_some(&self.pads[port])
        } else if port == 0 && self.pad.connected {
            Some(&self.pad)
        } else {
            None
        }
    }

    /// Whether any controller port on this copy is currently connected.
    pub fn any_pad_connected(&self) -> bool {
        (0..self.effective_pad_count()).any(|i| self.pad_at(i).is_some_and(|p| p.connected))
    }

    /// Whether this copy's unseated controller port is in cloaked standby mode.
    pub fn is_pad_standby(&self) -> bool {
        self.flags & INPUT_FLAG_PAD_STANDBY != 0
    }

    /// Port index of the connected pad matching `hid_key`, if any.
    pub fn port_for_hid(&self, key: u64) -> Option<usize> {
        if key == 0 {
            return None;
        }
        (0..self.effective_pad_count()).find(|&i| self.pad_at(i).is_some_and(|p| p.connected && p.hid_key == key))
    }

    /// Port index of the connected pad matching `wgi_id`, if any.
    pub fn port_for_wgi(&self, id: u64) -> Option<usize> {
        if id == 0 {
            return None;
        }
        (0..self.effective_pad_count()).find(|&i| self.pad_at(i).is_some_and(|p| p.connected && p.wgi_id == id))
    }

    /// Port index of the connected pad matching real XInput slot `slot`, if any.
    pub fn port_for_xinput(&self, slot: u8) -> Option<usize> {
        (0..self.effective_pad_count()).find(|&i| self.pad_at(i).is_some_and(|p| p.connected && p.xinput_slot == Some(slot)))
    }

    /// Whether port `port` currently has a first-use claim press active.
    pub fn port_claim_press(&self, port: usize) -> bool {
        if port >= MAX_PADS_PER_INSTANCE {
            return false;
        }
        (self.pad_claim_mask & (1u32 << port) != 0) || (port == 0 && self.flags & INPUT_FLAG_CLAIM_PRESS != 0)
    }
}

/// The pad's words, at 16.
#[repr(C)]
pub struct PadWords {
    pub connected: AtomicU32,
    pub buttons: AtomicU32,
    pub left_trigger: AtomicU32,
    pub right_trigger: AtomicU32,
    pub thumb_lx: AtomicU32,
    pub thumb_ly: AtomicU32,
    pub thumb_rx: AtomicU32,
    pub thumb_ry: AtomicU32,
    pub packet_number: AtomicU32,
    /// `xinput_slot + 1`, 0 for none.
    pub xinput_slot: AtomicU32,
    pub hid_key_lo: AtomicU32,
    pub hid_key_hi: AtomicU32,
}

/// The mouse's words, at 64.
#[repr(C)]
pub struct MouseWords {
    pub active: AtomicU32,
    pub cursor_x: AtomicU32,
    pub cursor_y: AtomicU32,
    pub delta_x: AtomicU32,
    pub delta_y: AtomicU32,
    pub wheel_delta: AtomicU32,
    pub buttons: AtomicU32,
    pub reserved: [AtomicU32; 1],
}

/// The keyboard's words, at 96.
#[repr(C)]
pub struct KeyboardWords {
    pub active: AtomicU32,
    pub keys: [AtomicU32; KEY_WORDS],
    pub reserved: [AtomicU32; 3],
}

/// The wheel's words, at 144.
#[repr(C)]
pub struct WheelWords {
    pub connected: AtomicU32,
    pub steer: AtomicU32,
    pub throttle: AtomicU32,
    pub brake: AtomicU32,
    pub clutch: AtomicU32,
    pub buttons: AtomicU32,
    pub reserved: [AtomicU32; 2],
}

/// The pane projection's words, at 176 (44 bytes).
#[repr(C)]
pub struct PaneWords {
    pub dest_x: AtomicU32,
    pub dest_y: AtomicU32,
    pub dest_w: AtomicU32,
    pub dest_h: AtomicU32,
    pub uv_bits: [AtomicU32; 4],
    pub compositor_hwnd_lo: AtomicU32,
    pub compositor_hwnd_hi: AtomicU32,
    pub flags: AtomicU32,
}

/// The whole block, as both sides see it.
#[repr(C)]
pub struct InputHeader {
    pub magic: AtomicU32,
    pub seq: AtomicU32,
    /// An `InputMode`.
    pub mode: AtomicU32,
    pub flags: AtomicU32,
    pub pad: PadWords,
    pub mouse: MouseWords,
    pub keyboard: KeyboardWords,
    pub wheel: WheelWords,
    pub pane: PaneWords,
    pub reserved: [AtomicU32; 9],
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
    pub fn clip_norm(&self) -> Option<[f32; 4]> {
        (self.flags & CURSOR_HAS_CLIP_RECT != 0).then(|| self.clip_bits.map(f32::from_bits))
    }

    pub fn has_shape(&self) -> bool {
        self.flags & CURSOR_HAS_SHAPE != 0
    }

    pub fn hidden_show(&self) -> bool {
        self.flags & CURSOR_HIDDEN_SHOW != 0
    }

    pub fn hidden_shape(&self) -> bool {
        self.flags & CURSOR_HIDDEN_SHAPE != 0
    }

    pub fn clipped(&self) -> bool {
        self.flags & CURSOR_CLIPPED != 0
    }

    pub fn recentering(&self) -> bool {
        self.flags & CURSOR_RECENTERING != 0
    }

    pub fn coalescing(&self) -> bool {
        self.flags & CURSOR_COALESCING != 0
    }
}

/// Bidirectional lock-free cursor & coalesced-move channel sitting at offset 256 of the
/// 4 KiB `InputBlock` mapping. Split across two 64-byte cache lines so host writes and
/// hook writes never false-share.
#[repr(C)]
pub struct CursorChannel {
    // --- Cache line 0 (offset 256..320): Host writes, Hook reads ---
    pub move_seq: AtomicU32,
    pub move_wparam: AtomicU32,
    pub move_client_x: AtomicU32,
    pub move_client_y: AtomicU32,
    pub _host_pad: [AtomicU32; 12],
    // --- Cache line 1 (offset 320..384): Hook writes, Host reads ---
    pub move_acked: AtomicU32,
    /// Odd while hook is writing `cursor_*` fields, even when stable (seqlock).
    pub cursor_seq: AtomicU32,
    pub cursor_handle_lo: AtomicU32,
    pub cursor_handle_hi: AtomicU32,
    pub cursor_flags: AtomicU32,
    pub clip_bits: [AtomicU32; 4],
    /// Monotonic generation bumped when `SetCursor` sets a new shape (even if handle
    /// value was reused after `DestroyCursor`).
    pub shape_gen: AtomicU32,
    /// Separate atomic bit set once `focus_proc` starts acknowledging coalesced moves
    /// (written without touching `cursor_seq`).
    pub coalescing: AtomicU32,
    pub _hook_pad: [AtomicU32; 5],
}

const _: () = assert!(std::mem::size_of::<CursorChannel>() == CURSOR_CHANNEL_SIZE);
const _: () = assert!(std::mem::offset_of!(CursorChannel, move_acked) == 64);

impl CursorChannel {
    /// A zeroed channel (tests).
    pub fn new() -> CursorChannel {
        unsafe { std::mem::zeroed() }
    }

    /// Borrows the channel from the base of a 4 KiB `InputBlock` mapping.
    ///
    /// # Safety
    /// Same requirements as `InputHeader::from_raw`.
    pub unsafe fn from_mapping<'a>(base: *const u8, len: usize) -> Option<&'a CursorChannel> {
        if base.is_null() || len < CURSOR_CHANNEL_OFFSET + CURSOR_CHANNEL_SIZE {
            return None;
        }
        let ptr = unsafe { base.add(CURSOR_CHANNEL_OFFSET) };
        if ptr.align_offset(std::mem::align_of::<CursorChannel>()) != 0 {
            return None;
        }
        Some(unsafe { &*(ptr as *const CursorChannel) })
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
        (self.move_client_x.load(Ordering::Relaxed) as i32, self.move_client_y.load(Ordering::Relaxed) as i32)
    }

    /// Hook: publishes cursor state (`handle`, `flags`, `clip_bits`, `shape_gen`) via
    /// seqlock on `cursor_seq`. Single writer (serialized by the hook's cursor mutex).
    pub fn publish_feedback(&self, fb: &CursorFeedback, shape_gen: u32) {
        let odd = self.cursor_seq.load(Ordering::Acquire).wrapping_add(1) | 1;
        self.cursor_seq.store(odd, Ordering::Release);
        fence(Ordering::Release);
        put(&self.cursor_handle_lo, fb.handle as u32);
        put(&self.cursor_handle_hi, (fb.handle >> 32) as u32);
        put(&self.cursor_flags, fb.flags);
        for (dst, src) in self.clip_bits.iter().zip(fb.clip_bits) {
            put(dst, src);
        }
        put(&self.shape_gen, shape_gen);
        self.cursor_seq.store(odd.wrapping_add(1), Ordering::Release);
    }

    /// Host: reads a tear-free cursor feedback snapshot and its shape generation, or
    /// `None` if never published (`seq == 0`) or torn mid-write.
    pub fn read_feedback(&self) -> Option<(CursorFeedback, u32)> {
        for _ in 0..8 {
            let seq = self.cursor_seq.load(Ordering::Acquire);
            if seq == 0 {
                return None;
            }
            if seq & 1 != 0 {
                std::hint::spin_loop();
                continue;
            }
            let handle = u64::from(get(&self.cursor_handle_lo)) | (u64::from(get(&self.cursor_handle_hi)) << 32);
            let mut flags = get(&self.cursor_flags);
            if self.coalescing.load(Ordering::Relaxed) != 0 {
                flags |= CURSOR_COALESCING;
            }
            let clip_bits = [get(&self.clip_bits[0]), get(&self.clip_bits[1]), get(&self.clip_bits[2]), get(&self.clip_bits[3])];
            let shape_gen = get(&self.shape_gen);
            fence(Ordering::Acquire);
            if self.cursor_seq.load(Ordering::Acquire) == seq {
                return Some((CursorFeedback { seq, handle, flags, clip_bits }, shape_gen));
            }
        }
        None
    }
}

impl Default for CursorChannel {
    fn default() -> CursorChannel {
        CursorChannel::new()
    }
}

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

/// Metadata for a captured RGBA/BGRA game cursor bitmap in `CursorBitmapSlot`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct CursorBitmapMeta {
    pub shape_gen: u32,
    pub width: u32,
    pub height: u32,
    pub hotspot_x: i32,
    pub hotspot_y: i32,
    pub flags: u32,
}

impl CursorBitmapMeta {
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
    pub shape_gen: AtomicU32,
    pub width: AtomicU32,
    pub height: AtomicU32,
    pub hotspot_x: AtomicU32,
    pub hotspot_y: AtomicU32,
    pub flags: AtomicU32,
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
        if base.is_null() || len < CURSOR_BITMAP_OFFSET + CURSOR_BITMAP_SLOT_SIZE {
            return None;
        }
        let ptr = unsafe { base.add(CURSOR_BITMAP_OFFSET) };
        if ptr.align_offset(std::mem::align_of::<CursorBitmapSlot>()) != 0 {
            return None;
        }
        Some(unsafe { &*(ptr as *const CursorBitmapSlot) })
    }

    /// Fast lock-free check of the last published `shape_gen` (0 when none/cleared).
    pub fn current_shape_gen(&self) -> u32 {
        self.shape_gen.load(Ordering::Acquire)
    }

    /// Hook: publishes a `width x height` BGRA8 cursor bitmap (clamped to 64x64) via
    /// seqlock. Single writer (serialized by the hook's cursor state).
    pub fn publish(&self, shape_gen: u32, width: u32, height: u32, hotspot_x: i32, hotspot_y: i32, bgra: &[u8]) {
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
        let odd = self.bmp_seq.load(Ordering::Acquire).wrapping_add(1) | 1;
        self.bmp_seq.store(odd, Ordering::Release);
        fence(Ordering::Release);
        put(&self.width, width);
        put(&self.height, height);
        put(&self.hotspot_x, hotspot_x as u32);
        put(&self.hotspot_y, hotspot_y as u32);
        put(&self.flags, CURSOR_BMP_VALID);
        for (dst, chunk) in self.pixels[..count].iter().zip(bgra.chunks_exact(4)) {
            let word = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            dst.store(word, Ordering::Relaxed);
        }
        put(&self.shape_gen, shape_gen);
        fence(Ordering::Release);
        self.bmp_seq.store(odd.wrapping_add(1), Ordering::Release);
    }

    /// Hook: marks the bitmap slot empty (e.g., `SetCursor(NULL)`).
    pub fn clear(&self, shape_gen: u32) {
        let odd = self.bmp_seq.load(Ordering::Acquire).wrapping_add(1) | 1;
        self.bmp_seq.store(odd, Ordering::Release);
        fence(Ordering::Release);
        put(&self.width, 0);
        put(&self.height, 0);
        put(&self.hotspot_x, 0);
        put(&self.hotspot_y, 0);
        put(&self.flags, 0);
        put(&self.shape_gen, shape_gen);
        fence(Ordering::Release);
        self.bmp_seq.store(odd.wrapping_add(1), Ordering::Release);
    }

    /// Host: reads a tear-free cursor bitmap into `out` (BGRA8 bytes, `width * height * 4`).
    /// Returns `None` if never published, cleared/invalid, or mid-write.
    pub fn read_into(&self, out: &mut Vec<u8>) -> Option<CursorBitmapMeta> {
        for _ in 0..8 {
            let seq = self.bmp_seq.load(Ordering::Acquire);
            if seq == 0 {
                return None;
            }
            if seq & 1 != 0 {
                std::hint::spin_loop();
                continue;
            }
            let meta = CursorBitmapMeta {
                shape_gen: get(&self.shape_gen),
                width: get(&self.width),
                height: get(&self.height),
                hotspot_x: get(&self.hotspot_x) as i32,
                hotspot_y: get(&self.hotspot_y) as i32,
                flags: get(&self.flags),
            };
            if !meta.valid() {
                fence(Ordering::Acquire);
                if self.bmp_seq.load(Ordering::Acquire) == seq {
                    out.clear();
                    return None;
                }
                continue;
            }
            let count = (meta.width as usize) * (meta.height as usize);
            out.clear();
            out.reserve(count * 4);
            for src in &self.pixels[..count] {
                out.extend_from_slice(&src.load(Ordering::Relaxed).to_le_bytes());
            }
            fence(Ordering::Acquire);
            if self.bmp_seq.load(Ordering::Acquire) == seq {
                return Some(meta);
            }
        }
        None
    }
}

/// Payload word helpers used strictly inside fenced seqlock write/read regions.
fn put(word: &AtomicU32, v: u32) {
    word.store(v, Ordering::Relaxed);
}

fn get(word: &AtomicU32) -> u32 {
    word.load(Ordering::Relaxed)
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
        if base.is_null() || len < INPUT_BLOCK_SIZE || base.align_offset(std::mem::align_of::<InputHeader>()) != 0 {
            return None;
        }
        // SAFETY: the caller's promise, and the checks above.
        Some(unsafe { &*(base as *const InputHeader) })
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

    pub fn valid_magic(&self) -> bool {
        self.magic.load(Ordering::Acquire) == INPUT_MAGIC
    }

    /// The mode now: the one load an input call makes while it passes through. A mode
    /// this build doesn't know passes through (the game keeps its input).
    pub fn mode(&self) -> InputMode {
        InputMode::from_u32(get(&self.mode)).unwrap_or_default()
    }

    /// Marks a snapshot as being written; returns the odd sequence to give `end_write`.
    /// A sequence left odd by a writer that died mid-write moves on to the next odd one.
    fn begin_write(&self) -> u32 {
        let odd = self.seq.load(Ordering::Acquire).wrapping_add(1) | 1;
        self.seq.store(odd, Ordering::Release);
        fence(Ordering::Release);
        odd
    }

    /// Marks the snapshot begun at `odd` as complete.
    fn end_write(&self, odd: u32) {
        self.seq.store(odd.wrapping_add(1), Ordering::Release);
    }

    /// Writes a snapshot's words (its `seq` aside). Call between `begin_write` and
    /// `end_write`.
    fn set_words(&self, s: &InputSnapshot) {
        put(&self.flags, s.flags);
        let (p, w) = (&s.pad, &self.pad);
        put(&w.connected, u32::from(p.connected));
        put(&w.buttons, p.buttons);
        put(&w.left_trigger, p.left_trigger.into());
        put(&w.right_trigger, p.right_trigger.into());
        put(&w.thumb_lx, i32::from(p.thumb_lx) as u32);
        put(&w.thumb_ly, i32::from(p.thumb_ly) as u32);
        put(&w.thumb_rx, i32::from(p.thumb_rx) as u32);
        put(&w.thumb_ry, i32::from(p.thumb_ry) as u32);
        put(&w.packet_number, p.packet_number);
        put(&w.xinput_slot, p.xinput_slot.map_or(0, |k| u32::from(k) + 1));
        put(&w.hid_key_lo, p.hid_key as u32);
        put(&w.hid_key_hi, (p.hid_key >> 32) as u32);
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
        // The mode last: a reader that only checks it sees the new devices' state with it.
        put(&self.mode, s.mode.as_u32());
    }

    /// The words now, whether or not they're mid-change.
    fn read(&self) -> InputSnapshot {
        let seq = self.seq.load(Ordering::Acquire);
        let (p, m, k, r, pn) = (&self.pad, &self.mouse, &self.keyboard, &self.wheel, &self.pane);
        let mut keys = [0u32; KEY_WORDS];
        for (v, word) in keys.iter_mut().zip(&k.keys) {
            *v = get(word);
        }
        let pad = VirtualPad {
            connected: get(&p.connected) != 0,
            buttons: get(&p.buttons),
            left_trigger: get(&p.left_trigger) as u8,
            right_trigger: get(&p.right_trigger) as u8,
            thumb_lx: get(&p.thumb_lx) as i16,
            thumb_ly: get(&p.thumb_ly) as i16,
            thumb_rx: get(&p.thumb_rx) as i16,
            thumb_ry: get(&p.thumb_ry) as i16,
            packet_number: get(&p.packet_number),
            xinput_slot: get(&p.xinput_slot).checked_sub(1).and_then(|k| u8::try_from(k).ok()),
            hid_key: u64::from(get(&p.hid_key_lo)) | (u64::from(get(&p.hid_key_hi)) << 32),
            wgi_id: 0,
        };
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
            keyboard: VirtualKeyboard { active: get(&k.active) != 0, keys, device_key: 0 },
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
                uv_bits: [get(&pn.uv_bits[0]), get(&pn.uv_bits[1]), get(&pn.uv_bits[2]), get(&pn.uv_bits[3])],
                compositor_hwnd: u64::from(get(&pn.compositor_hwnd_lo)) | (u64::from(get(&pn.compositor_hwnd_hi)) << 32),
                flags: get(&pn.flags),
            },
        }
    }

    /// Publishes a snapshot (its `seq` is ignored: the block keeps its own). One writer
    /// at a time.
    pub fn publish(&self, snapshot: &InputSnapshot) {
        let odd = self.begin_write();
        self.set_words(snapshot);
        self.end_write(odd);
    }

    /// A whole snapshot, or None while one is being written or when one was written
    /// during the copy (keep the last, or try again).
    pub fn read_stable(&self) -> Option<InputSnapshot> {
        let snapshot = self.read();
        self.unchanged_since(&snapshot).then_some(snapshot)
    }

    /// Whether `snapshot` was read whole: its sequence was even, and nothing was
    /// written since.
    fn unchanged_since(&self, snapshot: &InputSnapshot) -> bool {
        fence(Ordering::Acquire);
        snapshot.seq & 1 == 0 && self.seq.load(Ordering::Acquire) == snapshot.seq
    }
}

impl Default for InputHeader {
    fn default() -> InputHeader {
        InputHeader::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A snapshot with every field set from `i`, its signed ones negative, so a mix of
    /// two shows.
    fn snapshot(i: u32) -> InputSnapshot {
        let n = i as i32;
        let mut keyboard = VirtualKeyboard { active: true, keys: [i; KEY_WORDS], device_key: 0 };
        keyboard.set(0xff, true);
        InputSnapshot {
            seq: 0,
            mode: InputMode::Virtual,
            flags: i,
            pad: VirtualPad {
                connected: true,
                buttons: i,
                left_trigger: i as u8,
                right_trigger: !i as u8,
                thumb_lx: (i as i16).wrapping_neg(),
                thumb_ly: i as i16,
                thumb_rx: i16::MIN,
                thumb_ry: i16::MAX,
                packet_number: i,
                xinput_slot: Some((i % 4) as u8),
                hid_key: u64::from(i) << 32 | 0x1234,
                wgi_id: 0,
            },
            pads: [VirtualPad::default(); MAX_PADS_PER_INSTANCE],
            pad_count: 0,
            pad_claim_mask: 0,
            mouse: VirtualMouse {
                active: true,
                cursor_x: n.wrapping_neg(),
                cursor_y: n,
                delta_x: n.wrapping_mul(3),
                delta_y: n.wrapping_neg(),
                wheel_delta: n.wrapping_mul(120),
                buttons: MOUSE_LEFT | MOUSE_X2,
                device_key: 0,
                virtual_cursor: false,
            },
            keyboard,
            wheel: VirtualWheel { connected: true, steer: n.wrapping_neg(), throttle: i as u16, brake: u16::MAX, clutch: !i as u16, buttons: i },
            pane: PaneProjection {
                dest_x: n.wrapping_neg(),
                dest_y: n,
                dest_w: 960,
                dest_h: 1080,
                uv_bits: PaneProjection::uv_to_bits([0.1, 0.0, 0.9, 1.0]),
                compositor_hwnd: u64::from(i) << 16 | 0x42,
                flags: POINTER_LIVE_OS | POINTER_COMPOSITOR_FRONT,
            },
        }
    }

    #[test]
    fn the_layout_is_the_one_both_sides_use() {
        assert_eq!(std::mem::size_of::<InputHeader>(), INPUT_BLOCK_SIZE);
        let h = InputHeader::new();
        let base = &h as *const InputHeader as usize;
        let at = |p: &AtomicU32| p as *const AtomicU32 as usize - base;
        assert_eq!([at(&h.magic), at(&h.seq), at(&h.mode), at(&h.flags)], [0, 4, 8, 12]);
        let p = &h.pad;
        assert_eq!(
            [at(&p.connected), at(&p.buttons), at(&p.left_trigger), at(&p.right_trigger), at(&p.thumb_lx), at(&p.thumb_ly), at(&p.thumb_rx), at(&p.thumb_ry), at(&p.packet_number)],
            [16, 20, 24, 28, 32, 36, 40, 44, 48]
        );
        assert_eq!([at(&p.xinput_slot), at(&p.hid_key_lo), at(&p.hid_key_hi)], [52, 56, 60]);
        let m = &h.mouse;
        assert_eq!([at(&m.active), at(&m.cursor_x), at(&m.cursor_y), at(&m.delta_x), at(&m.delta_y), at(&m.wheel_delta), at(&m.buttons)], [64, 68, 72, 76, 80, 84, 88]);
        assert_eq!([at(&h.keyboard.active), at(&h.keyboard.keys[0]), at(&h.keyboard.keys[7])], [96, 100, 128]);
        let w = &h.wheel;
        assert_eq!([at(&w.connected), at(&w.steer), at(&w.throttle), at(&w.brake), at(&w.clutch), at(&w.buttons)], [144, 148, 152, 156, 160, 164]);
        assert_eq!([at(&h.pane.dest_x), at(&h.pane.flags)], [176, 216]);
        assert_eq!([at(&h.reserved[0]), at(&h.reserved[8])], [220, 252]);
        assert_eq!(INPUT_MAGIC.to_le_bytes(), *b"PPIN");
        for m in [InputMode::PassThrough, InputMode::BlockAll, InputMode::Virtual] {
            assert_eq!(InputMode::from_u32(m.as_u32()), Some(m));
        }
        assert_eq!([InputMode::PassThrough.as_u32(), InputMode::BlockAll.as_u32(), InputMode::Virtual.as_u32()], [0, 1, 2]);
        assert_eq!(InputMode::from_u32(3), None);
    }

    #[test]
    fn snapshots_publish_and_come_back() {
        let h = InputHeader::new();
        assert!(!h.valid_magic());
        h.init();
        assert!(h.valid_magic());
        assert_eq!(h.mode(), InputMode::PassThrough, "a new block passes through");
        assert_eq!(h.read_stable(), Some(InputSnapshot::default()));
        for i in [1, 0x8000, 0xdead_beef, u32::MAX] {
            let s = snapshot(i);
            h.publish(&InputSnapshot { seq: 12345, ..s });
            let got = h.read_stable().unwrap();
            assert_eq!(got, InputSnapshot { seq: got.seq, ..s }, "{i:#x}");
            assert_eq!(got.seq & 1, 0);
        }
        assert_eq!(h.read_stable().unwrap().seq, 8, "two per publish, whatever the snapshot said");
        assert_eq!(h.mode(), InputMode::Virtual);
        // The words as the hook reads them: signed values as their bits.
        assert_eq!(h.pad.thumb_rx.load(Ordering::Relaxed), i32::from(i16::MIN) as u32);
        assert_eq!(h.mouse.buttons.load(Ordering::Relaxed), 0b1_0001);
        // A mode from a newer hub passes through.
        h.mode.store(7, Ordering::Relaxed);
        assert_eq!(h.mode(), InputMode::PassThrough);
        assert_eq!(h.read_stable().unwrap().mode, InputMode::PassThrough);
        // Back to nothing.
        h.publish(&InputSnapshot { mode: InputMode::BlockAll, ..Default::default() });
        let s = h.read_stable().unwrap();
        assert_eq!(InputSnapshot { seq: 0, ..s }, InputSnapshot { mode: InputMode::BlockAll, ..Default::default() });
    }

    #[test]
    fn a_snapshot_written_during_its_copy_is_not_taken() {
        let h = InputHeader::new();
        h.init();
        h.publish(&snapshot(1));
        assert!(h.read_stable().is_some());
        // The writer is halfway through when the reader looks.
        let odd = h.begin_write();
        assert_eq!(odd & 1, 1);
        h.set_words(&snapshot(2));
        assert_eq!(h.read_stable(), None);
        h.end_write(odd);
        assert_eq!(h.read_stable().map(|s| s.pad.buttons), Some(2));
        // Or finishes one between the reader's two looks.
        let copy = h.read();
        assert!(h.unchanged_since(&copy));
        h.publish(&snapshot(3));
        assert!(!h.unchanged_since(&copy), "a copy taken across a publish");
        // Or starts one between them.
        let copy = h.read();
        let odd = h.begin_write();
        assert!(!h.unchanged_since(&copy));
        h.end_write(odd);
        assert!(!h.unchanged_since(&copy), "and finishes it");
        // A writer that died mid-write leaves the sequence odd: the next one still ends even.
        h.seq.store(41, Ordering::Relaxed);
        assert_eq!(h.read_stable(), None);
        h.publish(&snapshot(4));
        assert_eq!(h.read_stable().map(|s| s.seq), Some(44));
        // The sequence wraps without ever reading as complete mid-write.
        for start in [u32::MAX - 1, u32::MAX] {
            h.seq.store(start, Ordering::Relaxed);
            let odd = h.begin_write();
            assert_eq!(odd & 1, 1, "{start}");
            assert_eq!(h.read_stable(), None);
            h.end_write(odd);
            assert_eq!(h.read_stable().map(|s| s.seq & 1), Some(0), "{start}");
        }
    }

    #[test]
    fn keys_buttons_and_motion() {
        let mut k = VirtualKeyboard::default();
        for vk in 0..=255u8 {
            assert!(!k.is_down(vk));
        }
        for vk in [0u8, 1, 31, 32, 0x41, 0xa0, 0xff] {
            k.set(vk, true);
            assert!(k.is_down(vk), "{vk:#x}");
        }
        assert_eq!(k.keys[0], 1 | 2 | 1 << 31);
        assert_eq!(k.keys[1], 1);
        assert_eq!(k.keys[2], 1 << 1, "0x41 is A");
        assert_eq!(k.keys[5], 1, "0xa0 is left shift");
        assert_eq!(k.keys[7], 1 << 31);
        assert_eq!((0..=255u8).filter(|vk| k.is_down(*vk)).count(), 7);
        k.set(0x41, false);
        k.set(0x41, false);
        assert!(!k.is_down(0x41));
        assert!(k.is_down(0xa0), "the others stay");
        k.set(0xff, true);
        assert_eq!(k.keys[7], 1 << 31, "setting twice is once");

        let pad = VirtualPad { buttons: 0x0004_1000, ..Default::default() };
        assert_eq!((pad.xinput_buttons(), pad.extra_buttons()), (0x1000, 4));
        // A device's key is the same whoever computes it, its serial's case aside.
        assert_eq!(hid_key(0x054c, 0x09cc, "AB:CD"), hid_key(0x054c, 0x09cc, " ab:cd "));
        assert_ne!(hid_key(0x054c, 0x09cc, "ab:cd"), hid_key(0x054c, 0x09cc, "ab:ce"));
        assert_ne!(hid_key(0x054c, 0x09cc, ""), 0);
        // Where it's plugged in: one key for every collection of one device, whoever
        // reads its path (any case, with or without the interface's GUID).
        let col1 = r"\\?\HID#VID_054C&PID_0CE6&MI_03&Col01#8&3a1b2c&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        let col2 = r"\\?\hid#vid_054c&pid_0ce6&mi_03&col02#8&3a1b2c&0&0001#{884b96c3-56ef-11d1-bc8c-00a0c91405dd}";
        let other_port = r"\\?\HID#VID_054C&PID_0CE6&MI_03&Col01#8&99ffee&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        assert_eq!(hid_instance(col1).as_deref(), Some("vid_054c&pid_0ce6&mi_03#8&3a1b2c&0"));
        assert_eq!(hid_instance_key(0x054c, 0x0ce6, col1), hid_instance_key(0x054c, 0x0ce6, col2));
        assert_ne!(hid_instance_key(0x054c, 0x0ce6, col1), hid_instance_key(0x054c, 0x0ce6, other_port), "an identical pad elsewhere");
        assert_ne!(hid_instance_key(0x054c, 0x0ce6, col1), Some(hid_key(0x054c, 0x0ce6, "")));
        let bluetooth = r"\\?\HID#{00001124-0000-1000-8000-00805f9b34fb}_VID&0002054c_PID&0ce6#9&2b3c4d&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        assert!(hid_instance(bluetooth).is_some());
        assert_eq!(hid_instance(r"\\?\USB#VID_045E&PID_028E#123#{x}"), None, "not a HID path");
        assert_eq!(hid_instance(r"C:\saves\slot1.dat"), None);

        let earlier = VirtualMouse { delta_x: i32::MAX - 1, delta_y: 10, wheel_delta: -120, ..Default::default() };
        let now = VirtualMouse { delta_x: i32::MIN + 2, delta_y: 4, wheel_delta: 120, buttons: MOUSE_RIGHT | MOUSE_MIDDLE, ..Default::default() };
        assert_eq!(now.motion_since(&earlier), (4, -6, 240), "running totals wrap");
        assert!(now.is_down(MOUSE_RIGHT) && now.is_down(MOUSE_MIDDLE));
        assert!(!now.is_down(MOUSE_LEFT) && !now.is_down(MOUSE_X1) && !now.is_down(MOUSE_X2));
    }

    #[test]
    fn a_block_over_raw_memory() {
        let words: Vec<AtomicU32> = (0..INPUT_BLOCK_SIZE / 4 + 1).map(|_| AtomicU32::new(0)).collect();
        let base = words.as_ptr() as *const u8;
        // SAFETY: the vector lives through the test, and only atomics touch it.
        let h = unsafe { InputHeader::from_raw(base, words.len() * 4) }.unwrap();
        h.init();
        h.publish(&snapshot(5));
        assert_eq!(words[0].load(Ordering::Acquire), INPUT_MAGIC);
        assert_eq!(words[1].load(Ordering::Acquire), 2, "the sequence at 4");
        assert_eq!(words[2].load(Ordering::Acquire), InputMode::Virtual.as_u32(), "the mode at 8");
        assert_eq!(words[5].load(Ordering::Acquire), 5, "the pad's buttons at 20");
        assert_eq!(words[64].load(Ordering::Acquire), 0, "nothing past the block");
        assert!(unsafe { InputHeader::from_raw(base, INPUT_BLOCK_SIZE) }.is_some(), "exactly the block");
        assert!(unsafe { InputHeader::from_raw(base, INPUT_BLOCK_SIZE - 1) }.is_none(), "too short");
        assert!(unsafe { InputHeader::from_raw(base.wrapping_add(2), 512) }.is_none(), "misaligned");
        assert!(unsafe { InputHeader::from_raw(std::ptr::null(), 512) }.is_none());
    }

    /// A writer and readers on their own threads: a reader only ever takes snapshots from
    /// one publish, and their sequences never go back.
    #[test]
    fn readers_only_take_whole_snapshots() {
        const WRITES: u32 = 50_000;
        let shared = std::sync::Arc::new(InputHeader::new());
        shared.init();
        let w = shared.clone();
        let writer = std::thread::spawn(move || {
            for i in 1..=WRITES {
                w.publish(&snapshot(i));
            }
        });
        let readers: Vec<_> = (0..3)
            .map(|_| {
                let h = shared.clone();
                std::thread::spawn(move || {
                    let (mut last_seq, mut taken) = (0u32, 0u32);
                    loop {
                        let done = h.seq.load(Ordering::Acquire) == WRITES * 2;
                        if let Some(s) = h.read_stable() {
                            assert_eq!(s.seq & 1, 0);
                            assert!(s.seq >= last_seq, "{} after {last_seq}", s.seq);
                            last_seq = s.seq;
                            if s.seq != 0 {
                                let i = s.seq / 2;
                                assert_eq!(s, InputSnapshot { seq: s.seq, ..snapshot(i) }, "a snapshot from one publish");
                                taken += 1;
                            }
                        }
                        if done {
                            return taken;
                        }
                    }
                })
            })
            .collect();
        writer.join().unwrap();
        for r in readers {
            assert!(r.join().unwrap() > 0);
        }
        assert_eq!(shared.read_stable(), Some(InputSnapshot { seq: WRITES * 2, ..snapshot(WRITES) }));
    }

    #[test]
    fn pane_projection_round_trips_and_maps_clip() {
        let p = PaneProjection {
            dest_x: 960,
            dest_y: 0,
            dest_w: 960,
            dest_h: 1080,
            uv_bits: PaneProjection::uv_to_bits([0.25, 0.0, 0.75, 1.0]),
            compositor_hwnd: 0x1234,
            flags: POINTER_LIVE_OS | POINTER_COMPOSITOR_FRONT,
        };
        assert!(p.live_os() && p.compositor_front());
        // Middle of pane maps to middle of client (even with Fill UV crop).
        assert_eq!(p.project_to_client(960 + 480, 540, 1920, 1080), Some((960, 540)));
        assert_eq!(p.unproject_from_client(960, 540, 1920, 1080), Some((960 + 480, 540)));
        // Left edge of pane maps to u=0.25 of client (x=480), and unprojects back to pane left.
        assert_eq!(p.project_to_client(960, 0, 1920, 1080), Some((480, 0)));
        assert_eq!(p.unproject_from_client(480, 0, 1920, 1080), Some((960, 0)));
        // Outside pane clamps cleanly to the crop edges.
        assert_eq!(p.project_to_client(100, -50, 1920, 1080), Some((480, 0)));
        assert_eq!(p.project_to_client(2500, 2000, 1920, 1080), Some((1440, 1079)));
        // Full client clip maps to full pane dest; sub-rect inside crop maps proportionally.
        assert_eq!(p.project_clip_rect([0.0, 0.0, 1.0, 1.0]), Some([960, 0, 1920, 1080]));
        assert_eq!(p.project_clip_rect([0.25, 0.25, 0.75, 0.75]), Some([960, 270, 1920, 810]));
    }

    #[test]
    fn cursor_channel_coalesces_moves_and_publishes_feedback() {
        let words: Vec<AtomicU32> = (0..(CURSOR_CHANNEL_OFFSET + CURSOR_CHANNEL_SIZE) / 4).map(|_| AtomicU32::new(0)).collect();
        let base = words.as_ptr() as *const u8;
        assert!(unsafe { CursorChannel::from_mapping(base, INPUT_BLOCK_SIZE) }.is_none(), "256-byte block has no channel");
        let ch = unsafe { CursorChannel::from_mapping(base, words.len() * 4) }.unwrap();
        assert!(!ch.coalescing_active());
        assert_eq!(ch.read_feedback(), None);

        // Host posts move 1 -> in flight until hook acks.
        let s1 = ch.record_move(1, 10, 20);
        assert_eq!(s1, 1);
        assert!(!ch.is_move_acked(s1));
        assert_eq!(ch.latest_move_xy(), (10, 20));
        // Host records move 2 while move 1 is still in flight.
        let s2 = ch.record_move(1, 30, 40);
        assert_eq!(s2, 2);
        assert!(!ch.is_move_acked(s1));
        // Hook handles move 1 and acks the latest seq (2): s1 and s2 are both acked.
        assert_eq!(ch.ack_latest_move(), 2);
        assert!(ch.coalescing_active());
        assert!(ch.is_move_acked(s1));
        assert!(ch.is_move_acked(s2));

        // Feedback seqlock round-trip.
        let fb = CursorFeedback {
            seq: 0,
            handle: 0x0001_0003,
            flags: CURSOR_HAS_SHAPE | CURSOR_CLIPPED | CURSOR_HAS_CLIP_RECT,
            clip_bits: [0.0f32.to_bits(), 0.25f32.to_bits(), 1.0f32.to_bits(), 0.75f32.to_bits()],
        };
        ch.publish_feedback(&fb, 7);
        let (got, shape_gen) = ch.read_feedback().unwrap();
        assert_eq!(shape_gen, 7);
        assert_eq!(got.handle, 0x0001_0003);
        assert!(got.has_shape() && got.clipped() && got.coalescing() && !got.hidden_shape());
        assert_eq!(got.clip_norm(), Some([0.0, 0.25, 1.0, 0.75]));
    }

    #[test]
    fn pane_projection_handles_extreme_coords_and_nan_uvs() {
        let huge = PaneProjection { dest_x: 0, dest_y: 0, dest_w: u32::MAX, dest_h: u32::MAX, ..Default::default() };
        assert!(huge.project_clip_rect([0.0, 0.0, 1.0, 1.0]).is_some());
        let edge = PaneProjection { dest_x: i32::MAX, dest_y: 0, dest_w: 1, dest_h: 10, ..Default::default() };
        assert_eq!(edge.project_clip_rect([0.0, 0.0, 1.0, 1.0]), None);
        let nan_uv = PaneProjection { dest_w: 960, dest_h: 1080, uv_bits: PaneProjection::uv_to_bits([f32::NAN, 0.0, 1.0, 1.0]), ..Default::default() };
        assert_eq!(nan_uv.project_to_client(10, 10, 1920, 1080), None);
        assert_eq!(nan_uv.unproject_from_client(10, 10, 1920, 1080), None);
        assert_eq!(nan_uv.project_clip_rect([0.0, 0.0, 1.0, 1.0]), None);
    }

    #[test]
    fn hid_instance_keeps_trailing_segment_for_single_collection_devices() {
        // Multi-collection HID device: Col01 and Col02 collapse to one physical device key.
        let col1 = r"\\?\HID#VID_054C&PID_0CE6&MI_03&Col01#8&3a1b2c&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        let col2 = r"\\?\HID#VID_054C&PID_0CE6&MI_03&Col02#8&3a1b2c&0&0001#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        assert_eq!(hid_instance_key(0x054c, 0x0ce6, col1), hid_instance_key(0x054c, 0x0ce6, col2));
        // Single-collection XInput &IG_ controllers on a shared hub/bus whose trailing
        // instance segment differs MUST stay distinct (never collide in unique_keys).
        let ig_a = r"\\?\HID#VID_045E&PID_028E&IG_00#00&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        let ig_b = r"\\?\HID#VID_045E&PID_028E&IG_00#00&0001#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        assert_eq!(hid_instance(ig_a).as_deref(), Some("vid_045e&pid_028e&ig_00#00&0000"));
        assert_eq!(hid_instance(ig_b).as_deref(), Some("vid_045e&pid_028e&ig_00#00&0001"));
        assert_ne!(hid_instance_key(0x045e, 0x028e, ig_a), hid_instance_key(0x045e, 0x028e, ig_b));
        // Wireless receiver pads differing in &IG_00 vs &IG_01 stay distinct.
        let rx0 = r"\\?\HID#VID_045E&PID_02A1&IG_00#8&1a2b3c&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        let rx1 = r"\\?\HID#VID_045E&PID_02A1&IG_01#8&1a2b3c&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        assert_ne!(hid_instance_key(0x045e, 0x02a1, rx0), hid_instance_key(0x045e, 0x02a1, rx1));
    }

    #[test]
    fn wgi_stable_id_matches_non_roamable_and_falls_back_to_ordinal() {
        let a = wgi_stable_id("HID\\VID_045E&PID_028E\\1", 0x045e, 0x028e, 0);
        let b = wgi_stable_id("  HID\\VID_045E&PID_028E\\1 ", 0x045e, 0x028e, 3);
        let c = wgi_stable_id("HID\\VID_045E&PID_028E\\2", 0x045e, 0x028e, 0);
        assert_ne!(a, 0);
        assert_eq!(a, b);
        assert_ne!(a, c);
        let ord0 = wgi_stable_id("", 0x045e, 0x028e, 0);
        let ord1 = wgi_stable_id("", 0x045e, 0x028e, 1);
        assert_ne!(ord0, 0);
        assert_ne!(ord0, ord1);
    }

    #[test]
    fn cursor_bitmap_slot_round_trips_and_clears() {
        let words: Vec<AtomicU32> = (0..INPUT_SHM_SIZE / 4).map(|_| AtomicU32::new(0)).collect();
        let base = words.as_ptr() as *const u8;
        assert!(unsafe { CursorBitmapSlot::from_mapping(base, 4096) }.is_none(), "4 KiB mapping has no bitmap slot");
        let slot = unsafe { CursorBitmapSlot::from_mapping(base, INPUT_SHM_SIZE) }.unwrap();
        let mut out = Vec::new();
        assert_eq!(slot.read_into(&mut out), None);
        let pixels: Vec<u8> = (0..(4 * 4 * 4) as u8).collect();
        slot.publish(5, 4, 4, 1, 2, &pixels);
        assert_eq!(slot.current_shape_gen(), 5);
        let meta = slot.read_into(&mut out).unwrap();
        assert_eq!(meta, CursorBitmapMeta { shape_gen: 5, width: 4, height: 4, hotspot_x: 1, hotspot_y: 2, flags: CURSOR_BMP_VALID });
        assert_eq!(out, pixels);
        slot.clear(6);
        assert_eq!(slot.current_shape_gen(), 6);
        assert_eq!(slot.read_into(&mut out), None);
    }

    #[test]
    fn fast_mouse_keyboard_and_multi_pads_round_trip() {
        let mut backing: Vec<AtomicU64> = (0..INPUT_SHM_SIZE / 8).map(|_| AtomicU64::new(0)).collect();
        let base = backing.as_mut_ptr() as *const u8;
        let fm = unsafe { FastMouseBlock::from_mapping(base, INPUT_SHM_SIZE) }.unwrap();
        let fk = unsafe { FastKeyboardBlock::from_mapping(base, INPUT_SHM_SIZE) }.unwrap();
        let mp = unsafe { MultiPadsBlock::from_mapping(base, INPUT_SHM_SIZE) }.unwrap();
        assert_eq!(fm.read(), None);
        assert_eq!(fk.read(), None);
        assert_eq!(mp.read_stable(), None);

        let k_key = kbm_device_key(r"\\?\HID#VID_046D&PID_C52B#7&1234&0&0000#{884b96c3-56ef-11d1-bc8c-00a0c91405dd}");
        let m_key = kbm_device_key(r"\\?\HID#VID_046D&PID_C08B#7&5678&0&0000#{378de44c-56ef-11d1-bc8c-00a0c91405dd}");
        assert_ne!(k_key, 0);
        assert_ne!(m_key, 0);
        assert_ne!(k_key, m_key);
        assert_eq!(k_key, kbm_device_key(r"\\.\hid#vid_046d&pid_c52b#7&1234&0&0000#{00000000-0000-0000-0000-000000000000}"));

        fm.write(&VirtualMouse { active: true, cursor_x: -12, cursor_y: 420, delta_x: 10, delta_y: -5, wheel_delta: 120, buttons: MOUSE_LEFT, device_key: m_key, virtual_cursor: true });
        fm.record_motion(3, -2, 100, 200);
        fm.record_buttons(MOUSE_RIGHT, MOUSE_LEFT);
        fm.record_wheel(-120);
        let got_m = fm.read().unwrap();
        assert_eq!((got_m.cursor_x, got_m.cursor_y), (100, 200));
        assert_eq!((got_m.delta_x, got_m.delta_y, got_m.wheel_delta), (13, -7, 0));
        assert_eq!(got_m.buttons, MOUSE_RIGHT);
        assert_eq!(got_m.device_key, m_key);
        assert!(got_m.active && got_m.virtual_cursor && fm.is_virtual_cursor());

        let mut kb = VirtualKeyboard { active: true, device_key: k_key, ..Default::default() };
        kb.set(0x57, true); // W
        fk.write(&kb);
        fk.set_key(0x41, true); // A
        fk.set_key(0x57, false);
        let got_k = fk.read().unwrap();
        assert!(got_k.active && got_k.is_down(0x41) && !got_k.is_down(0x57));
        assert_eq!(got_k.device_key, k_key);

        // Multi-pad: 2 controllers in one copy, including an Xbox #5 WGI overflow pad (`xinput_slot: None, wgi_id != 0`).
        let p0 = VirtualPad { connected: true, buttons: 0x1000, xinput_slot: Some(0), hid_key: 0xaa, wgi_id: 0x1111, ..Default::default() };
        let p1 = VirtualPad { connected: true, buttons: 0x2000, xinput_slot: None, hid_key: 0, wgi_id: 0x5555, ..Default::default() };
        mp.publish(&[p0, p1], 0b10);
        let (_seq, count, pads, claim_mask) = mp.read_stable().unwrap();
        assert_eq!((count, claim_mask), (2, 0b10));
        assert_eq!(pads[0], p0);
        assert_eq!(pads[1], p1);
        let snap = InputSnapshot::default().with_pads(&[p0, p1]);
        assert_eq!(snap.effective_pad_count(), 2);
        assert_eq!(snap.port_for_hid(0xaa), Some(0));
        assert_eq!(snap.port_for_wgi(0x5555), Some(1));
        assert_eq!(snap.port_for_xinput(0), Some(0));
    }

    #[test]
    fn fast_mouse_block_is_tear_free_under_concurrent_high_rate_updates() {
        let mut backing = vec![0u64; INPUT_SHM_SIZE / 8];
        let base_addr = backing.as_mut_ptr() as usize;
        let fm = unsafe { FastMouseBlock::from_mapping(base_addr as *const u8, INPUT_SHM_SIZE) }.unwrap();
        fm.write(&VirtualMouse { active: true, cursor_x: 0, cursor_y: 0, virtual_cursor: true, ..Default::default() });
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let done_w = done.clone();
        let writer = std::thread::spawn(move || {
            let fm = unsafe { FastMouseBlock::from_mapping(base_addr as *const u8, INPUT_SHM_SIZE) }.unwrap();
            for i in 1..=20_000i32 {
                // Keep x == y so any torn 32-bit half would immediately break `cx == cy`.
                fm.record_motion(1, 2, i, i);
            }
            done_w.store(true, std::sync::atomic::Ordering::Release);
        });
        while !done.load(std::sync::atomic::Ordering::Acquire) {
            let (cx, cy) = fm.cursor_xy();
            assert_eq!(cx, cy, "cursor_packed must never tear between x and y");
        }
        writer.join().unwrap();
        let got = fm.read().unwrap();
        assert_eq!((got.cursor_x, got.cursor_y, got.delta_x, got.delta_y), (20_000, 20_000, 20_000, 40_000));
    }

    #[test]
    fn fast_mouse_record_delta_and_write_cursor_and_meta_do_not_clobber_each_other() {
        let mut backing = vec![0u64; INPUT_SHM_SIZE / 8];
        let base = backing.as_mut_ptr() as *const u8;
        let fm = unsafe { FastMouseBlock::from_mapping(base, INPUT_SHM_SIZE) }.unwrap();
        fm.write(&VirtualMouse {
            active: true,
            cursor_x: 320,
            cursor_y: 240,
            delta_x: 10,
            delta_y: -5,
            buttons: MOUSE_LEFT,
            wheel_delta: 120,
            ..Default::default()
        });
        let g0 = fm.generation();
        fm.record_delta(7, -3);
        assert!(fm.generation() > g0);
        // `record_delta` preserves cursor coordinates while accumulating deltas.
        let got = fm.read().unwrap();
        assert_eq!((got.cursor_x, got.cursor_y), (320, 240));
        assert_eq!((got.delta_x, got.delta_y), (17, -8));

        // `write_cursor_and_meta` updates cursor & flags without overwriting deltas/buttons/wheel.
        fm.write_cursor_and_meta(400, 300, true, false, 0);
        let got2 = fm.read().unwrap();
        assert_eq!((got2.cursor_x, got2.cursor_y), (400, 300));
        assert_eq!((got2.delta_x, got2.delta_y, got2.buttons, got2.wheel_delta), (17, -8, MOUSE_LEFT, 120));
    }

    #[test]
    fn pad_standby_flag_round_trips_through_input_header() {
        let mut backing = vec![0u64; INPUT_SHM_SIZE / 8];
        let hdr = unsafe { InputHeader::from_raw(backing.as_mut_ptr().cast::<u8>(), INPUT_SHM_SIZE) }.unwrap();
        hdr.init_mode(InputMode::Virtual);
        let snap = InputSnapshot { mode: InputMode::Virtual, flags: INPUT_FLAG_PAD_STANDBY, ..Default::default() };
        assert!(snap.is_pad_standby());
        hdr.publish(&snap);
        let got = hdr.read_stable().unwrap();
        assert_eq!(got.mode, InputMode::Virtual);
        assert_eq!(got.flags, INPUT_FLAG_PAD_STANDBY);
        assert!(got.is_pad_standby());

        let cleared = InputSnapshot { mode: InputMode::Virtual, flags: 0, ..Default::default() };
        hdr.publish(&cleared);
        let got2 = hdr.read_stable().unwrap();
        assert!(!got2.is_pad_standby());
    }
}
