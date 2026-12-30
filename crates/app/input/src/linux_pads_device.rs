use peerparty_base::sync::Mutex;
use std::os::fd::AsRawFd;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::BTN_SOUTH;
use crate::input_hub::{KbmDeviceInfo, KbmKind};
use crate::pad_common::{DeviceKind, Hid, Threads};

#[path = "linux_pads_open.rs"]
mod open_impl;

#[cfg(target_os = "linux")]
use open_impl::attach_deck_steam_companion;
#[cfg(target_os = "linux")]
pub(crate) use open_impl::{clear_non_gamepads, watch_hotplug};
use open_impl::{open, probe};

/// How long a quiet reader/hotplug thread waits before checking `Threads::stopping`.
/// 500 ms cuts idle wakeups 5x on Steam Deck while keeping shutdown responsive.
pub(super) const POLL_MS: i32 = 500;

/// Non-gamepad `/dev/input/event*` paths already probed and rejected, so the 3-second
/// fallback scan doesn't reopen and `ioctl` 15-30 non-gamepad devices on Steam Deck.
/// Cleared whenever `inotify` reports a `/dev/input` change.
pub(super) static NON_GAMEPADS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// `_IOC(_IOC_READ, 'E', nr, size)`.
const fn ior(nr: u32, size: u32) -> libc::c_ulong {
    ((2u32 << 30) | (size << 16) | (0x45 << 8) | nr) as libc::c_ulong
}

/// `EVIOCGID`: bus, vendor, product, version.
pub(super) const EVIOCGID: libc::c_ulong = ior(0x02, 8);
/// `EVIOCGNAME(128)`: the device's name.
pub(super) const EVIOCGNAME: libc::c_ulong = ior(0x06, 128);
/// `EVIOCGPHYS(128)`: physical USB/Bluetooth topology path (for `inst_key`).
pub(super) const EVIOCGPHYS: libc::c_ulong = ior(0x07, 128);
/// `EVIOCGUNIQ(128)`: unique hardware serial / MAC address (for `serial_key`).
pub(super) const EVIOCGUNIQ: libc::c_ulong = ior(0x08, 128);
/// `EVIOCGKEY(96)`: current live key/button state bitmap on open.
pub(super) const EVIOCGKEY: libc::c_ulong = ior(0x18, 96);
/// `EVIOCGBIT(0, 4)`: supported event types (`EV_KEY`, `EV_REL`, `EV_ABS`).
pub(super) const EVIOCGBIT_EV: libc::c_ulong = ior(0x20, 4);
/// `EVIOCGBIT(EV_KEY, 96)`: which keys and buttons it has (KEY_MAX is 0x2ff).
pub(super) const EVIOCGBIT_KEY: libc::c_ulong = ior(0x21, 96);
/// `EVIOCGBIT(EV_FF, 16)`: supported force-feedback effects (`FF_RUMBLE` = 0x50).
#[cfg(target_os = "linux")]
pub(super) const EVIOCGBIT_FF: libc::c_ulong = ior(0x35, 16);
/// `EVIOCSFF`: upload or update a force-feedback effect.
#[cfg(target_os = "linux")]
const EVIOCSFF: libc::c_ulong = super::eviocsff_ioctl() as libc::c_ulong;
/// `EVIOCGABS(axis)`: an axis's value, minimum, maximum, fuzz, flat, resolution.
pub(super) const fn eviocgabs(axis: u16) -> libc::c_ulong {
    ior(0x40 + axis as u32, 24)
}

/// Returns true if an `ioctl(EVIOCSFF)` or `write` errno indicates the evdev device
/// is gone, revoked, or unsupported so further FF pulses should be permanently disabled.
#[cfg(target_os = "linux")]
pub(super) fn is_fatal_ff_errno(errno: i32) -> bool {
    matches!(
        errno,
        libc::ENODEV
            | libc::ENXIO
            | libc::EBADF
            | libc::EACCES
            | libc::EPERM
            | libc::EIO
            | libc::ENOTTY
            | libc::EOPNOTSUPP
    )
}

/// Owns an independent non-blocking read-write evdev fd for uploading and triggering
/// subtle `FF_RUMBLE` UI pulses without sharing file status flags with the reader.
#[cfg(target_os = "linux")]
pub struct FfHandle {
    pub(super) file: std::fs::File,
    pub(super) effect_id: i16,
    pub(super) last_at: Option<std::time::Instant>,
    pub(super) disabled: bool,
}

