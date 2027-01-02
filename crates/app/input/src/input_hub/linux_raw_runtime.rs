use peerparty_base::sync::Mutex;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use peerparty_protocol::input_shm::{MOUSE_LEFT, MOUSE_MIDDLE, MOUSE_RIGHT, MOUSE_X1, MOUSE_X2};

use super::{EvdevPacket, kbm_device_keys};
use crate::input_hub::direct::{
    self, DirectEngine, KbStep, mono_ms, mouse_button_label, note_activity, vk_short_label,
};
use crate::input_hub::{DirectKbTarget, DirectRouting, RawEvent, raw_kbm};
use crate::linux_pads::{EVENT_SIZE, events, list_event_paths, probe_kbm_fd};

/// Synthetic device keys used for X11 fallback events when `/dev/input/event*` is
/// unreadable (e.g. user not in the `input` group). Never collide with FNV-1a evdev keys.
const X11_FALLBACK_KB_KEY: u64 = 0x5831_314B_4200_0001;
const X11_FALLBACK_MS_KEY: u64 = 0x5831_314D_5300_0002;

/// Consolidated Linux evdev hotplug, capability, and transient physical-activity state.
struct EvdevRuntimeState {
    has_kb: AtomicBool,
    has_mouse: AtomicBool,
    readable: AtomicBool,
    steam_virtual_kb_seen: AtomicBool,
    steam_virtual_ms_seen: AtomicBool,
    synthetic_drop_logged: AtomicBool,
    hotplug_gen: AtomicU64,
    inotify_active: AtomicBool,
    physical_kb_down: [AtomicBool; 256],
    physical_kb_last_ms: [AtomicU64; 256],
    physical_ms_btn_last_ms: AtomicU64,
}

impl EvdevRuntimeState {
    const fn new() -> Self {
        Self {
            has_kb: AtomicBool::new(false),
            has_mouse: AtomicBool::new(false),
            readable: AtomicBool::new(false),
            steam_virtual_kb_seen: AtomicBool::new(false),
            steam_virtual_ms_seen: AtomicBool::new(false),
            synthetic_drop_logged: AtomicBool::new(false),
            hotplug_gen: AtomicU64::new(1),
            inotify_active: AtomicBool::new(false),
            physical_kb_down: [const { AtomicBool::new(false) }; 256],
            physical_kb_last_ms: [const { AtomicU64::new(0) }; 256],
            physical_ms_btn_last_ms: AtomicU64::new(0),
        }
    }

    fn reset_transient(&self) {
        for flag in &self.physical_kb_down {
            flag.store(false, Ordering::Release);
        }
        for ts in &self.physical_kb_last_ms {
            ts.store(0, Ordering::Release);
        }
        self.physical_ms_btn_last_ms.store(0, Ordering::Release);
    }
}

static EVDEV: EvdevRuntimeState = EvdevRuntimeState::new();

pub(crate) fn hotplug_gen() -> u64 {
    EVDEV.hotplug_gen.load(Ordering::Acquire)
}

pub(crate) fn is_inotify_active() -> bool {
    EVDEV.inotify_active.load(Ordering::Acquire)
}

/// Resets transient per-session Linux evdev/X11-fallback state on `0 -> 1` and `1 -> 0`
/// session boundaries.
pub(crate) fn reset_transient_state() {
    EVDEV.reset_transient();
    release_x11_fallback();
    let mut st = direct_state().lock();
    refresh_routing(&mut st);
}

/// Returns `(active_within_700ms, last_activity_label)` for Touch-to-Identify on Linux.
pub fn activity_for(key: u64) -> (bool, String) {
    direct::activity_for(key)
}

struct DirectState {
    engine: DirectEngine,
    x11_held_keys: [bool; 256],
    x11_held_buttons: u32,
}

impl Default for DirectState {
    fn default() -> Self {
        Self {
            engine: DirectEngine::default(),
            x11_held_keys: [false; 256],
            x11_held_buttons: 0,
        }
    }
}

fn direct_state() -> &'static Mutex<DirectState> {
    static STATE: OnceLock<Mutex<DirectState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(DirectState::default()))
}

