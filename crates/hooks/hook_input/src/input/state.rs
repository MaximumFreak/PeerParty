//! Typed, lock-free global state structs for `hook_input`.
//!
//! Hot-path Win32 hook detours read and update these atomics directly without taking locks
//! so re-entrant calls and high-frequency polling loops never deadlock or regress latency.

use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU8, AtomicU32, AtomicU64, Ordering};

use crate::sys::detour::DetourSlot;

use super::{
    GetAsyncKeyStateFn, GetAudioDeviceIds, GetBattery, GetCapabilities, GetCapabilitiesEx,
    GetCursorPosFn, GetDSoundGuids, GetKeyStateFn, GetKeyboardStateFn, GetKeystroke,
    GetRawInputBuffer, GetRawInputData, GetRawInputDeviceInfo, GetRawInputDeviceList, GetState,
    SendInputFn, SetState, Slots, XInputEnableFn,
};

/// Each way of reading controllers a split-screen copy's game used, logged once (`first_use`)
/// so diagnostics identify which API carried stray input.
pub(super) struct InputApiUsage {
    pub(super) xinput: AtomicBool,
    pub(super) raw_hid: AtomicBool,
    pub(super) raw_buffer: AtomicBool,
    pub(super) dinput: AtomicBool,
    pub(super) wgi: AtomicBool,
    pub(super) wgi_raw: AtomicBool,
    pub(super) gameinput: AtomicBool,
    pub(super) winmm: AtomicBool,
    pub(super) wgi_other: AtomicBool,
    pub(super) steam_input: AtomicBool,
}

impl InputApiUsage {
    pub(super) const fn new() -> Self {
        Self {
            xinput: AtomicBool::new(false),
            raw_hid: AtomicBool::new(false),
            raw_buffer: AtomicBool::new(false),
            dinput: AtomicBool::new(false),
            wgi: AtomicBool::new(false),
            wgi_raw: AtomicBool::new(false),
            gameinput: AtomicBool::new(false),
            winmm: AtomicBool::new(false),
            wgi_other: AtomicBool::new(false),
            steam_input: AtomicBool::new(false),
        }
    }

    #[cfg(test)]
    pub(super) fn reset_for_test(&self) {
        self.xinput.store(false, Ordering::Relaxed);
        self.raw_hid.store(false, Ordering::Relaxed);
        self.raw_buffer.store(false, Ordering::Relaxed);
        self.dinput.store(false, Ordering::Relaxed);
        self.wgi.store(false, Ordering::Relaxed);
        self.wgi_raw.store(false, Ordering::Relaxed);
        self.gameinput.store(false, Ordering::Relaxed);
        self.winmm.store(false, Ordering::Relaxed);
        self.wgi_other.store(false, Ordering::Relaxed);
        self.steam_input.store(false, Ordering::Relaxed);
    }
}

/// Installed XInput export detours across all loaded `xinput*.dll` variants.
pub(super) struct XInputDetours {
    pub(super) states: Slots<GetState, 12>,
    /// Whether each `states` hook slot is `XInputGetStateEx` (ordinal 100, keeps Guide bit `0x0400`).
    pub(super) states_is_ex: [AtomicBool; 12],
    pub(super) keystrokes: Slots<GetKeystroke, 6>,
    pub(super) set_states: Slots<SetState, 6>,
    pub(super) capabilities: Slots<GetCapabilities, 6>,
    pub(super) capabilities_ex: Slots<GetCapabilitiesEx, 6>,
    pub(super) enables: Slots<XInputEnableFn, 6>,
    pub(super) batteries: Slots<GetBattery, 6>,
    pub(super) audio_ids: Slots<GetAudioDeviceIds, 6>,
    pub(super) dsound_guids: Slots<GetDSoundGuids, 6>,
}

impl XInputDetours {
    pub(super) const fn new() -> Self {
        Self {
            states: Slots::new(),
            states_is_ex: [const { AtomicBool::new(false) }; 12],
            keystrokes: Slots::new(),
            set_states: Slots::new(),
            capabilities: Slots::new(),
            capabilities_ex: Slots::new(),
            enables: Slots::new(),
            batteries: Slots::new(),
            audio_ids: Slots::new(),
            dsound_guids: Slots::new(),
        }
    }
}

