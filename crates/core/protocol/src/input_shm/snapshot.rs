use super::{
    INPUT_FLAG_CLAIM_PRESS, INPUT_FLAG_PAD_STANDBY, KEY_WORDS, MAX_PADS_PER_INSTANCE,
    POINTER_COMPOSITOR_FRONT, POINTER_LIVE_OS, POINTER_ROTATION_MASK, POINTER_ROTATION_SHIFT,
};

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

    /// Returns the numeric representation of this mode for shared memory.
    pub fn as_u32(self) -> u32 {
        self as u32
    }
}

/// The copy's controller, as XInput describes one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct VirtualPad {
    /// Whether the virtual controller is connected.
    pub connected: bool,
    /// XInput's `wButtons` in the low 16 bits; buttons XInput has no bit for (the guide
    /// button's own, paddles, a touchpad press) in the high 16.
    pub buttons: u32,
    /// Left analog trigger (`0..=255`).
    pub left_trigger: u8,
    /// Right analog trigger (`0..=255`).
    pub right_trigger: u8,
    /// Left stick X axis.
    pub thumb_lx: i16,
    /// Left stick Y axis.
    pub thumb_ly: i16,
    /// Right stick X axis.
    pub thumb_rx: i16,
    /// Right stick Y axis.
    pub thumb_ry: i16,
    /// XInput's `dwPacketNumber`: changes whenever the state does.
    pub packet_number: u32,
    /// The real XInput slot this controller is (system-wide), when it is one.
    pub xinput_slot: Option<u8>,
    /// Session-wide 0-based ordinal among connected non-XInput pads (`xinput_slot.is_none()`),
    /// used by Steam Input handle matching so XInput pads or split-screen seat numbers never
    /// shift the filtered non-XInput handle list index.
    pub non_xinput_slot: Option<u8>,
    /// Its HID device's key (`hid_key`), 0 when it isn't one or can't be told apart.
    pub hid_key: u64,
    /// Stable `Windows.Gaming.Input` device identifier (`wgi_stable_id`, 0 when none).
    /// Enables deterministic matching for Xbox / GIP controllers #1..#16 (including >4
    /// XInput overflow pads).
    pub wgi_id: u64,
}

/// Minimal streaming 64-bit FNV-1a hasher (keeps `peerparty_protocol` std-only).
struct Fnv1a64(u64);

impl Fnv1a64 {
    const fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    fn write(&mut self, bytes: &[u8]) {
        let mut h = self.0;
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        self.0 = h;
    }

