//! Shared direct lock-free KBM routing engine, Touch-to-Identify activity store,
//! and overlay-hotkey state shared by both Windows (`raw.rs`) and Linux (`linux_raw.rs`).

use std::collections::HashMap;
#[cfg(unix)]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use peerparty_base::sync::Mutex;
use peerparty_protocol::input_shm::{MOUSE_LEFT, MOUSE_MIDDLE, MOUSE_RIGHT, MOUSE_X1, MOUSE_X2};

#[cfg(windows)]
use super::KbmDeviceInfo;
use super::{DirectKbTarget, DirectMouseTarget, DirectRouting, RawEvent};

/// Consolidated RCU routing table and per-keyboard overlay-request slot shared across
/// `SessionHost` and background Raw Input / evdev threads.
struct DirectRoutingStore {
    ver: AtomicU64,
    routing: OnceLock<Mutex<Arc<DirectRouting>>>,
    /// Pending per-keyboard overlay open request (`instance_idx + 1`, `0` = none).
    overlay_req: AtomicU32,
    #[cfg(unix)]
    hotkeys: [AtomicBool; 256],
}

impl DirectRoutingStore {
    const fn new() -> Self {
        Self {
            ver: AtomicU64::new(0),
            routing: OnceLock::new(),
            overlay_req: AtomicU32::new(0),
            #[cfg(unix)]
            hotkeys: [const { AtomicBool::new(false) }; 256],
        }
    }

    fn routing(&self) -> &Mutex<Arc<DirectRouting>> {
        self.routing
            .get_or_init(|| Mutex::new(Arc::new(DirectRouting::default())))
    }

    fn store_routing(&self, r: DirectRouting) -> Option<DirectRouting> {
        let prev = std::mem::replace(&mut *self.routing().lock(), Arc::new(r));
        self.ver.fetch_add(1, Ordering::Release);
        Arc::try_unwrap(prev).ok()
    }

    fn record_overlay_request(&self, instance_idx: usize) {
        self.overlay_req
            .store(instance_idx as u32 + 1, Ordering::Release);
    }

    fn take_overlay_instance(&self) -> Option<usize> {
        let v = self.overlay_req.swap(0, Ordering::AcqRel);
        v.checked_sub(1).map(|i| i as usize)
    }

    fn clear_overlay_request(&self) {
        self.overlay_req.store(0, Ordering::Release);
    }

    #[cfg(unix)]
    fn set_watched_hotkeys(&self, vks: &[u32]) {
        let mut next = [false; 256];
        for &vk in vks {
            if let Some(slot) = next.get_mut(vk as usize) {
                *slot = true;
            }
        }
        for (flag, &on) in self.hotkeys.iter().zip(next.iter()) {
            flag.store(on, Ordering::Release);
        }
    }

    #[cfg(unix)]
    fn is_watched_hotkey(&self, vk: u32) -> bool {
        self.hotkeys
            .get(vk as usize)
            .is_some_and(|flag| flag.load(Ordering::Acquire))
    }
}

static DIRECT: DirectRoutingStore = DirectRoutingStore::new();

pub(crate) fn store_routing(r: DirectRouting) -> Option<DirectRouting> {
    DIRECT.store_routing(r)
}

pub(crate) fn take_overlay_instance() -> Option<usize> {
    DIRECT.take_overlay_instance()
}

pub(crate) fn clear_overlay_request() {
    DIRECT.clear_overlay_request();
}

#[cfg(unix)]
pub(crate) fn set_watched_hotkeys(vks: &[u32]) {
    DIRECT.set_watched_hotkeys(vks);
}

#[cfg(unix)]
pub(crate) fn is_watched_hotkey(vk: u32) -> bool {
    DIRECT.is_watched_hotkey(vk)
}

struct ActivityMap {
    entries: HashMap<u64, (u64, String)>,
}

fn activity_store() -> &'static Mutex<ActivityMap> {
    static ACT: OnceLock<Mutex<ActivityMap>> = OnceLock::new();
    ACT.get_or_init(|| {
        Mutex::new(ActivityMap {
            entries: HashMap::new(),
        })
    })
}

pub(crate) fn mono_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
}

static ACTIVITY_WATCH_UNTIL_MS: AtomicU64 = AtomicU64::new(0);