/// Installed Raw Input (`user32.dll`) detours.
pub(super) struct RawInputDetours {
    pub(super) info_w: DetourSlot<GetRawInputDeviceInfo>,
    pub(super) info_a: DetourSlot<GetRawInputDeviceInfo>,
    pub(super) data: DetourSlot<GetRawInputData>,
    pub(super) buffer: DetourSlot<GetRawInputBuffer>,
    pub(super) list: DetourSlot<GetRawInputDeviceList>,
}

impl RawInputDetours {
    pub(super) const fn new() -> Self {
        Self {
            info_w: DetourSlot::new(),
            info_a: DetourSlot::new(),
            data: DetourSlot::new(),
            buffer: DetourSlot::new(),
            list: DetourSlot::new(),
        }
    }
}

/// Installed Win32 keyboard/mouse state and cursor position detours.
pub(super) struct KbmDetours {
    pub(super) async_key: DetourSlot<GetAsyncKeyStateFn>,
    pub(super) key_state: DetourSlot<GetKeyStateFn>,
    pub(super) keyboard_state: DetourSlot<GetKeyboardStateFn>,
    pub(super) cursor_pos: DetourSlot<GetCursorPosFn>,
    pub(super) send_input: DetourSlot<SendInputFn>,
}

impl KbmDetours {
    pub(super) const fn new() -> Self {
        Self {
            async_key: DetourSlot::new(),
            key_state: DetourSlot::new(),
            keyboard_state: DetourSlot::new(),
            cursor_pos: DetourSlot::new(),
            send_input: DetourSlot::new(),
        }
    }
}

/// Consolidated detour registry for XInput, Raw Input, and Win32 KBM hooks.
pub(super) struct InputDetours {
    pub(super) xinput: XInputDetours,
    pub(super) raw: RawInputDetours,
    pub(super) kbm: KbmDetours,
}

impl InputDetours {
    pub(super) const fn new() -> Self {
        Self {
            xinput: XInputDetours::new(),
            raw: RawInputDetours::new(),
            kbm: KbmDetours::new(),
        }
    }
}

/// Claimed `Shift+<vk>` overlay hotkeys (`HostMsg::Hotkeys`) and per-path suppression latches.
pub(super) struct OverlayHotkeyState {
    pub(super) claimed: [AtomicBool; 256],
    pub(super) any_claimed: AtomicBool,
    pub(super) suppressed_raw: [AtomicBool; 256],
    pub(super) suppressed_msg: [AtomicBool; 256],
}

impl OverlayHotkeyState {
    pub(super) const fn new() -> Self {
        Self {
            claimed: [const { AtomicBool::new(false) }; 256],
            any_claimed: AtomicBool::new(false),
            suppressed_raw: [const { AtomicBool::new(false) }; 256],
            suppressed_msg: [const { AtomicBool::new(false) }; 256],
        }
    }

    pub(super) fn set(&self, vks: &[u32]) {
        let mut any = false;
        for (i, ((claimed, sup_raw), sup_msg)) in self
            .claimed
            .iter()
            .zip(&self.suppressed_raw)
            .zip(&self.suppressed_msg)
            .enumerate()
        {
            let on = vks.contains(&(i as u32));
            claimed.store(on, Ordering::Relaxed);
            if !on {
                sup_raw.store(false, Ordering::Relaxed);
                sup_msg.store(false, Ordering::Relaxed);
            }
            any |= on;
        }
        self.any_claimed.store(any, Ordering::Release);
    }

    #[inline]
    pub(super) fn has_any(&self) -> bool {
        self.any_claimed.load(Ordering::Acquire)
    }

    #[inline]
    pub(super) fn is_claimed(&self, vk: u32) -> bool {
        self.has_any()
            && usize::try_from(vk)
                .ok()
                .and_then(|i| self.claimed.get(i))
                .is_some_and(|b| b.load(Ordering::Relaxed))
    }

    pub(super) fn suppress_raw(
        &self,
        vk: u16,
        is_break: bool,
        shift_down: impl FnOnce() -> bool,
    ) -> bool {
        if !self.is_claimed(u32::from(vk)) {
            return false;
        }
        let Some(sup) = self.suppressed_raw.get(vk as usize) else {
            return false;
        };
        if !is_break && shift_down() {
            sup.store(true, Ordering::Relaxed);
            return true;
        }
        if is_break {
            return sup.swap(false, Ordering::Relaxed);
        }
        false
    }

