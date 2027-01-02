use std::collections::HashMap;

use peerparty_protocol::input_shm::{
    INPUT_FLAG_CLAIM_PRESS, InputMode, InputSnapshot, MAX_PADS_PER_INSTANCE, PaneProjection,
    VirtualKeyboard, VirtualMouse, VirtualPad, VirtualWheel,
};
use peerparty_protocol::session::InputAssignment;

use super::super::pad;
use super::shm::InputMapping;
use peerparty_rt::launch_types::{InstanceInputMode, InstanceInputs, KbmDeviceBinding};

/// The devices of a session as they are now, each apart.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Devices {
    /// The controllers, by index (`Pads::readings`' order).
    pub pads: Vec<VirtualPad>,
    /// Wheel state for controller seats whose physical device is a racing wheel, matching `pads`.
    pub pad_wheels: Vec<Option<VirtualWheel>>,
    /// Each controller's log name ("XInput slot 1", "HID 054c:0ce6"), matching `pads`.
    pub pad_names: Vec<Option<String>>,
    /// Whether each seat's controller is currently carrying a first-use claim press.
    pub pad_claim_press: Vec<bool>,
    /// Connected keyboards keyed by stable `kbm_device_key`.
    pub keyboards: HashMap<u64, VirtualKeyboard>,
    /// Connected mice keyed by stable `kbm_device_key`.
    pub mice: HashMap<u64, VirtualMouse>,
    /// Connected racing wheels keyed by device ID.
    pub wheels: HashMap<u64, VirtualWheel>,
    /// A keyboard's mouse, by their ids: `KeyboardMouse { device_id }` is the keyboard
    /// `device_id` and this mouse.
    pub pairs: HashMap<u64, u64>,
}

impl Devices {
    /// The mouse that goes with keyboard `id`: the one paired with it, else the mouse of
    /// the same id.
    pub(super) fn mouse_of(&self, id: u64) -> u64 {
        self.pairs.get(&id).copied().unwrap_or(id)
    }

    /// Combined state of every connected keyboard and mouse, for the focused pane of a
    /// split-screen session when it isn't bound to one specific device.
    pub fn combined_kbm(&self, cursor: Option<(i32, i32)>) -> (VirtualKeyboard, VirtualMouse) {
        (
            combined_keyboards_excluding(&self.keyboards, &[]),
            combined_mice_excluding(&self.mice, cursor, &[]),
        )
    }
}

pub(super) fn combined_keyboards_excluding(
    keyboards: &HashMap<u64, VirtualKeyboard>,
    exclude_kbs: &[u64],
) -> VirtualKeyboard {
    if exclude_kbs.is_empty()
        && keyboards.len() == 1
        && let Some(k) = keyboards.values().next()
    {
        return VirtualKeyboard {
            active: true,
            keys: k.keys,
            ..Default::default()
        };
    }
    let mut kb = VirtualKeyboard {
        active: true,
        ..Default::default()
    };
    for (&dev_key, k) in keyboards {
        if !exclude_kbs.is_empty() && exclude_kbs.contains(&dev_key) {
            continue;
        }
        for (dst, src) in kb.keys.iter_mut().zip(&k.keys) {
            *dst |= *src;
        }
    }
    kb
}

pub(super) fn combined_mice_excluding(
    mice: &HashMap<u64, VirtualMouse>,
    cursor: Option<(i32, i32)>,
    exclude_mice: &[u64],
) -> VirtualMouse {
    if exclude_mice.is_empty()
        && mice.len() == 1
        && let Some(m) = mice.values().next()
    {
        let (cursor_x, cursor_y) = cursor.unwrap_or((m.cursor_x, m.cursor_y));
        return VirtualMouse {
            active: true,
            cursor_x,
            cursor_y,
            delta_x: m.delta_x,
            delta_y: m.delta_y,
            wheel_delta: m.wheel_delta,
            buttons: m.buttons,
            ..Default::default()
        };
    }
    let mut ms = VirtualMouse {
        active: true,
        ..Default::default()
    };
    let mut any_cursor = false;
    for (&dev_key, m) in mice {
        if !exclude_mice.is_empty() && exclude_mice.contains(&dev_key) {
            continue;
        }
        ms.buttons |= m.buttons;
        ms.delta_x = ms.delta_x.wrapping_add(m.delta_x);
        ms.delta_y = ms.delta_y.wrapping_add(m.delta_y);
        ms.wheel_delta = ms.wheel_delta.wrapping_add(m.wheel_delta);
        if !any_cursor {
            ms.cursor_x = m.cursor_x;
            ms.cursor_y = m.cursor_y;
            any_cursor = true;
        }
    }
    if let Some((cx, cy)) = cursor {
        ms.cursor_x = cx;
        ms.cursor_y = cy;
    }
    ms
}