pub(crate) fn note_activity(key: u64, label: &str) {
    if key == 0 {
        return;
    }
    let now = mono_ms();
    if now > ACTIVITY_WATCH_UNTIL_MS.load(Ordering::Relaxed) {
        return;
    }
    // Throttle high-rate mouse motion ("Moving" at 1000-8000 Hz) and wheel scrolling
    // ("Scroll") to ~30 Hz per thread, reusing existing String allocations in-place.
    if label == "Moving" || label == "Scroll" {
        thread_local! {
            static LAST_MOVE: std::cell::Cell<(u64, u64)> = const { std::cell::Cell::new((0, 0)) };
            static LAST_SCROLL: std::cell::Cell<(u64, u64)> = const { std::cell::Cell::new((0, 0)) };
        }
        let cell = if label == "Moving" {
            &LAST_MOVE
        } else {
            &LAST_SCROLL
        };
        let (prev_key, prev_ms) = cell.get();
        if prev_key == key && now.saturating_sub(prev_ms) < 32 {
            return;
        }
        cell.set((key, now));
    }
    if let Some(mut map) = activity_store().try_lock() {
        if let Some(entry) = map.entries.get_mut(&key) {
            entry.0 = now;
            if entry.1 != label {
                entry.1.clear();
                entry.1.push_str(label);
            }
            return;
        }
        if map.entries.len() > 64 {
            map.entries
                .retain(|_, (t, _)| now.saturating_sub(*t) < 5_000);
        }
        map.entries.insert(key, (now, label.to_string()));
    }
}

/// Returns `(active_within_700ms, last_activity_label)` for Touch-to-Identify.
#[cfg(unix)]
pub(crate) fn activity_for(key: u64) -> (bool, String) {
    let now = mono_ms();
    ACTIVITY_WATCH_UNTIL_MS.store(now.saturating_add(2_000), Ordering::Relaxed);
    let map = activity_store().lock();
    match map.entries.get(&key) {
        Some((t, lbl)) if now.saturating_sub(*t) < 700 => (true, lbl.clone()),
        _ => (false, String::new()),
    }
}

/// Populates `active` and `last_activity` fields on a slice of enumerated KBM devices.
#[cfg(windows)]
pub(crate) fn populate_device_activities(devices: &mut [KbmDeviceInfo]) {
    let now = mono_ms();
    ACTIVITY_WATCH_UNTIL_MS.store(now.saturating_add(2_000), Ordering::Relaxed);
    let act = activity_store().lock();
    for d in devices {
        if let Some((t, lbl)) = act.entries.get(&d.key)
            && now.saturating_sub(*t) < 700
        {
            d.active = true;
            d.last_activity = lbl.clone();
        }
    }
}