    pub(super) fn suppress_msg(
        &self,
        msg: u32,
        wparam: usize,
        shift_down: impl Fn() -> bool,
    ) -> bool {
        if !self.has_any() {
            return false;
        }
        const WM_KEYDOWN: u32 = 0x0100;
        const WM_KEYUP: u32 = 0x0101;
        const WM_SYSKEYDOWN: u32 = 0x0104;
        const WM_SYSKEYUP: u32 = 0x0105;
        let vk = (wparam & 0xFF) as u32;
        if !self.is_claimed(vk) {
            return false;
        }
        let Some(sup) = self.suppressed_msg.get(vk as usize) else {
            return false;
        };
        match msg {
            WM_KEYDOWN | WM_SYSKEYDOWN if shift_down() => {
                sup.store(true, Ordering::Relaxed);
                true
            }
            WM_KEYUP | WM_SYSKEYUP => sup.swap(false, Ordering::Relaxed),
            _ => false,
        }
    }

    /// Clears transient key-down suppression latches without modifying configured hotkeys.
    pub(super) fn reset_suppressed(&self) {
        for flag in &self.suppressed_raw {
            flag.store(false, Ordering::Relaxed);
        }
        for flag in &self.suppressed_msg {
            flag.store(false, Ordering::Relaxed);
        }
    }
}

/// Per-overlay-opening counters and edge detectors for input held back vs. input that
/// reached the game while the overlay was visible.
pub(super) struct OverlayHoldCounters {
    /// Reads held back while the overlay showed: XInput states, raw-input reports.
    pub(super) held_xinput: AtomicU32,
    pub(super) held_raw: AtomicU32,
    /// Raw-input keyboard and mouse reports held while the overlay showed in a copy not in
    /// split screen (`keep_raw`): counted apart from `held_raw` (controllers).
    pub(super) held_raw_keys: AtomicU32,
    pub(super) held_raw_mouse: AtomicU32,
    /// Keyboard and mouse input that still reached the game while the overlay showed.
    pub(super) reached_raw_keys: AtomicU32,
    pub(super) reached_raw_mouse: AtomicU32,
    pub(super) reached_keys: AtomicU32,
    pub(super) reached_cursor: AtomicU32,
    /// Per key-state path (`GetAsyncKeyState`, `GetKeyState`, `GetKeyboardState`), keys
    /// answered up during this opening.
    pub(super) key_seen_up: [[AtomicBool; 256]; 3],
    /// Last cursor position answered during this opening, packed like `KbmState::last_cursor`.
    pub(super) reached_cursor_at: AtomicU64,
}

impl OverlayHoldCounters {
    pub(super) const fn new() -> Self {
        Self {
            held_xinput: AtomicU32::new(0),
            held_raw: AtomicU32::new(0),
            held_raw_keys: AtomicU32::new(0),
            held_raw_mouse: AtomicU32::new(0),
            reached_raw_keys: AtomicU32::new(0),
            reached_raw_mouse: AtomicU32::new(0),
            reached_keys: AtomicU32::new(0),
            reached_cursor: AtomicU32::new(0),
            key_seen_up: [const { [const { AtomicBool::new(false) }; 256] }; 3],
            reached_cursor_at: AtomicU64::new(u64::MAX),
        }
    }

    pub(super) fn take_held(&self) -> (u32, u32, u32, u32) {
        (
            self.held_xinput.swap(0, Ordering::Relaxed),
            self.held_raw.swap(0, Ordering::Relaxed),
            self.held_raw_keys.swap(0, Ordering::Relaxed),
            self.held_raw_mouse.swap(0, Ordering::Relaxed),
        )
    }

    pub(super) fn take_reached(&self) -> (u32, u32, u32, u32) {
        let counts = (
            self.reached_raw_keys.swap(0, Ordering::Relaxed),
            self.reached_raw_mouse.swap(0, Ordering::Relaxed),
            self.reached_keys.swap(0, Ordering::Relaxed),
            self.reached_cursor.swap(0, Ordering::Relaxed),
        );
        for path in &self.key_seen_up {
            for k in path {
                k.store(false, Ordering::Relaxed);
            }
        }
        self.reached_cursor_at.store(u64::MAX, Ordering::Relaxed);
        counts
    }

    pub(super) fn reset_transient(&self) {
        let _ = self.take_held();
        let _ = self.take_reached();
    }
}

