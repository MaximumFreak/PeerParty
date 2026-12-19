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

#![cfg_attr(not(target_os = "linux"), allow(dead_code, unused_imports))]

use crate::pad::{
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
pub const ID_SET_DEFAULT_DIGITAL_MAPPINGS: u8 = 0x85;
pub const ID_SET_SETTINGS_VALUES: u8 = 0x87;
pub const ID_LOAD_DEFAULT_SETTINGS: u8 = 0x8e;
/// Settings register IDs used with `ID_SET_SETTINGS_VALUES`.
pub const SETTING_LIZARD_MODE: u8 = 0x09;
pub const SETTING_STEAM_WATCHDOG_ENABLE: u8 = 0x47;

/// Parses a 64-byte Steam Deck `0x09` (`ID_CONTROLLER_DECK_STATE`) raw HID input report
/// into `host::pad::State`. Returns `None` for non-state packets or truncated slices.
pub fn parse_deck_report(data: &[u8]) -> Option<State> {
    if data.len() < REPORT_LEN
        || data[0] != 0x01
        || data[1] != 0x00
        || data[2] != ID_CONTROLLER_DECK_STATE
    {
        return None;
    }
    let b8 = data[8];
    let b9 = data[9];
    let b10 = data[10];
    let b11 = data[11];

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
    if data[14] & (1 << 2) != 0 {
        buttons |= QUICK_ACCESS;
    }

    let lt_raw = u16::from_le_bytes([data[44], data[45]]);
    let rt_raw = u16::from_le_bytes([data[46], data[47]]);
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
        (f32::from(i16::from_le_bytes([data[off], data[off + 1]])) / 32767.0).clamp(-1.0, 1.0)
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
    #[cfg(test)]
    pub fn on_hidraw(&mut self, s: State, now: std::time::Instant) -> State {
        self.on_hidraw_with_overlay(s, now, false)
    }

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

    pub fn on_steam(&mut self, s: State) -> State {
        self.steam = s;
        if s.in_use() {
            self.steam_live = true;
            self.hidraw_only_since = None;
        }
        self.effective()
    }

    pub fn on_steam_disconnected(&mut self) -> State {
        self.steam = State::default();
        self.steam_live = false;
        self.hidraw_only_since = None;
        self.effective()
    }

    #[cfg(test)]
    pub fn is_steam_live(&self) -> bool {
        self.steam_live
    }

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
mod imp {
    use peerparty_base::sync::Mutex;
    use std::fs::{self, File, OpenOptions};
    use std::io::Read;
    use std::os::fd::AsRawFd;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::{
        DECK_HID_INTERFACE, DeckInputBlender, HIDRAW_PATH_PREFIX, HidReadStep, STEAM_DECK_PID,
        VALVE_VID, build_lizard_disable_reports, build_lizard_restore_reports, classify_hid_read,
        parse_deck_report, parse_hidraw_uevent, parse_usb_interface_num,
    };
    use crate::pad::{DeviceKind, Hid, State, Style, Threads};

    struct DeckBridge {
        blender: Arc<Mutex<DeckInputBlender>>,
        state: Arc<Mutex<State>>,
        alive: Arc<AtomicBool>,
        list: std::sync::Weak<Mutex<Vec<Hid>>>,
        steam_vpad_path: Option<String>,
    }

    static DECK_BRIDGE: Mutex<Option<DeckBridge>> = Mutex::new(None);

    /// True when the direct Steam Deck `hidraw` reader is alive and does not yet have a
    /// Steam Input `28de:11ff` companion attached for custom mappings and rumble.
    pub fn needs_steam_companion() -> bool {
        let guard = DECK_BRIDGE.lock();
        guard
            .as_ref()
            .is_some_and(|b| b.alive.load(Ordering::Acquire) && b.steam_vpad_path.is_none())
    }

    /// True when the direct Steam Deck `hidraw` reader currently has an attached Steam
    /// Input `28de:11ff` companion.
    pub fn has_steam_companion() -> bool {
        let guard = DECK_BRIDGE.lock();
        guard
            .as_ref()
            .is_some_and(|b| b.alive.load(Ordering::Acquire) && b.steam_vpad_path.is_some())
    }

    /// True when `path` is the evdev node currently owned by the Steam Deck's internal
    /// Steam Input companion reader (so periodic `pads::scan` passes do not re-probe or
    /// open it as a second standalone controller).
    pub fn is_steam_companion_path(path: &str) -> bool {
        let guard = DECK_BRIDGE.lock();
        guard.as_ref().is_some_and(|b| {
            b.alive.load(Ordering::Acquire) && b.steam_vpad_path.as_deref() == Some(path)
        })
    }

    /// Claims the Steam Input companion slot for `vpad_path` (`28de:11ff`, pad 0), returning
    /// the shared blender, Deck `Hid` state, and Deck `alive` flag.
    pub type SteamCompanion = (
        Arc<Mutex<DeckInputBlender>>,
        Arc<Mutex<State>>,
        Arc<AtomicBool>,
    );

    pub fn claim_steam_companion(vpad_path: &str) -> Option<SteamCompanion> {
        let mut guard = DECK_BRIDGE.lock();
        let b = guard.as_mut()?;
        if !b.alive.load(Ordering::Acquire) || b.steam_vpad_path.is_some() {
            return None;
        }
        b.steam_vpad_path = Some(vpad_path.to_string());
        Some((b.blender.clone(), b.state.clone(), b.alive.clone()))
    }

    /// Releases the Steam Input companion slot when its evdev reader exits, clears its
    /// attached `FF_RUMBLE` handle so the disconnected evdev fd is not leaked, and reverts
    /// the Deck controller immediately to `hidraw`.
    pub fn release_steam_companion(vpad_path: &str) {
        let update = {
            let mut guard = DECK_BRIDGE.lock();
            if let Some(b) = guard.as_mut()
                && b.steam_vpad_path.as_deref() == Some(vpad_path)
            {
                b.steam_vpad_path = None;
                let s = b.blender.lock().on_steam_disconnected();
                Some((b.list.clone(), b.state.clone(), b.alive.clone(), s))
            } else {
                None
            }
        };
        if let Some((list, state, alive, s)) = update {
            if let Some(list) = list.upgrade() {
                let mut guard = list.lock();
                let still_detached = DECK_BRIDGE
                    .lock()
                    .as_ref()
                    .is_some_and(|b| Arc::ptr_eq(&b.alive, &alive) && b.steam_vpad_path.is_none());
                if still_detached
                    && let Some(deck) = guard.iter_mut().find(|h| Arc::ptr_eq(&h.alive, &alive))
                {
                    deck.ff = None;
                }
            }
            crate::linux_pads::publish_state(&state, s);
        }
    }

    /// Linux `HIDIOCSFEATURE(65)` ioctl request (`_IOWR('H', 0x06, [u8; 65])`).
    const HIDIOCSFEATURE_65: libc::c_ulong =
        (3 << 30) | (65 << 16) | ((b'H' as libc::c_ulong) << 8) | 0x06;
    const POLL_MS: libc::c_int = 120;

    fn fnv1a64(bytes: &[u8]) -> u64 {
        peerparty_base::hash::fnv1a64(bytes)
    }

    static PROBE_LOGGED: AtomicBool = AtomicBool::new(false);

    fn log_probe_once(msg: &str) {
        if !PROBE_LOGGED.swap(true, Ordering::AcqRel) {
            peerparty_launcher_rt::logging::shell_note(msg);
        }
    }

    fn proc_is_live(pid_str: &str) -> bool {
        let Ok(raw) = fs::read_to_string(format!("/proc/{pid_str}/stat")) else {
            return false;
        };
        let Some(rparen) = raw.rfind(')') else {
            return false;
        };
        let Some(state) = raw[rparen + 1..].split_whitespace().next() else {
            return false;
        };
        !matches!(state, "Z" | "X" | "x")
    }

    fn is_live_steam_pid(pid_str: &str) -> bool {
        let Ok(comm) = fs::read_to_string(format!("/proc/{pid_str}/comm")) else {
            return false;
        };
        if comm.trim() != "steam" || !proc_is_live(pid_str) {
            return false;
        }
        if let Ok(cmdline) = fs::read(format!("/proc/{pid_str}/cmdline"))
            && cmdline
                .split(|&b| b == 0)
                .any(|arg| matches!(arg, b"-ifrunning" | b"-shutdown"))
        {
            return false;
        }
        true
    }

    /// Best-effort check for whether the desktop Steam client is currently running.
    pub fn is_steam_client_running() -> bool {
        if let Some(home) = peerparty_launcher_rt::os::linux::home() {
            let pid_file = home.join(".steam").join("steam.pid");
            if let Ok(raw) = fs::read_to_string(&pid_file)
                && let Ok(pid) = raw.trim().parse::<u32>()
                && pid > 1
                && is_live_steam_pid(&pid.to_string())
            {
                return true;
            }
        }
        let Ok(rd) = fs::read_dir("/proc") else {
            return false;
        };
        for entry in rd.flatten() {
            let name = entry.file_name();
            let s = name.to_string_lossy();
            if !s.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            if is_live_steam_pid(&s) {
                return true;
            }
        }
        false
    }

    /// Discovers the `/dev/hidraw*` node for the Steam Deck's built-in controller
    /// (`28de:1205`, USB interface 2).
    pub fn discover_deck_hidraw() -> Option<PathBuf> {
        let rd = fs::read_dir("/sys/class/hidraw").ok()?;
        let mut names: Vec<String> = rd
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("hidraw"))
            .collect();
        names.sort();
        for name in names {
            let sys = Path::new("/sys/class/hidraw").join(&name);
            let Ok(uevent) = fs::read_to_string(sys.join("device/uevent")) else {
                continue;
            };
            if parse_hidraw_uevent(&uevent) != Some((VALVE_VID, STEAM_DECK_PID)) {
                continue;
            }
            // Interface 2 is the controller raw HID stream; interfaces 0/1 are lizard kbd/mouse.
            let iface = fs::read_to_string(sys.join("device/../bInterfaceNumber"))
                .ok()
                .and_then(|s| parse_usb_interface_num(&s));
            if iface == Some(DECK_HID_INTERFACE) {
                let dev = PathBuf::from("/dev").join(&name);
                if dev.exists() {
                    return Some(dev);
                }
            }
        }
        None
    }

    /// Returns true when the Steam Deck's built-in controller (`28de:1205`, USB
    /// interface 2) is present in `/sys/class/hidraw`.
    pub fn has_deck_hardware() -> bool {
        discover_deck_hidraw().is_some()
    }

    fn send_feature_65(fd: libc::c_int, packet: &[u8; 65]) -> Result<(), i32> {
        let mut buf = *packet;
        let rc = unsafe { libc::ioctl(fd, HIDIOCSFEATURE_65, buf.as_mut_ptr()) };
        if rc < 0 {
            Err(std::io::Error::last_os_error().raw_os_error().unwrap_or(-1))
        } else {
            Ok(())
        }
    }

    struct LizardGuard {
        file: File,
        active: bool,
    }

    impl Drop for LizardGuard {
        fn drop(&mut self) {
            if !self.active || is_steam_client_running() {
                return;
            }
            let reports = build_lizard_restore_reports();
            let r0 = send_feature_65(self.file.as_raw_fd(), &reports[0]);
            let r1 = send_feature_65(self.file.as_raw_fd(), &reports[1]);
            peerparty_launcher_rt::logging::shell_note(&format!(
                "steamdeck_hid: restored lizard mode on drop (0x85={r0:?}, 0x8e={r1:?})"
            ));
        }
    }

    /// Scans for the Steam Deck's `28de:1205` interface-2 `hidraw` node and opens a direct
    /// reader unconditionally (active `O_RDWR` + lizard-mode disable when Steam is absent,
    /// or non-intrusive `O_RDONLY` when Steam is running so the Deck works regardless of
    /// Steam Input Desktop Config vs Gamepad Action Set).
    pub(crate) fn scan(list: &Arc<Mutex<Vec<Hid>>>, threads: &Arc<Threads>) {
        if threads.stopping() {
            return;
        }
        {
            let guard = list.lock();
            if guard
                .iter()
                .any(|h| h.alive.load(Ordering::Acquire) && h.path.starts_with(HIDRAW_PATH_PREFIX))
            {
                return;
            }
        }
        let Some(dev_path) = discover_deck_hidraw() else {
            return;
        };
        let hid_path = format!("{HIDRAW_PATH_PREFIX}{}", dev_path.display());

        let steam_running = is_steam_client_running();
        let (file, writable): (File, bool) = if !steam_running {
            match OpenOptions::new().read(true).write(true).open(&dev_path) {
                Ok(f) => (f, true),
                Err(rw_err) => {
                    let rw_errno = rw_err.raw_os_error().unwrap_or(-1);
                    match OpenOptions::new().read(true).open(&dev_path) {
                        Ok(f) => {
                            log_probe_once(&format!(
                                "steamdeck_hid: {} O_RDWR failed (errno={rw_errno}: {rw_err}); fell back to O_RDONLY",
                                dev_path.display()
                            ));
                            (f, false)
                        }
                        Err(ro_err) => {
                            let ro_errno = ro_err.raw_os_error().unwrap_or(-1);
                            log_probe_once(&format!(
                                "steamdeck_hid: {} open failed steam_running=false (O_RDWR errno={rw_errno}, O_RDONLY errno={ro_errno}: {ro_err})",
                                dev_path.display()
                            ));
                            return;
                        }
                    }
                }
            }
        } else {
            match OpenOptions::new().read(true).open(&dev_path) {
                Ok(f) => (f, false),
                Err(ro_err) => {
                    let ro_errno = ro_err.raw_os_error().unwrap_or(-1);
                    log_probe_once(&format!(
                        "steamdeck_hid: {} passive O_RDONLY failed steam_running=true (errno={ro_errno}: {ro_err})",
                        dev_path.display()
                    ));
                    return;
                }
            }
        };

        let mut lizard_disabled = false;
        if writable {
            let reports = build_lizard_disable_reports();
            let r0 = send_feature_65(file.as_raw_fd(), &reports[0]);
            let r1 = send_feature_65(file.as_raw_fd(), &reports[1]);
            lizard_disabled = r0.is_ok() && r1.is_ok();
            peerparty_launcher_rt::logging::shell_note(&format!(
                "steamdeck_hid: opened {} O_RDWR steam_running=false lizard_disable={lizard_disabled} (0x81={r0:?}, 0x87={r1:?})",
                dev_path.display()
            ));
        } else {
            peerparty_launcher_rt::logging::shell_note(&format!(
                "steamdeck_hid: opened {} O_RDONLY passive fallback (steam_running={steam_running})",
                dev_path.display()
            ));
        }
        // Construct LizardGuard immediately so even a failed thread spawn restores Lizard Mode.
        let mut lizard_guard = LizardGuard {
            file,
            active: lizard_disabled,
        };
        PROBE_LOGGED.store(true, Ordering::Release);

        let state = Arc::new(Mutex::new(State::default()));
        let alive = Arc::new(AtomicBool::new(true));
        let blender = Arc::new(Mutex::new(DeckInputBlender::default()));
        let inst_key = fnv1a64(hid_path.as_bytes());
        {
            let mut bridge = DECK_BRIDGE.lock();
            *bridge = Some(DeckBridge {
                blender: blender.clone(),
                state: state.clone(),
                alive: alive.clone(),
                list: Arc::downgrade(list),
                steam_vpad_path: None,
            });
        }
        {
            let mut guard = list.lock();
            // Evict any silent kernel hid-steam evdev 28de:1205 entry so the Deck's built-in
            // controls never appear twice in the device list.
            guard.retain(|h| {
                if h.bus != 0x06
                    && h.vid == VALVE_VID
                    && h.pid == STEAM_DECK_PID
                    && !h.path.starts_with(HIDRAW_PATH_PREFIX)
                {
                    h.alive.store(false, Ordering::Release);
                    false
                } else {
                    true
                }
            });
            guard.push(Hid {
                path: hid_path,
                bus: 0x03,
                vid: VALVE_VID,
                pid: STEAM_DECK_PID,
                name: Arc::from(format!("HID {VALVE_VID:04x}:{STEAM_DECK_PID:04x}")),
                product: "Valve Steam Deck Controller (HID)".into(),
                style: Style::Xbox,
                kind: DeviceKind::Gamepad,
                state: state.clone(),
                alive: alive.clone(),
                ff: None,
                home: true,
                stick: 0,
                serial_key: 0,
                inst_key,
            });
        }

        let (stop, reader_alive) = (threads.clone(), alive.clone());
        let started = threads.spawn("peerparty-steamdeck-hid", move || {
            let mut buf = [0u8; 128];
            while !stop.stopping() && reader_alive.load(Ordering::Acquire) {
                let mut pfd = libc::pollfd {
                    fd: lizard_guard.file.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                match unsafe { libc::poll(&mut pfd, 1, POLL_MS) } {
                    0 => continue,
                    n if n < 0
                        && std::io::Error::last_os_error().kind()
                            == std::io::ErrorKind::Interrupted =>
                    {
                        continue;
                    }
                    n if n < 0 => break,
                    _ => {}
                }
                if pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                    break;
                }
                match classify_hid_read(lizard_guard.file.read(&mut buf)) {
                    HidReadStep::Report(n) => {
                        if let Some(s) = parse_deck_report(&buf[..n]) {
                            let steam_overlay =
                                peerparty_launcher_rt::shell_state::gamescope_steam_overlay_active(
                                );
                            let out = blender.lock().on_hidraw_with_overlay(
                                s,
                                std::time::Instant::now(),
                                steam_overlay,
                            );
                            crate::linux_pads::publish_state(&state, out);
                        }
                    }
                    HidReadStep::Continue => continue,
                    HidReadStep::Stop => break,
                }
            }
            // Clear any held buttons/axes before marking dead so sleep/wake or sudden
            // disconnects never leave a ghost button stuck in the UI or overlay.
            crate::linux_pads::publish_state(&state, State::default());
            reader_alive.store(false, Ordering::Release);
        });
        if !started {
            alive.store(false, Ordering::Release);
            list.lock().retain(|e| !Arc::ptr_eq(&e.alive, &alive));
            let mut bridge = DECK_BRIDGE.lock();
            if bridge
                .as_ref()
                .is_some_and(|b| Arc::ptr_eq(&b.alive, &alive))
            {
                *bridge = None;
            }
        }
    }
}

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