const VK_HEX_LABELS: [&str; 256] = [
    "Key 0x00", "Key 0x01", "Key 0x02", "Key 0x03", "Key 0x04", "Key 0x05", "Key 0x06", "Key 0x07",
    "Key 0x08", "Key 0x09", "Key 0x0A", "Key 0x0B", "Key 0x0C", "Key 0x0D", "Key 0x0E", "Key 0x0F",
    "Key 0x10", "Key 0x11", "Key 0x12", "Key 0x13", "Key 0x14", "Key 0x15", "Key 0x16", "Key 0x17",
    "Key 0x18", "Key 0x19", "Key 0x1A", "Key 0x1B", "Key 0x1C", "Key 0x1D", "Key 0x1E", "Key 0x1F",
    "Key 0x20", "Key 0x21", "Key 0x22", "Key 0x23", "Key 0x24", "Key 0x25", "Key 0x26", "Key 0x27",
    "Key 0x28", "Key 0x29", "Key 0x2A", "Key 0x2B", "Key 0x2C", "Key 0x2D", "Key 0x2E", "Key 0x2F",
    "Key 0x30", "Key 0x31", "Key 0x32", "Key 0x33", "Key 0x34", "Key 0x35", "Key 0x36", "Key 0x37",
    "Key 0x38", "Key 0x39", "Key 0x3A", "Key 0x3B", "Key 0x3C", "Key 0x3D", "Key 0x3E", "Key 0x3F",
    "Key 0x40", "Key 0x41", "Key 0x42", "Key 0x43", "Key 0x44", "Key 0x45", "Key 0x46", "Key 0x47",
    "Key 0x48", "Key 0x49", "Key 0x4A", "Key 0x4B", "Key 0x4C", "Key 0x4D", "Key 0x4E", "Key 0x4F",
    "Key 0x50", "Key 0x51", "Key 0x52", "Key 0x53", "Key 0x54", "Key 0x55", "Key 0x56", "Key 0x57",
    "Key 0x58", "Key 0x59", "Key 0x5A", "Key 0x5B", "Key 0x5C", "Key 0x5D", "Key 0x5E", "Key 0x5F",
    "Key 0x60", "Key 0x61", "Key 0x62", "Key 0x63", "Key 0x64", "Key 0x65", "Key 0x66", "Key 0x67",
    "Key 0x68", "Key 0x69", "Key 0x6A", "Key 0x6B", "Key 0x6C", "Key 0x6D", "Key 0x6E", "Key 0x6F",
    "Key 0x70", "Key 0x71", "Key 0x72", "Key 0x73", "Key 0x74", "Key 0x75", "Key 0x76", "Key 0x77",
    "Key 0x78", "Key 0x79", "Key 0x7A", "Key 0x7B", "Key 0x7C", "Key 0x7D", "Key 0x7E", "Key 0x7F",
    "Key 0x80", "Key 0x81", "Key 0x82", "Key 0x83", "Key 0x84", "Key 0x85", "Key 0x86", "Key 0x87",
    "Key 0x88", "Key 0x89", "Key 0x8A", "Key 0x8B", "Key 0x8C", "Key 0x8D", "Key 0x8E", "Key 0x8F",
    "Key 0x90", "Key 0x91", "Key 0x92", "Key 0x93", "Key 0x94", "Key 0x95", "Key 0x96", "Key 0x97",
    "Key 0x98", "Key 0x99", "Key 0x9A", "Key 0x9B", "Key 0x9C", "Key 0x9D", "Key 0x9E", "Key 0x9F",
    "Key 0xA0", "Key 0xA1", "Key 0xA2", "Key 0xA3", "Key 0xA4", "Key 0xA5", "Key 0xA6", "Key 0xA7",
    "Key 0xA8", "Key 0xA9", "Key 0xAA", "Key 0xAB", "Key 0xAC", "Key 0xAD", "Key 0xAE", "Key 0xAF",
    "Key 0xB0", "Key 0xB1", "Key 0xB2", "Key 0xB3", "Key 0xB4", "Key 0xB5", "Key 0xB6", "Key 0xB7",
    "Key 0xB8", "Key 0xB9", "Key 0xBA", "Key 0xBB", "Key 0xBC", "Key 0xBD", "Key 0xBE", "Key 0xBF",
    "Key 0xC0", "Key 0xC1", "Key 0xC2", "Key 0xC3", "Key 0xC4", "Key 0xC5", "Key 0xC6", "Key 0xC7",
    "Key 0xC8", "Key 0xC9", "Key 0xCA", "Key 0xCB", "Key 0xCC", "Key 0xCD", "Key 0xCE", "Key 0xCF",
    "Key 0xD0", "Key 0xD1", "Key 0xD2", "Key 0xD3", "Key 0xD4", "Key 0xD5", "Key 0xD6", "Key 0xD7",
    "Key 0xD8", "Key 0xD9", "Key 0xDA", "Key 0xDB", "Key 0xDC", "Key 0xDD", "Key 0xDE", "Key 0xDF",
    "Key 0xE0", "Key 0xE1", "Key 0xE2", "Key 0xE3", "Key 0xE4", "Key 0xE5", "Key 0xE6", "Key 0xE7",
    "Key 0xE8", "Key 0xE9", "Key 0xEA", "Key 0xEB", "Key 0xEC", "Key 0xED", "Key 0xEE", "Key 0xEF",
    "Key 0xF0", "Key 0xF1", "Key 0xF2", "Key 0xF3", "Key 0xF4", "Key 0xF5", "Key 0xF6", "Key 0xF7",
    "Key 0xF8", "Key 0xF9", "Key 0xFA", "Key 0xFB", "Key 0xFC", "Key 0xFD", "Key 0xFE", "Key 0xFF",
];