fn release_held_keys_state(state: &mut [u8; 256], target: &DirectKbTarget) {
    if let Some(fk) = target.mapping.fast_keyboard() {
        for (vk, &pressed) in state.iter().enumerate() {
            if pressed != 0 {
                fk.set_key(vk as u8, false);
            }
        }
    }
    *state = [0u8; 256];
}

fn release_held_mouse_buttons(
    held: u32,
    _pos: (i32, i32),
    target: &crate::input_hub::DirectMouseTarget,
) {
    if held != 0
        && let Some(fm) = target.mapping.fast_mouse()
    {
        fm.record_buttons(0, held);
    }
}

fn refresh_routing(st: &mut DirectState) {
    st.engine.refresh_routing(
        crate::input_hub::session::generation(),
        |cur, old| cur.instance_idx == old.instance_idx,
        |cur, old| std::sync::Arc::ptr_eq(&cur.mapping, &old.mapping),
        release_held_keys_state,
        release_held_mouse_buttons,
    );
}

/// Replaces the direct KB/M routing table and flushes held keys/buttons on deactivated targets.
pub fn set_routing(r: DirectRouting) -> Option<DirectRouting> {
    let prev = direct::store_routing(r);
    // Apply pause/deactivation key releases immediately rather than waiting for the next event.
    let mut st = direct_state().lock();
    refresh_routing(&mut st);
    prev
}

/// Consumes and returns a pending per-keyboard overlay open request, if any.
pub fn take_overlay_instance() -> Option<usize> {
    direct::take_overlay_instance()
}

/// Updates the set of virtual-key codes monitored for overlay hotkey chords.
pub fn set_watched_hotkeys(vks: &[u32]) {
    direct::set_watched_hotkeys(vks);
}

/// Returns `true` if `vk` is in the currently watched hotkey set.
pub fn is_watched_hotkey(vk: u32) -> bool {
    direct::is_watched_hotkey(vk)
}

/// Returns `true` if at least one physical evdev keyboard is currently open.
pub fn evdev_has_keyboard() -> bool {
    EVDEV.has_kb.load(Ordering::Acquire)
}

/// Returns `true` if at least one physical evdev mouse is currently open.
pub fn evdev_has_mouse() -> bool {
    EVDEV.has_mouse.load(Ordering::Acquire)
}

fn dispatch_events(events: &[RawEvent], record_activity: bool) {
    let mut cleared_kbs: Vec<u64> = Vec::new();
    let mut mouse_batch: Vec<RawEvent> = Vec::new();
    dispatch_events_with_scratch(events, record_activity, &mut cleared_kbs, &mut mouse_batch);
}