/// Whether a Raw Input KBM device is a keyboard or a mouse.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum KbmKind {
    /// Physical keyboard device.
    Keyboard,
    /// Physical mouse or pointing device.
    Mouse,
}

/// One physical keyboard or mouse discovered via Raw Input for the Input Stage UI and
/// Touch-to-Identify activity readout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KbmDeviceInfo {
    /// Stable 64-bit `kbm_device_key` (identical in launcher and hook).
    pub key: u64,
    /// Canonical token (`kb:<hex>` or `mouse:<hex>`).
    pub token: String,
    /// Whether this device is a keyboard or a mouse.
    pub kind: KbmKind,
    /// Friendly hardware product name (or `"Keyboard #N"` / `"Mouse #N"`).
    pub label: String,
    /// Short connection/port badge (`"USB"`, `"HID"`, `"PS/2"`, ...).
    pub badge: String,
    /// True if this physical device produced input within the last ~600 ms.
    pub active: bool,
    /// Short live readout for Touch-to-Identify (e.g. `"W"`, `"L-Click"`, `"Moving"`).
    pub last_activity: String,
}

#[cfg(any(windows, unix))]
#[derive(Default)]
pub(crate) struct KbmListCache {
    entries: Vec<KbmDeviceInfo>,
    cached_gen: u64,
    updated_at: Option<std::time::Instant>,
    in_flight: bool,
    wake: Option<Box<dyn FnOnce() + Send>>,
}

#[cfg(any(windows, unix))]
struct KbmEnumJob {
    cache: &'static peerparty_base::sync::Mutex<KbmListCache>,
    get_gen: fn() -> u64,
    enumerate: fn() -> Vec<KbmDeviceInfo>,
}