/// Short human-readable label for Touch-to-Identify activity readouts.
pub(crate) fn vk_short_label(vk: u8) -> std::borrow::Cow<'static, str> {
    use std::borrow::Cow;
    match vk {
        b'0'..=b'9' => {
            let i = usize::from(vk - b'0');
            Cow::Borrowed("0123456789".get(i..i + 1).unwrap_or("?"))
        }
        b'A'..=b'Z' => {
            let i = usize::from(vk - b'A');
            Cow::Borrowed("ABCDEFGHIJKLMNOPQRSTUVWXYZ".get(i..i + 1).unwrap_or("?"))
        }
        0x20 => Cow::Borrowed("Space"),
        0x0D => Cow::Borrowed("Enter"),
        0x1B => Cow::Borrowed("Esc"),
        0x09 => Cow::Borrowed("Tab"),
        0x08 => Cow::Borrowed("Bksp"),
        0x25 => Cow::Borrowed("Left"),
        0x26 => Cow::Borrowed("Up"),
        0x27 => Cow::Borrowed("Right"),
        0x28 => Cow::Borrowed("Down"),
        0xA0 | 0xA1 | 0x10 => Cow::Borrowed("Shift"),
        0xA2 | 0xA3 | 0x11 => Cow::Borrowed("Ctrl"),
        0xA4 | 0xA5 | 0x12 => Cow::Borrowed("Alt"),
        0x70..=0x7B => Cow::Borrowed(match vk {
            0x70 => "F1",
            0x71 => "F2",
            0x72 => "F3",
            0x73 => "F4",
            0x74 => "F5",
            0x75 => "F6",
            0x76 => "F7",
            0x77 => "F8",
            0x78 => "F9",
            0x79 => "F10",
            0x7A => "F11",
            _ => "F12",
        }),
        _ => Cow::Borrowed(VK_HEX_LABELS.get(usize::from(vk)).copied().unwrap_or("Key")),
    }
}

/// Short human-readable mouse button label for Touch-to-Identify.
pub(crate) fn mouse_button_label(down: u32) -> &'static str {
    if down & MOUSE_LEFT != 0 {
        "L-Click"
    } else if down & MOUSE_RIGHT != 0 {
        "R-Click"
    } else if down & MOUSE_MIDDLE != 0 {
        "M-Click"
    } else if down & MOUSE_X1 != 0 {
        "Back"
    } else if down & MOUSE_X2 != 0 {
        "Forward"
    } else {
        "Click"
    }
}

/// Outcome of routing a pinned keyboard transition into `FastKeyboardBlock`.
pub(crate) enum KbStep {
    /// Device unpinned, paused, or inactive.
    Ignored,
    /// Per-keyboard overlay hotkey fired; held keys were released.
    HotkeyTriggered,
    /// Key transition written into `FastKeyboardBlock`.
    Applied {
        #[cfg(windows)]
        hwnd: isize,
        #[cfg(windows)]
        is_alt: bool,
    },
}

/// Outcome of routing mouse events into `FastMouseBlock`.
#[cfg(windows)]
pub(crate) struct MouseApplied<'a> {
    pub target: &'a DirectMouseTarget,
    pub pos_key: u64,
    pub pos: (i32, i32),
    pub moved: bool,
}

/// Shared direct KBM routing state (generation-stamped session sync, version-checked RCU
/// snapshot, per-keyboard modifier states, virtual cursor positions, and held button tracking).
pub(crate) struct DirectEngine {
    session_gen: u64,
    routing_ver: u64,
    pub(crate) routing: Arc<DirectRouting>,
    pub(crate) kb_states: HashMap<u64, [u8; 256]>,
    pub(crate) mouse_pos: HashMap<u64, (i32, i32)>,
    mouse_buttons: HashMap<u64, u32>,
}

impl Default for DirectEngine {
    fn default() -> Self {
        Self {
            session_gen: 0,
            routing_ver: 0,
            routing: Arc::new(DirectRouting::default()),
            kb_states: HashMap::new(),
            mouse_pos: HashMap::new(),
            mouse_buttons: HashMap::new(),
        }
    }
}

fn sync_sided_modifier(state: &mut [u8; 256], vk: u8) {
    if let 0xA0..=0xA5 = vk {
        let left = (vk & !1) as usize;
        let generic = (0x10 + (vk - 0xA0) / 2) as usize;
        let active = state.get(left).copied().unwrap_or(0) != 0
            || state.get(left + 1).copied().unwrap_or(0) != 0;
        if let Some(slot) = state.get_mut(generic) {
            *slot = if active { 0x80 } else { 0 };
        }
    }
}

