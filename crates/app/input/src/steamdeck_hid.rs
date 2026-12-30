//! Direct `/dev/hidraw*` reader for the Steam Deck's built-in controller (`28de:1205`,
//! USB interface 2, 64-byte `0x09` state reports).
//!
//! Stock SteamOS udev rules (`60-steam-input.rules`) grant the logged-in user `rw` ACLs
//! (`TAG+="uaccess"`) on the Steam Deck controller's `hidraw` node:
//! - When the Steam client is NOT running (e.g., standalone / non-Steam games launched in
//!   Bare KWin Appliance mode with `app-steam@autostart.service` skipped), PeerParty opens
//!   `/dev/hidraw*` `O_RDWR`, disables Lizard Mode (`0x81` `ID_CLEAR_DIGITAL_MAPPINGS` +
//!   `0x87` `ID_SET_SETTINGS_VALUES` with `SETTING_LIZARD_MODE=0` and
//!   `SETTING_STEAM_WATCHDOG_ENABLE=0`), reads 250 Hz raw gamepad reports directly, and
//!   restores Lizard Mode (`0x85` + `0x8e`) on drop.
//! - When the Steam client IS running (Steam-store games), PeerParty never sends feature
//!   reports (never fighting Steam Input), and still opens `/dev/hidraw*` read-only
//!   (`O_RDONLY`) unconditionally. The Deck's MCU streams 250 Hz `0x09` hardware reports
//!   (all buttons, sticks, triggers, `View+Menu`, and `...` Quick Access) regardless of
//!   whether Steam is in Desktop Config or Gamepad Action Set, so the Deck controller
//!   works immediately without relying on Steam's virtual `28de:11ff` pad.
//!
//! All packet parsing, feature-report builders, and sysfs uevent/interface parsers are
//! pure functions tested on both Windows and Linux.

use crate::pad_common::{
    BACK, DOWN, EAST, HOME, LB, LEFT, LSTICK, NORTH, QUICK_ACCESS, RB, RIGHT, RSTICK, SOUTH, START,
    State, UP, WEST,
};

/// Valve Corporation USB Vendor ID.
pub const VALVE_VID: u16 = 0x28de;
/// Steam Deck built-in controller ("Neptune") USB Product ID.
pub const STEAM_DECK_PID: u16 = 0x1205;
/// Steam Input virtual Xbox 360 pad Product ID.
pub const STEAM_VIRTUAL_PID: u16 = 0x11ff;
/// USB interface carrying raw 64-byte Steam Deck HID input/feature reports (0 and 1 are lizard mouse/kbd).
pub const DECK_HID_INTERFACE: u32 = 2;
/// Fixed length of a Steam Deck raw HID input report.
pub const REPORT_LEN: usize = 64;
/// Input report type byte (`data[2]`) for Steam Deck controller state (`ID_CONTROLLER_DECK_STATE`).
pub const ID_CONTROLLER_DECK_STATE: u8 = 0x09;

/// Feature report command IDs (from the Valve controller HID protocol).
pub const ID_CLEAR_DIGITAL_MAPPINGS: u8 = 0x81;
/// Feature report command ID restoring default digital mappings.
pub const ID_SET_DEFAULT_DIGITAL_MAPPINGS: u8 = 0x85;
/// Feature report command ID writing controller setting registers.
pub const ID_SET_SETTINGS_VALUES: u8 = 0x87;
/// Feature report command ID restoring default firmware settings.
pub const ID_LOAD_DEFAULT_SETTINGS: u8 = 0x8e;
/// Settings register IDs used with `ID_SET_SETTINGS_VALUES`.
pub const SETTING_LIZARD_MODE: u8 = 0x09;
/// Settings register ID enabling/disabling the Steam-client watchdog.
pub const SETTING_STEAM_WATCHDOG_ENABLE: u8 = 0x47;

