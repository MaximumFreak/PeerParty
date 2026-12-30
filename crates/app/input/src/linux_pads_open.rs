use peerparty_base::sync::Mutex;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use peerparty_base::hash::fnv1a64;

use super::super::{
    ABS_HAT0X, ABS_HAT0Y, ABS_RX, ABS_RY, ABS_RZ, ABS_X, ABS_Y, ABS_Z, AbsRange, BTN_SOUTH,
    EVENT_SIZE, EvdevReadStep, Event, Ranges, Translate, classify_evdev_read, events,
    publish_state, uses_xbox_labels,
};
#[cfg(target_os = "linux")]
use super::super::{EV_FF, FF_RUMBLE};
#[cfg(target_os = "linux")]
use super::EVIOCGBIT_FF;
#[cfg(target_os = "linux")]
use super::FfHandle;
use super::{
    EVIOCGBIT_EV, EVIOCGBIT_KEY, EVIOCGID, EVIOCGKEY, EVIOCGNAME, EVIOCGPHYS, EVIOCGUNIQ,
    NON_GAMEPADS, POLL_MS, classify_kind, eviocgabs, read_ioctl_str,
};
#[cfg(target_os = "linux")]
use crate::pad_common::RumbleSink;
use crate::pad_common::{Hid, Threads, style_of};

/// Clears the negative non-gamepad cache (called on explicit `request_rescan()`).
#[cfg(target_os = "linux")]
pub(crate) fn clear_non_gamepads() {
    NON_GAMEPADS.lock().clear();
}

/// Watches `/dev/input` with Linux `inotify` (`IN_CREATE | IN_ATTRIB | IN_MOVED_TO`)
/// so USB and Bluetooth controllers waking from sleep trigger an immediate rescan
/// instead of waiting for the periodic fallback timer.
#[cfg(target_os = "linux")]
pub(crate) fn watch_hotplug(
    dirty: Arc<AtomicBool>,
    active: Arc<AtomicBool>,
    threads: &Arc<Threads>,
) {
    let fd = crate::input_hub::linux_raw::open_dev_input_inotify();
    if fd < 0 {
        return;
    }
    active.store(true, Ordering::Release);
    let active_flag = active.clone();
    let stop = threads.clone();
    let started = threads.spawn("peerparty-pad-hotplug", move || {
        let mut buf = [0u8; 4096];
        let hdr_size = std::mem::size_of::<libc::inotify_event>();
        let mut watch_removed = false;
        let mut acl_retry_at: Option<std::time::Instant> = None;
        while !stop.stopping() && !watch_removed {
            if acl_retry_at.is_some_and(|at| std::time::Instant::now() >= at) {
                acl_retry_at = None;
                dirty.store(true, Ordering::Release);
            }
            let wait_ms = match acl_retry_at {
                Some(at) => {
                    let rem = at.saturating_duration_since(std::time::Instant::now());
                    let ms = (rem.as_nanos().saturating_add(999_999) / 1_000_000) as i32;
                    ms.clamp(1, POLL_MS)
                }
                None => POLL_MS,
            };
            let mut pfd = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: `pfd` points to one initialized `libc::pollfd` with open `fd`.
            let polled = unsafe { libc::poll(&mut pfd, 1, wait_ms) };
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
            let mut saw_event_node = false;
            loop {
                // SAFETY: `fd` is non-blocking and `buf.len()` matches the read byte count.
                let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
                if n <= 0 {
                    break;
                }
                let mut off = 0usize;
                let total = n as usize;
                while off + hdr_size <= total {
                    // SAFETY: `off + hdr_size <= total <= buf.len()`, and `read_unaligned` handles any alignment.
                    let ev = unsafe {
                        std::ptr::read_unaligned(
                            buf.as_ptr().add(off).cast::<libc::inotify_event>(),
                        )
                    };
                    let name_len = ev.len as usize;
                    let next = off.saturating_add(hdr_size).saturating_add(name_len);
                    if next > total {
                        break;
                    }
                    if ev.mask & libc::IN_Q_OVERFLOW != 0 {
                        saw_event_node = true;
                    }
                    if ev.mask & libc::IN_IGNORED != 0 {
                        watch_removed = true;
                        break;
                    }
                    if name_len > 0
                        && let Some(raw) = buf.get(off + hdr_size..off + hdr_size + name_len)
                    {
                        let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
                        if let Some(bytes) = raw.get(..end)
                            && let Ok(name) = std::str::from_utf8(bytes)
                            && super::super::is_event_node_name(name)
                        {
                            saw_event_node = true;
                        }
                    }
                    off = next;
                }
            }
            if saw_event_node {
                NON_GAMEPADS.lock().clear();
                // Brief settle so udev/logind finishes applying session ACLs on fast USB
                // devices, plus a single non-blocking 180 ms follow-up retry for slower
                // Bluetooth reconnects whose ACLs arrive after IN_CREATE.
                std::thread::sleep(std::time::Duration::from_millis(35));
                dirty.store(true, Ordering::Release);
                acl_retry_at =
                    Some(std::time::Instant::now() + std::time::Duration::from_millis(180));
            }
        }
        active_flag.store(false, Ordering::Release);
        // SAFETY: `fd` is owned by this thread and closed once on exit.
        unsafe { libc::close(fd) };
    });
    if !started {
        active.store(false, Ordering::Release);
        // SAFETY: Thread did not start, so `fd` remains owned here.
        unsafe { libc::close(fd) };
    }
}

