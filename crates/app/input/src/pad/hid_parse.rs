use super::super::*;

pub(in crate::pad) fn from_xinput(s: &[u8; STATE_LEN]) -> State {
    let byte = |at: usize| s.get(at).copied().unwrap_or(0);
    let w = u16::from_le_bytes([byte(4), byte(5)]);
    let map = [
        (0x0001, UP),
        (0x0002, DOWN),
        (0x0004, LEFT),
        (0x0008, RIGHT),
        (0x0010, START),
        (0x0020, BACK),
        (0x0040, LSTICK),
        (0x0080, RSTICK),
        (0x0100, LB),
        (0x0200, RB),
        (0x0400, HOME),
        (0x1000, SOUTH),
        (0x2000, EAST),
        (0x4000, WEST),
        (0x8000, NORTH),
    ];
    let buttons = map
        .iter()
        .filter(|(x, _)| w & x != 0)
        .fold(0, |b, (_, l)| b | l);
    let thumb =
        |at: usize| (i16::from_le_bytes([byte(at), byte(at + 1)]) as f32 / 32767.0).max(-1.0);
    let trigger = |v: u8| f32::from(v) / 255.0;
    State {
        buttons,
        lx: thumb(8),
        ly: thumb(10),
        rx: thumb(12),
        ry: thumb(14),
        lt: trigger(byte(6)),
        rt: trigger(byte(7)),
    }
}

/// A d-pad hat value (0 = up, clockwise, 8 or more = centred).
#[cfg(any(windows, test))]
pub(in crate::pad) fn hat(v: u8) -> u32 {
    match v {
        0 => UP,
        1 => UP | RIGHT,
        2 => RIGHT,
        3 => RIGHT | DOWN,
        4 => DOWN,
        5 => DOWN | LEFT,
        6 => LEFT,
        7 => LEFT | UP,
        _ => 0,
    }
}

#[cfg(any(windows, test))]
pub(in crate::pad) fn axis(v: u8) -> f32 {
    ((v as f32 - 128.0) / 127.0).max(-1.0)
}

/// An 8-bit trigger, 0..1.
#[cfg(any(windows, test))]
pub(in crate::pad) fn trigger(v: u8) -> f32 {
    f32::from(v) / 255.0
}

/// A digital trigger (the Switch Pro's ZL / ZR): released or all the way.
#[cfg(any(windows, test))]
pub(in crate::pad) fn pulled(down: bool) -> f32 {
    if down { 1.0 } else { 0.0 }
}

/// A value's logical range from a generic pad's report descriptor, and its size in bits.
#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::pad) struct Range {
    pub(in crate::pad) min: i32,
    pub(in crate::pad) max: i32,
    pub(in crate::pad) bits: u16,
}

#[cfg(any(windows, test))]
impl Range {
    pub(in crate::pad) fn new(min: i32, max: i32, bits: u16) -> Range {
        // A maximum written in too few bytes (65535 as two) comes back negative: it
        // means the field's unsigned top.
        let max = if max < min && min >= 0 && (1..32).contains(&bits) {
            ((1i64 << bits) - 1) as i32
        } else {
            max
        };
        Range { min, max, bits }
    }

    /// The raw field as the number the descriptor means: a range below zero is
    /// two's complement in `bits`.
    pub(in crate::pad) fn signed(self, v: u32) -> i64 {
        if self.min < 0 && self.bits == 32 {
            i64::from(v as i32)
        } else if self.min < 0 && (1..32).contains(&self.bits) && (v >> (self.bits - 1)) & 1 == 1 {
            v as i64 - (1i64 << self.bits)
        } else {
            v as i64
        }
    }
}

/// A generic pad's stick and hat ranges, read once when it's opened.
#[cfg(windows)]
#[derive(Clone, Copy, Debug, Default)]
pub(in crate::pad) struct Ranges {
    pub(in crate::pad) x: Option<Range>,
    pub(in crate::pad) y: Option<Range>,
    /// Z / Rz: the right stick on most DirectInput pads.
    pub(in crate::pad) z: Option<Range>,
    pub(in crate::pad) rz: Option<Range>,
    /// Rx / Ry: the right stick on pads without Z / Rz.
    pub(in crate::pad) rx: Option<Range>,
    pub(in crate::pad) ry: Option<Range>,
    pub(in crate::pad) hat: Option<Range>,
    /// Simulation Controls: Steering, Throttle, Brake, Accelerator, Clutch.
    pub(in crate::pad) steering: Option<Range>,
    pub(in crate::pad) throttle: Option<Range>,
    pub(in crate::pad) brake: Option<Range>,
    pub(in crate::pad) accel: Option<Range>,
    pub(in crate::pad) clutch: Option<Range>,
}