/// Parses a 64-byte Steam Deck `0x09` (`ID_CONTROLLER_DECK_STATE`) raw HID input report
/// into `host::pad::State`. Returns `None` for non-state packets or truncated slices.
pub fn parse_deck_report(data: &[u8]) -> Option<State> {
    if data.len() < REPORT_LEN
        || data.first().copied() != Some(0x01)
        || data.get(1).copied() != Some(0x00)
        || data.get(2).copied() != Some(ID_CONTROLLER_DECK_STATE)
    {
        return None;
    }
    let b8 = data.get(8).copied()?;
    let b9 = data.get(9).copied()?;
    let b10 = data.get(10).copied()?;
    let b11 = data.get(11).copied()?;

    let mut buttons = 0u32;
    if b8 & (1 << 7) != 0 {
        buttons |= SOUTH;
    }
    if b8 & (1 << 5) != 0 {
        buttons |= EAST;
    }
    if b8 & (1 << 6) != 0 {
        buttons |= WEST;
    }
    if b8 & (1 << 4) != 0 {
        buttons |= NORTH;
    }
    if b8 & (1 << 3) != 0 {
        buttons |= LB;
    }
    if b8 & (1 << 2) != 0 {
        buttons |= RB;
    }

    if b9 & (1 << 0) != 0 {
        buttons |= UP;
    }
    if b9 & (1 << 1) != 0 {
        buttons |= RIGHT;
    }
    if b9 & (1 << 2) != 0 {
        buttons |= LEFT;
    }
    if b9 & (1 << 3) != 0 {
        buttons |= DOWN;
    }
    if b9 & (1 << 4) != 0 {
        buttons |= BACK;
    }
    if b9 & (1 << 5) != 0 {
        buttons |= HOME;
    }
    if b9 & (1 << 6) != 0 {
        buttons |= START;
    }

    if b10 & (1 << 6) != 0 {
        buttons |= LSTICK;
    }
    if b11 & (1 << 2) != 0 {
        buttons |= RSTICK;
    }
    // Byte 14 bit 2: Steam Deck Quick Access ("...") button (BTN_BASE in hid-steam.c).
    if data.get(14).copied()? & (1 << 2) != 0 {
        buttons |= QUICK_ACCESS;
    }

    let lt_raw = u16::from_le_bytes([data.get(44).copied()?, data.get(45).copied()?]);
    let rt_raw = u16::from_le_bytes([data.get(46).copied()?, data.get(47).copied()?]);
    let lt = if lt_raw > 0 {
        (f32::from(lt_raw.min(32767)) / 32767.0).clamp(0.0, 1.0)
    } else if b8 & (1 << 1) != 0 {
        1.0
    } else {
        0.0
    };
    let rt = if rt_raw > 0 {
        (f32::from(rt_raw.min(32767)) / 32767.0).clamp(0.0, 1.0)
    } else if b8 & (1 << 0) != 0 {
        1.0
    } else {
        0.0
    };

    let axis = |off: usize| {
        let lo = data.get(off).copied().unwrap_or(0);
        let hi = data.get(off + 1).copied().unwrap_or(0);
        (f32::from(i16::from_le_bytes([lo, hi])) / 32767.0).clamp(-1.0, 1.0)
    };
    // Hardware sticks report positive-up for Y, matching `host::pad::State` directly.
    let lx = axis(48);
    let ly = axis(50);
    let rx = axis(52);
    let ry = axis(54);

    Some(State {
        buttons,
        lx,
        ly,
        rx,
        ry,
        lt,
        rt,
    })
}

/// How long `hidraw` must show active input while Steam Input (`28de:11ff`) stays
/// completely idle before falling back from Steam Input to direct `hidraw` (e.g. if Steam
/// switched back to Desktop Config mid-session).
pub const STEAM_INPUT_SILENCE_FALLBACK: std::time::Duration = std::time::Duration::from_millis(250);