pub(super) struct ProbedPad {
    pub(super) file: std::fs::File,
    pub(super) path: String,
    pub(super) keys: [u8; 96],
    pub(super) bus: u16,
    pub(super) vid: u16,
    pub(super) pid: u16,
    pub(super) product: String,
    pub(super) phys: String,
    pub(super) uniq: String,
}

pub(super) fn probe(path: String) -> Option<ProbedPad> {
    let file = std::fs::File::open(&path).ok()?;
    let fd = file.as_raw_fd();
    let mut keys = [0u8; 96];
    // SAFETY: `fd` is an open evdev descriptor and `keys` matches `EVIOCGBIT_KEY` (96 bytes).
    let key_rc = unsafe { libc::ioctl(fd, EVIOCGBIT_KEY, keys.as_mut_ptr()) };
    if key_rc < 0 {
        return None;
    }
    let has = |code: u16| {
        keys.get(usize::from(code / 8))
            .is_some_and(|b| b & (1 << (code % 8)) != 0)
    };
    // Gamepads only (a keyboard or mouse has no BTN_SOUTH).
    if !has(BTN_SOUTH) {
        let mut cache = NON_GAMEPADS.lock();
        if cache.len() < 128 && !cache.iter().any(|p| p == &path) {
            cache.push(path);
        }
        return None;
    }
    let mut id = [0u16; 4];
    // SAFETY: `fd` is an open evdev descriptor and `id` matches `EVIOCGID` (8 bytes).
    let id_rc = unsafe { libc::ioctl(fd, EVIOCGID, id.as_mut_ptr()) };
    if id_rc < 0 {
        return None;
    }
    let (bus, vid, pid) = (id[0], id[1], id[2]);
    let product = read_ioctl_str(fd, EVIOCGNAME);
    let phys = read_ioctl_str(fd, EVIOCGPHYS);
    let uniq = read_ioctl_str(fd, EVIOCGUNIQ);
    Some(ProbedPad {
        file,
        path,
        keys,
        bus,
        vid,
        pid,
        product,
        phys,
        uniq,
    })
}