/// A stick value as -1..1 across its range. Without one (a descriptor Windows
/// couldn't read), a guess: 8 or 16 bits, unsigned.
#[cfg(any(windows, test))]
pub(in crate::pad) fn stick(v: u32, r: Option<Range>) -> f32 {
    match r {
        Some(r) if r.max > r.min => {
            let v = r.signed(v).clamp(r.min as i64, r.max as i64) as f64;
            let half = (r.max as f64 - r.min as f64) / 2.0;
            ((v - r.min as f64 - half) / half) as f32
        }
        _ if v <= 255 => axis(v as u8),
        _ => ((v as f32 - 32768.0) / 32767.0).clamp(-1.0, 1.0),
    }
}

/// The d-pad from a hat value: positions count from the range's minimum (some pads
/// start at 1), 4 of them on a 4-way hat. Outside the range is the null value pads send
/// for released, not a direction.
#[cfg(any(windows, test))]
pub(in crate::pad) fn hat_in(v: u32, r: Option<Range>) -> u32 {
    let Some(r) = r else {
        return hat(v.min(255) as u8);
    };
    let v = r.signed(v);
    let span = i64::from(r.max) - i64::from(r.min);
    if v < i64::from(r.min) || v > i64::from(r.max) || span > 8 {
        return 0;
    }
    let pos = (v - i64::from(r.min)) as u8;
    if span == 3 { hat(pos * 2) } else { hat(pos) }
}

/// DualShock 4 / DualSense in their common layout: sticks at 0..4, buttons from `b`,
/// the triggers' travel at `t` and `t + 1`.
#[cfg(any(windows, test))]
pub(in crate::pad) fn playstation(r: &[u8], b: usize, t: usize) -> Option<State> {
    if r.len() < (b + 3).max(t + 2) {
        return None;
    }
    let (b0, b1, b2) = (
        r.get(b).copied()?,
        r.get(b + 1).copied()?,
        r.get(b + 2).copied()?,
    );
    let mut buttons = hat(b0 & 0x0f);
    let face = [(0x10, WEST), (0x20, SOUTH), (0x40, EAST), (0x80, NORTH)];
    buttons |= face
        .iter()
        .filter(|(x, _)| b0 & x != 0)
        .fold(0, |a, (_, l)| a | l);
    let more = [
        (0x01, LB),
        (0x02, RB),
        (0x10, BACK),
        (0x20, START),
        (0x40, LSTICK),
        (0x80, RSTICK),
    ];
    buttons |= more
        .iter()
        .filter(|(x, _)| b1 & x != 0)
        .fold(0, |a, (_, l)| a | l);
    if b2 & 0x01 != 0 {
        buttons |= HOME;
    }
    Some(State {
        buttons,
        lx: axis(r.first().copied()?),
        ly: -axis(r.get(1).copied()?),
        rx: axis(r.get(2).copied()?),
        ry: -axis(r.get(3).copied()?),
        lt: trigger(r.get(t).copied()?),
        rt: trigger(r.get(t + 1).copied()?),
    })
}

