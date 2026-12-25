//! A session's input, read once for every copy in it: controllers (`pad`), keyboards and
//! mice (`RawInput` / evdev), and wheels. Each copy with an `InputBlock` gets what its
//! `InputAssignment` names (`publish`). While the overlay is open every block says `BlockAll`.

#[cfg(any(windows, unix))]
mod direct;
#[cfg(any(unix, test))]
pub mod linux_raw;
mod overlay;
mod raw;
mod routing;
mod session;
mod shm;
#[cfg(test)]
mod tests;

#[cfg(windows)]
pub(crate) fn raw_hotplug_active() -> bool {
    raw::is_hotplug_active()
}

#[cfg(windows)]
pub(super) fn session_raw_active() -> bool {
    session::is_active()
}

pub use overlay::RemoteInputOverlay;
use overlay::{apply_pad_held, merge_overlay_kbm, merge_overlay_pad, pane_hwnd_for};
pub use routing::{
    Devices, DirectKbTarget, DirectMouseTarget, DirectRouting, Kbm, KbmDeviceInfo, KbmKind,
    RawEvent, assign_non_xinput_slots, compute_pad_standby, pad_standby_env_enabled, reading_pad,
    reading_wheel, route, virtual_pad, xinput_buttons,
};
use routing::{RouteCtx, RouteDevices};
pub use shm::InputBlock;
#[cfg(windows)]
pub use shm::InputMapping;

use std::collections::HashMap;

#[cfg(test)]
use peerparty_protocol::input_shm::INPUT_FLAG_PAD_HELD;
use peerparty_protocol::input_shm::{
    INPUT_FLAG_CLAIM_PRESS, INPUT_FLAG_PAD_STANDBY, InputMode, InputSnapshot, PaneProjection,
    VirtualKeyboard, VirtualMouse, VirtualPad, VirtualWheel,
};
use peerparty_protocol::session::{ANY_KEYBOARD, InputAssignment};

use super::pad;
use peerparty_rt::launch_types::{InstanceInputMode, InstanceInputs, KbmDeviceBinding};

use routing::{combined_excluding, route_profile_excluding, route_profile_from};

/// Minimal per-instance surface needed by `InputHub` to publish virtual input state.
pub trait InputInstance {
    /// Returns `true` if this instance has exited or disconnected.
    fn is_gone(&self) -> bool;
    /// Returns `true` if this instance has a mapped virtual input block.
    fn has_input_block(&self) -> bool;
    /// Returns a mutable reference to this instance's virtual input block, if any.
    fn input_block_mut(&mut self) -> Option<&mut InputBlock>;
    /// Returns this instance's client screen dimensions in pixels, if known.
    fn screen_size(&self) -> Option<(u32, u32)>;
    /// Returns this instance's active input assignment.
    fn input_assignment(&self) -> InputAssignment;
    /// Sends a `HostMsg` notification to this instance's hook.
    fn send_host_msg(&mut self, msg: &peerparty_protocol::ipc::HostMsg);
}

/// Coordinates polling and publishing of controllers, keyboards, mice, and wheels
/// into every session instance's virtual input shared-memory block.
pub struct InputHub {
    pads: pad::Pads,
    /// The controllers as last published, and their packet numbers (which change when a
    /// controller's state does).
    last_pads: Vec<(pad::State, u32)>,
    wheels: HashMap<u64, VirtualWheel>,
    pairs: HashMap<u64, u64>,
    /// Whether this hub has ensured the process-wide Raw Input / evdev thread is running.
    #[cfg(any(windows, unix))]
    raw_started: bool,
    /// Whether this hub attached to `session::SESSION` (kept separate from `raw_started` so
    /// tests that stub `raw_started = true` never affect the global session refcount on drop).
    #[cfg(any(windows, unix))]
    session_raw_counted: bool,
    /// Off Windows/Unix the keyboards and mice come in through `apply_raw`.
    #[cfg(not(any(windows, unix)))]
    kbm: Kbm,
    /// The pane the last `publish_session` gave the combined keyboard and mouse.
    kbm_focus: Option<usize>,
    /// Per-instance standby latch so copies that started in Standby (or had a tentative
    /// pad migrate away) never unplug mid-game while their controller port remains open.
    standby_latched: Vec<bool>,
    /// Cached `PEERPARTY_PAD_STANDBY` setting (true unless explicitly disabled).
    standby_enabled: bool,
    /// Reusable scratch buffers avoiding per-tick heap allocations (60-1000 Hz hot paths).
    scratch_readings: Vec<Option<pad::Reading>>,
    scratch_pads: Vec<VirtualPad>,
    scratch_pad_wheels: Vec<Option<VirtualWheel>>,
    scratch_pad_claim_press: Vec<bool>,
    scratch_pinned_kbs: Vec<u64>,
    scratch_pinned_mice: Vec<u64>,
    scratch_pinned_bounds: Vec<u64>,
    scratch_unpinned_mice: Vec<u64>,
    /// Optional remote input overlay merged atomically before publishing SHM snapshots.
    remote_overlay: Option<RemoteInputOverlay>,
}