/// Snapshot of 30-second XInput diagnostic counters taken by `log_summary`.
pub(super) struct XInputDiagnostics {
    pub(super) calls: u32,
    pub(super) ok: u32,
    pub(super) err: u32,
    pub(super) active: u32,
    pub(super) absent: u32,
    pub(super) standby: u32,
    pub(super) reentrant: u32,
    pub(super) absent_by_pad: [u32; 4],
}

/// Lock-free XInput hot-path counters, standby tracking, and SHM-fallback latches.
pub(super) struct XInputRuntimeState {
    pub(super) calls: AtomicU32,
    pub(super) ok: AtomicU32,
    pub(super) err: AtomicU32,
    pub(super) active: AtomicU32,
    pub(super) absent: AtomicU32,
    pub(super) standby: AtomicU32,
    pub(super) reentrant: AtomicU32,
    /// Absent answers by controller index (0..=3, higher in 3).
    pub(super) absent_by_pad: [AtomicU32; 4],
    /// When the game last asked XInput for controller 0 (`since_start_ms`; 0 never).
    pub(super) pad0_at_ms: AtomicU64,
    /// Last `dwPacketNumber` returned to the game per XInput port `0..3`.
    pub(super) last_pkt: [AtomicU32; 4],
    /// Non-zero while `Policy::BlockAll` has latched a bumped rest-state `dwPacketNumber`
    /// for XInput port `0..3` (`1` = normal +1 bump, `2` = wrap-past-0 bump from `u32::MAX`).
    pub(super) block_all_bump: [AtomicU8; 4],
    /// Cumulative `dwPacketNumber` offset applied on normal routes after leaving
    /// `Policy::BlockAll` so the next real/virtual input cannot collide with the bumped
    /// rest packet number.
    pub(super) block_all_pkt_offset: [AtomicU32; 4],
    /// True once Standby served at least one probe, for logging Standby -> Connected.
    pub(super) was_standby: AtomicBool,
    /// Latched per XInput port `0..3` when in-process `XInputGetState(Ex)` reads at rest
    /// while SHM has live input.
    pub(super) use_shm: [AtomicBool; 4],
    /// Physical XInput slots (`0..4`) that have latched to SHM fallback.
    pub(super) phys_use_shm: [AtomicBool; 4],
    pub(super) dead_since_ms: [AtomicU64; 4],
    pub(super) real_pkt: [AtomicU32; 4],
    /// Offset added to SHM's `packet_number` once `use_shm[port]` latches.
    pub(super) shm_pkt_offset: [AtomicU32; 4],
    /// Bitmask of physical XInput slots (`0..4`) that this process last set to non-zero
    /// vibration, so motors can be stopped cleanly on seat change, disconnect, or overlay open.
    pub(super) rumble_active: AtomicU8,
}

impl XInputRuntimeState {
    pub(super) const fn new() -> Self {
        Self {
            calls: AtomicU32::new(0),
            ok: AtomicU32::new(0),
            err: AtomicU32::new(0),
            active: AtomicU32::new(0),
            absent: AtomicU32::new(0),
            standby: AtomicU32::new(0),
            reentrant: AtomicU32::new(0),
            absent_by_pad: [const { AtomicU32::new(0) }; 4],
            pad0_at_ms: AtomicU64::new(0),
            last_pkt: [const { AtomicU32::new(0) }; 4],
            block_all_bump: [const { AtomicU8::new(0) }; 4],
            block_all_pkt_offset: [const { AtomicU32::new(0) }; 4],
            was_standby: AtomicBool::new(false),
            use_shm: [const { AtomicBool::new(false) }; 4],
            phys_use_shm: [const { AtomicBool::new(false) }; 4],
            dead_since_ms: [const { AtomicU64::new(0) }; 4],
            real_pkt: [const { AtomicU32::new(0) }; 4],
            shm_pkt_offset: [const { AtomicU32::new(0) }; 4],
            rumble_active: AtomicU8::new(0),
        }
    }

    pub(super) fn reset_shm_fallback(&self) {
        for flag in &self.use_shm {
            flag.store(false, Ordering::Release);
        }
        for flag in &self.phys_use_shm {
            flag.store(false, Ordering::Release);
        }
        for off in &self.shm_pkt_offset {
            off.store(0, Ordering::Relaxed);
        }
        for dead in &self.dead_since_ms {
            dead.store(0, Ordering::Relaxed);
        }
    }