/// Parses one input report from a known pad. `report` starts with the report id.
#[cfg(any(windows, test))]
pub(in crate::pad) fn parse_known(vid: u16, pid: u16, report: &[u8]) -> Option<State> {
    let (id, r) = report.split_first()?;
    match (vid, pid) {
        // DualShock 4 (v1, v2, wireless adapter).
        (0x054c, 0x05c4 | 0x09cc | 0x0ba0) => match id {
            // Triggers right after the buttons.
            0x01 => playstation(r, 4, 7),
            0x11 if r.len() > 6 => playstation(r.get(2..)?, 4, 7),
            _ => None,
        },
        // DualSense, DualSense Edge.
        (0x054c, 0x0ce6 | 0x0df2) => match id {
            // The full report: triggers right after the sticks.
            0x01 if r.len() >= 10 && r.len() > 30 => playstation(r, 7, 4),
            // Bluetooth's simple report is laid out as the DualShock 4's.
            0x01 => playstation(r, 4, 7),
            0x31 if r.len() > 11 => playstation(r.get(1..)?, 7, 4),
            _ => None,
        },
        // Switch Pro Controller.
        (0x057e, 0x2009) => match id {
            0x3f if r.len() >= 3 => {
                let (b0, b1) = (r.first().copied()?, r.get(1).copied()?);
                let mut buttons = hat(r.get(2).copied()?);
                // Nintendo's positions: B south, A east, Y west, X north.
                let map0 = [
                    (0x01, SOUTH),
                    (0x02, EAST),
                    (0x04, WEST),
                    (0x08, NORTH),
                    (0x10, LB),
                    (0x20, RB),
                ];
                buttons |= map0
                    .iter()
                    .filter(|(x, _)| b0 & x != 0)
                    .fold(0, |a, (_, l)| a | l);
                let map1 = [
                    (0x01, BACK),
                    (0x02, START),
                    (0x04, LSTICK),
                    (0x08, RSTICK),
                    (0x10, HOME),
                ];
                buttons |= map1
                    .iter()
                    .filter(|(x, _)| b1 & x != 0)
                    .fold(0, |a, (_, l)| a | l);
                // The sticks after the hat: four 16-bit values, centred on 0x8000, down
                // positive.
                let at = |i: usize| {
                    let lo = r.get(i).copied().unwrap_or(0);
                    let hi = r.get(i + 1).copied().unwrap_or(0);
                    ((f32::from(u16::from_le_bytes([lo, hi])) - 32768.0) / 32767.0).clamp(-1.0, 1.0)
                };
                let (lx, ly, rx, ry) = if r.len() >= 11 {
                    (at(3), -at(5), at(7), -at(9))
                } else {
                    (0.0, 0.0, 0.0, 0.0)
                };
                Some(State {
                    buttons,
                    lx,
                    ly,
                    rx,
                    ry,
                    lt: pulled(b0 & 0x40 != 0),
                    rt: pulled(b0 & 0x80 != 0),
                })
            }
            0x30 if r.len() >= 11 => {
                let (right, shared, left) =
                    (r.get(2).copied()?, r.get(3).copied()?, r.get(4).copied()?);
                let map = [
                    (right, 0x01, WEST),
                    (right, 0x02, NORTH),
                    (right, 0x04, SOUTH),
                    (right, 0x08, EAST),
                    (right, 0x40, RB),
                    (shared, 0x01, BACK),
                    (shared, 0x02, START),
                    (shared, 0x04, RSTICK),
                    (shared, 0x08, LSTICK),
                    (shared, 0x10, HOME),
                    (left, 0x01, DOWN),
                    (left, 0x02, UP),
                    (left, 0x04, RIGHT),
                    (left, 0x08, LEFT),
                    (left, 0x40, LB),
                ];
                let buttons = map
                    .iter()
                    .filter(|(v, x, _)| v & x != 0)
                    .fold(0, |a, (_, _, l)| a | l);
                // Each stick: two 12-bit values packed in three bytes, up positive.
                let stick_at = |at: usize| {
                    let b0 = r.get(at).copied().unwrap_or(0);
                    let b1 = r.get(at + 1).copied().unwrap_or(0);
                    let b2 = r.get(at + 2).copied().unwrap_or(0);
                    let raw_x = u16::from(b0) | (u16::from(b1 & 0x0f) << 8);
                    let raw_y = u16::from(b1 >> 4) | (u16::from(b2) << 4);
                    let unit = |v: u16| ((v as f32 - 2048.0) / 1400.0).clamp(-1.0, 1.0);
                    (unit(raw_x), unit(raw_y))
                };
                let (lx, ly) = stick_at(5);
                let (rx, ry) = stick_at(8);
                Some(State {
                    buttons,
                    lx,
                    ly,
                    rx,
                    ry,
                    lt: pulled(left & 0x80 != 0),
                    rt: pulled(right & 0x80 != 0),
                })
            }
            _ => None,
        },
        _ => None,
    }
}

#[cfg(any(windows, test))]
fn contains_ascii_ci(haystack: &str, needle: &[u8]) -> bool {
    haystack
        .as_bytes()
        .windows(needle.len())
        .any(|w| w.eq_ignore_ascii_case(needle))
}