impl DirectEngine {
    /// Synchronizes transient per-thread state against `cur_gen` (`session::generation()`).
    ///
    /// - If `cur_gen == self.session_gen`, preserves all live key/cursor/button state.
    /// - If `cur_gen != self.session_gen`, releases any held keys/buttons on active targets
    ///   and clears `kb_states`, `mouse_pos`, and held mouse buttons so a new session
    ///   generation always starts clean.
    pub(crate) fn sync_session_generation(
        &mut self,
        cur_gen: u64,
        on_kb_release: &mut impl FnMut(&mut [u8; 256], &DirectKbTarget),
        on_mouse_release: &mut impl FnMut(u32, (i32, i32), &DirectMouseTarget),
    ) -> bool {
        if self.session_gen == cur_gen {
            return false;
        }
        if !self.routing.paused {
            for (&dev, target) in &self.routing.keyboards {
                if target.active
                    && let Some(state) = self.kb_states.get_mut(&dev)
                {
                    on_kb_release(state, target);
                }
            }
            for (&dev, target) in &self.routing.mice {
                if target.active
                    && let Some(held) = self.mouse_buttons.remove(&dev).filter(|&b| b != 0)
                {
                    let pos = self.mouse_pos.get(&dev).copied().unwrap_or((0, 0));
                    on_mouse_release(held, pos, target);
                }
            }
            if let Some(shared) = self.routing.shared_mouse.as_ref()
                && shared.active
                && let Some(held) = self.mouse_buttons.remove(&0).filter(|&b| b != 0)
            {
                let pos = self.mouse_pos.get(&0).copied().unwrap_or((0, 0));
                on_mouse_release(held, pos, shared);
            }
        }
        self.kb_states.clear();
        self.mouse_pos.clear();
        self.mouse_buttons.clear();
        self.session_gen = cur_gen;
        true
    }

    /// Refreshes the cached `DirectRouting` snapshot when `DIRECT.ver` advances,
    /// syncing session generation first, invoking `on_kb_release` / `on_mouse_release`
    /// for any keyboard or mouse whose target was deactivated or reassigned, and
    /// initializing virtual cursor positions for newly activated virtual-cursor mice.
    pub(crate) fn refresh_routing(
        &mut self,
        cur_gen: u64,
        same_kb_target: impl Fn(&DirectKbTarget, &DirectKbTarget) -> bool,
        same_mouse_target: impl Fn(&DirectMouseTarget, &DirectMouseTarget) -> bool,
        mut on_kb_release: impl FnMut(&mut [u8; 256], &DirectKbTarget),
        mut on_mouse_release: impl FnMut(u32, (i32, i32), &DirectMouseTarget),
    ) {
        self.sync_session_generation(cur_gen, &mut on_kb_release, &mut on_mouse_release);
        let ver = DIRECT.ver.load(Ordering::Acquire);
        if self.routing_ver == ver {
            return;
        }
        let next = DIRECT.routing().lock().clone();
        self.apply_routing_update(
            next,
            same_kb_target,
            same_mouse_target,
            &mut on_kb_release,
            &mut on_mouse_release,
        );
        self.routing_ver = ver;
    }