#[cfg(target_os = "linux")]
impl crate::pad_common::RumbleSink for FfHandle {
    fn pulse(&mut self, haptic: crate::pad_common::Haptic) {
        self.pulse(haptic);
    }
}

#[cfg(target_os = "linux")]
impl FfHandle {
    pub(crate) fn pulse(&mut self, haptic: crate::pad_common::Haptic) {
        use std::io::Write;
        if self.disabled {
            return;
        }
        let now = std::time::Instant::now();
        if haptic == crate::pad_common::Haptic::Tick
            && self.last_at.is_some_and(|t| {
                now.saturating_duration_since(t) < std::time::Duration::from_millis(40)
            })
        {
            return;
        }
        let (ms, strong, weak) = haptic.params();
        let mut effect = super::FfEffect::rumble(self.effect_id, ms, strong, weak);
        // SAFETY: `self.file` is an open evdev fd and `effect` is a valid initialized `FfEffect`.
        let rc = unsafe { libc::ioctl(self.file.as_raw_fd(), EVIOCSFF, &mut effect) };
        if rc < 0 {
            if std::io::Error::last_os_error()
                .raw_os_error()
                .is_some_and(is_fatal_ff_errno)
            {
                self.disabled = true;
                return;
            }
            // If the driver evicted our FF slot across suspend/resume, reset to `-1` and retry once.
            if self.effect_id >= 0 {
                self.effect_id = -1;
                effect = super::FfEffect::rumble(-1, ms, strong, weak);
                // SAFETY: `self.file` is an open evdev fd and `effect` is a valid initialized `FfEffect`.
                let retry_rc = unsafe { libc::ioctl(self.file.as_raw_fd(), EVIOCSFF, &mut effect) };
                if retry_rc < 0 {
                    if std::io::Error::last_os_error()
                        .raw_os_error()
                        .is_some_and(is_fatal_ff_errno)
                    {
                        self.disabled = true;
                    }
                    return;
                }
            } else {
                return;
            }
        }
        self.effect_id = effect.id;
        self.last_at = Some(now);
        // SAFETY: `libc::input_event` is a plain C struct where zero-initialization is valid.
        let mut ev: libc::input_event = unsafe { std::mem::zeroed() };
        ev.type_ = super::EV_FF;
        ev.code = effect.id as u16;
        ev.value = 1;
        // SAFETY: `ev` is an initialized POD `libc::input_event` borrowed for the duration of `write`.
        let bytes = unsafe {
            std::slice::from_raw_parts(
                (&ev as *const libc::input_event).cast::<u8>(),
                std::mem::size_of::<libc::input_event>(),
            )
        };
        if let Err(e) = self.file.write(bytes)
            && e.kind() != std::io::ErrorKind::WouldBlock
            && e.raw_os_error().is_some_and(is_fatal_ff_errno)
        {
            self.disabled = true;
        }
    }
}

pub(super) fn read_ioctl_str(fd: libc::c_int, req: libc::c_ulong) -> String {
    let mut buf = [0u8; 128];
    // SAFETY: `fd` is an open evdev descriptor and `req` writes at most 128 bytes into `buf`.
    let n = unsafe { libc::ioctl(fd, req, buf.as_mut_ptr()) };
    if n > 0 {
        let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        String::from_utf8_lossy(buf.get(..len).unwrap_or(&buf))
            .trim()
            .to_string()
    } else {
        String::new()
    }
}

pub(super) fn classify_kind(product: &str, keys: &[u8; 96]) -> DeviceKind {
    let has = |code: u16| {
        keys.get(usize::from(code / 8))
            .is_some_and(|b| b & (1 << (code % 8)) != 0)
    };
    let contains_ascii_ci = |hay: &str, needle: &[u8]| {
        hay.as_bytes()
            .windows(needle.len())
            .any(|w| w.eq_ignore_ascii_case(needle))
    };
    // BTN_GEAR_DOWN (0x150) / BTN_GEAR_UP (0x151) or steering-wheel product names.
    if has(0x150)
        || has(0x151)
        || contains_ascii_ci(product, b"wheel")
        || contains_ascii_ci(product, b"driving force")
        || contains_ascii_ci(product, b"fanatec")
    {
        return DeviceKind::Wheel;
    }
    if contains_ascii_ci(product, b"hotas")
        || contains_ascii_ci(product, b"flight")
        || contains_ascii_ci(product, b"joystick")
    {
        return DeviceKind::FlightStick;
    }
    DeviceKind::Gamepad
}