impl Default for InputHub {
    fn default() -> Self {
        Self::new()
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "public hot-path publish API keeping per-frame inputs explicit"
)]
impl InputHub {
    /// Fires a subtle UI haptic pulse on the active controller when supported.
    pub fn rumble(&mut self, haptic: pad::Haptic) {
        self.pads.rumble(haptic);
    }

    /// Immediately zeroes any active UI haptic pulse (e.g. when closing `ShellUi`).
    pub fn stop_rumble(&mut self) {
        self.pads.stop_rumble();
    }
    /// Creates a new `InputHub` with default polling and routing state.
    pub fn new() -> InputHub {
        InputHub {
            pads: pad::Pads::new(),
            last_pads: Vec::new(),
            wheels: HashMap::new(),
            pairs: HashMap::new(),
            #[cfg(any(windows, unix))]
            raw_started: false,
            #[cfg(any(windows, unix))]
            session_raw_counted: false,
            #[cfg(not(any(windows, unix)))]
            kbm: Kbm::default(),
            kbm_focus: None,
            standby_latched: Vec::new(),
            standby_enabled: pad_standby_env_enabled(),
            scratch_readings: Vec::new(),
            scratch_pads: Vec::new(),
            scratch_pad_wheels: Vec::new(),
            scratch_pad_claim_press: Vec::new(),
            scratch_pinned_kbs: Vec::new(),
            scratch_pinned_mice: Vec::new(),
            scratch_pinned_bounds: Vec::new(),
            scratch_unpinned_mice: Vec::new(),
            remote_overlay: None,
        }
    }

    /// Sets or clears the optional remote input overlay (e.g. Companion Screen) merged
    /// atomically into the target instance's `InputSnapshot` before SHM publish.
    pub fn set_remote_overlay(&mut self, overlay: Option<RemoteInputOverlay>) {
        self.remote_overlay = overlay;
    }

    /// Builds the initial `InputSnapshot` for split-screen slot `slot` (including
    /// pre-seated controllers or `INPUT_FLAG_PAD_STANDBY`) so its `InputBlock` can be
    /// published before the game process executes its first instruction.
    pub fn initial_snapshot_for_slot(
        &mut self,
        slot: usize,
        profiles: &[InstanceInputs],
        seat_map: &[Vec<usize>],
    ) -> InputSnapshot {
        let devices = self.devices();
        let has_any_physical_pad = self.pads.has_any_physical_pad();
        let prof = profiles.get(slot).cloned().unwrap_or_default();
        let flat_seats = seat_map.get(slot).map(Vec::as_slice).unwrap_or(&[]);
        let ctx = RouteCtx {
            profile: &prof,
            flat_seats,
            overlay_open: false,
            is_focus: false,
            multi_mouse: false,
            focus_cursor: None,
            focus_pane: PaneProjection::default(),
            idle_pane: PaneProjection::default(),
        };
        let mut snapshot = route_profile_excluding(ctx, &devices, &[], &[]);
        if self.standby_latched.len() <= slot {
            self.standby_latched.resize(slot + 1, false);
        }
        if compute_pad_standby(
            &prof,
            snapshot.any_pad_connected(),
            has_any_physical_pad,
            self.standby_enabled,
            &mut self.standby_latched[slot],
        ) {
            snapshot.flags |= INPUT_FLAG_PAD_STANDBY;
        }
        snapshot
    }

    /// The controllers, for the overlay (it reads them while open, and for its buttons).
    pub fn pads(&mut self) -> &mut pad::Pads {
        &mut self.pads
    }

    /// Whether controller input requires 60 Hz XInput polling (Windows) rather than purely
    /// event-driven HID/evdev wakeups (Linux/Unix).
    pub fn uses_xinput_polling(&self) -> bool {
        self.pads.uses_xinput_polling()
    }

    /// Zero-allocation fingerprint of connected controllers and seat assignments.
    pub fn pad_topology_sig(&self) -> u64 {
        self.pads.topology_sig()
    }

    /// Remaps cached `last_pads` entries when `seat_map` renumbers flat seats.
    pub fn remap_last_pads(&mut self, new_len: usize, old_to_new: &[(usize, usize)]) {
        let mut next = vec![(pad::State::default(), 0u32); new_len];
        for &(old, new) in old_to_new {
            if new < new_len
                && let Some(prev) = self.last_pads.get(old)
            {
                next[new] = *prev;
            }
        }
        self.last_pads = next;
    }

