pub use peerparty_rt::DevicePin;

/// South face button (A / Cross / B).
pub const SOUTH: u32 = 1 << 0;
/// East face button (B / Circle / A).
pub const EAST: u32 = 1 << 1;
/// West face button (X / Square / Y).
pub const WEST: u32 = 1 << 2;
/// North face button (Y / Triangle / X).
pub const NORTH: u32 = 1 << 3;
/// Left bumper / shoulder button.
pub const LB: u32 = 1 << 4;
/// Right bumper / shoulder button.
pub const RB: u32 = 1 << 5;
/// Back / View / Create / Minus button.
pub const BACK: u32 = 1 << 6;
/// Start / Menu / Options / Plus button.
pub const START: u32 = 1 << 7;
/// Home / Guide / PlayStation button.
pub const HOME: u32 = 1 << 8;
/// D-pad Up.
pub const UP: u32 = 1 << 9;
/// D-pad Down.
pub const DOWN: u32 = 1 << 10;
/// D-pad Left.
pub const LEFT: u32 = 1 << 11;
/// D-pad Right.
pub const RIGHT: u32 = 1 << 12;
/// Left stick click (L3).
pub const LSTICK: u32 = 1 << 13;
/// Right stick click (R3).
pub const RSTICK: u32 = 1 << 14;
/// Steam Deck Quick Access ("...") button (Desktop Mode overlay trigger; never forwarded to games).
pub const QUICK_ACCESS: u32 = 1 << 15;
/// Digital left trigger bit for UI page-jump navigation (`Pads::triggers`).
pub const TRIG_LT: u8 = 1 << 0;
/// Digital right trigger bit for UI page-jump navigation (`Pads::triggers`).
pub const TRIG_RT: u8 = 1 << 1;

/// Subtle UI haptic feedback presets for Linux / Steam Deck evdev (`FF_RUMBLE`)
/// and Windows XInput (`XInputSetState`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Haptic {
    /// Crisp micro-tick on tile focus, page-jump, category, or tab change.
    Tick = 1,
    /// Slightly firmer pulse when launching a game from the controller.
    Launch = 2,
}

impl Haptic {
    /// Converts a raw wire byte back into a `Haptic` preset, if valid.
    pub fn from_u8(v: u8) -> Option<Haptic> {
        match v {
            1 => Some(Haptic::Tick),
            2 => Some(Haptic::Launch),
            _ => None,
        }
    }

    /// Returns `(duration_ms, strong_magnitude, weak_magnitude)` shared by Linux
    /// `FF_RUMBLE` and Windows `XInputSetState`.
    pub const fn params(self) -> (u16, u16, u16) {
        match self {
            Haptic::Tick => (24, 0, 0x2600),
            Haptic::Launch => (42, 0x1600, 0x3600),
        }
    }
}

/// Button glyph style for a controller family.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Style {
    /// Xbox-style A/B/X/Y glyphs.
    #[default]
    Xbox,
    /// PlayStation-style Cross/Circle/Square/Triangle glyphs.
    PlayStation,
    /// Nintendo-style B/A/Y/X glyphs.
    Nintendo,
}

/// What kind of physical controller a device is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum DeviceKind {
    /// Standard gamepad.
    #[default]
    Gamepad,
    /// Racing wheel and pedals.
    Wheel,
    /// Flight stick / HOTAS.
    FlightStick,
    /// Generic joystick.
    Joystick,
}

/// A live connected controller, wheel, or flight stick for the launcher UI device picker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceInfo {
    /// Canonical pin token (`DevicePin::to_token`).
    pub id: String,
    /// Friendly name ("Xbox Wireless Controller", "Racing wheel", ...).
    pub label: String,
    /// Short badge ("XInput 1", "Extended #5", "PlayStation", "Wheel", "Flight", ...).
    pub badge: String,
    /// Controller category (gamepad, wheel, flight stick, or joystick).
    pub kind: DeviceKind,
    /// Glyph style for UI button prompts.
    pub style: Style,
    /// Currently receiving input (button down, stick/wheel deflected, or trigger/pedal pressed).
    pub active: bool,
}