    fn apply_routing_update(
        &mut self,
        next: Arc<DirectRouting>,
        same_kb_target: impl Fn(&DirectKbTarget, &DirectKbTarget) -> bool,
        same_mouse_target: impl Fn(&DirectMouseTarget, &DirectMouseTarget) -> bool,
        on_kb_release: &mut impl FnMut(&mut [u8; 256], &DirectKbTarget),
        on_mouse_release: &mut impl FnMut(u32, (i32, i32), &DirectMouseTarget),
    ) {
        let old_paused = self.routing.paused;
        let old_routing = std::mem::replace(&mut self.routing, next);
        for (&dev, old_target) in &old_routing.keyboards {
            if !old_paused && old_target.active {
                let still_same = !self.routing.paused
                    && self
                        .routing
                        .keyboards
                        .get(&dev)
                        .is_some_and(|t| t.active && same_kb_target(t, old_target));
                if !still_same && let Some(state) = self.kb_states.get_mut(&dev) {
                    on_kb_release(state, old_target);
                }
            }
        }
        for (&dev, old_target) in &old_routing.mice {
            if !old_paused && old_target.active {
                let still_same = !self.routing.paused
                    && self
                        .routing
                        .mice
                        .get(&dev)
                        .is_some_and(|t| t.active && same_mouse_target(t, old_target));
                if !still_same
                    && let Some(held) = self.mouse_buttons.remove(&dev).filter(|&b| b != 0)
                {
                    let pos = self.mouse_pos.get(&dev).copied().unwrap_or((0, 0));
                    on_mouse_release(held, pos, old_target);
                }
            }
        }
        if let Some(old_shared) = old_routing.shared_mouse.as_ref()
            && !old_paused
            && old_shared.active
        {
            let still_same = !self.routing.paused
                && self
                    .routing
                    .shared_mouse
                    .as_ref()
                    .is_some_and(|t| t.active && same_mouse_target(t, old_shared));
            if !still_same && let Some(held) = self.mouse_buttons.remove(&0).filter(|&b| b != 0) {
                let pos = self.mouse_pos.get(&0).copied().unwrap_or((0, 0));
                on_mouse_release(held, pos, old_shared);
            }
        }
        if !self.routing.paused {
            let mut init_vc = |key: u64, target: &DirectMouseTarget, was_vc: bool| {
                if target.active && target.virtual_cursor && !was_vc {
                    let w = target.client_w.max(1) as i32;
                    let h = target.client_h.max(1) as i32;
                    let pos = self.mouse_pos.entry(key).or_insert((w / 2, h / 2));
                    pos.0 = pos.0.clamp(0, w - 1);
                    pos.1 = pos.1.clamp(0, h - 1);
                    if let Some(fm) = target.mapping.fast_mouse() {
                        fm.record_motion(0, 0, pos.0, pos.1);
                    }
                    #[cfg(windows)]
                    if let Some(wake) = target.wake_event.as_ref() {
                        wake.signal();
                    }
                }
            };
            for (&dev, target) in &self.routing.mice {
                let was_vc = !old_paused
                    && old_routing
                        .mice
                        .get(&dev)
                        .is_some_and(|t| t.active && t.virtual_cursor);
                init_vc(dev, target, was_vc);
            }
            if let Some(target) = self.routing.shared_mouse.as_ref() {
                let was_vc = !old_paused
                    && old_routing
                        .shared_mouse
                        .as_ref()
                        .is_some_and(|t| t.active && t.virtual_cursor);
                init_vc(0, target, was_vc);
            }
        }
    }

    /// Updates per-keyboard modifier state, checks the per-keyboard overlay hotkey, and
    /// writes key transitions directly into `FastKeyboardBlock`.
    pub(crate) fn apply_keyboard(
        &mut self,
        device: u64,
        vk: u8,
        down: bool,
        hotkey_match: impl Fn(u8) -> bool,
        mut on_hotkey_release: impl FnMut(&mut [u8; 256], &DirectKbTarget),
    ) -> KbStep {
        let Some(target) = self.routing.keyboards.get(&device) else {
            return KbStep::Ignored;
        };
        if self.routing.paused || !target.active {
            // Still apply key-up transitions to `kb_states` so modifiers/keys released
            // while paused or while an overlay is open never stick when resuming.
            if !down && let Some(state) = self.kb_states.get_mut(&device) {
                if let Some(slot) = state.get_mut(vk as usize) {
                    *slot = 0;
                }
                sync_sided_modifier(state, vk);
            }
            return KbStep::Ignored;
        }
        let state = self.kb_states.entry(device).or_insert([0u8; 256]);
        if let Some(slot) = state.get_mut(vk as usize) {
            *slot = if down { 0x80 } else { 0 };
        }
        sync_sided_modifier(state, vk);
        // Per-keyboard overlay hotkey (Shift+Tab or watched Shift+<vk>) opens THAT
        // keyboard's instance overlay without interrupting others or forwarding the key.
        if down
            && hotkey_match(vk)
            && state.get(0x10).copied().unwrap_or(0) != 0
            && state.get(0x11).copied().unwrap_or(0) == 0
            && state.get(0x12).copied().unwrap_or(0) == 0
        {
            if let Some(slot) = state.get_mut(vk as usize) {
                *slot = 0;
            }
            DIRECT.record_overlay_request(target.instance_idx);
            on_hotkey_release(state, target);
            return KbStep::HotkeyTriggered;
        }
        if let Some(fk) = target.mapping.fast_keyboard() {
            fk.set_key(vk, down);
            if let 0xA0..=0xA5 = vk {
                let generic = 0x10 + (vk - 0xA0) / 2;
                fk.set_key(
                    generic,
                    state.get(generic as usize).copied().unwrap_or(0) != 0,
                );
            }
        }
        #[cfg(windows)]
        let is_alt = state.get(0x12).copied().unwrap_or(0) != 0;
        KbStep::Applied {
            #[cfg(windows)]
            hwnd: target.hwnd,
            #[cfg(windows)]
            is_alt,
        }
    }