/// Combines direct Steam Deck hardware `hidraw` reports (`28de:1205`) with Steam Input's
/// virtual Xbox 360 pad (`28de:11ff`, pad 0) into a single logical Deck controller:
/// - Starts on `hidraw` so the Deck works immediately even if Steam stays in Desktop Config.
/// - Switches to Steam Input (`28de:11ff`) on the first live event from `28de:11ff`,
///   preserving 100% of custom Steam Input mappings (back paddles, gyro-to-stick, action
///   layers) while still merging the `...` Quick Access button from `hidraw`.
/// - Automatically falls back to `hidraw` if `hidraw` sees active input while `28de:11ff`
///   stays completely silent for `STEAM_INPUT_SILENCE_FALLBACK`.
#[derive(Debug, Default)]
pub struct DeckInputBlender {
    hidraw: State,
    steam: State,
    steam_live: bool,
    hidraw_only_since: Option<std::time::Instant>,
}

impl DeckInputBlender {
    /// Updates the direct `hidraw` report assuming no Steam overlay is open.
    #[cfg(test)]
    pub fn on_hidraw(&mut self, s: State, now: std::time::Instant) -> State {
        self.on_hidraw_with_overlay(s, now, false)
    }

    /// Updates the direct `hidraw` report, suppressing raw input when `steam_overlay_active`
    /// is true and falling back from Steam Input if Steam stays silent past the threshold.
    pub fn on_hidraw_with_overlay(
        &mut self,
        s: State,
        now: std::time::Instant,
        steam_overlay_active: bool,
    ) -> State {
        if steam_overlay_active {
            // While Steam's own Gamescope menu (Steam / `...` / OSK) is open, Steam
            // intentionally mutes its virtual pad (`28de:11ff`). Suppress raw `hidraw`
            // output completely (whether `steam_live` is true or false) and never treat
            // that silence as a Desktop Config fallback.
            self.hidraw = State::default();
            self.hidraw_only_since = None;
            return State::default();
        }
        self.hidraw = s;
        if self.steam_live {
            // Ignore Quick Access (`...`) alone when checking for Steam Input silence,
            // since Steam's virtual Xbox 360 pad does not expose the `...` button.
            let hidraw_gamepad_active = State {
                buttons: s.buttons & !QUICK_ACCESS,
                ..s
            }
            .in_use();
            if hidraw_gamepad_active && !self.steam.in_use() {
                let since = *self.hidraw_only_since.get_or_insert(now);
                if now.duration_since(since) >= STEAM_INPUT_SILENCE_FALLBACK {
                    self.steam_live = false;
                    self.hidraw_only_since = None;
                }
            } else {
                self.hidraw_only_since = None;
            }
        }
        self.effective()
    }

    /// Updates the Steam Input virtual pad state and marks Steam Input live when active.
    pub fn on_steam(&mut self, s: State) -> State {
        self.steam = s;
        if s.in_use() {
            self.steam_live = true;
            self.hidraw_only_since = None;
        }
        self.effective()
    }

    /// Clears Steam Input state on disconnect and reverts immediately to direct `hidraw`.
    pub fn on_steam_disconnected(&mut self) -> State {
        self.steam = State::default();
        self.steam_live = false;
        self.hidraw_only_since = None;
        self.effective()
    }

    /// Returns whether Steam Input's virtual pad is currently the active input source.
    #[cfg(test)]
    pub fn is_steam_live(&self) -> bool {
        self.steam_live
    }

    /// Returns the blended controller state (Steam Input + `QUICK_ACCESS`, or `hidraw`).
    pub fn effective(&self) -> State {
        if self.steam_live {
            let mut out = self.steam;
            out.buttons |= self.hidraw.buttons & QUICK_ACCESS;
            out
        } else {
            self.hidraw
        }
    }
}

/// Builds the two 65-byte `HIDIOCSFEATURE` packets (`report_id = 0x00` + 64-byte payload)
/// that disable Steam Deck Lizard Mode and the firmware Steam-client watchdog.
pub fn build_lizard_disable_reports() -> [[u8; 65]; 2] {
    let mut clear_digital = [0u8; 65];
    clear_digital[1] = ID_CLEAR_DIGITAL_MAPPINGS;

    let mut set_values = [0u8; 65];
    set_values[1] = ID_SET_SETTINGS_VALUES;
    set_values[2] = 6; // two (reg: u8, val: u16 LE) tuples
    set_values[3] = SETTING_LIZARD_MODE;
    set_values[4] = 0;
    set_values[5] = 0;
    set_values[6] = SETTING_STEAM_WATCHDOG_ENABLE;
    set_values[7] = 0;
    set_values[8] = 0;

    [clear_digital, set_values]
}