/// Enumerates physical keyboards and mice visible in `/dev/input/event*` (static descriptors only).
fn enumerate_kbm_devices() -> Vec<KbmDeviceInfo> {
    let Ok(dir) = std::fs::read_dir("/dev/input") else {
        return Vec::new();
    };
    let mut paths: Vec<String> = dir
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("event"))
        .map(|e| e.path().to_string_lossy().into_owned())
        .collect();
    paths.sort_by(|a, b| {
        super::event_node_num(a)
            .cmp(&super::event_node_num(b))
            .then_with(|| a.cmp(b))
    });
    let mut out = Vec::new();
    for path in paths {
        let Ok(file) = std::fs::File::open(&path) else {
            continue;
        };
        let fd = file.as_raw_fd();
        let mut ev_bits = [0u8; 4];
        let mut keys = [0u8; 96];
        // SAFETY: `fd` is an open evdev descriptor and `ev_bits` matches `EVIOCGBIT_EV` (4 bytes).
        let ev_rc = unsafe { libc::ioctl(fd, EVIOCGBIT_EV, ev_bits.as_mut_ptr()) };
        // SAFETY: `fd` is an open evdev descriptor and `keys` matches `EVIOCGBIT_KEY` (96 bytes).
        let key_rc = unsafe { libc::ioctl(fd, EVIOCGBIT_KEY, keys.as_mut_ptr()) };
        if ev_rc < 0 || key_rc < 0 {
            continue;
        }
        let has_ev = |ev: u8| {
            ev_bits
                .get(usize::from(ev / 8))
                .is_some_and(|b| b & (1 << (ev % 8)) != 0)
        };
        let has_key = |code: u16| {
            keys.get(usize::from(code / 8))
                .is_some_and(|b| b & (1 << (code % 8)) != 0)
        };
        // Skip gamepads (BTN_SOUTH).
        if has_key(BTN_SOUTH) {
            continue;
        }
        let is_kb = has_ev(1) && has_key(30) && has_key(28); // KEY_A (30) + KEY_ENTER (28)
        let is_mouse = has_ev(2) && has_key(0x110); // EV_REL (2) + BTN_LEFT (0x110)
        if !is_kb && !is_mouse {
            continue;
        }
        let mut id = [0u16; 4];
        // SAFETY: `fd` is an open evdev descriptor and `id` matches `EVIOCGID` (8 bytes).
        let id_rc = unsafe { libc::ioctl(fd, EVIOCGID, id.as_mut_ptr()) };
        let (bustype, vendor, product) = if id_rc >= 0 {
            (id[0], id[1], id[2])
        } else {
            (0, 0, 0)
        };
        let label = read_ioctl_str(fd, EVIOCGNAME);
        if crate::input_hub::linux_raw::is_steam_virtual_kbm(bustype, vendor, product, &label) {
            continue;
        }
        let phys = read_ioctl_str(fd, EVIOCGPHYS);
        let uniq = read_ioctl_str(fd, EVIOCGUNIQ);
        let key_seed = if !uniq.is_empty() {
            uniq.as_str()
        } else if !phys.is_empty() {
            phys.as_str()
        } else {
            path.as_str()
        };
        let (kb_key, ms_key) =
            crate::input_hub::linux_raw::kbm_device_keys(key_seed, is_kb, is_mouse);
        if let Some(key) = kb_key {
            out.push(KbmDeviceInfo {
                key,
                token: format!("kb:{key:016x}"),
                kind: KbmKind::Keyboard,
                label: if label.is_empty() {
                    format!("Keyboard ({path})")
                } else {
                    label.clone()
                },
                badge: if phys.contains("usb") {
                    "USB".into()
                } else {
                    "evdev".into()
                },
                active: false,
                last_activity: String::new(),
            });
        }
        if let Some(mkey) = ms_key {
            out.push(KbmDeviceInfo {
                key: mkey,
                token: format!("mouse:{mkey:016x}"),
                kind: KbmKind::Mouse,
                label: if label.is_empty() {
                    format!("Mouse ({path})")
                } else {
                    label
                },
                badge: if phys.contains("usb") {
                    "USB".into()
                } else {
                    "evdev".into()
                },
                active: false,
                last_activity: String::new(),
            });
        }
    }
    out
}