#[cfg(any(windows, unix))]
fn run_kbm_enum_job(job: KbmEnumJob) {
    let mut any_changed = false;
    for attempt in 0..4 {
        let gen_before = (job.get_gen)();
        let fresh = (job.enumerate)();
        let gen_after = (job.get_gen)();
        let (done, wake_cb) = {
            let mut guard = job.cache.lock();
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
}

#[cfg(any(windows, unix))]
fn enqueue_kbm_enum_job(job: KbmEnumJob) -> bool {
    use std::collections::VecDeque;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, Ordering};
    static WORKER: OnceLock<(
        peerparty_base::sync::Mutex<VecDeque<KbmEnumJob>>,
        peerparty_base::sync::Condvar,
    )> = OnceLock::new();
    static STARTED: AtomicBool = AtomicBool::new(false);
    let pair = WORKER.get_or_init(|| {
        (
            peerparty_base::sync::Mutex::new(VecDeque::new()),
            peerparty_base::sync::Condvar::new(),
        )
    });
    if !STARTED.load(Ordering::Acquire)
        && STARTED
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        && std::thread::Builder::new()
            .name("peerparty-kbm-enum".into())
            .spawn(move || {
                let (lock, cv) = pair;
                loop {
                    let next = {
                        let mut queue = lock.lock();
                        while queue.is_empty() {
                            queue = cv.wait(queue);
                        }
                        queue.pop_front()
                    };
                    if let Some(j) = next {
                        run_kbm_enum_job(j);
                    }
                }
            })
            .is_err()
    {
        STARTED.store(false, Ordering::Release);
        return false;
    }
    let (lock, cv) = pair;
    let mut queue = lock.lock();
    queue.push_back(job);
    drop(queue);
    cv.notify_one();
    true
}

#[cfg(any(windows, unix))]
pub(crate) fn refresh_kbm_list_cache(
    cache: &'static peerparty_base::sync::Mutex<KbmListCache>,
    cur_gen: u64,
    ttl: std::time::Duration,
    wake: Option<Box<dyn FnOnce() + Send>>,
    get_gen: fn() -> u64,
    enumerate: fn() -> Vec<KbmDeviceInfo>,
) -> Vec<KbmDeviceInfo> {
    let (out, spawn) = {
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
        && !enqueue_kbm_enum_job(KbmEnumJob {
            cache,
            get_gen,
            enumerate,
        })
    {
        let mut guard = cache.lock();
        guard.in_flight = false;
        guard.wake = None;
    }
    out
}

/// Direct lock-free target for a pinned physical keyboard on the dedicated Raw Input thread.
#[derive(Clone)]
pub struct DirectKbTarget {
    /// Index of the target game instance in the session.
    pub instance_idx: usize,
    /// Shared-memory mapping backing the instance's `FastKeyboardBlock`.
    pub mapping: std::sync::Arc<InputMapping>,
    /// Target game window handle (`0` when unset).
    pub hwnd: isize,
    /// Whether direct posting to this target is currently active.
    pub active: bool,
}

/// Direct lock-free target for a pinned physical mouse on the dedicated Raw Input thread.
#[derive(Clone)]
pub struct DirectMouseTarget {
    /// Shared-memory mapping backing the instance's `FastMouseBlock`.
    pub mapping: std::sync::Arc<InputMapping>,
    /// Target game window handle (`0` when unset).
    pub hwnd: isize,
    /// Target client width in pixels for virtual cursor clamping.
    pub client_w: u32,
    /// Target client height in pixels for virtual cursor clamping.
    pub client_h: u32,
    /// Whether this target renders a compositor-driven virtual cursor.
    pub virtual_cursor: bool,
    /// Optional ref-counted Win32 event handle (`gpu.rs` wake event) pulsed on virtual cursor move.
    #[cfg(windows)]
    pub wake_event: Option<std::sync::Arc<peerparty_base::wake::WakeHandle>>,
    /// Whether direct posting to this target is currently active.
    pub active: bool,
}

/// Snapshot of pinned and active shared KB/M routing read lock-free (via version check)
/// by the dedicated Raw Input thread on every `WM_INPUT` packet.
#[derive(Clone, Default)]
pub struct DirectRouting {
    /// Pinned keyboard targets keyed by `kbm_device_key`.
    pub keyboards: HashMap<u64, DirectKbTarget>,
    /// Pinned mouse targets keyed by `kbm_device_key`.
    pub mice: HashMap<u64, DirectMouseTarget>,
    /// Active shared (unpinned) mouse target (the focused pane when its mouse binding is
    /// `KbmDeviceBinding::Shared`), so raw deltas/buttons/wheel land in `FastMouseBlock`
    /// at full mouse polling rate instead of waiting for the 60 Hz session host tick.
    pub shared_mouse: Option<DirectMouseTarget>,
    /// True while any overlay/Layout Studio/dialog owns global input (suppresses direct game posting).
    pub paused: bool,
}

/// Whether `PEERPARTY_PAD_STANDBY` allows cloaked standby pads (default: true; off when
/// explicitly set to `0` / `off` / `false`).
pub fn pad_standby_env_enabled() -> bool {
    peerparty_protocol::env::env_bool(peerparty_protocol::env::PAD_STANDBY).unwrap_or(true)
}

/// Computes whether an instance's `InputSnapshot` should carry `INPUT_FLAG_PAD_STANDBY`,
/// and updates `latched` so a copy that started in Standby (or had a tentative pad
/// migrate away while still having an open controller port) never unplugs mid-game.
pub fn compute_pad_standby(
    profile: &InstanceInputs,
    any_pad_connected: bool,
    has_any_physical_pad: bool,
    standby_enabled: bool,
    latched: &mut bool,
) -> bool {
    if !standby_enabled || profile.mode == InstanceInputMode::WatchOnly || profile.pads.is_empty() {
        *latched = false;
        return false;
    }
    let has_any_pad_binding = profile
        .pads
        .iter()
        .any(|p| matches!(p, peerparty_rt::launch_types::PadPortBinding::AnyPad));
    let has_open_pad = profile.pads.iter().any(|p| {
        matches!(
            p,
            peerparty_rt::launch_types::PadPortBinding::Auto
                | peerparty_rt::launch_types::PadPortBinding::AnyPad
        )
    });
    if any_pad_connected {
        if has_open_pad {
            *latched = true;
        }
        return false;
    }
    let active = *latched || has_any_pad_binding || (has_open_pad && has_any_physical_pad);
    if active {
        *latched = true;
    }
    active
}

/// Common routing context for a single player instance profile.
pub(super) struct RouteCtx<'a> {
    pub(super) profile: &'a InstanceInputs,
    pub(super) flat_seats: &'a [usize],
    pub(super) overlay_open: bool,
    pub(super) is_focus: bool,
    pub(super) multi_mouse: bool,
    pub(super) focus_cursor: Option<(i32, i32)>,
    pub(super) focus_pane: PaneProjection,
    pub(super) idle_pane: PaneProjection,
}

/// Borrow-split device slices passed into `route_profile_from`.
pub(super) struct RouteDevices<'a> {
    pub(super) all_pads: &'a [VirtualPad],
    pub(super) all_pad_wheels: &'a [Option<VirtualWheel>],
    pub(super) all_pad_claim_press: &'a [bool],
    pub(super) keyboards: &'a HashMap<u64, VirtualKeyboard>,
    pub(super) mice: &'a HashMap<u64, VirtualMouse>,
    pub(super) pinned_kbs: &'a [u64],
    pub(super) pinned_mice: &'a [u64],
}