/// Builds the two 65-byte `HIDIOCSFEATURE` packets that restore default Steam Deck
/// Lizard Mode and default digital mappings on exit.
pub fn build_lizard_restore_reports() -> [[u8; 65]; 2] {
    let mut default_digital = [0u8; 65];
    default_digital[1] = ID_SET_DEFAULT_DIGITAL_MAPPINGS;

    let mut load_defaults = [0u8; 65];
    load_defaults[1] = ID_LOAD_DEFAULT_SETTINGS;

    [default_digital, load_defaults]
}

/// Parses a sysfs HID `uevent` file (`HID_ID=BBBB:VVVVVVVV:PPPPPPPP`) into `(vid, pid)`.
pub fn parse_hidraw_uevent(uevent: &str) -> Option<(u16, u16)> {
    for line in uevent.lines() {
        let Some(rest) = line.trim().strip_prefix("HID_ID=") else {
            continue;
        };
        let mut parts = rest.split(':');
        let _bus = parts.next()?;
        let vid = u32::from_str_radix(parts.next()?, 16).ok()?;
        let pid = u32::from_str_radix(parts.next()?, 16).ok()?;
        return Some((vid as u16, pid as u16));
    }
    None
}

/// Parses a USB interface `bInterfaceNumber` hex string (`"02\n"` -> `Some(2)`).
pub fn parse_usb_interface_num(text: &str) -> Option<u32> {
    u32::from_str_radix(text.trim(), 16).ok()
}

/// Path prefix used for `Hid::path` entries backed by this direct `hidraw` reader.
pub const HIDRAW_PATH_PREFIX: &str = "hidraw:";

#[cfg(target_os = "linux")]
#[path = "steamdeck_hid_linux.rs"]
mod imp;

#[cfg(target_os = "linux")]
pub(crate) use imp::scan;
#[cfg(target_os = "linux")]
pub use imp::{
    claim_steam_companion, has_deck_hardware, has_steam_companion, is_steam_companion_path,
    needs_steam_companion, release_steam_companion,
};

/// Outcome of a single `hidraw` `read()` call on the Steam Deck controller node.
#[cfg(any(target_os = "linux", test))]
#[derive(Debug, PartialEq, Eq)]
enum HidReadStep {
    Report(usize),
    Continue,
    Stop,
}