#[derive(Default)]
struct KbmListCache {
    entries: Vec<KbmDeviceInfo>,
    cached_gen: u64,
    updated_at: Option<std::time::Instant>,
    in_flight: bool,
    wake: Option<Box<dyn FnOnce() + Send>>,
}

/// Enumerates physical keyboards and mice visible in `/dev/input/event*` for Input Stage
/// without blocking the caller: returns the cached snapshot immediately and refreshes on
/// a background thread when uninitialized, stale, or after an evdev hotplug event.
pub fn list_kbm_devices_with_wake(wake: Option<Box<dyn FnOnce() + Send>>) -> Vec<KbmDeviceInfo> {
    static CACHE: std::sync::OnceLock<Mutex<KbmListCache>> = std::sync::OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(KbmListCache::default()));
    let cur_gen = crate::input_hub::linux_raw::hotplug_gen();
    let ttl = if crate::input_hub::linux_raw::is_inotify_active() {
        std::time::Duration::from_secs(15)
    } else {
        std::time::Duration::from_secs(4)
    };
    let (mut out, spawn) = {
        let mut guard = cache.lock();
        let stale = guard
            .updated_at
            .is_none_or(|at| guard.cached_gen != cur_gen || at.elapsed() >= ttl);
        let mut should_spawn = false;
        if stale {
            if wake.is_some() && guard.wake.is_none() {
                guard.wake = wake;
            }
            if !guard.in_flight {
                guard.in_flight = true;
                should_spawn = true;
            }
        }
        (guard.entries.clone(), should_spawn)
    };
    if spawn
        && std::thread::Builder::new()
            .name("peerparty-kbm-enum".into())
            .spawn(move || {
                let mut any_changed = false;
                for attempt in 0..4 {
                    let gen_before = crate::input_hub::linux_raw::hotplug_gen();
                    let fresh = enumerate_kbm_devices();
                    let gen_after = crate::input_hub::linux_raw::hotplug_gen();
                    let (done, wake_cb) = {
                        let mut guard = cache.lock();
                        let changed = guard.entries != fresh || guard.updated_at.is_none();
                        any_changed |= changed;
                        guard.entries = fresh;
                        guard.cached_gen = gen_before;
                        guard.updated_at = Some(std::time::Instant::now());
                        if gen_after != gen_before && attempt < 3 {
                            (false, None)
                        } else {
                            guard.in_flight = false;
                            let cb = if any_changed || gen_after != gen_before {
                                guard.wake.take()
                            } else {
                                None
                            };
                            guard.wake = None;
                            (true, cb)
                        }
                    };
                    if done {
                        if let Some(w) = wake_cb {
                            w();
                        }
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            })
            .is_err()
    {
        let mut guard = cache.lock();
        guard.in_flight = false;
        guard.wake = None;
    }
    for d in &mut out {
        let (active, last_activity) = crate::input_hub::linux_raw::activity_for(d.key);
        d.active = active;
        d.last_activity = last_activity;
    }
    out
}

/// Returns the cached physical keyboard/mouse device list without registering a wake callback.
pub fn list_kbm_devices() -> Vec<KbmDeviceInfo> {
    list_kbm_devices_with_wake(None)
}

/// Opens every gamepad in `/dev/input` not read yet, each read on one of `threads`.
pub(crate) fn scan(list: &Arc<Mutex<Vec<Hid>>>, threads: &Arc<Threads>) {
    let Ok(dir) = std::fs::read_dir("/dev/input") else {
        return;
    };
    let mut paths: Vec<String> = dir
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("event"))
        .map(|e| e.path().to_string_lossy().into_owned())
        .collect();
    paths.sort_by(|a, b| {
        super::event_node_num(a)
            .cmp(&super::event_node_num(b))
            .then_with(|| a.cmp(b))
    });

    let mut physical = Vec::new();
    let mut virtual_xbox = Vec::new();
    for path in paths {
        if threads.stopping() {
            return;
        }
        if list
            .lock()
            .iter()
            .any(|h| h.alive.load(Ordering::Acquire) && h.path == path)
        {
            continue;
        }
        #[cfg(target_os = "linux")]
        if crate::steamdeck_hid::is_steam_companion_path(&path) {
            continue;
        }
        if NON_GAMEPADS.lock().iter().any(|p| p == &path) {
            continue;
        }
        let Some(probed) = probe(path) else { continue };
        if super::is_virtual_xbox_pad(probed.bus, &probed.product) {
            virtual_xbox.push(probed);
        } else {
            physical.push(probed);
        }
    }

    // 1. Open newly discovered physical (non-virtual) pads first so virtual-pad
    //    deduplication sees them immediately regardless of `/dev/input/eventN` order.
    for probed in physical {
        if threads.stopping() {
            return;
        }
        open(list, threads, probed);
    }

    // 2. Open the direct Steam Deck `hidraw` reader first (if Deck hardware is present)
    //    so `plan_virtual_pads` sees `has_hidraw_deck = true` on the very first pass and
    //    suppresses redundant Steam Input `28de:11ff` virtual mirrors immediately.
    #[cfg(target_os = "linux")]
    crate::steamdeck_hid::scan(list, threads);

    // 2b. Attach Steam Input's lowest-index Deck virtual pad (`28de:11ff`, pad 0) as an
    //     internal companion to `steamdeck_hid` (not a separate seat!) so custom Steam
    //     Input mappings and Deck vibration (`FF_RUMBLE`) work seamlessly whenever Steam
    //     Input Gamepad Mode is active, while `hidraw` guarantees zero-downtime fallback.
    #[cfg(target_os = "linux")]
    if crate::steamdeck_hid::needs_steam_companion() {
        let best_idx = virtual_xbox
            .iter()
            .enumerate()
            .filter(|(_, p)| {
                p.vid == crate::steamdeck_hid::VALVE_VID
                    && p.pid == crate::steamdeck_hid::STEAM_VIRTUAL_PID
            })
            .min_by(|(_, a), (_, b)| {
                super::virtual_xbox_pad_index(&a.product)
                    .unwrap_or(u32::MAX)
                    .cmp(&super::virtual_xbox_pad_index(&b.product).unwrap_or(u32::MAX))
                    .then_with(|| {
                        super::event_node_num(&a.path)
                            .unwrap_or(u32::MAX)
                            .cmp(&super::event_node_num(&b.path).unwrap_or(u32::MAX))
                    })
                    .then_with(|| a.path.cmp(&b.path))
            })
            .map(|(idx, _)| idx);
        if let Some(idx) = best_idx {
            let companion = virtual_xbox.remove(idx);
            attach_deck_steam_companion(list, threads, companion);
        }
    }

    // 3. Reconcile Steam Input virtual Xbox 360 pads (`BUS_VIRTUAL = 0x06`) against
    //    live physical pads: evict any previously opened virtual pads that became
    //    redundant when a physical pad arrived, and open only non-redundant new ones.
    #[cfg(target_os = "linux")]
    let has_deck_hw = crate::steamdeck_hid::has_deck_hardware();
    #[cfg(not(target_os = "linux"))]
    let has_deck_hw = false;
    #[cfg(target_os = "linux")]
    let has_steam_companion = crate::steamdeck_hid::has_steam_companion();
    #[cfg(not(target_os = "linux"))]
    let has_steam_companion = false;

    let plan = {
        let mut guard = list.lock();
        let existing: Vec<super::PadSummary> = guard
            .iter()
            .filter(|h| h.alive.load(Ordering::Acquire))
            .map(|h| super::PadSummary {
                path: h.path.clone(),
                bus: h.bus,
                vid: h.vid,
                pid: h.pid,
                product: h.product.clone(),
            })
            .collect();
        let new_virtual: Vec<super::PadSummary> = virtual_xbox
            .iter()
            .map(|p| super::PadSummary {
                path: p.path.clone(),
                bus: p.bus,
                vid: p.vid,
                pid: p.pid,
                product: p.product.clone(),
            })
            .collect();
        let plan =
            super::plan_virtual_pads(&existing, &new_virtual, has_deck_hw, has_steam_companion);
        if !plan.evict_paths.is_empty() {
            guard.retain(|h| {
                if plan.evict_paths.iter().any(|p| p == &h.path) {
                    h.alive.store(false, Ordering::Release);
                    false
                } else {
                    true
                }
            });
        }
        plan
    };

    for probed in virtual_xbox {
        if threads.stopping() {
            return;
        }
        if plan.open_paths.iter().any(|p| p == &probed.path) {
            open(list, threads, probed);
        }
    }
}