/// Routes a composable `InstanceInputs` profile (independent keyboard, independent mouse,
/// and `0..=8` ordered controller ports mapped via `flat_seats`) into an `InputSnapshot`.
#[cfg(test)]
pub(super) fn route_profile(ctx: RouteCtx<'_>, d: &Devices) -> InputSnapshot {
    route_profile_excluding(ctx, d, &[], &[])
}

pub(super) fn route_profile_excluding(
    ctx: RouteCtx<'_>,
    d: &Devices,
    pinned_kbs: &[u64],
    pinned_mice: &[u64],
) -> InputSnapshot {
    route_profile_from(
        ctx,
        RouteDevices {
            all_pads: &d.pads,
            all_pad_wheels: &d.pad_wheels,
            all_pad_claim_press: &d.pad_claim_press,
            keyboards: &d.keyboards,
            mice: &d.mice,
            pinned_kbs,
            pinned_mice,
        },
    )
}

pub(super) fn apply_kbm_profile(
    s: &mut InputSnapshot,
    profile: &InstanceInputs,
    keyboards: &HashMap<u64, VirtualKeyboard>,
    mice: &HashMap<u64, VirtualMouse>,
    (pinned_kbs, pinned_mice): (&[u64], &[u64]),
    (is_focus, multi_mouse, focus_cursor, focus_pane): (
        bool,
        bool,
        Option<(i32, i32)>,
        PaneProjection,
    ),
) {
    // Keyboard (independent of mouse).
    match profile.keyboard {
        KbmDeviceBinding::None => s.keyboard = VirtualKeyboard::default(),
        KbmDeviceBinding::Shared => {
            s.keyboard = if is_focus {
                combined_keyboards_excluding(keyboards, pinned_kbs)
            } else {
                VirtualKeyboard::default()
            };
        }
        KbmDeviceBinding::Pinned(kb_key) => {
            let mut kb = keyboards.get(&kb_key).copied().unwrap_or_default();
            kb.active = true;
            kb.device_key = kb_key;
            s.keyboard = kb;
        }
    }

    // Mouse (completely independent of keyboard).
    match profile.mouse {
        KbmDeviceBinding::None => s.mouse = VirtualMouse::default(),
        KbmDeviceBinding::Shared => {
            if is_focus {
                let mut ms = combined_mice_excluding(mice, focus_cursor, pinned_mice);
                ms.virtual_cursor = multi_mouse;
                s.mouse = ms;
                if !multi_mouse {
                    s.pane = focus_pane;
                }
            } else {
                s.mouse = VirtualMouse::default();
            }
        }
        KbmDeviceBinding::Pinned(ms_key) => {
            let mut ms = mice.get(&ms_key).copied().unwrap_or_default();
            ms.active = true;
            ms.device_key = ms_key;
            ms.virtual_cursor = multi_mouse;
            s.mouse = ms;
            // Smart `live_os` retention: when <= 1 mouse is active in the session (even if
            // multiple keyboards are split!), preserve 0.0 ms OS hardware cursor projection!
            if !multi_mouse && is_focus {
                s.pane = focus_pane;
            }
        }
    }
}