    /// Routes mouse motion, button, and wheel events into `FastMouseBlock`.
    #[cfg(windows)]
    pub(crate) fn apply_mouse(
        &mut self,
        device: u64,
        events: &[RawEvent],
    ) -> Option<MouseApplied<'_>> {
        let (target, pos_key) = resolve_mouse_target(&self.routing, device)?;
        if self.routing.paused || !target.active {
            release_paused_buttons(&mut self.mouse_buttons, target, pos_key, events);
            return None;
        }
        let (pos, moved) = apply_mouse_shm(
            &mut self.mouse_pos,
            &mut self.mouse_buttons,
            target,
            pos_key,
            events,
        );
        Some(MouseApplied {
            target,
            pos_key,
            pos,
            moved,
        })
    }

    /// Routes mouse motion, button, and wheel events into `FastMouseBlock` (Unix).
    #[cfg(unix)]
    pub(crate) fn apply_mouse(&mut self, device: u64, events: &[RawEvent]) {
        let Some((target, pos_key)) = resolve_mouse_target(&self.routing, device) else {
            return;
        };
        if self.routing.paused || !target.active {
            release_paused_buttons(&mut self.mouse_buttons, target, pos_key, events);
            return;
        }
        apply_mouse_shm(
            &mut self.mouse_pos,
            &mut self.mouse_buttons,
            target,
            pos_key,
            events,
        );
    }
}

fn resolve_mouse_target(routing: &DirectRouting, device: u64) -> Option<(&DirectMouseTarget, u64)> {
    match routing.mice.get(&device) {
        Some(t) => Some((t, device)),
        None => routing.shared_mouse.as_ref().map(|t| (t, 0u64)),
    }
}

fn release_paused_buttons(
    mouse_buttons: &mut HashMap<u64, u32>,
    target: &DirectMouseTarget,
    pos_key: u64,
    events: &[RawEvent],
) {
    for &ev in events {
        if let RawEvent::Buttons { up, .. } = ev
            && up != 0
        {
            if let Some(held) = mouse_buttons.get_mut(&pos_key) {
                *held &= !up;
            }
            if let Some(fm) = target.mapping.fast_mouse() {
                fm.record_buttons(0, up);
            }
        }
    }
}