pub(super) fn open(list: &Arc<Mutex<Vec<Hid>>>, threads: &Arc<Threads>, probed: ProbedPad) {
    let ProbedPad {
        mut file,
        path,
        keys,
        bus,
        vid,
        pid,
        product,
        phys,
        uniq,
    } = probed;
    let fd = file.as_raw_fd();
    // Skip duplicate kernel hid-steam evdev 28de:1205 when direct hidraw reader owns it.
    if bus != 0x06
        && vid == crate::steamdeck_hid::VALVE_VID
        && pid == crate::steamdeck_hid::STEAM_DECK_PID
        && list.lock().iter().any(|h| {
            h.alive.load(Ordering::Acquire)
                && h.path.starts_with(crate::steamdeck_hid::HIDRAW_PATH_PREFIX)
        })
    {
        return;
    }
    let serial_key = if !uniq.is_empty() {
        fnv1a64(uniq.as_bytes())
    } else {
        0
    };
    let inst_key = if !phys.is_empty() {
        fnv1a64(phys.as_bytes())
    } else {
        fnv1a64(path.as_bytes())
    };
    let kind = classify_kind(&product, &keys);
    let style = style_of(vid);
    let xbox_labels = uses_xbox_labels(bus, vid, &product);

    let range = |axis: u16| {
        let mut info = [0i32; 6];
        // SAFETY: `fd` is an open evdev descriptor and `info` matches `struct input_absinfo` (24 bytes).
        let rc = unsafe { libc::ioctl(fd, eviocgabs(axis), info.as_mut_ptr()) };
        (rc >= 0 && info[2] > info[1]).then_some((
            AbsRange {
                min: info[1],
                max: info[2],
            },
            info[0],
        ))
    };
    let default = Ranges::default();
    let ax_x = range(ABS_X);
    let ax_y = range(ABS_Y);
    let ax_rx = range(ABS_RX);
    let ax_ry = range(ABS_RY);
    let ax_z = range(ABS_Z);
    let ax_rz = range(ABS_RZ);
    let ax_hatx = range(ABS_HAT0X);
    let ax_haty = range(ABS_HAT0Y);
    let ranges = Ranges {
        x: ax_x.map_or(default.x, |r| r.0),
        y: ax_y.map_or(default.y, |r| r.0),
        rx: ax_rx.map_or(default.rx, |r| r.0),
        ry: ax_ry.map_or(default.ry, |r| r.0),
        z: ax_z.map_or(default.z, |r| r.0),
        rz: ax_rz.map_or(default.rz, |r| r.0),
    };
    // Seed initial translator state from live EVIOCGKEY + EVIOCGABS values (including
    // digital D-pad buttons 0x220..=0x223 and HAT0 axes).
    let mut init_t = Translate::with_xbox_labels(ranges, xbox_labels);
    let mut live_keys = [0u8; 96];
    // SAFETY: `fd` is an open evdev descriptor and `live_keys` matches `EVIOCGKEY` (96 bytes).
    let live_rc = unsafe { libc::ioctl(fd, EVIOCGKEY, live_keys.as_mut_ptr()) };
    if live_rc >= 0 {
        for code in (0x130u16..=0x13e).chain(0x220u16..=0x223) {
            if live_keys
                .get(usize::from(code / 8))
                .is_some_and(|b| b & (1 << (code % 8)) != 0)
            {
                init_t.apply(Event {
                    kind: super::super::EV_KEY,
                    code,
                    value: 1,
                });
            }
        }
    }
    for (code, val) in [
        (ABS_X, ax_x.map(|r| r.1)),
        (ABS_Y, ax_y.map(|r| r.1)),
        (ABS_RX, ax_rx.map(|r| r.1)),
        (ABS_RY, ax_ry.map(|r| r.1)),
        (ABS_Z, ax_z.map(|r| r.1)),
        (ABS_RZ, ax_rz.map(|r| r.1)),
        (ABS_HAT0X, ax_hatx.map(|r| r.1)),
        (ABS_HAT0Y, ax_haty.map(|r| r.1)),
    ] {
        if let Some(v) = val {
            init_t.apply(Event {
                kind: super::super::EV_ABS,
                code,
                value: v,
            });
        }
    }
    let state = Arc::new(Mutex::new(init_t.state()));
    let alive = Arc::new(AtomicBool::new(true));
    #[cfg(target_os = "linux")]
    let ff = {
        use std::os::unix::fs::OpenOptionsExt;
        let mut ev_bits = [0u8; 4];
        // SAFETY: `fd` is an open evdev descriptor and `ev_bits` matches `EVIOCGBIT_EV` (4 bytes).
        let ev_rc = unsafe { libc::ioctl(fd, EVIOCGBIT_EV, ev_bits.as_mut_ptr()) };
        let has_ev_ff = ev_rc >= 0
            && ev_bits
                .get(usize::from(EV_FF / 8))
                .is_some_and(|b| b & (1 << (EV_FF % 8)) != 0);
        let mut ff_bits = [0u8; 16];
        let ff_rc = if has_ev_ff {
            // SAFETY: `fd` is an open evdev descriptor and `ff_bits` matches `EVIOCGBIT_FF` (16 bytes).
            unsafe { libc::ioctl(fd, EVIOCGBIT_FF, ff_bits.as_mut_ptr()) }
        } else {
            -1
        };
        let has_rumble = ff_rc >= 0
            && ff_bits
                .get(usize::from(FF_RUMBLE / 8))
                .is_some_and(|b| b & (1 << (FF_RUMBLE % 8)) != 0);
        if has_rumble {
            std::fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&path)
                .ok()
                .map(|f| {
                    Arc::new(Mutex::new(Box::new(FfHandle {
                        file: f,
                        effect_id: -1,
                        last_at: None,
                        disabled: false,
                    }) as Box<dyn RumbleSink>))
                })
        } else {
            None
        }
    };
    {
        let mut guard = list.lock();
        guard.push(Hid {
            path,
            bus,
            vid,
            pid,
            name: Arc::from(format!("HID {vid:04x}:{pid:04x}")),
            product,
            style,
            kind,
            state: state.clone(),
            alive: alive.clone(),
            #[cfg(target_os = "linux")]
            ff,
            home: true,
            stick: 0,
            serial_key,
            inst_key,
        });
    }
    let (stop, reader_alive) = (threads.clone(), alive.clone());
    let read = move || {
        let alive = reader_alive;
        let mut t = init_t;
        let mut buf = [0u8; EVENT_SIZE * 64];
        // Reads end when the device goes (unplugged, or its access taken away), when
        // evicted by a matching physical pad, or when the pads are dropped: a quiet
        // device is waited on in short `poll`s.
        while !stop.stopping() && alive.load(Ordering::Acquire) {
            let mut ready = libc::pollfd {
                fd: file.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: `ready` points to one initialized `libc::pollfd` with open `file`.
            let polled = unsafe { libc::poll(&mut ready, 1, POLL_MS) };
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
            if ready.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                break;
            }
            let n = match classify_evdev_read(file.read(&mut buf)) {
                EvdevReadStep::Data(n) => n,
                EvdevReadStep::Retry => continue,
                EvdevReadStep::Stop => break,
            };
            for e in events(buf.get(..n).unwrap_or(&buf)) {
                if let Some(s) = t.apply(e) {
                    publish_state(&state, s);
                }
            }
        }
        // Clear any held buttons/axes before marking dead so sleep/wake or sudden
        // disconnects never leave a ghost button stuck in the UI or overlay.
        publish_state(&state, crate::pad_common::State::default());
        alive.store(false, Ordering::Release);
    };
    if !threads.spawn("peerparty-pad-evdev", read) {
        // Stopping, or no thread: the device (closed with the unrun reader) isn't read.
        list.lock().retain(|e| !Arc::ptr_eq(&e.alive, &alive));
    }
}