pub(super) fn route_profile_from(ctx: RouteCtx<'_>, devs: RouteDevices<'_>) -> InputSnapshot {
    let RouteCtx {
        profile,
        flat_seats,
        overlay_open,
        is_focus,
        multi_mouse,
        focus_cursor,
        focus_pane,
        idle_pane,
    } = ctx;
    let RouteDevices {
        all_pads,
        all_pad_wheels,
        all_pad_claim_press,
        keyboards,
        mice,
        pinned_kbs,
        pinned_mice,
    } = devs;
    // Preserve `idle_pane` (carrying `compositor_hwnd`) even in `BlockAll` so newly
    // created/shown game windows stay tucked behind the fullscreen compositor while the
    // launching shell or overlay is open.
    let mut s = InputSnapshot {
        pane: idle_pane,
        ..Default::default()
    };
    if overlay_open || profile.mode == InstanceInputMode::WatchOnly {
        s.mode = InputMode::BlockAll;
        return s;
    }
    s.mode = InputMode::Virtual;

    // 1. Controllers (0..=8 ports mapped from `flat_seats` into `MultiPadsBlock`).
    let mut pads = [VirtualPad::default(); MAX_PADS_PER_INSTANCE];
    let mut pad_count = 0usize;
    let mut claim_mask = 0u32;
    let mut wheel = VirtualWheel::default();
    for (port, &flat) in flat_seats.iter().take(MAX_PADS_PER_INSTANCE).enumerate() {
        let p = all_pads.get(flat).copied().unwrap_or_default();
        if all_pad_claim_press.get(flat).copied().unwrap_or(false) {
            claim_mask |= 1u32 << port;
            if port == 0 {
                s.flags |= INPUT_FLAG_CLAIM_PRESS;
            }
        }
        if !wheel.connected
            && let Some(w) = all_pad_wheels.get(flat).and_then(|w| *w)
        {
            wheel = w;
        }
        if let Some(dst) = pads.get_mut(port) {
            *dst = p;
            pad_count = port + 1;
        }
    }
    if let Some(slice) = pads.get(..pad_count) {
        s = s.with_pads(slice);
    }
    s.pad_claim_mask = claim_mask;
    s.wheel = wheel;

    apply_kbm_profile(
        &mut s,
        profile,
        keyboards,
        mice,
        (pinned_kbs, pinned_mice),
        (is_focus, multi_mouse, focus_cursor, focus_pane),
    );

    s
}

/// What a copy with `assignment` sees now (`overlay_open`: the overlay has the input).
pub fn route(assignment: &InputAssignment, overlay_open: bool, d: &Devices) -> InputSnapshot {
    let mut s = InputSnapshot::default();
    if overlay_open {
        s.mode = InputMode::BlockAll;
        return s;
    }
    match *assignment {
        InputAssignment::All => s.mode = InputMode::PassThrough,
        InputAssignment::None => s.mode = InputMode::BlockAll,
        InputAssignment::Controller { index } => {
            s.mode = InputMode::Virtual;
            if let Ok(i) = usize::try_from(index) {
                s.pad = d.pads.get(i).copied().unwrap_or_default();
                if d.pad_claim_press.get(i).copied().unwrap_or(false) {
                    s.flags |= INPUT_FLAG_CLAIM_PRESS;
                }
                if let Some(w) = d.pad_wheels.get(i).and_then(|w| *w) {
                    s.wheel = w;
                }
            }
        }
        InputAssignment::KeyboardMouse { device_id } => {
            s.mode = InputMode::Virtual;
            s.keyboard = d
                .keyboards
                .get(&device_id)
                .map(|k| VirtualKeyboard { active: true, ..*k })
                .unwrap_or_default();
            s.mouse = d
                .mice
                .get(&d.mouse_of(device_id))
                .map(|m| VirtualMouse { active: true, ..*m })
                .unwrap_or_default();
        }
        InputAssignment::Wheel { device_id } => {
            s.mode = InputMode::Virtual;
            s.wheel = d
                .wheels
                .get(&device_id)
                .map(|w| VirtualWheel {
                    connected: true,
                    ..*w
                })
                .unwrap_or_default();
        }
    }
    s
}