fn apply_mouse_shm(
    mouse_pos: &mut HashMap<u64, (i32, i32)>,
    mouse_buttons: &mut HashMap<u64, u32>,
    target: &DirectMouseTarget,
    pos_key: u64,
    events: &[RawEvent],
) -> ((i32, i32), bool) {
    let w = target.client_w.max(1);
    let h = target.client_h.max(1);
    let pos = mouse_pos
        .entry(pos_key)
        .or_insert((w as i32 / 2, h as i32 / 2));
    if target.virtual_cursor
        && let Some(fm) = target.mapping.fast_mouse()
    {
        let shm_pos = fm.cursor_xy();
        if shm_pos != *pos {
            *pos = shm_pos;
        }
    }
    let mut moved = false;
    for &ev in events {
        match ev {
            RawEvent::Motion { dx, dy, .. } => {
                if target.virtual_cursor {
                    pos.0 = pos.0.saturating_add(dx).clamp(0, w as i32 - 1);
                    pos.1 = pos.1.saturating_add(dy).clamp(0, h as i32 - 1);
                    if let Some(fm) = target.mapping.fast_mouse() {
                        fm.record_motion(dx, dy, pos.0, pos.1);
                    }
                } else if let Some(fm) = target.mapping.fast_mouse() {
                    // Live OS cursor mode: write raw deltas at full hardware polling
                    // rate without touching `cursor_packed` (live OS cursor owns that).
                    fm.record_delta(dx, dy);
                }
                moved = true;
            }
            RawEvent::Buttons { down, up, .. } => {
                let held = mouse_buttons.entry(pos_key).or_insert(0);
                *held = (*held | down) & !up;
                if let Some(fm) = target.mapping.fast_mouse() {
                    fm.record_buttons(down, up);
                }
            }
            RawEvent::Wheel { delta, .. } => {
                if let Some(fm) = target.mapping.fast_mouse() {
                    fm.record_wheel(delta);
                }
            }
            RawEvent::Key { .. } => {}
        }
    }
    (*pos, moved)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_engine_sync_session_generation_preserves_same_and_clears_new() {
        let mut engine = DirectEngine::default();
        let mut state = [0u8; 256];
        state[0x57] = 0x80;
        engine.kb_states.insert(10, state);
        engine.mouse_pos.insert(20, (320, 240));
        engine.mouse_buttons.insert(20, MOUSE_LEFT);

        // Same generation (0 == 0): idempotent, preserves live transient state.
        let (mut kb_releases, mut mouse_releases) = (0u32, 0u32);
        let changed =
            engine.sync_session_generation(0, &mut |_, _| kb_releases += 1, &mut |_, _, _| {
                mouse_releases += 1;
            });
        assert!(!changed);
        assert_eq!((kb_releases, mouse_releases), (0, 0));
        assert!(engine.kb_states.contains_key(&10));
        assert_eq!(engine.mouse_pos.get(&20), Some(&(320, 240)));
        assert_eq!(engine.mouse_buttons.get(&20), Some(&MOUSE_LEFT));

        // Advancing to generation 1 clears stale per-session keyboard/mouse caches.
        let changed =
            engine.sync_session_generation(1, &mut |_, _| kb_releases += 1, &mut |_, _, _| {
                mouse_releases += 1;
            });
        assert!(changed);
        assert!(engine.kb_states.is_empty());
        assert!(engine.mouse_pos.is_empty());
        assert!(engine.mouse_buttons.is_empty());

        // Subsequent check at generation 1 preserves fresh live state.
        engine.mouse_pos.insert(20, (640, 360));
        let changed =
            engine.sync_session_generation(1, &mut |_, _| kb_releases += 1, &mut |_, _, _| {
                mouse_releases += 1;
            });
        assert!(!changed);
        assert_eq!(engine.mouse_pos.get(&20), Some(&(640, 360)));
    }

    #[test]
    fn direct_engine_refresh_routing_releases_held_mouse_buttons_on_pause() {
        let dir = std::env::temp_dir();
        let block = super::super::InputBlock::create_file(
            &dir,
            std::process::id().wrapping_add(0x4100_0001),
        )
        .expect("shm block");
        let mapping = block.mapping();
        let fm = mapping.fast_mouse().expect("fast mouse");
        fm.record_motion(0, 0, 320, 180);
        let dev = 0xDEAD_BEEF_1234_5678u64;

        let mut routing = DirectRouting::default();
        routing.mice.insert(
            dev,
            DirectMouseTarget {
                mapping: mapping.clone(),
                hwnd: 0x1234,
                client_w: 1280,
                client_h: 720,
                virtual_cursor: true,
                active: true,
                #[cfg(windows)]
                wake_event: None,
            },
        );
        let mut engine = DirectEngine {
            routing: Arc::new(routing.clone()),
            ..Default::default()
        };
        engine.mouse_pos.insert(dev, (320, 180));
        let events = [RawEvent::Buttons {
            device: dev,
            down: MOUSE_LEFT | MOUSE_RIGHT,
            up: 0,
        }];
        #[cfg(windows)]
        assert!(engine.apply_mouse(dev, &events).is_some());
        #[cfg(unix)]
        engine.apply_mouse(dev, &events);
        assert_eq!(
            engine.mouse_buttons.get(&dev),
            Some(&(MOUSE_LEFT | MOUSE_RIGHT))
        );

        // Pausing routing (overlay open) releases held buttons via `on_mouse_release`.
        let mut paused = routing;
        paused.paused = true;
        let mut released = Vec::new();
        engine.apply_routing_update(
            Arc::new(paused),
            |_, _| true,
            |cur, old| Arc::ptr_eq(&cur.mapping, &old.mapping) && cur.hwnd == old.hwnd,
            &mut |_, _| {},
            &mut |held, pos, target| {
                if let Some(fm) = target.mapping.fast_mouse() {
                    fm.record_buttons(0, held);
                }
                released.push((held, pos, target.hwnd));
            },
        );
        assert_eq!(
            released,
            vec![(MOUSE_LEFT | MOUSE_RIGHT, (320, 180), 0x1234)]
        );
        assert!(!engine.mouse_buttons.contains_key(&dev));
        assert_eq!(fm.buttons.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn direct_routing_store_clears_overlay_request_on_reset() {
        let store = DirectRoutingStore::new();
        assert_eq!(store.take_overlay_instance(), None);

        store.record_overlay_request(3);
        store.clear_overlay_request();
        assert_eq!(store.take_overlay_instance(), None);

        store.record_overlay_request(1);
        assert_eq!(store.take_overlay_instance(), Some(1));
        assert_eq!(store.take_overlay_instance(), None);
    }
}