    pub(super) fn take_diagnostics(&self) -> XInputDiagnostics {
        let take = |a: &AtomicU32| a.swap(0, Ordering::Relaxed);
        XInputDiagnostics {
            calls: take(&self.calls),
            ok: take(&self.ok),
            err: take(&self.err),
            active: take(&self.active),
            absent: take(&self.absent),
            standby: take(&self.standby),
            reentrant: take(&self.reentrant),
            absent_by_pad: self.absent_by_pad.each_ref().map(take),
        }
    }

    pub(super) fn reset_transient(&self) {
        self.reset_shm_fallback();
        self.was_standby.store(false, Ordering::Relaxed);
        for pkt in &self.last_pkt {
            pkt.store(0, Ordering::Relaxed);
        }
        for bump in &self.block_all_bump {
            bump.store(0, Ordering::Relaxed);
        }
        for off in &self.block_all_pkt_offset {
            off.store(0, Ordering::Relaxed);
        }
        self.rumble_active.store(0, Ordering::Relaxed);
    }
}

/// Lock-free Raw Input & WinMM counters and cloaked standby handle state.
pub(super) struct RawCounters {
    /// Cloaked Raw Input `&IG_` anchor handle exposed while in Standby (0 when none).
    pub(super) standby_raw_handle: AtomicIsize,
    pub(super) raw_list_probes: AtomicU32,
    pub(super) winmm_probes: AtomicU32,
    pub(super) raw_hid_kept: AtomicU32,
    pub(super) raw_hid_dropped: AtomicU32,
}

impl RawCounters {
    pub(super) const fn new() -> Self {
        Self {
            standby_raw_handle: AtomicIsize::new(0),
            raw_list_probes: AtomicU32::new(0),
            winmm_probes: AtomicU32::new(0),
            raw_hid_kept: AtomicU32::new(0),
            raw_hid_dropped: AtomicU32::new(0),
        }
    }

    pub(super) fn take_diagnostics(&self) -> (u32, u32, u32, u32) {
        let take = |a: &AtomicU32| a.swap(0, Ordering::Relaxed);
        (
            take(&self.raw_hid_kept),
            take(&self.raw_hid_dropped),
            take(&self.raw_list_probes),
            take(&self.winmm_probes),
        )
    }

    pub(super) fn clear_standby_handle(&self) -> isize {
        self.standby_raw_handle.swap(0, Ordering::Relaxed)
    }
}

/// Generation-stamped session lifecycle coordinator for transient per-session input state.
///
/// Tracks the active SHM attachment generation and monotonic session reset epoch so:
/// - Genuinely new SHM generations (`AttachedNew { generation }`) deterministically
///   reset transient state in one single place before hooks are installed.
/// - Idempotent re-attaches of the same generation (`AlreadyAttached { generation }`)
///   preserve live transient state (held keys, cursor, seat/standby latches).
/// - Session stop (`1 -> 0` via `on_detach`) and explicit resets advance `reset_epoch`.
pub(super) struct SessionLifecycle {
    /// Active SHM attachment generation (`0` = no SHM attached).
    shm_generation: AtomicU64,
    /// Monotonic count of completed transient-state resets across session boundaries.
    reset_epoch: AtomicU64,
    /// Whether an SHM-backed session is currently active (`0 -> 1` on attach, `1 -> 0` on detach).
    active: AtomicBool,
}

impl SessionLifecycle {
    pub(super) const fn new() -> Self {
        Self {
            shm_generation: AtomicU64::new(0),
            reset_epoch: AtomicU64::new(0),
            active: AtomicBool::new(false),
        }
    }