/// XInput's `wButtons` for the logical layout's buttons (pad.rs), Home as the Guide bit
/// `XInputGetStateEx` reports.
pub fn xinput_buttons(logical: u32) -> u32 {
    const MAP: [(u32, u32); 15] = [
        (pad::UP, 0x0001),
        (pad::DOWN, 0x0002),
        (pad::LEFT, 0x0004),
        (pad::RIGHT, 0x0008),
        (pad::START, 0x0010),
        (pad::BACK, 0x0020),
        (pad::LSTICK, 0x0040),
        (pad::RSTICK, 0x0080),
        (pad::LB, 0x0100),
        (pad::RB, 0x0200),
        (pad::HOME, 0x0400),
        (pad::SOUTH, 0x1000),
        (pad::EAST, 0x2000),
        (pad::WEST, 0x4000),
        (pad::NORTH, 0x8000),
    ];
    MAP.iter()
        .filter(|(l, _)| logical & l != 0)
        .fold(0, |b, (_, x)| b | x)
}

/// A stick value, -1..1, as XInput's.
pub(super) fn thumb(v: f32) -> i16 {
    (v.clamp(-1.0, 1.0) * 32767.0).round() as i16
}

/// A trigger value, 0..1, as XInput's.
pub(super) fn trigger(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// A controller as read (`Pads::readings`) as a copy's virtual pad, with `packet` as
/// its packet number: an XInput pad's state as XInput gave it, byte for byte, with its
/// slot (the game's XInput calls go to that slot); another pad's translated
/// (`virtual_pad`), with its HID key (the game's reads of that device go through).
pub fn reading_pad(r: &pad::Reading, packet: u32) -> VirtualPad {
    let Some((slot, raw)) = r.xinput else {
        return VirtualPad {
            hid_key: r.hid_key,
            wgi_id: r.wgi_id,
            ..virtual_pad(&r.state, packet)
        };
    };
    let i16_at = |at: usize| {
        let bytes: [u8; 2] = raw
            .get(at..at + 2)
            .and_then(|s| s.try_into().ok())
            .unwrap_or([0; 2]);
        i16::from_le_bytes(bytes)
    };
    VirtualPad {
        connected: true,
        buttons: u32::from(u16::from_le_bytes([raw[0], raw[1]])),
        left_trigger: raw[2],
        right_trigger: raw[3],
        thumb_lx: i16_at(4),
        thumb_ly: i16_at(6),
        thumb_rx: i16_at(8),
        thumb_ry: i16_at(10),
        packet_number: packet,
        xinput_slot: u8::try_from(slot).ok(),
        non_xinput_slot: None,
        hid_key: r.hid_key,
        wgi_id: r.wgi_id,
    }
}

/// Assigns session-wide 0-based ordinals (`non_xinput_slot`) to connected pads without an
/// `xinput_slot`, so Steam Input can index its filtered non-XInput handle list reliably
/// across solo and split-screen modes even when XInput pads are also plugged in.
pub fn assign_non_xinput_slots(pads: &mut [VirtualPad]) {
    let mut next = 0u8;
    for p in pads {
        if p.connected && p.xinput_slot.is_none() {
            p.non_xinput_slot = Some(next);
            next = next.saturating_add(1);
        } else {
            p.non_xinput_slot = None;
        }
    }
}

/// A controller's state as a copy's virtual pad: its buttons, both sticks and both
/// triggers, with `packet` as its packet number.
pub fn virtual_pad(state: &pad::State, packet: u32) -> VirtualPad {
    VirtualPad {
        connected: true,
        buttons: xinput_buttons(state.buttons),
        left_trigger: trigger(state.lt),
        right_trigger: trigger(state.rt),
        thumb_lx: thumb(state.lx),
        thumb_ly: thumb(state.ly),
        thumb_rx: thumb(state.rx),
        thumb_ry: thumb(state.ry),
        packet_number: packet,
        xinput_slot: None,
        non_xinput_slot: None,
        hid_key: 0,
        wgi_id: 0,
    }
}

/// A racing wheel reading mapped to `VirtualWheel` (None for non-wheel devices).
pub fn reading_wheel(r: &pad::Reading) -> Option<VirtualWheel> {
    (r.kind == pad::DeviceKind::Wheel).then(|| VirtualWheel {
        connected: true,
        steer: (r.state.lx.clamp(-1.0, 1.0) * 32767.0).round() as i32,
        throttle: (r.state.rt.clamp(0.0, 1.0) * f32::from(u16::MAX)).round() as u16,
        brake: (r.state.lt.clamp(0.0, 1.0) * f32::from(u16::MAX)).round() as u16,
        clutch: 0,
        buttons: xinput_buttons(r.state.buttons),
    })
}

/// The keyboards and mice apart, from their raw input events (`RawInput` on Windows).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Kbm {
    /// Connected keyboards keyed by stable `kbm_device_key`.
    pub keyboards: HashMap<u64, VirtualKeyboard>,
    /// Connected mice keyed by stable `kbm_device_key`.
    pub mice: HashMap<u64, VirtualMouse>,
    /// The client size of the copy each mouse moves in, its cursor kept inside.
    pub(super) bounds: HashMap<u64, (u32, u32)>,
    /// Keys and mouse buttons gone down so far (a held key's repeats and the modifiers
    /// not counted, nor keys of a hotkey): a session sees from it which player plays
    /// with the keyboard.
    pub presses: u64,
    /// Non-modifier keyboard keys gone down so far (excluding mouse clicks and keys
    /// pressed with Ctrl+Alt or a Windows key held).
    pub key_presses: u64,
    /// Key and mouse button events of any kind so far (ups too): while this stays the
    /// same, only the mice moved or turned their wheels (`InputHub::publish_kbm`).
    pub others: u64,
}