    /// Mouse `mouse` goes with keyboard `keyboard` (`InputAssignment::KeyboardMouse`),
    /// as the session's player picks them.
    pub fn pair_mouse(&mut self, keyboard: u64, mouse: u64) {
        self.pairs.insert(keyboard, mouse);
    }

    /// Whether Windows reported a device arrival/removal (`WM_DEVICECHANGE`) since the last
    /// check, used to wake XInput polling immediately when a wireless controller turns on.
    pub fn take_device_changed(&self) -> bool {
        #[cfg(windows)]
        {
            raw::DEVICE_CHANGED.swap(false, std::sync::atomic::Ordering::AcqRel)
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    /// Starts telling keyboards and mice apart (raw input on Windows, evdev monitor on
    /// Linux/SteamOS), for copies given one.
    fn want_kbm(&mut self) {
        #[cfg(windows)]
        if !self.raw_started {
            let _ = session::attach_hub(&mut self.session_raw_counted);
            // Reuse the single process-wide Raw Input thread so session start/exit
            // never clobbers or removes global `RegisterRawInputDevices` registration.
            raw::ensure_global_monitor();
            self.raw_started = true;
        }
        #[cfg(unix)]
        if !self.raw_started {
            let _ = session::attach_hub(&mut self.session_raw_counted);
            linux_raw::ensure_global_monitor();
            self.raw_started = true;
        }
    }

    fn with_kbm<T>(&mut self, f: impl FnOnce(&mut Kbm) -> T) -> T {
        #[cfg(any(windows, unix))]
        {
            let mut kbm = raw_kbm().lock();
            f(&mut kbm)
        }
        #[cfg(not(any(windows, unix)))]
        {
            f(&mut self.kbm)
        }
    }

    /// Keys and mouse buttons pressed so far (`Kbm::presses`).
    pub fn kbm_presses(&mut self) -> u64 {
        self.with_kbm(|k| k.presses)
    }

    /// Non-modifier keyboard keys pressed so far (`Kbm::key_presses`).
    pub fn kbm_key_presses(&mut self) -> u64 {
        self.with_kbm(|k| k.key_presses)
    }

    /// Key and button events so far (`Kbm::others`).
    pub fn kbm_others(&mut self) -> u64 {
        self.with_kbm(|k| k.others)
    }

    /// The devices now: the controllers as the last poll read them (a packet number
    /// moves on for each one whose state changed), the keyboards and mice, the wheels.
    pub fn devices(&mut self) -> Devices {
        let readings = self.pads.readings();
        self.last_pads
            .resize(readings.len(), (pad::State::default(), 0));
        let mut pads = Vec::with_capacity(readings.len());
        let mut pad_wheels = Vec::with_capacity(readings.len());
        let mut pad_names = Vec::with_capacity(readings.len());
        let mut pad_claim_press = Vec::with_capacity(readings.len());
        for (r, (last, packet)) in readings.iter().zip(self.last_pads.iter_mut()) {
            // A seat whose controller is away: its copy has no controller meanwhile.
            let Some(r) = r else {
                pads.push(VirtualPad::default());
                pad_wheels.push(None);
                pad_names.push(None);
                pad_claim_press.push(false);
                continue;
            };
            if r.state != *last {
                *last = r.state;
                *packet = packet.wrapping_add(1);
            }
            pads.push(reading_pad(r, *packet));
            pad_wheels.push(reading_wheel(r));
            pad_names.push(Some(r.name.clone()));
            pad_claim_press.push(r.claim_press);
        }
        assign_non_xinput_slots(&mut pads);
        let (keyboards, mice) = self.with_kbm(|k| (k.keyboards.clone(), k.mice.clone()));
        Devices {
            pads,
            pad_wheels,
            pad_names,
            pad_claim_press,
            keyboards,
            mice,
            wheels: self.wheels.clone(),
            pairs: self.pairs.clone(),
        }
    }

    /// Updates the lock-free direct routing table used by the dedicated high-priority
    /// Raw Input thread so pinned keyboards and mice write straight into SHM and post
    /// directly to their target game windows with zero host-tick wait.
    pub fn set_direct_routing(&mut self, routing: DirectRouting) {
        if !routing.keyboards.is_empty()
            || !routing.mice.is_empty()
            || routing.shared_mouse.is_some()
        {
            self.want_kbm();
        }
        #[cfg(windows)]
        raw::set_routing(routing);
        #[cfg(unix)]
        linux_raw::set_routing(routing);
        #[cfg(not(any(windows, unix)))]
        let _ = routing;
    }

    /// Consumes a pending per-keyboard overlay open request (e.g. `Shift+Tab` pressed on
    /// Keyboard #2 opens Keyboard #2's instance overlay while other copies keep playing).
    pub fn take_overlay_hotkey_instance(&self) -> Option<usize> {
        #[cfg(windows)]
        {
            raw::take_overlay_instance()
        }
        #[cfg(unix)]
        {
            linux_raw::take_overlay_instance()
        }
        #[cfg(not(any(windows, unix)))]
        {
            None
        }
    }

    /// Fast mouse/keyboard publish for composable `InstanceInputs` profiles (runs between
    /// full ticks when only mouse/keyboard moved).
    pub fn publish_kbm_profiles<I: InputInstance>(
        &mut self,
        instances: &mut [I],
        profiles: &[InstanceInputs],
        focus: Option<usize>,
        multi_mouse: bool,
        focus_cursor: Option<(i32, i32)>,
        focus_pane: PaneProjection,
        pane_hwnds: &[u64],
    ) {
        self.kbm_focus = focus;
        self.scratch_pinned_kbs.clear();
        self.scratch_pinned_mice.clear();
        for (i, p) in profiles.iter().enumerate() {
            if p.mode == InstanceInputMode::WatchOnly
                || !instances.get(i).is_some_and(|inst| !inst.is_gone())
            {
                continue;
            }
            if let KbmDeviceBinding::Pinned(k) = p.keyboard {
                self.scratch_pinned_kbs.push(k);
            }
            if let KbmDeviceBinding::Pinned(m) = p.mouse {
                self.scratch_pinned_mice.push(m);
            }
        }
        #[cfg(any(windows, unix))]
        let kbm_guard = raw_kbm().lock();
        #[cfg(any(windows, unix))]
        let k: &Kbm = &kbm_guard;
        #[cfg(not(any(windows, unix)))]
        let k: &Kbm = &self.kbm;
        let pinned_kbs = &self.scratch_pinned_kbs;
        let pinned_mice = &self.scratch_pinned_mice;
        for (idx, inst) in instances.iter_mut().enumerate() {
            let Some(block) = inst.input_block_mut() else {
                continue;
            };
            let Some(mut s) = block.last.filter(|s| s.mode == InputMode::Virtual) else {
                continue;
            };
            let Some(prof) = profiles.get(idx) else {
                continue;
            };
            if prof.mode == InstanceInputMode::WatchOnly {
                continue;
            }
            let is_focus = focus == Some(idx);
            let pane_hwnd = pane_hwnd_for(pane_hwnds, idx, focus_pane.compositor_hwnd);
            let idle_pane = PaneProjection {
                compositor_hwnd: pane_hwnd,
                ..Default::default()
            };
            let active_focus_pane = PaneProjection {
                compositor_hwnd: pane_hwnd,
                ..focus_pane
            };
            s.pane = idle_pane;
            let shared_kbm = if is_focus
                && (prof.keyboard == KbmDeviceBinding::Shared
                    || prof.mouse == KbmDeviceBinding::Shared)
            {
                Some(combined_excluding(
                    &k.keyboards,
                    &k.mice,
                    focus_cursor,
                    pinned_kbs,
                    pinned_mice,
                ))
            } else {
                None
            };
            match prof.keyboard {
                KbmDeviceBinding::None => s.keyboard = VirtualKeyboard::default(),
                KbmDeviceBinding::Shared => {
                    s.keyboard = shared_kbm.map_or_else(VirtualKeyboard::default, |(kb, _)| kb);
                }
                KbmDeviceBinding::Pinned(kb_key) => {
                    let mut kb = k.keyboards.get(&kb_key).copied().unwrap_or_default();
                    kb.active = true;
                    kb.device_key = kb_key;
                    s.keyboard = kb;
                }
            }
            match prof.mouse {
                KbmDeviceBinding::None => s.mouse = VirtualMouse::default(),
                KbmDeviceBinding::Shared => {
                    if let Some((_, mut ms)) = shared_kbm {
                        ms.virtual_cursor = multi_mouse;
                        s.mouse = ms;
                        if !multi_mouse {
                            s.pane = active_focus_pane;
                        }
                    } else {
                        s.mouse = VirtualMouse::default();
                    }
                }
                KbmDeviceBinding::Pinned(ms_key) => {
                    let mut ms = k.mice.get(&ms_key).copied().unwrap_or_default();
                    ms.active = true;
                    ms.device_key = ms_key;
                    ms.virtual_cursor = multi_mouse;
                    s.mouse = ms;
                    if !multi_mouse && is_focus {
                        s.pane = active_focus_pane;
                    }
                }
            }
            let (mut rm, mut rk) = (false, false);
            if let Some(ov) = self.remote_overlay
                && ov.instance == idx
            {
                rm = ov.mouse.active;
                rk = ov.keyboard.active;
                merge_overlay_kbm(&mut s, &ov);
            }
            block.set_remote_kbm(rm, rk);
            block.publish(&s);
        }
    }

    /// Fast controller-only publish for composable `InstanceInputs` profiles (runs between
    /// full ticks when an event-driven HID/evdev reader wakes the session host).
    /// Updates only `MultiPadsBlock` (and `VirtualWheel`) for copies already in
    /// `InputMode::Virtual` that are not blocked by an open overlay or `pads_held`.
    pub fn publish_pads_profiles<I: InputInstance>(
        &mut self,
        instances: &mut [I],
        profiles: &[InstanceInputs],
        seat_map: &[Vec<usize>],
        open: &[bool],
        pads_held: &[bool],
    ) {
        if !instances.iter().any(|i| i.has_input_block()) {
            return;
        }
        self.refresh_pad_scratch();
        for (idx, inst) in instances.iter_mut().enumerate() {
            if inst.is_gone()
                || open.get(idx).copied().unwrap_or(false)
                || pads_held.get(idx).copied().unwrap_or(false)
            {
                continue;
            }
            let Some(prof) = profiles.get(idx) else {
                continue;
            };
            if prof.mode == InstanceInputMode::WatchOnly {
                continue;
            }
            let Some(block) = inst.input_block_mut() else {
                continue;
            };
            let Some(mut s) = block.last.filter(|s| s.mode == InputMode::Virtual) else {
                continue;
            };
            let flat_seats = seat_map.get(idx).map(Vec::as_slice).unwrap_or(&[]);
            let mut pads =
                [VirtualPad::default(); peerparty_protocol::input_shm::MAX_PADS_PER_INSTANCE];
            let mut pad_count = 0usize;
            let mut claim_mask = 0u32;
            let mut wheel = VirtualWheel::default();
            for (port, &flat) in flat_seats
                .iter()
                .take(peerparty_protocol::input_shm::MAX_PADS_PER_INSTANCE)
                .enumerate()
            {
                let p = self.scratch_pads.get(flat).copied().unwrap_or_default();
                if self
                    .scratch_pad_claim_press
                    .get(flat)
                    .copied()
                    .unwrap_or(false)
                {
                    claim_mask |= 1u32 << port;
                }
                if !wheel.connected
                    && let Some(w) = self.scratch_pad_wheels.get(flat).and_then(|w| *w)
                {
                    wheel = w;
                }
                pads[port] = p;
                pad_count = port + 1;
            }
            if claim_mask & 1 != 0 {
                s.flags |= INPUT_FLAG_CLAIM_PRESS;
            } else {
                s.flags &= !INPUT_FLAG_CLAIM_PRESS;
            }
            s = s.with_pads(&pads[..pad_count]);
            s.pad_claim_mask = claim_mask;
            s.wheel = wheel;
            if let Some(ov) = self.remote_overlay
                && ov.instance == idx
            {
                merge_overlay_pad(&mut s, &ov);
            }
            block.publish(&s);
        }
    }

    /// Refreshes `scratch_pads`, `scratch_pad_wheels`, and `scratch_pad_claim_press`
    /// from the latest controller poll without allocating `Vec`s, `String`s, or cloning `HashMap`s.
    fn refresh_pad_scratch(&mut self) {
        self.pads.fill_readings(&mut self.scratch_readings, false);
        self.last_pads
            .resize(self.scratch_readings.len(), (pad::State::default(), 0));
        self.scratch_pads.clear();
        self.scratch_pad_wheels.clear();
        self.scratch_pad_claim_press.clear();
        for (r, (last, packet)) in self.scratch_readings.iter().zip(self.last_pads.iter_mut()) {
            let Some(r) = r else {
                self.scratch_pads.push(VirtualPad::default());
                self.scratch_pad_wheels.push(None);
                self.scratch_pad_claim_press.push(false);
                continue;
            };
            if r.state != *last {
                *last = r.state;
                *packet = packet.wrapping_add(1);
            }
            self.scratch_pads.push(reading_pad(r, *packet));
            self.scratch_pad_wheels.push(reading_wheel(r));
            self.scratch_pad_claim_press.push(r.claim_press);
        }
        assign_non_xinput_slots(&mut self.scratch_pads);
    }

    /// Full session publish using composable `InstanceInputs` profiles and per-instance
    /// `seat_map` (`0..=8` flat controller seats per instance).
    pub fn publish_session_profiles<I: InputInstance>(
        &mut self,
        instances: &mut [I],
        profiles: &[InstanceInputs],
        seat_map: &[Vec<usize>],
        open: &[bool],
        pads_held: &[bool],
        focus: Option<usize>,
        multi_mouse: bool,
        focus_cursor: Option<(i32, i32)>,
        focus_pane: PaneProjection,
        pane_hwnds: &[u64],
    ) {
        if !instances.iter().any(|i| i.has_input_block()) {
            return;
        }
        let any_kbm = focus.is_some() || profiles.iter().any(InstanceInputs::has_pinned_kbm);
        if any_kbm {
            self.want_kbm();
        }
        self.scratch_pinned_bounds.clear();
        for (idx, inst) in instances.iter().enumerate() {
            if !inst.has_input_block() {
                continue;
            }
            if let Some(prof) = profiles.get(idx)
                && let KbmDeviceBinding::Pinned(ms_key) = prof.mouse
                && let Some((w, h)) = inst.screen_size()
            {
                self.scratch_pinned_bounds.push(ms_key);
                self.with_kbm(|k| k.set_bounds(ms_key, w, h));
            }
        }
        if multi_mouse
            && let Some(f) = focus
            && profiles
                .get(f)
                .is_some_and(|p| p.mouse == KbmDeviceBinding::Shared)
            && let Some((w, h)) = instances.get(f).and_then(|inst| inst.screen_size())
        {
            self.scratch_unpinned_mice.clear();
            let pinned_bounds = &self.scratch_pinned_bounds;
            let unpinned = &mut self.scratch_unpinned_mice;
            #[cfg(any(windows, unix))]
            {
                let mut k = raw_kbm().lock();
                unpinned.extend(
                    k.mice
                        .keys()
                        .copied()
                        .filter(|id| !pinned_bounds.contains(id)),
                );
                for &id in unpinned.iter() {
                    k.set_bounds(id, w, h);
                }
            }
            #[cfg(not(any(windows, unix)))]
            {
                unpinned.extend(
                    self.kbm
                        .mice
                        .keys()
                        .copied()
                        .filter(|id| !pinned_bounds.contains(id)),
                );
                for &id in unpinned.iter() {
                    self.kbm.set_bounds(id, w, h);
                }
            }
        }
        self.refresh_pad_scratch();
        let has_any_physical_pad = self.pads.has_any_physical_pad();
        if self.standby_latched.len() < instances.len() {
            self.standby_latched.resize(instances.len(), false);
        }
        let is_open = |i: usize| open.get(i).copied().unwrap_or(false);
        let is_held = |i: usize| pads_held.get(i).copied().unwrap_or(false);
        self.kbm_focus = focus.filter(|&f| !is_open(f));
        self.scratch_pinned_kbs.clear();
        self.scratch_pinned_mice.clear();
        for (i, p) in profiles.iter().enumerate() {
            if p.mode == InstanceInputMode::WatchOnly
                || !instances.get(i).is_some_and(|inst| !inst.is_gone())
            {
                continue;
            }
            if let KbmDeviceBinding::Pinned(k) = p.keyboard {
                self.scratch_pinned_kbs.push(k);
            }
            if let KbmDeviceBinding::Pinned(m) = p.mouse {
                self.scratch_pinned_mice.push(m);
            }
        }
        let mut pad_notes_needed: Vec<(usize, InputSnapshot)> = Vec::new();
        {
            #[cfg(any(windows, unix))]
            let kbm_guard = raw_kbm().lock();
            #[cfg(any(windows, unix))]
            let kbm: &Kbm = &kbm_guard;
            #[cfg(not(any(windows, unix)))]
            let kbm: &Kbm = &self.kbm;
            let default_prof = InstanceInputs::default();
            for (idx, inst) in instances.iter_mut().enumerate() {
                let prof = profiles.get(idx).unwrap_or(&default_prof);
                let flat_seats = seat_map.get(idx).map(Vec::as_slice).unwrap_or(&[]);
                let pane_hwnd = pane_hwnd_for(pane_hwnds, idx, focus_pane.compositor_hwnd);
                let idle_pane = PaneProjection {
                    compositor_hwnd: pane_hwnd,
                    ..Default::default()
                };
                let active_focus_pane = PaneProjection {
                    compositor_hwnd: pane_hwnd,
                    ..focus_pane
                };
                let ctx = RouteCtx {
                    profile: prof,
                    flat_seats,
                    overlay_open: is_open(idx),
                    is_focus: self.kbm_focus == Some(idx),
                    multi_mouse,
                    focus_cursor,
                    focus_pane: active_focus_pane,
                    idle_pane,
                };
                let devs = RouteDevices {
                    all_pads: &self.scratch_pads,
                    all_pad_wheels: &self.scratch_pad_wheels,
                    all_pad_claim_press: &self.scratch_pad_claim_press,
                    keyboards: &kbm.keyboards,
                    mice: &kbm.mice,
                    pinned_kbs: &self.scratch_pinned_kbs,
                    pinned_mice: &self.scratch_pinned_mice,
                };
                let mut snapshot = route_profile_from(ctx, devs);
                let any_seated_connected = flat_seats
                    .iter()
                    .take(peerparty_protocol::input_shm::MAX_PADS_PER_INSTANCE)
                    .any(|&flat| self.scratch_pads.get(flat).is_some_and(|p| p.connected));
                let standby_active = compute_pad_standby(
                    prof,
                    if snapshot.mode == InputMode::Virtual {
                        snapshot.any_pad_connected()
                    } else {
                        any_seated_connected
                    },
                    has_any_physical_pad,
                    self.standby_enabled,
                    &mut self.standby_latched[idx],
                );
                if (snapshot.mode == InputMode::Virtual && standby_active)
                    || (snapshot.mode == InputMode::BlockAll
                        && prof.mode != InstanceInputMode::WatchOnly
                        && (standby_active
                            || (any_seated_connected
                                && self.standby_enabled
                                && !prof.pads.is_empty())))
                {
                    snapshot.flags |= INPUT_FLAG_PAD_STANDBY;
                }
                let (mut rm, mut rk) = (false, false);
                if let Some(ov) = self.remote_overlay
                    && ov.instance == idx
                    && snapshot.mode == InputMode::Virtual
                {
                    rm = ov.mouse.active;
                    rk = ov.keyboard.active;
                    merge_overlay_pad(&mut snapshot, &ov);
                    merge_overlay_kbm(&mut snapshot, &ov);
                }
                if is_held(idx) {
                    apply_pad_held(&mut snapshot);
                }
                if let Some(block) = inst.input_block_mut() {
                    block.set_remote_kbm(rm, rk);
                    block.publish(&snapshot);
                    if block.note_pad(&snapshot) {
                        pad_notes_needed.push((idx, snapshot));
                    }
                }
            }
        }
        if !pad_notes_needed.is_empty() {
            let named = self.pads.readings();
            for (idx, snapshot) in pad_notes_needed {
                let flat_seats = seat_map.get(idx).map(Vec::as_slice).unwrap_or(&[]);
                let names: Vec<String> = flat_seats
                    .iter()
                    .enumerate()
                    .filter_map(|(port, &flat)| {
                        let p = snapshot.pad_at(port).filter(|p| p.connected)?;
                        let name = named
                            .get(flat)
                            .and_then(|r| r.as_ref())
                            .map_or("pad", |r| r.name.as_str());
                        Some(format!(
                            "port {port}={name} (xinput={:?}, hid={:#x}, wgi={:#x})",
                            p.xinput_slot, p.hid_key, p.wgi_id
                        ))
                    })
                    .collect();
                let text = if names.is_empty() && snapshot.is_pad_standby() {
                    "input: this copy's controller moved away; staying in cloaked standby at rest"
                        .into()
                } else if names.is_empty() {
                    "input: this copy's controller(s) went away".into()
                } else {
                    format!("input: this copy's controller(s): {}", names.join(", "))
                };
                instances[idx].send_host_msg(&peerparty_protocol::ipc::HostMsg::Note { text });
                instances[idx].send_host_msg(&peerparty_protocol::ipc::HostMsg::DevicesChanged);
            }
        }
    }

    /// Writes each copy's block from its assignment (`route`). A copy given a keyboard
    /// and mouse starts the raw input reader; its mouse's cursor is kept inside the
    /// copy's screen.
    pub fn publish<I: InputInstance>(&mut self, instances: &mut [I], overlay_open: bool) {
        let open = vec![overlay_open; instances.len()];
        let held = vec![false; instances.len()];
        self.publish_session(
            instances,
            &open,
            &held,
            None,
            None,
            PaneProjection::default(),
            &[],
        );
    }

    /// Writes each copy's block from its assignment (`route`; `open[i]`: copy `i`'s
    /// overlay is open, and has its input; `pads_held[i]`: buttons from an overlay close
    /// or seat swap are still held), and in a split-screen session (`focus: Some(i)`) also
    /// routes combined keyboard and mouse state to the focused pane (a controller player's,
    /// or the keyboard player's: `ANY_KEYBOARD`) while keeping unfocused panes isolated.
    pub fn publish_session<I: InputInstance>(
        &mut self,
        instances: &mut [I],
        open: &[bool],
        pads_held: &[bool],
        focus: Option<usize>,
        focus_cursor: Option<(i32, i32)>,
        focus_pane: PaneProjection,
        pane_hwnds: &[u64],
    ) {
        if !instances.iter().any(|i| i.has_input_block()) {
            return;
        }
        if focus.is_some() {
            self.want_kbm();
        }
        for inst in instances.iter().filter(|i| i.has_input_block()) {
            if let InputAssignment::KeyboardMouse { device_id } = inst.input_assignment()
                && device_id != ANY_KEYBOARD
            {
                self.want_kbm();
                let mouse = self.pairs.get(&device_id).copied().unwrap_or(device_id);
                if let Some((w, h)) = inst.screen_size() {
                    self.with_kbm(|k| k.set_bounds(mouse, w, h));
                }
            }
        }
        let devices = self.devices();
        let is_open = |i: usize| open.get(i).copied().unwrap_or(false);
        let is_held = |i: usize| pads_held.get(i).copied().unwrap_or(false);
        self.kbm_focus = focus.filter(|&f| !is_open(f));
        let focused_kbm = self.kbm_focus.map(|_| devices.combined_kbm(focus_cursor));
        for (idx, inst) in instances.iter_mut().enumerate() {
            let mut snapshot = route(&inst.input_assignment(), is_open(idx), &devices);
            if is_held(idx) {
                apply_pad_held(&mut snapshot);
            }
            let pane_hwnd = pane_hwnd_for(pane_hwnds, idx, focus_pane.compositor_hwnd);
            let idle_pane = PaneProjection {
                compositor_hwnd: pane_hwnd,
                ..Default::default()
            };
            snapshot.pane = idle_pane;
            if let Some((kb, ms)) = focused_kbm
                && focus == Some(idx)
                && matches!(
                    inst.input_assignment(),
                    InputAssignment::Controller { .. }
                        | InputAssignment::KeyboardMouse {
                            device_id: ANY_KEYBOARD
                        }
                )
            {
                snapshot.keyboard = kb;
                snapshot.mouse = ms;
                snapshot.pane = PaneProjection {
                    compositor_hwnd: pane_hwnd,
                    ..focus_pane
                };
            }
            if let Some(block) = inst.input_block_mut() {
                block.publish(&snapshot);
                if block.note_pad(&snapshot) {
                    let (seat_idx, seat_name) = match inst.input_assignment() {
                        InputAssignment::Controller { index } => (
                            Some(index),
                            usize::try_from(index)
                                .ok()
                                .and_then(|i| devices.pad_names.get(i))
                                .and_then(|n| n.as_deref()),
                        ),
                        _ => (None, None),
                    };
                    let text = match (snapshot.pad.connected, seat_idx, seat_name) {
                        (true, Some(seat), Some(name)) => format!(
                            "input: this copy's controller (seat {seat}) is {name} (xinput_slot={:?}, hid_key={:#x})",
                            snapshot.pad.xinput_slot, snapshot.pad.hid_key
                        ),
                        (true, _, _) => format!(
                            "input: this copy's controller connected (xinput_slot={:?}, hid_key={:#x})",
                            snapshot.pad.xinput_slot, snapshot.pad.hid_key
                        ),
                        (false, Some(seat), _) => {
                            format!("input: this copy's controller (seat {seat}) went away")
                        }
                        (false, None, _) => "input: this copy's controller went away".into(),
                    };
                    inst.send_host_msg(&peerparty_protocol::ipc::HostMsg::Note { text });
                    inst.send_host_msg(&peerparty_protocol::ipc::HostMsg::DevicesChanged);
                }
            }
        }
    }
}

#[cfg(any(windows, unix))]
impl Drop for InputHub {
    fn drop(&mut self) {
        let _ = session::detach_hub(&mut self.session_raw_counted);
    }
}

/// Enumerates all connected physical keyboards and mice with friendly product names and
/// live Touch-to-Identify activity readouts (non-blocking; refreshes off the calling thread).
pub fn list_kbm_devices() -> Vec<KbmDeviceInfo> {
    #[cfg(windows)]
    {
        raw::list_devices()
    }
    #[cfg(unix)]
    {
        crate::linux_pads::list_kbm_devices()
    }
    #[cfg(not(any(windows, unix)))]
    {
        Vec::new()
    }
}

/// Like `list_kbm_devices`, invoking `wake` if an asynchronous background refresh updates
/// the cached list (e.g. `ctx.request_repaint()` for the launcher UI).
pub fn list_kbm_devices_with_wake(wake: impl FnOnce() + Send + 'static) -> Vec<KbmDeviceInfo> {
    #[cfg(windows)]
    {
        raw::list_devices_with_wake(Some(Box::new(wake)))
    }
    #[cfg(unix)]
    {
        crate::linux_pads::list_kbm_devices_with_wake(Some(Box::new(wake)))
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = wake;
        Vec::new()
    }
}

/// Starts the background Raw Input / evdev listener for Touch-to-Identify in the launcher UI
/// (idempotent; shares the same dedicated thread).
#[cfg(windows)]
pub fn ensure_kbm_monitor() {
    raw::ensure_global_monitor();
}

/// Starts the background evdev KB/M listener on Unix (idempotent).
#[cfg(unix)]
pub fn ensure_kbm_monitor() {
    linux_raw::ensure_global_monitor();
}

/// No-op KB/M monitor stub on platforms without Raw Input or evdev support.
#[cfg(not(any(windows, unix)))]
pub fn ensure_kbm_monitor() {}

/// The keyboards and mice raw input / evdev has seen, written by the dedicated input thread.
#[cfg(any(windows, unix))]
pub(super) fn raw_kbm() -> &'static peerparty_base::sync::Mutex<Kbm> {
    static KBM: std::sync::OnceLock<peerparty_base::sync::Mutex<Kbm>> = std::sync::OnceLock::new();
    KBM.get_or_init(Default::default)
}