fn dispatch_events_with_scratch(
    events: &[RawEvent],
    record_activity: bool,
    cleared_kbs: &mut Vec<u64>,
    mouse_batch: &mut Vec<RawEvent>,
) {
    if events.is_empty() {
        return;
    }
    cleared_kbs.clear();
    mouse_batch.clear();
    {
        let mut st = direct_state().lock();
        refresh_routing(&mut st);
        let mut mouse_dev: Option<u64> = None;
        let mut batch_mono_ms: Option<u64> = None;
        let mut moved_devs = [0u64; 8];
        let mut moved_len = 0usize;
        let mut scrolled_devs = [0u64; 8];
        let mut scrolled_len = 0usize;
        for &ev in events {
            match ev {
                RawEvent::Key { device, vk, down } => {
                    if record_activity {
                        if let Some(flag) = EVDEV.physical_kb_down.get(vk as usize) {
                            flag.store(down, Ordering::Release);
                        }
                        if down {
                            let now_ms = *batch_mono_ms.get_or_insert_with(mono_ms);
                            if let Some(ts) = EVDEV.physical_kb_last_ms.get(vk as usize) {
                                ts.store(now_ms, Ordering::Release);
                            }
                            note_activity(device, &vk_short_label(vk));
                        }
                    }
                    if matches!(
                        st.engine.apply_keyboard(
                            device,
                            vk,
                            down,
                            |v| v == 0x09 || direct::is_watched_hotkey(u32::from(v)),
                            release_held_keys_state
                        ),
                        KbStep::HotkeyTriggered
                    ) && !cleared_kbs.contains(&device)
                    {
                        cleared_kbs.push(device);
                    }
                }
                RawEvent::Motion { device, .. }
                | RawEvent::Buttons { device, .. }
                | RawEvent::Wheel { device, .. } => {
                    if record_activity {
                        match ev {
                            RawEvent::Buttons { down, .. } if down != 0 => {
                                let now_ms = *batch_mono_ms.get_or_insert_with(mono_ms);
                                EVDEV
                                    .physical_ms_btn_last_ms
                                    .store(now_ms, Ordering::Release);
                                note_activity(device, mouse_button_label(down));
                            }
                            RawEvent::Wheel { .. } => {
                                let seen = scrolled_devs
                                    .get(..scrolled_len)
                                    .is_some_and(|s| s.contains(&device));
                                if !seen {
                                    if let Some(slot) = scrolled_devs.get_mut(scrolled_len) {
                                        *slot = device;
                                        scrolled_len += 1;
                                    } else {
                                        note_activity(device, "Scroll");
                                    }
                                }
                            }
                            RawEvent::Motion { .. } => {
                                let seen = moved_devs
                                    .get(..moved_len)
                                    .is_some_and(|s| s.contains(&device));
                                if !seen {
                                    if let Some(slot) = moved_devs.get_mut(moved_len) {
                                        *slot = device;
                                        moved_len += 1;
                                    } else {
                                        note_activity(device, "Moving");
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    if let Some(prev) = mouse_dev
                        && prev != device
                    {
                        st.engine.apply_mouse(prev, mouse_batch);
                        mouse_batch.clear();
                    }
                    mouse_dev = Some(device);
                    mouse_batch.push(ev);
                }
            }
        }
        if record_activity {
            for &device in moved_devs.get(..moved_len).into_iter().flatten() {
                note_activity(device, "Moving");
            }
            for &device in scrolled_devs.get(..scrolled_len).into_iter().flatten() {
                note_activity(device, "Scroll");
            }
        }
        if let Some(dev) = mouse_dev
            && !mouse_batch.is_empty()
        {
            st.engine.apply_mouse(dev, mouse_batch);
        }
    }
    let mut kbm = raw_kbm().lock();
    for &ev in events {
        if let RawEvent::Key { device, .. } = ev
            && cleared_kbs.contains(&device)
        {
            continue;
        }
        kbm.apply(ev);
    }
    for kb in &*cleared_kbs {
        if let Some(state) = kbm.keyboards.get_mut(kb) {
            state.keys = [0u32; 8];
        }
    }
}

/// Releases all held keys/buttons for a disconnected or `SYN_DROPPED` evdev device.
fn release_device(kb_key: Option<u64>, ms_key: Option<u64>) {
    if let Some(kb) = kb_key {
        {
            let mut st = direct_state().lock();
            refresh_routing(&mut st);
            if let Some(target) = st.engine.routing.keyboards.get(&kb).cloned() {
                if let Some(state) = st.engine.kb_states.get_mut(&kb) {
                    release_held_keys_state(state, &target);
                }
            } else {
                st.engine.kb_states.remove(&kb);
            }
        }
        let mut kbm = raw_kbm().lock();
        let released = kbm
            .keyboards
            .get_mut(&kb)
            .map(|state| std::mem::take(&mut state.keys))
            .unwrap_or([0u32; 8]);
        for (word, &mask) in released.iter().enumerate() {
            let mut bits = mask;
            if bits == 0 {
                continue;
            }
            for (other_kb, other_state) in &kbm.keyboards {
                if *other_kb != kb
                    && let Some(&other_mask) = other_state.keys.get(word)
                {
                    bits &= !other_mask;
                }
            }
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                if let Some(flag) = EVDEV.physical_kb_down.get(word * 32 + bit) {
                    flag.store(false, Ordering::Release);
                }
                bits &= bits - 1;
            }
        }
    }
    if let Some(ms) = ms_key {
        {
            let mut st = direct_state().lock();
            refresh_routing(&mut st);
            let clear = [RawEvent::Buttons {
                device: ms,
                down: 0,
                up: MOUSE_LEFT | MOUSE_RIGHT | MOUSE_MIDDLE | MOUSE_X1 | MOUSE_X2,
            }];
            st.engine.apply_mouse(ms, &clear);
        }
        let mut kbm = raw_kbm().lock();
        if let Some(state) = kbm.mice.get_mut(&ms) {
            state.buttons = 0;
        }
    }
}

fn apply_raw_kbm_single(ev: RawEvent, cleared_kb: Option<u64>) {
    let mut kbm = raw_kbm().lock();
    if let Some(kb) = cleared_kb {
        if let Some(state) = kbm.keyboards.get_mut(&kb) {
            state.keys = [0u32; 8];
        }
        return;
    }
    kbm.apply(ev);
}

fn dispatch_single_event_locked(st: &mut DirectState, ev: RawEvent) -> Option<u64> {
    refresh_routing(st);
    match ev {
        RawEvent::Key { device, vk, down } => {
            if matches!(
                st.engine.apply_keyboard(
                    device,
                    vk,
                    down,
                    |v| v == 0x09 || direct::is_watched_hotkey(u32::from(v)),
                    release_held_keys_state
                ),
                KbStep::HotkeyTriggered
            ) {
                return Some(device);
            }
        }
        RawEvent::Motion { device, .. }
        | RawEvent::Buttons { device, .. }
        | RawEvent::Wheel { device, .. } => {
            st.engine.apply_mouse(device, std::slice::from_ref(&ev));
        }
    }
    None
}

fn dispatch_single_event(ev: RawEvent) {
    let cleared_kb = {
        let mut st = direct_state().lock();
        dispatch_single_event_locked(&mut st, ev)
    };
    apply_raw_kbm_single(ev, cleared_kb);
}

/// Feeds a shared-focus X11 key event when evdev keyboards are unavailable.
pub fn feed_x11_key(vk: u8, down: bool) {
    let ev = RawEvent::Key {
        device: X11_FALLBACK_KB_KEY,
        vk,
        down,
    };
    let cleared_kb = {
        let mut st = direct_state().lock();
        if let Some(slot) = st.x11_held_keys.get_mut(vk as usize) {
            *slot = down;
        }
        dispatch_single_event_locked(&mut st, ev)
    };
    apply_raw_kbm_single(ev, cleared_kb);
}

/// Feeds a shared-focus X11 mouse motion delta when evdev mice are unavailable.
pub fn feed_x11_motion(dx: i32, dy: i32) {
    if dx == 0 && dy == 0 {
        return;
    }
    dispatch_single_event(RawEvent::Motion {
        device: X11_FALLBACK_MS_KEY,
        dx,
        dy,
    });
}

/// Feeds a shared-focus X11 mouse button transition when evdev mice are unavailable.
pub fn feed_x11_button(bit: u32, down: bool) {
    if bit == 0 {
        return;
    }
    let ev = if down {
        RawEvent::Buttons {
            device: X11_FALLBACK_MS_KEY,
            down: bit,
            up: 0,
        }
    } else {
        RawEvent::Buttons {
            device: X11_FALLBACK_MS_KEY,
            down: 0,
            up: bit,
        }
    };
    let cleared_kb = {
        let mut st = direct_state().lock();
        if down {
            st.x11_held_buttons |= bit;
        } else {
            st.x11_held_buttons &= !bit;
        }
        dispatch_single_event_locked(&mut st, ev)
    };
    apply_raw_kbm_single(ev, cleared_kb);
}

/// Feeds a shared-focus X11 mouse wheel delta when evdev mice are unavailable.
pub fn feed_x11_wheel(delta: i32) {
    if delta == 0 {
        return;
    }
    dispatch_single_event(RawEvent::Wheel {
        device: X11_FALLBACK_MS_KEY,
        delta,
    });
}

/// Releases every key and mouse button currently held via the X11 fallback path
/// (called on `FocusOut` or when a UI overlay/ShellUi takes input capture).
pub fn release_x11_fallback() {
    let mut to_release: Vec<RawEvent> = Vec::new();
    {
        let mut st = direct_state().lock();
        for (vk, held) in st.x11_held_keys.iter_mut().enumerate() {
            if *held {
                *held = false;
                to_release.push(RawEvent::Key {
                    device: X11_FALLBACK_KB_KEY,
                    vk: vk as u8,
                    down: false,
                });
            }
        }
        if st.x11_held_buttons != 0 {
            let up = std::mem::replace(&mut st.x11_held_buttons, 0);
            to_release.push(RawEvent::Buttons {
                device: X11_FALLBACK_MS_KEY,
                down: 0,
                up,
            });
        }
    }
    dispatch_events(&to_release, false);
}

/// Returns true when a compositor-forwarded `wl_keyboard` / X11 key-down event has no
/// backing physical `evdev` keyboard on a Steam Deck / Steam Input system (meaning it
/// originated from Steam Input's virtual Desktop Config, e.g. A -> Enter pausing the game).
pub fn should_drop_synthetic_wayland_key(vk: u8, down: bool) -> bool {
    if !down || !EVDEV.readable.load(Ordering::Acquire) {
        return false;
    }
    let guard_active = EVDEV.steam_virtual_kb_seen.load(Ordering::Acquire)
        || crate::steamdeck_hid::has_deck_hardware();
    if !guard_active {
        return false;
    }
    if EVDEV.has_kb.load(Ordering::Acquire) {
        if EVDEV
            .physical_kb_down
            .get(vk as usize)
            .is_some_and(|f| f.load(Ordering::Acquire))
        {
            return false;
        }
        let last = EVDEV
            .physical_kb_last_ms
            .get(vk as usize)
            .map_or(0, |t| t.load(Ordering::Acquire));
        if last != 0 && mono_ms().saturating_sub(last) <= 120 {
            return false;
        }
    }
    if !EVDEV.synthetic_drop_logged.swap(true, Ordering::AcqRel) {
        peerparty_rt::logging::shell_note(&format!(
            "input: suppressed synthetic compositor key (vk=0x{vk:02x}) with no matching physical keyboard (Steam Desktop Config guard)"
        ));
    }
    true
}

/// Returns true when a compositor-forwarded mouse button press has no backing physical
/// `evdev` mouse on a Steam Deck / Steam Input system (Steam Desktop Config R2/L2 clicks).
pub fn should_drop_synthetic_wayland_mouse_button(down: bool) -> bool {
    if !down || !EVDEV.readable.load(Ordering::Acquire) {
        return false;
    }
    let guard_active = EVDEV.steam_virtual_ms_seen.load(Ordering::Acquire)
        || crate::steamdeck_hid::has_deck_hardware();
    if !guard_active {
        return false;
    }
    if EVDEV.has_mouse.load(Ordering::Acquire) {
        let last = EVDEV.physical_ms_btn_last_ms.load(Ordering::Acquire);
        if last != 0 && mono_ms().saturating_sub(last) <= 120 {
            return false;
        }
    }
    true
}

struct OpenDev {
    path: String,
    file: std::fs::File,
    kb_key: Option<u64>,
    ms_key: Option<u64>,
    packet: EvdevPacket,
}

fn scan_kbm_devices(devs: &mut Vec<OpenDev>) -> bool {
    let mut added = false;
    for path in list_event_paths() {
        if devs.iter().any(|d| d.path == path) {
            continue;
        }
        let Ok(file) = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&path)
        else {
            continue;
        };
        EVDEV.readable.store(true, Ordering::Release);
        let Some(probe) = probe_kbm_fd(file.as_raw_fd(), &path) else {
            continue;
        };
        if super::is_steam_virtual_kbm(probe.bustype, probe.vendor, probe.product, &probe.label) {
            if probe.is_kb {
                EVDEV.steam_virtual_kb_seen.store(true, Ordering::Release);
            }
            if probe.is_mouse {
                EVDEV.steam_virtual_ms_seen.store(true, Ordering::Release);
            }
            continue;
        }
        let (kb_key, ms_key) = kbm_device_keys(probe.key_seed(&path), probe.is_kb, probe.is_mouse);
        devs.push(OpenDev {
            path,
            file,
            kb_key,
            ms_key,
            packet: EvdevPacket::default(),
        });
        added = true;
        EVDEV.hotplug_gen.fetch_add(1, Ordering::Release);
    }
    let has_kb = devs.iter().any(|d| d.kb_key.is_some());
    let has_ms = devs.iter().any(|d| d.ms_key.is_some());
    let kb_gained = !EVDEV.has_kb.swap(has_kb, Ordering::AcqRel) && has_kb;
    let ms_gained = !EVDEV.has_mouse.swap(has_ms, Ordering::AcqRel) && has_ms;
    if kb_gained || ms_gained {
        // Release any X11 fallback keys/buttons held before evdev took over.
        release_x11_fallback();
    }
    added
}

pub(super) fn evdev_fallback_scan_interval(inotify_active: bool) -> Duration {
    if inotify_active {
        Duration::from_secs(30)
    } else {
        Duration::from_secs(3)
    }
}

fn run_evdev_monitor() {
    let mut devs: Vec<OpenDev> = Vec::new();
    let _ = scan_kbm_devices(&mut devs);

    #[cfg(target_os = "linux")]
    let mut inotify_fd = super::open_dev_input_inotify();
    #[cfg(not(target_os = "linux"))]
    let mut inotify_fd: libc::c_int = -1;

    let mut last_scan = Instant::now();
    let mut acl_retry_at: Option<Instant> = None;
    let mut buf = [0u8; EVENT_SIZE * 64];
    let mut inotify_buf = [0u8; 4096];
    let mut pfds: Vec<libc::pollfd> = Vec::new();
    let mut pfds_dirty = true;
    let mut pfds_inotify_fd = inotify_fd;
    let mut cleared_kbs: Vec<u64> = Vec::new();
    let mut mouse_batch: Vec<RawEvent> = Vec::new();
    let mut read_batch: Vec<RawEvent> = Vec::new();
    EVDEV
        .inotify_active
        .store(inotify_fd >= 0, Ordering::Release);
    let mut fallback_scan_interval = evdev_fallback_scan_interval(inotify_fd >= 0);

    loop {
        let now = Instant::now();
        if acl_retry_at.is_some_and(|at| now >= at) {
            acl_retry_at = None;
            pfds_dirty |= scan_kbm_devices(&mut devs);
            last_scan = now;
        } else if now.saturating_duration_since(last_scan) >= fallback_scan_interval {
            pfds_dirty |= scan_kbm_devices(&mut devs);
            last_scan = now;
        }

        if pfds_dirty || pfds_inotify_fd != inotify_fd {
            pfds.clear();
            pfds.reserve(devs.len() + usize::from(inotify_fd >= 0));
            if inotify_fd >= 0 {
                pfds.push(libc::pollfd {
                    fd: inotify_fd,
                    events: libc::POLLIN,
                    revents: 0,
                });
            }
            for d in &devs {
                pfds.push(libc::pollfd {
                    fd: d.file.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                });
            }
            pfds_dirty = false;
            pfds_inotify_fd = inotify_fd;
        } else {
            for p in &mut pfds {
                p.revents = 0;
            }
        }

        let next_fallback_scan = last_scan + fallback_scan_interval;
        let next_deadline = match acl_retry_at {
            Some(at) => at.min(next_fallback_scan),
            None => next_fallback_scan,
        };
        let rem = next_deadline.saturating_duration_since(now);
        let rem_ms = rem.as_nanos().saturating_add(999_999) / 1_000_000;
        let timeout_ms = i32::try_from(rem_ms.clamp(1, 30_000)).unwrap_or(30_000);

        if pfds.is_empty() {
            std::thread::sleep(Duration::from_millis(timeout_ms as u64));
            continue;
        }
        // SAFETY: `pfds` contains `pfds.len()` initialized `libc::pollfd` structs with open fds.
        let rc = unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, timeout_ms) };
        if rc <= 0 {
            continue;
        }

        let dev_offset = usize::from(inotify_fd >= 0);
        let inotify_revents = pfds.first().map_or(0, |p| p.revents);
        if inotify_fd >= 0
            && inotify_revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0
        {
            // SAFETY: `inotify_fd` is owned by this thread and closed once on error.
            unsafe { libc::close(inotify_fd) };
            inotify_fd = -1;
            pfds_dirty = true;
            EVDEV.inotify_active.store(false, Ordering::Release);
            fallback_scan_interval = evdev_fallback_scan_interval(false);
        } else if inotify_fd >= 0 && inotify_revents & libc::POLLIN != 0 {
            loop {
                // SAFETY: `inotify_fd` is non-blocking and `inotify_buf` length matches the count argument.
                let n = unsafe {
                    libc::read(
                        inotify_fd,
                        inotify_buf.as_mut_ptr().cast(),
                        inotify_buf.len(),
                    )
                };
                if n <= 0 {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(35));
            pfds_dirty |= scan_kbm_devices(&mut devs);
            EVDEV.hotplug_gen.fetch_add(1, Ordering::Release);
            let scan_now = Instant::now();
            last_scan = scan_now;
            acl_retry_at = Some(scan_now + Duration::from_millis(180));
        }

        let mut dead: Vec<usize> = Vec::new();
        read_batch.clear();
        for (idx, pfd) in pfds.iter().skip(dev_offset).enumerate() {
            if idx >= devs.len() {
                break;
            }
            if pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                dead.push(idx);
                continue;
            }
            if pfd.revents & libc::POLLIN == 0 {
                continue;
            }
            let Some(dev) = devs.get_mut(idx) else {
                continue;
            };
            loop {
                match dev.file.read(&mut buf) {
                    Ok(0) => {
                        dead.push(idx);
                        break;
                    }
                    Ok(n) => {
                        for ev in events(buf.get(..n).unwrap_or(&buf)) {
                            if dev
                                .packet
                                .push_into(ev, dev.kb_key, dev.ms_key, &mut read_batch)
                            {
                                if !read_batch.is_empty() {
                                    dispatch_events_with_scratch(
                                        &read_batch,
                                        true,
                                        &mut cleared_kbs,
                                        &mut mouse_batch,
                                    );
                                    read_batch.clear();
                                }
                                release_device(dev.kb_key, dev.ms_key);
                            }
                        }
                    }
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            || e.kind() == std::io::ErrorKind::Interrupted =>
                    {
                        break;
                    }
                    Err(_) => {
                        dead.push(idx);
                        break;
                    }
                }
            }
        }
        if !read_batch.is_empty() {
            dispatch_events_with_scratch(&read_batch, true, &mut cleared_kbs, &mut mouse_batch);
            read_batch.clear();
        }

        if !dead.is_empty() {
            dead.sort_unstable();
            dead.dedup();
            for idx in dead.into_iter().rev() {
                let removed = devs.remove(idx);
                release_device(removed.kb_key, removed.ms_key);
            }
            pfds_dirty = true;
            EVDEV
                .has_kb
                .store(devs.iter().any(|d| d.kb_key.is_some()), Ordering::Release);
            EVDEV
                .has_mouse
                .store(devs.iter().any(|d| d.ms_key.is_some()), Ordering::Release);
            EVDEV.hotplug_gen.fetch_add(1, Ordering::Release);
        }
    }
}

/// Starts the single process-wide Linux evdev KB/M monitor thread (idempotent).
pub fn ensure_global_monitor() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        if let Err(e) = std::thread::Builder::new()
            .name("peerparty-kbm-evdev".into())
            .spawn(run_evdev_monitor)
        {
            peerparty_rt::logging::shell_note(&format!(
                "input_hub: failed to spawn evdev monitor thread: {e}"
            ));
        }
    });
}

