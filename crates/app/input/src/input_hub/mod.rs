//! A session's input, read once for every copy in it: controllers (`pad`), keyboards and
//! mice (`RawInput` / evdev), and wheels. Each copy with an `InputBlock` gets what its
//! `InputAssignment` names (`publish`). While the overlay is open every block says `BlockAll`.

#[cfg(any(windows, unix))]
mod direct;
#[cfg(any(unix, test))]
pub mod linux_raw;
mod overlay;
mod publish;
mod raw;
pub(crate) mod routing;
mod session;
mod shm;
#[cfg(test)]
mod tests;

#[cfg(windows)]
pub(super) fn session_raw_active() -> bool {
    session::is_active()
}

pub use overlay::RemoteInputOverlay;
#[cfg(test)]
use overlay::apply_pad_held;
use routing::RouteCtx;
pub use routing::{
    Devices, DirectKbTarget, DirectMouseTarget, DirectRouting, Kbm, KbmDeviceInfo, KbmKind,
    RawEvent, assign_non_xinput_slots, compute_pad_standby, pad_standby_env_enabled, reading_pad,
    reading_wheel, route, virtual_pad, xinput_buttons,
};
pub use shm::InputBlock;
#[cfg(windows)]
pub use shm::InputMapping;

use std::collections::HashMap;

#[cfg(test)]
use peerparty_protocol::input_shm::{INPUT_FLAG_CLAIM_PRESS, INPUT_FLAG_PAD_HELD, InputMode};
use peerparty_protocol::input_shm::{
    INPUT_FLAG_PAD_STANDBY, InputSnapshot, PaneProjection, VirtualPad, VirtualWheel,
};
#[cfg(test)]
use peerparty_protocol::session::ANY_KEYBOARD;
use peerparty_protocol::session::InputAssignment;

use super::pad;
use peerparty_rt::launch_types::InstanceInputs;
#[cfg(test)]
use peerparty_rt::launch_types::{InstanceInputMode, KbmDeviceBinding};

use routing::route_profile_excluding;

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
    scratch_pending_publish: Vec<(usize, InputSnapshot, bool, bool)>,
    /// Optional remote input overlay merged atomically before publishing SHM snapshots.
    remote_overlay: Option<RemoteInputOverlay>,
}

impl Default for InputHub {
    fn default() -> Self {
        Self::new()
    }
}

type FocusTarget<'a> = (Option<usize>, Option<(i32, i32)>, PaneProjection, &'a [u64]);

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
            scratch_pending_publish: Vec::new(),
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
        if let Some(latched) = self.standby_latched.get_mut(slot)
            && compute_pad_standby(
                &prof,
                snapshot.any_pad_connected(),
                has_any_physical_pad,
                self.standby_enabled,
                latched,
            )
        {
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
            if let Some(dst) = next.get_mut(new)
                && let Some(prev) = self.last_pads.get(old)
            {
                *dst = *prev;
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
        let (keyboards, mice) = self.with_kbm(|k| (k.keyboards.clone(), k.mice.clone()));
        self.devices_with_kbm(keyboards, mice)
    }

    pub(super) fn devices_with_kbm(
        &mut self,
        keyboards: HashMap<u64, peerparty_protocol::input_shm::VirtualKeyboard>,
        mice: HashMap<u64, peerparty_protocol::input_shm::VirtualMouse>,
    ) -> Devices {
        self.pads.fill_readings(&mut self.scratch_readings, true);
        self.last_pads
            .resize(self.scratch_readings.len(), (pad::State::default(), 0));
        self.scratch_pads.clear();
        self.scratch_pad_wheels.clear();
        self.scratch_pad_claim_press.clear();
        let mut pad_names = Vec::with_capacity(self.scratch_readings.len());
        for (r, (last, packet)) in self.scratch_readings.iter().zip(self.last_pads.iter_mut()) {
            // A seat whose controller is away: its copy has no controller meanwhile.
            let Some(r) = r else {
                self.scratch_pads.push(VirtualPad::default());
                self.scratch_pad_wheels.push(None);
                pad_names.push(None);
                self.scratch_pad_claim_press.push(false);
                continue;
            };
            if r.state != *last {
                *last = r.state;
                *packet = packet.wrapping_add(1);
            }
            self.scratch_pads.push(reading_pad(r, *packet));
            self.scratch_pad_wheels.push(reading_wheel(r));
            pad_names.push(Some(r.name.clone()));
            self.scratch_pad_claim_press.push(r.claim_press);
        }
        assign_non_xinput_slots(&mut self.scratch_pads);
        Devices {
            pads: self.scratch_pads.clone(),
            pad_wheels: self.scratch_pad_wheels.clone(),
            pad_names,
            pad_claim_press: self.scratch_pad_claim_press.clone(),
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
        let _ = self.swap_direct_routing(routing);
    }

    /// Replaces the lock-free direct routing table and returns the previous
    /// `DirectRouting` buffer for map reuse when no background reader still holds it.
    pub fn swap_direct_routing(&mut self, routing: DirectRouting) -> Option<DirectRouting> {
        if !routing.keyboards.is_empty()
            || !routing.mice.is_empty()
            || routing.shared_mouse.is_some()
        {
            self.want_kbm();
        }
        #[cfg(windows)]
        {
            raw::set_routing(routing)
        }
        #[cfg(unix)]
        {
            linux_raw::set_routing(routing)
        }
        #[cfg(not(any(windows, unix)))]
        {
            let _ = routing;
            None
        }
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