    #[cfg(test)]
    pub(super) fn shm_generation(&self) -> u64 {
        self.shm_generation.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(super) fn reset_epoch(&self) -> u64 {
        self.reset_epoch.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(super) fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    /// Coordinates an SHM attach outcome with deterministic transient-state resets.
    ///
    /// Returns `true` if a genuinely new SHM generation triggered `on_reset`.
    pub(super) fn on_attach(
        &self,
        outcome: super::shm::AttachOutcome,
        on_reset: impl FnOnce(),
        on_install: impl FnOnce(),
    ) -> bool {
        match outcome {
            super::shm::AttachOutcome::AttachedNew { generation } => {
                let prev = self.shm_generation.fetch_max(generation, Ordering::AcqRel);
                self.active.store(true, Ordering::Release);
                let did_reset = generation > prev;
                if did_reset {
                    self.reset_epoch.fetch_add(1, Ordering::AcqRel);
                    on_reset();
                }
                on_install();
                did_reset
            }
            super::shm::AttachOutcome::AlreadyAttached { .. } => {
                self.active.store(true, Ordering::Release);
                on_install();
                false
            }
            super::shm::AttachOutcome::Failed => false,
        }
    }

    /// Handles an explicit `1 -> 0` session detach boundary, resetting transient state once
    /// and advancing `reset_epoch`. Idempotent when already detached.
    #[cfg(test)]
    pub(super) fn on_detach(&self, on_reset: impl FnOnce()) -> bool {
        if self.active.swap(false, Ordering::AcqRel) {
            self.shm_generation.store(0, Ordering::Release);
            self.reset_epoch.fetch_add(1, Ordering::AcqRel);
            on_reset();
            true
        } else {
            false
        }
    }

    /// Advances the reset epoch for an explicit transient-state reset outside `on_attach`.
    pub(super) fn bump_epoch(&self) -> u64 {
        self.reset_epoch.fetch_add(1, Ordering::AcqRel) + 1
    }
}

/// Consolidated root state for lock-free input hooks, counters, hotkeys, and session lifecycle.
///
/// Lock discipline:
/// - Every field is lock-free (`Atomic*` or write-once `OnceLock` detours); no mutexes are
///   held on hot input paths, so re-entrant Win32/COM callbacks cannot deadlock.
pub(super) struct InputGlobals {
    pub(super) api_usage: InputApiUsage,
    pub(super) detours: InputDetours,
    pub(super) overlay_hotkeys: OverlayHotkeyState,
    pub(super) overlay_hold: OverlayHoldCounters,
    pub(super) xinput: XInputRuntimeState,
    pub(super) raw_counters: RawCounters,
    pub(super) session: SessionLifecycle,
}

impl InputGlobals {
    pub(super) const fn new() -> Self {
        Self {
            api_usage: InputApiUsage::new(),
            detours: InputDetours::new(),
            overlay_hotkeys: OverlayHotkeyState::new(),
            overlay_hold: OverlayHoldCounters::new(),
            xinput: XInputRuntimeState::new(),
            raw_counters: RawCounters::new(),
            session: SessionLifecycle::new(),
        }
    }

    #[cfg(test)]
    pub(super) fn reset_for_test(&self) {
        self.api_usage.reset_for_test();
        self.overlay_hotkeys.set(&[]);
        self.overlay_hold.reset_transient();
        let _ = self.xinput.take_diagnostics();
        self.xinput.pad0_at_ms.store(0, Ordering::Relaxed);
        self.xinput.reset_transient();
        let _ = self.raw_counters.take_diagnostics();
        self.raw_counters.clear_standby_handle();
        self.session.active.store(false, Ordering::Release);
        self.session.shm_generation.store(0, Ordering::Release);
        self.session.reset_epoch.store(0, Ordering::Release);
    }
}

pub(super) static GLOBALS: InputGlobals = InputGlobals::new();

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_globals_reset_for_test_clears_mutable_state() {
        let g = InputGlobals::new();
        g.api_usage.xinput.store(true, Ordering::Relaxed);
        g.overlay_hotkeys.set(&[0x41]);
        g.overlay_hold.held_xinput.store(7, Ordering::Relaxed);
        g.xinput.calls.store(9, Ordering::Relaxed);
        g.xinput.was_standby.store(true, Ordering::Relaxed);
        g.raw_counters
            .standby_raw_handle
            .store(0x55, Ordering::Relaxed);
        g.session.bump_epoch();

        g.reset_for_test();

        assert!(!g.api_usage.xinput.load(Ordering::Relaxed));
        assert!(!g.overlay_hotkeys.has_any());
        assert_eq!(g.overlay_hold.held_xinput.load(Ordering::Relaxed), 0);
        assert_eq!(g.xinput.calls.load(Ordering::Relaxed), 0);
        assert!(!g.xinput.was_standby.load(Ordering::Relaxed));
        assert_eq!(g.raw_counters.standby_raw_handle.load(Ordering::Relaxed), 0);
        assert_eq!(g.session.reset_epoch(), 0);
    }
}