#[cfg(test)]
pub(crate) fn test_dispatch_for_tests(events: &[RawEvent]) {
    dispatch_events(events, true);
}

#[cfg(test)]
pub(crate) fn test_release_device_for_tests(kb_key: Option<u64>, ms_key: Option<u64>) {
    release_device(kb_key, ms_key);
}

#[cfg(test)]
pub(crate) fn test_physical_kb_down_for_tests(vk: u8) -> bool {
    EVDEV.physical_kb_down[vk as usize].load(Ordering::Acquire)
}

#[cfg(test)]
mod x11_lock_tests {
    use super::*;

    #[test]
    fn x11_key_and_button_update_held_state_and_dispatch_once() {
        let vk = b'Z';
        feed_x11_key(vk, true);
        feed_x11_button(MOUSE_LEFT, true);
        {
            let st = direct_state().lock();
            assert_eq!(st.x11_held_keys.get(vk as usize).copied(), Some(true));
            assert_ne!(st.x11_held_buttons & MOUSE_LEFT, 0);
        }
        release_x11_fallback();
        {
            let st = direct_state().lock();
            assert_eq!(st.x11_held_keys.get(vk as usize).copied(), Some(false));
            assert_eq!(st.x11_held_buttons & MOUSE_LEFT, 0);
        }
    }
}