/// Shift, Ctrl, Alt and the Windows keys, either side: held for a hotkey (Ctrl+Alt+1
/// focusing a pane), not playing.
pub(super) fn modifier(vk: u8) -> bool {
    matches!(vk, 0x10..=0x12 | 0xA0..=0xA5 | 0x5B | 0x5C)
}

/// One raw input event, by device. (Off Windows nothing reads keyboards and mice apart
/// yet: an evdev reader would make these.)
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RawEvent {
    /// Keyboard key transition.
    Key {
        /// Stable keyboard device key.
        device: u64,
        /// Virtual-key code.
        vk: u8,
        /// `true` for key press, `false` for release.
        down: bool,
    },
    /// Relative motion.
    Motion {
        /// Stable mouse device key.
        device: u64,
        /// Relative horizontal delta.
        dx: i32,
        /// Relative vertical delta.
        dy: i32,
    },
    /// `MOUSE_*` buttons gone down and up.
    Buttons {
        /// Stable mouse device key.
        device: u64,
        /// Bitmask of buttons pressed.
        down: u32,
        /// Bitmask of buttons released.
        up: u32,
    },
    /// Mouse scroll wheel delta.
    Wheel {
        /// Stable mouse device key.
        device: u64,
        /// Vertical scroll delta.
        delta: i32,
    },
}

impl Kbm {
    /// Clears all held keyboard keys and mouse buttons across every tracked device while
    /// preserving device entries and monotonic activity counters (called on `0 -> 1` and
    /// `1 -> 0` session lifecycle boundaries so a key or button released while idle cannot
    /// stay stuck down).
    pub fn release_all(&mut self) {
        for kb in self.keyboards.values_mut() {
            kb.keys = [0; peerparty_protocol::input_shm::KEY_WORDS];
        }
        for m in self.mice.values_mut() {
            m.buttons = 0;
        }
    }

    /// Applies one raw keyboard or mouse event to the tracked device state.
    pub fn apply(&mut self, e: RawEvent) {
        match e {
            RawEvent::Key { device, vk, down } => {
                self.others += 1;
                let k = self.keyboards.entry(device).or_default();
                // A session hotkey (Ctrl+Alt+1-4, Ctrl+Alt+E) isn't playing either.
                let chord =
                    (k.is_down(0x11) && k.is_down(0x12)) || k.is_down(0x5B) || k.is_down(0x5C);
                if down && !k.is_down(vk) && !modifier(vk) && !chord {
                    self.presses += 1;
                    self.key_presses += 1;
                }
                k.set(vk, down);
                // A left or right Shift, Ctrl or Alt is also the key either side reads
                // as (VK_SHIFT ...), down while either is.
                if let 0xA0..=0xA5 = vk {
                    let left = vk & !1;
                    k.set(
                        0x10 + (vk - 0xA0) / 2,
                        k.is_down(left) || k.is_down(left + 1),
                    );
                }
            }
            RawEvent::Motion { device, dx, dy } => {
                let bounds = self.bounds.get(&device).copied();
                let m = self.mice.entry(device).or_default();
                m.delta_x = m.delta_x.wrapping_add(dx);
                m.delta_y = m.delta_y.wrapping_add(dy);
                let (w, h) = bounds.unwrap_or((u32::MAX, u32::MAX));
                let max = |n: u32| i32::try_from(n.saturating_sub(1)).unwrap_or(i32::MAX);
                m.cursor_x = m.cursor_x.saturating_add(dx).clamp(0, max(w));
                m.cursor_y = m.cursor_y.saturating_add(dy).clamp(0, max(h));
            }
            RawEvent::Buttons { device, down, up } => {
                self.others += 1;
                let m = self.mice.entry(device).or_default();
                if down & !m.buttons != 0 {
                    self.presses += 1;
                }
                m.buttons = (m.buttons | down) & !up;
            }
            RawEvent::Wheel { device, delta } => {
                let m = self.mice.entry(device).or_default();
                m.wheel_delta = m.wheel_delta.wrapping_add(delta);
            }
        }
    }