/// Normalized controller input state across all backends.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct State {
    /// Logical button bitmask (`SOUTH`, `EAST`, `WEST`, `NORTH`, ...).
    pub buttons: u32,
    /// Left stick horizontal axis, -1..1, right positive.
    pub lx: f32,
    /// Left stick vertical axis, -1..1, up positive.
    pub ly: f32,
    /// Right stick horizontal axis, -1..1, right positive.
    pub rx: f32,
    /// Right stick vertical axis, -1..1, up positive.
    pub ry: f32,
    /// Left trigger, 0 (released) to 1.
    pub lt: f32,
    /// Right trigger, 0 (released) to 1.
    pub rt: f32,
}

impl State {
    /// Whether a player is using the controller: a button down, or a stick or trigger
    /// pushed past half way (a resting stick's drift doesn't count).
    pub fn in_use(self) -> bool {
        self.buttons != 0
            || [self.lx, self.ly, self.rx, self.ry]
                .iter()
                .any(|v| v.abs() > 0.5)
            || self.lt > 0.5
            || self.rt > 0.5
    }

    /// Like `in_use`, but ignores D-pad directions and Left Stick movement so
    /// navigating overlay/shell UI with a controller doesn't light it up as active.
    pub fn in_use_non_nav(self) -> bool {
        let non_dir = self.buttons & !(UP | DOWN | LEFT | RIGHT);
        non_dir != 0 || self.rx.abs() > 0.5 || self.ry.abs() > 0.5 || self.lt > 0.5 || self.rt > 0.5
    }

    /// The buttons, with the stick as the d-pad (`stick`, from rest).
    pub fn with_stick(self) -> u32 {
        self.buttons | self.stick(0)
    }

    /// The stick as one d-pad direction: the axis pushed further, so a diagonal push
    /// doesn't press two (and switch a tab while moving down a list). It presses past
    /// half way and lets go under 0.35, so a stick resting near the line doesn't flicker
    /// between pressed and not. `held`: the direction it gave at the last poll.
    pub fn stick(self, held: u32) -> u32 {
        let along = |d: u32| match d {
            UP => self.ly,
            DOWN => -self.ly,
            LEFT => -self.lx,
            RIGHT => self.lx,
            _ => 0.0,
        };
        if held != 0 && along(held) > 0.35 {
            return held;
        }
        let (x, y) = if self.lx.abs() >= self.ly.abs() {
            (self.lx, 0.0)
        } else {
            (0.0, self.ly)
        };
        match () {
            _ if x > 0.5 => RIGHT,
            _ if x < -0.5 => LEFT,
            _ if y > 0.5 => UP,
            _ if y < -0.5 => DOWN,
            _ => 0,
        }
    }
}

/// Appends `" #1"`, `" #2"`, ... to any controllers that share an identical display
/// label so multiple identical gamepads are distinguishable in the sidebar and live panes.
pub(super) fn disambiguate_device_labels(devs: &mut [DeviceInfo]) {
    let mut counts = std::collections::HashMap::<String, usize>::new();
    for d in devs.iter() {
        *counts.entry(d.label.clone()).or_insert(0) += 1;
    }
    let mut seen = std::collections::HashMap::<String, usize>::new();
    for d in devs.iter_mut() {
        if counts.get(&d.label).copied().unwrap_or(0) > 1 {
            let n = seen.entry(d.label.clone()).or_insert(0);
            *n += 1;
            d.label = format!("{} #{}", d.label, *n);
        }
    }
}

/// The buttons in `b`, by name.
pub fn names(b: u32) -> String {
    let all = [
        (SOUTH, "A/Cross"),
        (EAST, "B/Circle"),
        (WEST, "X/Square"),
        (NORTH, "Y/Triangle"),
        (LB, "LB"),
        (RB, "RB"),
        (BACK, "View/Create"),
        (START, "Menu/Options"),
        (HOME, "Home/Guide/PS"),
        (LSTICK, "L3"),
        (RSTICK, "R3"),
        (UP, "Up"),
        (DOWN, "Down"),
        (LEFT, "Left"),
        (RIGHT, "Right"),
    ];
    let v: Vec<&str> = all
        .iter()
        .filter(|(x, _)| b & x != 0)
        .map(|(_, n)| *n)
        .collect();
    if v.is_empty() {
        "-".into()
    } else {
        v.join(" + ")
    }
}