/// Attaches Steam Input's Deck virtual Xbox 360 pad (`28de:11ff`, pad 0) internally to
/// the direct `steamdeck_hid` Deck controller: wires its `FF_RUMBLE` handle onto the
/// Deck's `Hid` entry (restoring native Deck haptics/vibration) and feeds live Steam
/// Input events through `DeckInputBlender` so custom Steam Input mappings work whenever
/// Gamepad Mode is active while `hidraw` stays ready as an instant fallback.
#[cfg(target_os = "linux")]
pub(super) fn attach_deck_steam_companion(
    list: &Arc<Mutex<Vec<Hid>>>,
    threads: &Arc<Threads>,
    probed: ProbedPad,
) {
    use std::os::unix::fs::OpenOptionsExt;

    let ProbedPad {
        mut file,
        path,
        bus,
        vid,
        product,
        ..
    } = probed;
    let Some((blender, state, deck_alive)) = crate::steamdeck_hid::claim_steam_companion(&path)
    else {
        return;
    };

    let fd = file.as_raw_fd();
    let xbox_labels = uses_xbox_labels(bus, vid, &product);
    let range = |axis: u16| {
        let mut info = [0i32; 6];
        // SAFETY: `fd` is an open evdev descriptor and `info` matches `struct input_absinfo` (24 bytes).
        let rc = unsafe { libc::ioctl(fd, eviocgabs(axis), info.as_mut_ptr()) };
        (rc >= 0 && info[2] > info[1]).then_some(AbsRange {
            min: info[1],
            max: info[2],
        })
    };
    let default = Ranges::default();
    let ranges = Ranges {
        x: range(ABS_X).unwrap_or(default.x),
        y: range(ABS_Y).unwrap_or(default.y),
        rx: range(ABS_RX).unwrap_or(default.rx),
        ry: range(ABS_RY).unwrap_or(default.ry),
        z: range(ABS_Z).unwrap_or(default.z),
        rz: range(ABS_RZ).unwrap_or(default.rz),
    };

    let mut ev_bits = [0u8; 4];
    // SAFETY: `fd` is an open evdev descriptor and `ev_bits` matches `EVIOCGBIT_EV` (4 bytes).
    let ev_rc = unsafe { libc::ioctl(fd, EVIOCGBIT_EV, ev_bits.as_mut_ptr()) };
    let has_ev_ff = ev_rc >= 0
        && ev_bits
            .get(usize::from(EV_FF / 8))
            .is_some_and(|b| b & (1 << (EV_FF % 8)) != 0);
    let mut ff_bits = [0u8; 16];
    let ff_rc = if has_ev_ff {
        // SAFETY: `fd` is an open evdev descriptor and `ff_bits` matches `EVIOCGBIT_FF` (16 bytes).
        unsafe { libc::ioctl(fd, EVIOCGBIT_FF, ff_bits.as_mut_ptr()) }
    } else {
        -1
    };
    let has_rumble = ff_rc >= 0
        && ff_bits
            .get(usize::from(FF_RUMBLE / 8))
            .is_some_and(|b| b & (1 << (FF_RUMBLE % 8)) != 0);
    let ff = if has_rumble {
        std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&path)
            .ok()
            .map(|f| {
                Arc::new(Mutex::new(Box::new(FfHandle {
                    file: f,
                    effect_id: -1,
                    last_at: None,
                    disabled: false,
                }) as Box<dyn RumbleSink>))
            })
    } else {
        None
    };
    let has_ff = ff.is_some();
    // Attach FF_RUMBLE before spawning the reader thread so an immediate exit
    // (and its release_steam_companion call) cannot race ahead and leave a
    // disconnected evdev fd stuck on deck.ff.
    if let Some(ff_handle) = ff {
        let mut guard = list.lock();
        if let Some(deck) = guard
            .iter_mut()
            .find(|h| h.alive.load(Ordering::Acquire) && Arc::ptr_eq(&h.alive, &deck_alive))
        {
            deck.ff = Some(ff_handle);
        }
    }
    let init_t = Translate::with_xbox_labels(ranges, xbox_labels);
    let stop = threads.clone();
    let vpath = path.clone();
    let read = move || {
        let mut t = init_t;
        let mut buf = [0u8; EVENT_SIZE * 64];
        while !stop.stopping() && deck_alive.load(Ordering::Acquire) {
            let mut ready = libc::pollfd {
                fd: file.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: `ready` points to one initialized `libc::pollfd` with open `file`.
            let polled = unsafe { libc::poll(&mut ready, 1, POLL_MS) };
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
            if ready.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                break;
            }
            let n = match classify_evdev_read(file.read(&mut buf)) {
                EvdevReadStep::Data(n) => n,
                EvdevReadStep::Retry => continue,
                EvdevReadStep::Stop => break,
            };
            for e in events(buf.get(..n).unwrap_or(&buf)) {
                if let Some(s) = t.apply(e) {
                    let out = blender.lock().on_steam(s);
                    publish_state(&state, out);
                }
            }
        }
        crate::steamdeck_hid::release_steam_companion(&vpath);
    };
    if !threads.spawn("peerparty-deck-steam-input", read) {
        crate::steamdeck_hid::release_steam_companion(&path);
        return;
    }
    peerparty_rt::logging::shell_note(&format!(
        "steamdeck_hid: attached Steam Input companion {path} ({product:?}, rumble={has_ff})"
    ));
}