    /// The mouse `device` moves in a copy `w` by `h` pixels: its cursor stays inside.
    pub fn set_bounds(&mut self, device: u64, w: u32, h: u32) {
        self.bounds.insert(device, (w, h));
        if let Some(m) = self.mice.get_mut(&device) {
            m.cursor_x = m
                .cursor_x
                .clamp(0, i32::try_from(w.saturating_sub(1)).unwrap_or(i32::MAX));
            m.cursor_y = m
                .cursor_y
                .clamp(0, i32::try_from(h.saturating_sub(1)).unwrap_or(i32::MAX));
        }
    }
}

#[cfg(test)]
mod split_kbm_tests {
    use super::*;

    #[test]
    fn combined_keyboards_and_mice_respect_exclusions_independently() {
        let mut kb1 = VirtualKeyboard::default();
        kb1.set(0x41, true);
        let mut kb2 = VirtualKeyboard::default();
        kb2.set(0x42, true);
        let mut keyboards = HashMap::new();
        keyboards.insert(1, kb1);
        keyboards.insert(2, kb2);

        let kb = combined_keyboards_excluding(&keyboards, &[1]);
        assert!(kb.active);
        assert!(!kb.is_down(0x41));
        assert!(kb.is_down(0x42));

        let mut mice = HashMap::new();
        mice.insert(
            10,
            VirtualMouse {
                buttons: 1,
                delta_x: 5,
                cursor_x: 10,
                cursor_y: 20,
                ..Default::default()
            },
        );
        mice.insert(
            20,
            VirtualMouse {
                buttons: 2,
                delta_x: 7,
                cursor_x: 30,
                cursor_y: 40,
                ..Default::default()
            },
        );

        let ms = combined_mice_excluding(&mice, Some((100, 200)), &[10]);
        assert!(ms.active);
        assert_eq!(ms.buttons, 2);
        assert_eq!(ms.delta_x, 7);
        assert_eq!((ms.cursor_x, ms.cursor_y), (100, 200));
    }

    #[test]
    fn apply_kbm_profile_handles_mixed_shared_and_pinned_bindings() {
        let mut kb_shared = VirtualKeyboard::default();
        kb_shared.set(0x57, true);
        let mut kb_pinned = VirtualKeyboard::default();
        kb_pinned.set(0x41, true);
        let mut keyboards = HashMap::new();
        keyboards.insert(1, kb_shared);
        keyboards.insert(2, kb_pinned);

        let mut mice = HashMap::new();
        mice.insert(
            10,
            VirtualMouse {
                buttons: 1,
                ..Default::default()
            },
        );
        mice.insert(
            20,
            VirtualMouse {
                buttons: 4,
                ..Default::default()
            },
        );

        let profile = InstanceInputs {
            keyboard: KbmDeviceBinding::Shared,
            mouse: KbmDeviceBinding::Pinned(20),
            ..Default::default()
        };
        let mut snap = InputSnapshot::default();
        apply_kbm_profile(
            &mut snap,
            &profile,
            &keyboards,
            &mice,
            (&[2], &[20]),
            (true, false, None, PaneProjection::default()),
        );
        assert!(snap.keyboard.is_down(0x57));
        assert!(!snap.keyboard.is_down(0x41));
        assert_eq!(snap.mouse.buttons, 4);
        assert_eq!(snap.mouse.device_key, 20);
    }
}