/// Classifies a HID controller by its top-level usage, simulation axes, and product name.
#[cfg(any(windows, test))]
pub(in crate::pad) fn classify_kind(
    usage_page: u16,
    usage: u16,
    product: &str,
    has_steering: bool,
    has_throttle: bool,
) -> DeviceKind {
    if usage_page == 0x02 {
        return match usage {
            0x02 => DeviceKind::Wheel,
            0x01 | 0x05 => DeviceKind::FlightStick,
            _ => DeviceKind::Joystick,
        };
    }
    if has_steering
        || [
            "wheel", "driving", "racing", "pedals", "g29", "g920", "g923", "t300", "t150", "t248",
            "fanatec", "moza", "simagic",
        ]
        .iter()
        .any(|k| contains_ascii_ci(product, k.as_bytes()))
    {
        return DeviceKind::Wheel;
    }
    if [
        "flight", "hotas", "throttle", "yoke", "rudder", "t.16000", "warthog", "virpil", "vkb",
        "x52", "x56",
    ]
    .iter()
    .any(|k| contains_ascii_ci(product, k.as_bytes()))
    {
        return DeviceKind::FlightStick;
    }
    if has_throttle
        || (usage == 0x04
            && (contains_ascii_ci(product, b"joystick") || contains_ascii_ci(product, b"stick")))
    {
        return DeviceKind::Joystick;
    }
    DeviceKind::Gamepad
}

/// Whether a HID top-level collection is a game controller, racing wheel, or flight stick.
#[cfg(any(windows, test))]
pub(in crate::pad) fn is_supported_hid_usage(usage_page: u16, usage: u16) -> bool {
    match usage_page {
        // Generic Desktop: Joystick (4), Gamepad (5), Multi-axis Controller (8).
        0x01 => matches!(usage, 0x04 | 0x05 | 0x08),
        // Simulation Controls: Flight (1), Automobile/Wheel (2), Sailing (4), Spaceship (5).
        0x02 => matches!(usage, 0x01 | 0x02 | 0x04 | 0x05),
        _ => false,
    }
}

/// The glyphs for a pad by its USB vendor.
pub(crate) fn style_of(vid: u16) -> Style {
    match vid {
        0x054c => Style::PlayStation,
        0x057e => Style::Nintendo,
        _ => Style::Xbox,
    }
}

/// Whether an `&IG_` HID correlation entry should be retained on a HID rescan.
/// Metadata-only (`!readable`) entries have no reader thread to clear `alive` on
/// disconnect, so they must be pruned once their device path disappears from `hid_paths()`.
#[cfg(any(windows, test))]
pub(in crate::pad) fn should_keep_ig(
    alive: bool,
    readable: bool,
    path: &str,
    present_paths: &[String],
) -> bool {
    alive && (readable || present_paths.iter().any(|p| p == path))
}

/// Extracts the two-digit `&IG_XX` index from an XInput HID interface path (`0..4`).
#[cfg(any(windows, test))]
#[cfg_attr(
    not(windows),
    expect(dead_code, reason = "used only on Windows targets")
)]
pub(in crate::pad) fn ig_index_in_path(path: &str) -> Option<u8> {
    let at = path
        .as_bytes()
        .windows(4)
        .position(|w| w.eq_ignore_ascii_case(b"&ig_"))?
        + 4;
    let digits = path.get(at..at + 2)?;
    u8::from_str_radix(digits, 16).ok().filter(|&n| n < 4)
}

/// A controller's name for a player: its product name without the "Controller ( )"
/// Windows wraps some in, else one for its kind (gamepad, wheel, flight stick, joystick).
pub fn friendly_name_for(product: &str, style: Style, kind: DeviceKind) -> String {
    let p = product.trim();
    let p = p
        .strip_prefix("Controller (")
        .and_then(|r| r.strip_suffix(')'))
        .unwrap_or(p)
        .trim();
    if !p.is_empty() {
        return p.to_string();
    }
    match kind {
        DeviceKind::Wheel => "Racing wheel",
        DeviceKind::FlightStick => "Flight stick",
        DeviceKind::Joystick => "Joystick",
        DeviceKind::Gamepad => match style {
            Style::Xbox => "Xbox controller",
            Style::PlayStation => "PlayStation controller",
            Style::Nintendo => "Nintendo controller",
        },
    }
    .to_string()
}

/// A trigger axis, 0 at the bottom of its range to 1 at the top. Without a range, a
/// guess: 8 or 16 bits.
#[cfg(any(windows, test))]
pub(in crate::pad) fn pulled_by(v: u32, r: Option<Range>) -> f32 {
    match r {
        Some(r) if r.max > r.min => {
            ((r.signed(v).clamp(r.min as i64, r.max as i64) - r.min as i64) as f64
                / (r.max as f64 - r.min as f64)) as f32
        }
        _ if v <= 255 => trigger(v as u8),
        _ => (v as f32 / 65535.0).clamp(0.0, 1.0),
    }
}

/// Both triggers on one axis (`stick`'s -1..1): the left one above its middle, the
/// right one below.
#[cfg(any(windows, test))]
pub(in crate::pad) fn shared_triggers(z: f32) -> (f32, f32) {
    (z.max(0.0), (-z).max(0.0))
}
