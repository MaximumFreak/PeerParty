use peerparty_base::sync::Mutex;
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use super::{
    DECK_HID_INTERFACE, DeckInputBlender, HIDRAW_PATH_PREFIX, HidReadStep, STEAM_DECK_PID,
    VALVE_VID, build_lizard_disable_reports, build_lizard_restore_reports, classify_hid_read,
    parse_deck_report, parse_hidraw_uevent, parse_usb_interface_num,
};
use crate::pad_common::{DeviceKind, Hid, State, Style, Threads};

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

/// Shared blender, Deck `Hid` state, and `alive` flag returned when claiming the
/// Steam Input companion slot.
pub type SteamCompanion = (
    Arc<Mutex<DeckInputBlender>>,
    Arc<Mutex<State>>,
    Arc<AtomicBool>,
);

/// Claims the Steam Input companion slot for `vpad_path` (`28de:11ff`, pad 0), returning
/// the shared blender, Deck `Hid` state, and Deck `alive` flag.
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
            // Lock order is `list` -> `DECK_BRIDGE` (no call site acquires `list` while
            // holding `DECK_BRIDGE`). Re-check detachment while holding `list` so a
            // concurrent `claim_steam_companion` + `deck.ff = Some(...)` cannot be
            // clobbered between dropping `DECK_BRIDGE` and locking `list`.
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

static PROBE_LOGGED: AtomicBool = AtomicBool::new(false);

fn log_probe_once(msg: &str) {
    if !PROBE_LOGGED.swap(true, Ordering::AcqRel) {
        peerparty_rt::logging::shell_note(msg);
    }
}

fn proc_is_live(pid_str: &str) -> bool {
    let Ok(raw) = fs::read_to_string(format!("/proc/{pid_str}/stat")) else {
        return false;
    };
    let Some(rparen) = raw.rfind(')') else {
        return false;
    };
    let Some(state) = raw
        .get(rparen + 1..)
        .and_then(|s| s.split_whitespace().next())
    else {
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
    if let Some(home) = peerparty_rt::os::linux::home() {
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

/// Cached result of `discover_deck_hidraw().is_some()`:
/// `0` = unknown, `1` = absent, `2` = present.
static DECK_HW_CACHE: AtomicU8 = AtomicU8::new(0);

/// Returns true when the Steam Deck's built-in controller (`28de:1205`, USB
/// interface 2) is present in `/sys/class/hidraw`.
pub fn has_deck_hardware() -> bool {
    match DECK_HW_CACHE.load(Ordering::Acquire) {
        1 => false,
        2 => true,
        _ => {
            let present = discover_deck_hidraw().is_some();
            DECK_HW_CACHE.store(if present { 2 } else { 1 }, Ordering::Release);
            present
        }
    }
}

fn send_feature_65(fd: libc::c_int, packet: &[u8; 65]) -> Result<(), i32> {
    let mut buf = *packet;
    // SAFETY: `fd` is an open hidraw descriptor and `buf` is a 65-byte buffer matching `HIDIOCSFEATURE_65`.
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
        peerparty_rt::logging::shell_note(&format!(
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
            DECK_HW_CACHE.store(2, Ordering::Release);
            return;
        }
    }
    let Some(dev_path) = discover_deck_hidraw() else {
        DECK_HW_CACHE.store(1, Ordering::Release);
        return;
    };
    DECK_HW_CACHE.store(2, Ordering::Release);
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
        peerparty_rt::logging::shell_note(&format!(
            "steamdeck_hid: opened {} O_RDWR steam_running=false lizard_disable={lizard_disabled} (0x81={r0:?}, 0x87={r1:?})",
            dev_path.display()
        ));
    } else {
        peerparty_rt::logging::shell_note(&format!(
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
    let inst_key = peerparty_base::hash::fnv1a64(hid_path.as_bytes());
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
            // SAFETY: `pfd` points to a valid single `libc::pollfd` entry for the duration of `poll`.
            let polled = unsafe { libc::poll(&mut pfd, 1, POLL_MS) };
            match polled {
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
                    if let Some(bytes) = buf.get(..n)
                        && let Some(s) = parse_deck_report(bytes)
                    {
                        let steam_overlay =
                            peerparty_rt::shell_state::gamescope_steam_overlay_active();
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