#[cfg(any(target_os = "linux", test))]
fn classify_hid_read(res: std::io::Result<usize>) -> HidReadStep {
    match res {
        Ok(0) => HidReadStep::Stop,
        Ok(n) if n < REPORT_LEN => HidReadStep::Continue,
        Ok(n) => HidReadStep::Report(n),
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock
            ) =>
        {
            HidReadStep::Continue
        }
        Err(_) => HidReadStep::Stop,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_steam_deck_0x09_report_buttons_triggers_and_sticks() {
        assert_eq!(parse_deck_report(&[0u8; 32]), None, "short report rejected");
        let mut pkt = [0u8; REPORT_LEN];
        pkt[0] = 0x01;
        pkt[1] = 0x00;
        pkt[2] = 0x04; // battery status, not state
        assert_eq!(parse_deck_report(&pkt), None);

        pkt[2] = ID_CONTROLLER_DECK_STATE;
        // A + X + LB + RB
        pkt[8] = (1 << 7) | (1 << 6) | (1 << 3) | (1 << 2);
        // DPad Up + View (BACK) + Menu (START) + Steam (HOME)
        pkt[9] = (1 << 0) | (1 << 4) | (1 << 5) | (1 << 6);
        // Left stick click
        pkt[10] = 1 << 6;
        // Right stick click
        pkt[11] = 1 << 2;
        // Quick Access ("...") button
        pkt[14] = 1 << 2;
        // Triggers: LT = 32767 (full), RT = 16384 (~half)
        pkt[44..46].copy_from_slice(&32767u16.to_le_bytes());
        pkt[46..48].copy_from_slice(&16384u16.to_le_bytes());
        // Sticks: LX = +32767, LY = +32767 (up), RX = -32768 (left), RY = -16384 (half down)
        pkt[48..50].copy_from_slice(&32767i16.to_le_bytes());
        pkt[50..52].copy_from_slice(&32767i16.to_le_bytes());
        pkt[52..54].copy_from_slice(&(-32768i16).to_le_bytes());
        pkt[54..56].copy_from_slice(&(-16384i16).to_le_bytes());

        let s = parse_deck_report(&pkt).expect("valid 0x09 state");
        assert_eq!(
            s.buttons,
            SOUTH | WEST | LB | RB | UP | BACK | HOME | START | LSTICK | RSTICK | QUICK_ACCESS
        );
        assert!((s.lt - 1.0).abs() < 1e-4);
        assert!((s.rt - 0.5).abs() < 0.01);
        assert!((s.lx - 1.0).abs() < 1e-4);
        assert!((s.ly - 1.0).abs() < 1e-4);
        assert!((s.rx + 1.0).abs() < 1e-4);
        assert!((s.ry + 0.5).abs() < 0.01);
    }

    #[test]
    fn builds_lizard_disable_and_restore_feature_reports() {
        let [clear, set] = build_lizard_disable_reports();
        assert_eq!(clear[0], 0x00);
        assert_eq!(clear[1], ID_CLEAR_DIGITAL_MAPPINGS);
        assert_eq!(set[0], 0x00);
        assert_eq!(set[1], ID_SET_SETTINGS_VALUES);
        assert_eq!(set[2], 6);
        assert_eq!(
            set[3..9],
            [
                SETTING_LIZARD_MODE,
                0,
                0,
                SETTING_STEAM_WATCHDOG_ENABLE,
                0,
                0
            ]
        );

        let [def_dig, load_def] = build_lizard_restore_reports();
        assert_eq!(def_dig[0], 0x00);
        assert_eq!(def_dig[1], ID_SET_DEFAULT_DIGITAL_MAPPINGS);
        assert_eq!(load_def[0], 0x00);
        assert_eq!(load_def[1], ID_LOAD_DEFAULT_SETTINGS);
    }

    #[test]
    fn parses_hidraw_uevent_and_usb_interface_number() {
        let uevent = "DRIVER=steam\nHID_ID=0003:000028DE:00001205\nHID_NAME=Valve Software Steam Deck Controller\n";
        assert_eq!(
            parse_hidraw_uevent(uevent),
            Some((VALVE_VID, STEAM_DECK_PID))
        );
        assert_eq!(parse_hidraw_uevent("HID_NAME=Keyboard\n"), None);
        assert_eq!(parse_usb_interface_num("02\n"), Some(2));
        assert_eq!(parse_usb_interface_num("00"), Some(0));
        assert_eq!(parse_usb_interface_num("zz"), None);
    }

    #[test]
    fn deck_input_blender_prefers_live_steam_input_and_falls_back_to_hidraw() {
        let t0 = std::time::Instant::now();
        let mut b = DeckInputBlender::default();

        // Starts on hidraw (works immediately even in Desktop Config).
        let out = b.on_hidraw(
            State {
                buttons: SOUTH,
                ..State::default()
            },
            t0,
        );
        assert!(!b.is_steam_live());
        assert_eq!(out.buttons, SOUTH);

        // First live Steam Input event switches to Steam Input mappings (e.g. remapped NORTH)
        // while preserving Quick Access (`...`) from hidraw.
        let out = b.on_steam(State {
            buttons: NORTH,
            ..State::default()
        });
        assert!(b.is_steam_live());
        assert_eq!(out.buttons, NORTH);

        let out = b.on_hidraw(
            State {
                buttons: QUICK_ACCESS,
                ..State::default()
            },
            t0 + std::time::Duration::from_millis(400),
        );
        assert!(
            b.is_steam_live(),
            "Quick Access alone must not trigger silence fallback"
        );
        assert_eq!(out.buttons, NORTH | QUICK_ACCESS);

        // Release Steam Input, then press hidraw buttons while Steam stays silent >= 250ms
        // (e.g. switched back to Desktop Config) -> falls back to hidraw automatically.
        let _ = b.on_steam(State::default());
        let t1 = t0 + std::time::Duration::from_millis(500);
        let out = b.on_hidraw(
            State {
                buttons: EAST,
                ..State::default()
            },
            t1,
        );
        assert!(b.is_steam_live());
        assert_eq!(out.buttons, 0);

        let out = b.on_hidraw(
            State {
                buttons: EAST,
                ..State::default()
            },
            t1 + STEAM_INPUT_SILENCE_FALLBACK,
        );
        assert!(!b.is_steam_live());
        assert_eq!(out.buttons, EAST);

        // Disconnect clears Steam state and reverts cleanly.
        let _ = b.on_steam(State {
            buttons: WEST,
            ..State::default()
        });
        assert!(b.is_steam_live());
        let out = b.on_steam_disconnected();
        assert!(!b.is_steam_live());
        assert_eq!(out.buttons, EAST);
    }

    #[test]
    fn deck_input_blender_does_not_fall_back_to_hidraw_while_steam_overlay_active() {
        let t0 = std::time::Instant::now();
        let mut b = DeckInputBlender::default();
        let _ = b.on_steam(State {
            buttons: SOUTH,
            ..State::default()
        });
        let _ = b.on_steam(State::default());
        assert!(b.is_steam_live());

        // While Steam's own menu (Steam / `...`) is open, Steam mutes `28de:11ff` while
        // hardware `hidraw` continues emitting menu navigation buttons. Never trip the
        // 250ms silence fallback back to raw `hidraw`.
        let out = b.on_hidraw_with_overlay(
            State {
                buttons: DOWN,
                ..State::default()
            },
            t0,
            true,
        );
        assert!(b.is_steam_live());
        assert_eq!(out.buttons, 0);

        let out = b.on_hidraw_with_overlay(
            State {
                buttons: SOUTH,
                ..State::default()
            },
            t0 + STEAM_INPUT_SILENCE_FALLBACK + std::time::Duration::from_secs(2),
            true,
        );
        assert!(
            b.is_steam_live(),
            "Steam overlay silence must not revert DeckInputBlender to raw hidraw"
        );
        assert_eq!(out.buttons, 0);

        // Even when Steam Input is not live (e.g. Desktop Config / raw hidraw mode),
        // an active SteamOS overlay must suppress raw hidraw and Quick Access reports.
        let mut raw = DeckInputBlender::default();
        let out = raw.on_hidraw_with_overlay(
            State {
                buttons: SOUTH | QUICK_ACCESS,
                ..State::default()
            },
            t0,
            true,
        );
        assert!(!raw.is_steam_live());
        assert_eq!(out.buttons, 0);
    }

    #[test]
    fn classify_hid_read_stops_on_eof_and_retries_eintr_or_wouldblock() {
        assert_eq!(classify_hid_read(Ok(0)), HidReadStep::Stop);
        assert_eq!(classify_hid_read(Ok(REPORT_LEN - 1)), HidReadStep::Continue);
        assert_eq!(
            classify_hid_read(Ok(REPORT_LEN)),
            HidReadStep::Report(REPORT_LEN)
        );
        assert_eq!(
            classify_hid_read(Err(std::io::Error::from(std::io::ErrorKind::Interrupted))),
            HidReadStep::Continue
        );
        assert_eq!(
            classify_hid_read(Err(std::io::Error::from(std::io::ErrorKind::WouldBlock))),
            HidReadStep::Continue
        );
        assert_eq!(
            classify_hid_read(Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe))),
            HidReadStep::Stop
        );
    }
}