    fn write_ascii_lower(&mut self, bytes: &[u8]) {
        let mut h = self.0;
        for &b in bytes {
            h ^= u64::from(b.to_ascii_lowercase());
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        self.0 = h;
    }

    const fn finish_nonzero(&self) -> u64 {
        if self.0 == 0 { 1 } else { self.0 }
    }
}

fn hex_nibble(n: u16) -> u8 {
    let d = (n & 0xf) as u8;
    if d < 10 { b'0' + d } else { b'a' + (d - 10) }
}

fn write_vid_pid(h: &mut Fnv1a64, vid: u16, pid: u16, sep: u8) {
    let prefix = [
        hex_nibble(vid >> 12),
        hex_nibble(vid >> 8),
        hex_nibble(vid >> 4),
        hex_nibble(vid),
        b':',
        hex_nibble(pid >> 12),
        hex_nibble(pid >> 8),
        hex_nibble(pid >> 4),
        hex_nibble(pid),
        sep,
    ];
    h.write(&prefix);
}

/// A HID device's key, the same in the launcher and in the game: its vendor, product and
/// serial number (case aside). Never 0, which means none.
pub fn hid_key(vid: u16, pid: u16, serial: &str) -> u64 {
    let mut h = Fnv1a64::new();
    write_vid_pid(&mut h, vid, pid, b':');
    let trimmed = serial.trim();
    if trimmed.is_ascii() {
        h.write_ascii_lower(trimmed.as_bytes());
    } else {
        h.write(trimmed.to_lowercase().as_bytes());
    }
    h.finish_nonzero()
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
    let rest = lower
        .strip_prefix(r"\\?\")
        .or_else(|| lower.strip_prefix(r"\\.\"))
        .unwrap_or(&lower);
    let mut parts = rest.split('#');
    if parts.next()? != "hid" {
        return None;
    }
    let dev_part = parts.next()?;
    let inst_part = parts.next()?;
    let mut has_col = false;
    let mut out = String::with_capacity(dev_part.len() + 1 + inst_part.len());
    for p in dev_part.split('&').filter(|p| !p.is_empty()) {
        if p.starts_with("col") {
            has_col = true;
        } else {
            if !out.is_empty() {
                out.push('&');
            }
            out.push_str(p);
        }
    }
    if out.is_empty() || inst_part.split('&').all(|p| p.is_empty()) {
        return None;
    }
    let inst = if has_col {
        inst_part
            .rsplit_once('&')
            .map_or(inst_part, |(head, _)| head)
    } else {
        inst_part
    };
    out.push('#');
    out.push_str(inst);
    Some(out)
}

/// Stable 64-bit FNV-1a identifier for a `Windows.Gaming.Input` device (shared between
/// launcher `WgiPads` and hook `wgi.rs`, never 0). Uses `IRawGameController2::NonRoamableId`
/// when available, falling back to `(vid, pid, ordinal)`.
pub fn wgi_stable_id(non_roamable_id: &str, vid: u16, pid: u16, ordinal: usize) -> u64 {
    let mut h = Fnv1a64::new();
    let trimmed = non_roamable_id.trim();
    if !trimmed.is_empty() {
        h.write(b"wgi:");
        h.write(trimmed.as_bytes());
    } else {
        h.write(b"wgi-ord:");
        h.write(&vid.to_le_bytes());
        h.write(&pid.to_le_bytes());
        h.write(&(ordinal as u32).to_le_bytes());
    }
    h.finish_nonzero()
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
    let rest = trimmed
        .strip_prefix(r"\\?\")
        .or_else(|| trimmed.strip_prefix(r"\\.\"))
        .unwrap_or(trimmed);
    let core = match rest.rfind("#{") {
        Some(at) => &rest[..at],
        None => rest,
    };
    let mut h = Fnv1a64::new();
    h.write(b"kbm:");
    h.write_ascii_lower(core.as_bytes());
    h.finish_nonzero()
}

/// A HID device's key by where it's plugged in (`hid_instance`), for one without a
/// serial number of its own: never equal to a serial one (`hid_key`), never 0.
pub fn hid_instance_key(vid: u16, pid: u16, path: &str) -> Option<u64> {
    let instance = hid_instance(path)?;
    let mut h = Fnv1a64::new();
    write_vid_pid(&mut h, vid, pid, b'@');
    h.write(instance.as_bytes());
    Some(h.finish_nonzero())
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
    /// Whether virtual mouse input is active.
    pub active: bool,
    /// Where the copy's cursor is, in its client pixels.
    pub cursor_x: i32,
    /// Cursor Y position in client pixels.
    pub cursor_y: i32,
    /// Motion X so far, a running total that wraps (`motion_since`).
    pub delta_x: i32,
    /// Motion Y so far, a running total that wraps (`motion_since`).
    pub delta_y: i32,
    /// Wheel scroll total so far, wrapping (`motion_since`).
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
        (
            self.delta_x.wrapping_sub(earlier.delta_x),
            self.delta_y.wrapping_sub(earlier.delta_y),
            self.wheel_delta.wrapping_sub(earlier.wheel_delta),
        )
    }

    /// Returns `true` if `button` (`MOUSE_*`) is currently pressed.
    pub fn is_down(&self, button: u32) -> bool {
        self.buttons & button != 0
    }
}

/// The copy's keyboard: which keys are down.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct VirtualKeyboard {
    /// Whether virtual keyboard input is active.
    pub active: bool,
    /// Bit `vk % 32` of word `vk / 32` for each Win32 virtual-key code.
    pub keys: [u32; KEY_WORDS],
    /// Pinned physical keyboard key (`kbm_device_key`), or `0` for shared/any keyboard.
    pub device_key: u64,
}

impl VirtualKeyboard {
    /// Returns `true` if Win32 virtual-key code `vk` is currently pressed.
    pub fn is_down(&self, vk: u8) -> bool {
        self.keys
            .get(usize::from(vk >> 5))
            .is_some_and(|w| w & (1 << (vk & 31)) != 0)
    }

    /// Sets or clears the pressed bit for Win32 virtual-key code `vk`.
    pub fn set(&mut self, vk: u8, down: bool) {
        let Some(word) = self.keys.get_mut(usize::from(vk >> 5)) else {
            return;
        };
        let bit = 1u32 << (vk & 31);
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
    /// Whether the virtual racing wheel is connected.
    pub connected: bool,
    /// Left negative, right positive.
    pub steer: i32,
    /// Throttle pedal, 0 released to `u16::MAX` pressed all the way.
    pub throttle: u16,
    /// Brake pedal, 0 released to `u16::MAX` pressed all the way.
    pub brake: u16,
    /// Clutch pedal, 0 released to `u16::MAX` pressed all the way.
    pub clutch: u16,
    /// Wheel button bitmask.
    pub buttons: u32,
}

/// Where this copy's frames sit on screen (compositor physical pixels) and which UV
/// sub-rect they sample, so the hook can map between the live OS hardware pointer and
/// the game's client pixels in-process with zero IPC latency.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct PaneProjection {
    /// Pane left offset in compositor pixels.
    pub dest_x: i32,
    /// Pane top offset in compositor pixels.
    pub dest_y: i32,
    /// Pane width in compositor pixels.
    pub dest_w: u32,
    /// Pane height in compositor pixels.
    pub dest_h: u32,
    /// `f32::to_bits` of `[u0, v0, u1, v1]`; all-zero means `[0.0, 0.0, 1.0, 1.0]`.
    pub uv_bits: [u32; 4],
    /// Session compositor HWND (`0` when none), for instant `WM_APP_CURSOR` wakeups.
    pub compositor_hwnd: u64,
    /// `POINTER_*` flags.
    pub flags: u32,
}

impl PaneProjection {
    /// Encodes a `[u0, v0, u1, v1]` float rectangle as raw `u32` bit patterns.
    pub fn uv_to_bits(uv: [f32; 4]) -> [u32; 4] {
        [
            uv[0].to_bits(),
            uv[1].to_bits(),
            uv[2].to_bits(),
            uv[3].to_bits(),
        ]
    }

    /// Source UV sub-rectangle `[u0, v0, u1, v1]` in `0.0..=1.0`.
    pub fn uv(&self) -> [f32; 4] {
        if self.uv_bits == [0; 4] {
            [0.0, 0.0, 1.0, 1.0]
        } else {
            self.uv_bits.map(f32::from_bits)
        }
    }

    /// Returns `true` if [`POINTER_LIVE_OS`] is set and the pane has non-zero size.
    pub fn live_os(&self) -> bool {
        self.flags & POINTER_LIVE_OS != 0 && self.dest_w > 0 && self.dest_h > 0
    }

    /// Returns `true` if [`POINTER_COMPOSITOR_FRONT`] is set.
    pub fn compositor_front(&self) -> bool {
        self.flags & POINTER_COMPOSITOR_FRONT != 0
    }

    /// Encodes a clockwise quarter-turn pane rotation (`0..=3`) into `PaneProjection::flags`.
    pub const fn rotation_flags(rotation: u8) -> u32 {
        ((rotation & 3) as u32) << POINTER_ROTATION_SHIFT
    }

    /// Clockwise quarter-turn pane rotation (`0..=3` for 0°/90°/180°/270°).
    pub const fn rotation(&self) -> u8 {
        ((self.flags & POINTER_ROTATION_MASK) >> POINTER_ROTATION_SHIFT) as u8
    }

    fn finite_uv(&self) -> Option<[f32; 4]> {
        if self.dest_w == 0 || self.dest_h == 0 {
            return None;
        }
        let uv = self.uv();
        uv.iter().all(|v| v.is_finite()).then_some(uv)
    }

    fn uv_with_span(&self) -> Option<([f32; 4], f64, f64)> {
        let uv = self.finite_uv()?;
        let uw = f64::from(uv[2] - uv[0]);
        let vh = f64::from(uv[3] - uv[1]);
        (uw > 1e-6 && vh > 1e-6).then_some((uv, uw, vh))
    }

    /// Projects a physical screen point `(sx, sy)` on the compositor into game client
    /// pixels `(0..cw, 0..ch)`, accounting for UV crop and quarter-turn pane rotation.
    pub fn project_to_client(&self, sx: i32, sy: i32, cw: u32, ch: u32) -> Option<(i32, i32)> {
        if cw == 0 || ch == 0 {
            return None;
        }
        let uv = self.finite_uv()?;
        let rx =
            ((f64::from(sx) - f64::from(self.dest_x)) / f64::from(self.dest_w)).clamp(0.0, 1.0);
        let ry =
            ((f64::from(sy) - f64::from(self.dest_y)) / f64::from(self.dest_h)).clamp(0.0, 1.0);
        let (ru, rv) = match self.rotation() {
            1 => (ry, 1.0 - rx),
            2 => (1.0 - rx, 1.0 - ry),
            3 => (1.0 - ry, rx),
            _ => (rx, ry),
        };
        let u = f64::from(uv[0]) + ru * f64::from(uv[2] - uv[0]);
        let v = f64::from(uv[1]) + rv * f64::from(uv[3] - uv[1]);
        let gx = (u * f64::from(cw) + 1e-9)
            .floor()
            .clamp(0.0, f64::from(cw - 1)) as i32;
        let gy = (v * f64::from(ch) + 1e-9)
            .floor()
            .clamp(0.0, f64::from(ch - 1)) as i32;
        Some((gx, gy))
    }

    /// Inverse of `project_to_client`: maps a game client pixel `(gx, gy)` back to
    /// physical screen coordinates inside the compositor's drawn frame rect.
    pub fn unproject_from_client(&self, gx: i32, gy: i32, cw: u32, ch: u32) -> Option<(i32, i32)> {
        if cw == 0 || ch == 0 {
            return None;
        }
        let (uv, uw, vh) = self.uv_with_span()?;
        let u = (f64::from(gx) + 0.5) / f64::from(cw);
        let v = (f64::from(gy) + 0.5) / f64::from(ch);
        let ru = ((u - f64::from(uv[0])) / uw).clamp(0.0, 1.0);
        let rv = ((v - f64::from(uv[1])) / vh).clamp(0.0, 1.0);
        let (rx, ry) = match self.rotation() {
            1 => (1.0 - rv, ru),
            2 => (1.0 - ru, 1.0 - rv),
            3 => (rv, 1.0 - ru),
            _ => (ru, rv),
        };
        let max_x = f64::from(self.dest_w - 1);
        let max_y = f64::from(self.dest_h - 1);
        let sx = self
            .dest_x
            .saturating_add((rx * f64::from(self.dest_w)).floor().clamp(0.0, max_x) as i32);
        let sy = self
            .dest_y
            .saturating_add((ry * f64::from(self.dest_h)).floor().clamp(0.0, max_y) as i32);
        Some((sx, sy))
    }

    /// Maps a normalized game client clip rect `[left, top, right, bottom]` in `0.0..=1.0`
    /// to a physical screen rect `[left, top, right, bottom]` clamped inside `dest`.
    pub fn project_clip_rect(&self, norm: [f32; 4]) -> Option<[i32; 4]> {
        if !norm.iter().all(|v| v.is_finite()) {
            return None;
        }
        let (uv, uw, vh) = self.uv_with_span()?;
        let max_r =
            (i64::from(self.dest_x) + i64::from(self.dest_w)).min(i64::from(i32::MAX)) as i32;
        let max_b =
            (i64::from(self.dest_y) + i64::from(self.dest_h)).min(i64::from(i32::MAX)) as i32;
        if max_r <= self.dest_x || max_b <= self.dest_y {
            return None;
        }
        let ru_lo = ((f64::from(norm[0].min(norm[2])) - f64::from(uv[0])) / uw).clamp(0.0, 1.0);
        let ru_hi = ((f64::from(norm[0].max(norm[2])) - f64::from(uv[0])) / uw).clamp(0.0, 1.0);
        let rv_lo = ((f64::from(norm[1].min(norm[3])) - f64::from(uv[1])) / vh).clamp(0.0, 1.0);
        let rv_hi = ((f64::from(norm[1].max(norm[3])) - f64::from(uv[1])) / vh).clamp(0.0, 1.0);
        let (rx_lo, rx_hi, ry_lo, ry_hi) = match self.rotation() {
            1 => (1.0 - rv_hi, 1.0 - rv_lo, ru_lo, ru_hi),
            2 => (1.0 - ru_hi, 1.0 - ru_lo, 1.0 - rv_hi, 1.0 - rv_lo),
            3 => (rv_lo, rv_hi, 1.0 - ru_hi, 1.0 - ru_lo),
            _ => (ru_lo, ru_hi, rv_lo, rv_hi),
        };
        let l = self
            .dest_x
            .saturating_add((rx_lo * f64::from(self.dest_w)).round() as i32);
        let t = self
            .dest_y
            .saturating_add((ry_lo * f64::from(self.dest_h)).round() as i32);
        let r = self
            .dest_x
            .saturating_add((rx_hi * f64::from(self.dest_w)).round() as i32)
            .max(l.saturating_add(1));
        let b = self
            .dest_y
            .saturating_add((ry_hi * f64::from(self.dest_h)).round() as i32)
            .max(t.saturating_add(1));
        Some([
            l.clamp(self.dest_x, max_r - 1),
            t.clamp(self.dest_y, max_b - 1),
            r.clamp(self.dest_x + 1, max_r),
            b.clamp(self.dest_y + 1, max_b),
        ])
    }
}

/// The block's words at one moment (one `InputHeader::read_stable`), or what a writer
/// publishes (its `seq` is the block's own, and ignored).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct InputSnapshot {
    /// Block sequence counter captured when this snapshot was read.
    pub seq: u32,
    /// Active input routing mode for this copy.
    pub mode: InputMode,
    /// `INPUT_FLAG_*` bitmask.
    pub flags: u32,
    /// Primary controller (port 0), kept in sync with `pads[0]` for single-pad callers.
    pub pad: VirtualPad,
    /// All controller ports routed to this copy (`0..pad_count`, up to 8).
    pub pads: [VirtualPad; MAX_PADS_PER_INSTANCE],
    /// Number of active ports in `pads` (`0..=8`; 0 falls back to `pad` for legacy tests).
    pub pad_count: u8,
    /// Bit `port` is set when port `port` is carrying a first-use claim press.
    pub pad_claim_mask: u32,
    /// Virtual mouse state.
    pub mouse: VirtualMouse,
    /// Virtual keyboard state.
    pub keyboard: VirtualKeyboard,
    /// Virtual racing wheel state.
    pub wheel: VirtualWheel,
    /// Compositor pane projection metadata.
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
        self.pad = if n > 0 {
            self.pads[0]
        } else {
            VirtualPad::default()
        };
        self
    }

    /// Number of controller ports configured on this copy (honors legacy single-`pad` snapshots).
    pub fn effective_pad_count(&self) -> usize {
        let n = usize::from(self.pad_count).min(MAX_PADS_PER_INSTANCE);
        if n > 0 {
            n
        } else {
            usize::from(self.pad.connected)
        }
    }

    /// Controller at in-game `port` (`0..MAX_PADS_PER_INSTANCE`), if present.
    pub fn pad_at(&self, port: usize) -> Option<&VirtualPad> {
        if port >= MAX_PADS_PER_INSTANCE {
            return None;
        }
        let n = usize::from(self.pad_count).min(MAX_PADS_PER_INSTANCE);
        if n > 0 {
            (port < n).then(|| self.pads.get(port)).flatten()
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
        (0..self.effective_pad_count()).find(|&i| {
            self.pad_at(i)
                .is_some_and(|p| p.connected && p.hid_key == key)
        })
    }

    /// Port index of the connected pad matching `wgi_id`, if any.
    pub fn port_for_wgi(&self, id: u64) -> Option<usize> {
        if id == 0 {
            return None;
        }
        (0..self.effective_pad_count()).find(|&i| {
            self.pad_at(i)
                .is_some_and(|p| p.connected && p.wgi_id == id)
        })
    }

    /// Port index of the connected pad matching real XInput slot `slot`, if any.
    pub fn port_for_xinput(&self, slot: u8) -> Option<usize> {
        (0..self.effective_pad_count()).find(|&i| {
            self.pad_at(i)
                .is_some_and(|p| p.connected && p.xinput_slot == Some(slot))
        })
    }

    /// Whether port `port` currently has a first-use claim press active.
    pub fn port_claim_press(&self, port: usize) -> bool {
        if port >= MAX_PADS_PER_INSTANCE {
            return false;
        }
        (self.pad_claim_mask & (1u32 << port) != 0)
            || (port == 0 && self.flags & INPUT_FLAG_CLAIM_PRESS != 0)
    }
}
