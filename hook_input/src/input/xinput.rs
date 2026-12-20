//! XInput export hooks and consolidated process-global hook state.
//!
//! ## Lock Discipline
//! - `STATE.real_cache[0..4]` are independent leaf locks (`peerparty_base::sync::traced::Mutex`),
//!   never nested with each other or with any other `hook_input` lock, and never held
//!   across real XInput FFI calls (`real_xinput` releases the slot lock before invoking
//!   the detour target and re-acquires it to store the result).
//! - `STATE.own_hid_read`, `STATE.primed_xinput14`, `STATE.log_once`, and `XINPUT_STATE`
//!   (in `state.rs`) are lock-free atomics on the per-frame XInput polling fast path.
//! - `STATE.start` is a write-once `OnceLock<Instant>`.
//! - `IN_XINPUT` is a thread-local re-entrancy guard preventing wrapper DLL forwarding
//!   (`xinput1_3.dll` / `xinput9_1_0.dll` -> `xinput1_4.dll`) from double-routing.

use super::seat::*;
use super::*;

/// Short per-slot cache for `real_xinput` so 1000+ Hz WGI/DirectInput/GameInput polling
/// threads across multiple split-screen copies don't hammer the XInput kernel driver.
struct RealXInputCache {
    at_us: u64,
    state: Option<[u8; 16]>,
}

/// One-shot diagnostic log guards and change-detection tags for XInput hooks.
struct XInputLogOnce {
    first_active: AtomicBool,
    err: AtomicBool,
    standby: AtomicBool,
    no_seat: AtomicBool,
    yield_hid: AtomicBool,
    native_wait: AtomicBool,
    enable_false: AtomicBool,
    last_caps: AtomicU64,
    last_caps_ex: AtomicU64,
}

impl XInputLogOnce {
    const fn new() -> Self {
        Self {
            first_active: AtomicBool::new(false),
            err: AtomicBool::new(false),
            standby: AtomicBool::new(false),
            no_seat: AtomicBool::new(false),
            yield_hid: AtomicBool::new(false),
            native_wait: AtomicBool::new(false),
            enable_false: AtomicBool::new(false),
            last_caps: AtomicU64::new(u64::MAX),
            last_caps_ex: AtomicU64::new(u64::MAX),
        }
    }
}

/// Consolidated process-global state for the XInput hook module (complementing the
/// shared hot-path counters in `state::XINPUT_STATE`).
struct XInputHookState {
    real_cache: [Mutex<RealXInputCache>; 4],
    start: OnceLock<std::time::Instant>,
    primed_xinput14: AtomicBool,
    /// This copy's own HID controllers (`hid_key`s), once the game reads them natively
    /// (direct HID, Raw Input, or DirectInput): XInput and Windows.Gaming.Input don't
    /// also synthesize a virtual Xbox pad for that same controller.
    own_hid_read: [AtomicU64; peerparty_protocol::input_shm::MAX_PADS_PER_INSTANCE],
    log_once: XInputLogOnce,
}

impl XInputHookState {
    const fn new() -> Self {
        Self {
            real_cache: [const {
                Mutex::new(
                    "input.xinput.real_cache",
                    RealXInputCache {
                        at_us: 0,
                        state: None,
                    },
                )
            }; 4],
            start: OnceLock::new(),
            primed_xinput14: AtomicBool::new(false),
            own_hid_read: [const { AtomicU64::new(0) };
                peerparty_protocol::input_shm::MAX_PADS_PER_INSTANCE],
            log_once: XInputLogOnce::new(),
        }
    }
}

static STATE: XInputHookState = XInputHookState::new();

pub(super) fn reset_xinput_shm_fallback() {
    GLOBALS.xinput.reset_shm_fallback();
    for cache in &STATE.real_cache {
        super::lock_state(cache, "xinput::real_cache").at_us = 0;
    }
}

thread_local! {
    /// Already inside one of our XInput hooks calling the real DLL: wrapper DLLs
    /// (`xinput1_3.dll`, `xinput9_1_0.dll`) forward into `xinput1_4.dll`, which is also
    /// hooked. Without this guard, routing controller 0 -> real slot 1..3 re-enters the
    /// inner hook with `pad != 0` and fails with `ERROR_DEVICE_NOT_CONNECTED`.
    static IN_XINPUT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(super) struct XInputCall(bool);

impl XInputCall {
    pub(super) fn enter() -> XInputCall {
        XInputCall(IN_XINPUT.with(|f| f.replace(true)))
    }
}

impl Drop for XInputCall {
    fn drop(&mut self) {
        IN_XINPUT.with(|f| f.set(self.0));
    }
}

pub(super) fn in_xinput() -> bool {
    IN_XINPUT.with(std::cell::Cell::get)
}

pub(super) fn hook_xinput(dll: &str) -> usize {
    let Some(m) = module(dll) else { return 0 };
    // Resolve every export before entering `detour::batch` so loader/GetProcAddress calls
    // stay outside the batch window.
    let get_state_addrs = [
        (
            proc_addr(m, c"XInputGetState".as_ptr() as *const u8),
            "XInputGetState",
            false,
        ),
        (proc_addr(m, 100 as *const u8), "XInputGetStateEx", true),
    ];
    let keystroke_addr = proc_addr(m, c"XInputGetKeystroke".as_ptr().cast());
    let set_state_addr = proc_addr(m, c"XInputSetState".as_ptr().cast());
    let caps_addr = proc_addr(m, c"XInputGetCapabilities".as_ptr().cast());
    let caps_ex_addr = proc_addr(m, 108 as *const u8);
    let enable_addr = proc_addr(m, c"XInputEnable".as_ptr().cast());
    let battery_addr = proc_addr(m, c"XInputGetBatteryInformation".as_ptr().cast());
    let audio_ids_addr = proc_addr(m, c"XInputGetAudioDeviceIds".as_ptr().cast());
    let dsound_addr = proc_addr(m, c"XInputGetDSoundAudioDeviceGuids".as_ptr().cast());
    let mut n = 0;
    let mut names = Vec::new();
    crate::sys::detour::batch(|| {
        for (addr, label, is_ex) in get_state_addrs {
            if let Some(a) = addr
                && arm_slot(
                    &GLOBALS.detours.xinput.states,
                    a,
                    state_detours(),
                    label,
                    |slot| {
                        GLOBALS.detours.xinput.states_is_ex[slot].store(is_ex, Ordering::Relaxed);
                    },
                )
                .is_some()
            {
                names.push(format!("{label} at {a:#x}"));
                n += 1;
            }
        }
        if let Some(a) = keystroke_addr {
            n += arm(
                &GLOBALS.detours.xinput.keystrokes,
                a,
                keystroke_detours(),
                "XInputGetKeystroke",
            );
        }
        if let Some(a) = set_state_addr {
            n += arm(
                &GLOBALS.detours.xinput.set_states,
                a,
                per_slot!(SetState, [0, 1, 2, 3, 4, 5], set_state, (pad: u32, v: *mut u8) -> u32),
                "XInputSetState",
            );
        }
        if let Some(a) = caps_addr {
            n += arm(
                &GLOBALS.detours.xinput.capabilities,
                a,
                per_slot!(GetCapabilities, [0, 1, 2, 3, 4, 5], capabilities, (pad: u32, flags: u32, out: *mut u8) -> u32),
                "XInputGetCapabilities",
            );
        }
        if let Some(a) = caps_ex_addr {
            n += arm(
                &GLOBALS.detours.xinput.capabilities_ex,
                a,
                per_slot!(GetCapabilitiesEx, [0, 1, 2, 3, 4, 5], capabilities_ex, (reserved: u32, pad: u32, flags: u32, out: *mut u8) -> u32),
                "XInputGetCapabilitiesEx",
            );
        }
        if let Some(a) = enable_addr {
            n += arm(
                &GLOBALS.detours.xinput.enables,
                a,
                per_slot!(XInputEnableFn, [0, 1, 2, 3, 4, 5], xinput_enable, (enable: i32) -> ()),
                "XInputEnable",
            );
        }
        if let Some(a) = battery_addr {
            n += arm(
                &GLOBALS.detours.xinput.batteries,
                a,
                per_slot!(GetBattery, [0, 1, 2, 3, 4, 5], battery, (pad: u32, kind: u8, out: *mut u8) -> u32),
                "XInputGetBatteryInformation",
            );
        }
        if let Some(a) = audio_ids_addr {
            n += arm(
                &GLOBALS.detours.xinput.audio_ids,
                a,
                per_slot!(GetAudioDeviceIds, [0, 1, 2, 3, 4, 5], audio_ids, (pad: u32, render: *mut u16, render_n: *mut u32, capture: *mut u16, capture_n: *mut u32) -> u32),
                "XInputGetAudioDeviceIds",
            );
        }
        if let Some(a) = dsound_addr {
            n += arm(
                &GLOBALS.detours.xinput.dsound_guids,
                a,
                per_slot!(GetDSoundGuids, [0, 1, 2, 3, 4, 5], dsound_guids, (pad: u32, render: *mut [u8; 16], capture: *mut [u8; 16]) -> u32),
                "XInputGetDSoundAudioDeviceGuids",
            );
        }
    });
    if !names.is_empty() {
        log!("input: {dll}: {}", names.join(", "));
    }
    n
}

pub(super) fn state_detours() -> [GetState; 12] {
    per_slot!(GetState, [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11], get_state, (pad: u32, out: *mut u8) -> u32)
}

/// Packs `VirtualPad` into a 16-byte `XINPUT_STATE` buffer:
/// `[dwPacketNumber: u32, wButtons: u16, bLeftTrigger: u8, bRightTrigger: u8, sThumbLX..RY: i16]`.
pub(crate) fn pack_xinput_state(pad: &VirtualPad, out: &mut [u8; 16]) {
    out[0..4].copy_from_slice(&pad.packet_number.to_le_bytes());
    out[4..6].copy_from_slice(&pad.xinput_buttons().to_le_bytes());
    out[6] = pad.left_trigger;
    out[7] = pad.right_trigger;
    out[8..10].copy_from_slice(&pad.thumb_lx.to_le_bytes());
    out[10..12].copy_from_slice(&pad.thumb_ly.to_le_bytes());
    out[12..14].copy_from_slice(&pad.thumb_rx.to_le_bytes());
    out[14..16].copy_from_slice(&pad.thumb_ry.to_le_bytes());
}

pub(super) fn pack_xinput_state_for_slot(
    pad: &VirtualPad,
    is_ex: bool,
    pkt_offset: u32,
    out: &mut [u8; 16],
) {
    pack_xinput_state(pad, out);
    if pkt_offset != 0 {
        let pkt = pad.packet_number.wrapping_add(pkt_offset);
        out[0..4].copy_from_slice(&pkt.to_le_bytes());
    }
    if !is_ex {
        let btns = pad.xinput_buttons() & !XINPUT_GUIDE_BIT;
        out[4..6].copy_from_slice(&btns.to_le_bytes());
    }
}

/// Whether the SHM virtual pad has live input that the given XInput export would report
/// (non-Ex `XInputGetState` masks out the `0x0400` Guide bit).
pub(super) fn virtual_pad_active(pad: &VirtualPad, is_ex: bool) -> bool {
    let btns = if is_ex {
        pad.xinput_buttons()
    } else {
        pad.xinput_buttons() & !XINPUT_GUIDE_BIT
    };
    btns != 0
        || pad.left_trigger > 16
        || pad.right_trigger > 16
        || pad.thumb_lx.unsigned_abs() > 8000
        || pad.thumb_ly.unsigned_abs() > 8000
        || pad.thumb_rx.unsigned_abs() > 8000
        || pad.thumb_ry.unsigned_abs() > 8000
}

/// Returns `true` once in-process XInput has read at rest while SHM had live input for
/// at least `XINPUT_SHM_FALLBACK_MS`, avoiding false latches from single-tick poll skew.
pub(super) fn should_latch_shm_fallback(
    real_active: bool,
    shm_active: bool,
    now_ms: u64,
    dead_since_ms: &AtomicU64,
) -> bool {
    if real_active || !shm_active {
        if dead_since_ms.load(Ordering::Relaxed) != 0 {
            dead_since_ms.store(0, Ordering::Relaxed);
        }
        return false;
    }
    let now = now_ms.max(1);
    match dead_since_ms.compare_exchange(0, now, Ordering::Relaxed, Ordering::Relaxed) {
        Ok(_) => false,
        Err(start) => now.saturating_sub(start) >= XINPUT_SHM_FALLBACK_MS,
    }
}

/// Summarizes an `XINPUT_STATE` buffer's contents and whether any button, trigger, or
/// stick is active past a small deadzone.
pub(super) fn xinput_inspect(out: *mut u8) -> Option<(u32, u16, u8, u8, i16, i16, i16, i16, bool)> {
    if out.is_null() {
        return None;
    }
    let s = unsafe { std::slice::from_raw_parts(out, 16) };
    let pkt = u32::from_le_bytes([s[0], s[1], s[2], s[3]]);
    let btns = u16::from_le_bytes([s[4], s[5]]);
    let (lt, rt) = (s[6], s[7]);
    let i16_at = |at: usize| i16::from_le_bytes([s[at], s[at + 1]]);
    let (lx, ly, rx, ry) = (i16_at(8), i16_at(10), i16_at(12), i16_at(14));
    let active = btns != 0
        || lt > 16
        || rt > 16
        || lx.unsigned_abs() > 8000
        || ly.unsigned_abs() > 8000
        || rx.unsigned_abs() > 8000
        || ry.unsigned_abs() > 8000;
    Some((pkt, btns, lt, rt, lx, ly, rx, ry, active))
}

pub(super) fn note_xinput_active(out: *mut u8) {
    if let Some((_, btns, lt, rt, lx, ly, rx, ry, true)) = xinput_inspect(out) {
        GLOBALS.xinput.active.fetch_add(1, Ordering::Relaxed);
        if !STATE.log_once.first_active.swap(true, Ordering::Relaxed) {
            log!(
                "input: XInput delivered first active input to the game (buttons={btns:#06x}, lt={lt}, rt={rt}, L=({lx},{ly}), R=({rx},{ry}))"
            );
        }
    }
}

/// Returns a `dwPacketNumber` for `Policy::BlockAll` rest state on an XInput port.
///
/// On the first blocked poll, advances `last_pkt` by 1 (skipping 0 so games that treat
/// `dwPacketNumber == 0` as uninitialized still process the update) so packet-gated
/// readers observe the transition to rest instead of keeping held buttons, triggers, or
/// sticks stuck while the overlay is open. Subsequent blocked polls keep returning the
/// latched packet number until normal routing resumes.
pub(super) fn block_all_packet_number(
    last_pkt: &AtomicU32,
    block_all_bump: &std::sync::atomic::AtomicU8,
    fallback_pkt: Option<u32>,
) -> u32 {
    if block_all_bump
        .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
    {
        let prev = last_pkt.load(Ordering::Relaxed);
        let base = if prev != 0 {
            prev
        } else {
            fallback_pkt.unwrap_or(0)
        };
        let (next, bump) = match base.wrapping_add(1) {
            0 => (1, 2),
            n => (n, 1),
        };
        last_pkt.store(next, Ordering::Release);
        if bump != 1 {
            block_all_bump.store(bump, Ordering::Release);
        }
        next
    } else {
        last_pkt.load(Ordering::Acquire).max(1)
    }
}

/// Clears the `Policy::BlockAll` latch when normal routing resumes and advances the port's
/// packet-number offset past the bumped rest packet so the next real or virtual controller
/// event (including `base + 1`, held buttons at `base`, or `u32::MAX` wraparound) cannot
/// collide with the rest packet number in packet-gated games.
pub(super) fn leave_block_all(
    block_all_bump: &std::sync::atomic::AtomicU8,
    block_all_pkt_offset: &AtomicU32,
) {
    let bump = block_all_bump.swap(0, Ordering::AcqRel);
    if bump != 0 {
        block_all_pkt_offset.fetch_add(u32::from(bump) + 1, Ordering::Relaxed);
    }
}

pub(super) fn get_state(i: usize, pad: u32, out: *mut u8) -> u32 {
    if in_xinput() {
        GLOBALS.xinput.reentrant.fetch_add(1, Ordering::Relaxed);
        let Some(h) = GLOBALS.detours.xinput.states.hooks[i].get() else {
            return ERROR_DEVICE_NOT_CONNECTED;
        };
        return unsafe { h.call(pad, out) };
    }
    match pad_policy() {
        Policy::PassThrough => {
            if (pad as usize) < 4 {
                let port = pad as usize;
                leave_block_all(
                    &GLOBALS.xinput.block_all_bump[port],
                    &GLOBALS.xinput.block_all_pkt_offset[port],
                );
            }
            let Some(h) = GLOBALS.detours.xinput.states.hooks[i].get() else {
                return ERROR_DEVICE_NOT_CONNECTED;
            };
            let rc = {
                let _g = XInputCall::enter();
                unsafe { h.call(pad, out) }
            };
            if rc == 0 && !out.is_null() {
                let port = (pad as usize).min(3);
                let raw_pkt = unsafe { u32::from_le_bytes(*(out as *const [u8; 4])) };
                let pkt_off = GLOBALS.xinput.block_all_pkt_offset[port].load(Ordering::Relaxed);
                let pkt = raw_pkt.wrapping_add(pkt_off);
                if pkt_off != 0 {
                    unsafe { std::ptr::copy_nonoverlapping(pkt.to_le_bytes().as_ptr(), out, 4) };
                }
                GLOBALS.xinput.last_pkt[port].store(pkt, Ordering::Relaxed);
            }
            rc
        }
        Policy::BlockAll => {
            let port = (pad as usize).min(3);
            let Some(h) = GLOBALS.detours.xinput.states.hooks[i].get() else {
                return ERROR_DEVICE_NOT_CONNECTED;
            };
            // A split-screen copy's controllers stay the ones it has (`seat_or_nothing`), at rest.
            let real = match seat_or_nothing().map(|snap| route(pad, &snap)) {
                None => pad,
                Some(Route::Real(k)) => k,
                Some(Route::Absent) => {
                    prime_xinput14();
                    return ERROR_DEVICE_NOT_CONNECTED;
                }
                Some(Route::Standby) => {
                    GLOBALS.xinput.was_standby.store(true, Ordering::Relaxed);
                    prime_xinput14();
                    if !out.is_null() {
                        let mut buf = [0u8; 16];
                        let pkt = block_all_packet_number(
                            &GLOBALS.xinput.last_pkt[port],
                            &GLOBALS.xinput.block_all_bump[port],
                            None,
                        );
                        buf[0..4].copy_from_slice(&pkt.to_le_bytes());
                        unsafe { std::ptr::copy_nonoverlapping(buf.as_ptr(), out, 16) };
                    }
                    GLOBALS
                        .overlay_hold
                        .held_xinput
                        .fetch_add(1, Ordering::Relaxed);
                    return 0;
                }
                Some(Route::Virtual) => {
                    prime_xinput14();
                    if !out.is_null() {
                        let mut buf = [0u8; 16];
                        let pkt = block_all_packet_number(
                            &GLOBALS.xinput.last_pkt[port],
                            &GLOBALS.xinput.block_all_bump[port],
                            None,
                        );
                        buf[0..4].copy_from_slice(&pkt.to_le_bytes());
                        unsafe { std::ptr::copy_nonoverlapping(buf.as_ptr(), out, 16) };
                    }
                    GLOBALS
                        .overlay_hold
                        .held_xinput
                        .fetch_add(1, Ordering::Relaxed);
                    return 0;
                }
            };
            let rc = {
                let _g = XInputCall::enter();
                unsafe { h.call(real, out) }
            };
            if rc == 0 && !out.is_null() {
                // XINPUT_STATE: bumped rest packet number, then zeroed 12-byte XINPUT_GAMEPAD.
                let real_pkt = unsafe { u32::from_le_bytes(*(out as *const [u8; 4])) };
                let pkt_off = GLOBALS.xinput.block_all_pkt_offset[port].load(Ordering::Relaxed);
                let pkt = block_all_packet_number(
                    &GLOBALS.xinput.last_pkt[port],
                    &GLOBALS.xinput.block_all_bump[port],
                    Some(real_pkt.wrapping_add(pkt_off)),
                );
                unsafe {
                    std::ptr::copy_nonoverlapping(pkt.to_le_bytes().as_ptr(), out, 4);
                    std::ptr::write_bytes(out.add(4), 0, 12);
                }
                GLOBALS
                    .overlay_hold
                    .held_xinput
                    .fetch_add(1, Ordering::Relaxed);
            }
            rc
        }
        Policy::Virtual(snap) => {
            if (pad as usize) < 4 {
                let port = pad as usize;
                leave_block_all(
                    &GLOBALS.xinput.block_all_bump[port],
                    &GLOBALS.xinput.block_all_pkt_offset[port],
                );
            }
            GLOBALS.xinput.calls.fetch_add(1, Ordering::Relaxed);
            if pad == 0 {
                GLOBALS
                    .xinput
                    .pad0_at_ms
                    .store(since_start_ms(), Ordering::Relaxed);
            }
            match route(pad, &snap) {
                Route::Real(k) => {
                    let port = (pad as usize).min(3);
                    let vp = snap.pad_at(port).copied().unwrap_or(snap.pad);
                    let is_ex = GLOBALS.detours.xinput.states_is_ex[i].load(Ordering::Relaxed);
                    let pkt_off = GLOBALS.xinput.block_all_pkt_offset[port].load(Ordering::Relaxed);
                    if port == 0 && GLOBALS.xinput.was_standby.swap(false, Ordering::Relaxed) {
                        log!(
                            "input: XInput controller 0 transitioned from cloaked standby to real XInput slot {k}"
                        );
                    }
                    if GLOBALS.xinput.use_shm[port].load(Ordering::Acquire) {
                        if !out.is_null() {
                            let mut buf = [0u8; 16];
                            let off = GLOBALS.xinput.shm_pkt_offset[port]
                                .load(Ordering::Relaxed)
                                .wrapping_add(pkt_off);
                            pack_xinput_state_for_slot(&vp, is_ex, off, &mut buf);
                            GLOBALS.xinput.last_pkt[port].store(
                                u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]),
                                Ordering::Relaxed,
                            );
                            unsafe { std::ptr::copy_nonoverlapping(buf.as_ptr(), out, 16) };
                            if port == 0 {
                                replay_opening(out);
                            }
                        }
                        GLOBALS.xinput.ok.fetch_add(1, Ordering::Relaxed);
                        note_xinput_active(out);
                        return 0;
                    }
                    let Some(h) = GLOBALS.detours.xinput.states.hooks[i].get() else {
                        return ERROR_DEVICE_NOT_CONNECTED;
                    };
                    let rc = {
                        let _g = XInputCall::enter();
                        unsafe { h.call(k, out) }
                    };
                    if rc == 0 {
                        GLOBALS.xinput.ok.fetch_add(1, Ordering::Relaxed);
                        if let Some((raw_pkt, .., real_active)) = xinput_inspect(out) {
                            let pkt = raw_pkt.wrapping_add(pkt_off);
                            if pkt_off != 0 {
                                unsafe {
                                    std::ptr::copy_nonoverlapping(
                                        pkt.to_le_bytes().as_ptr(),
                                        out,
                                        4,
                                    )
                                };
                            }
                            GLOBALS.xinput.real_pkt[port].store(raw_pkt, Ordering::Relaxed);
                            GLOBALS.xinput.last_pkt[port].store(pkt, Ordering::Relaxed);
                            if (port != 0 || SEAT.opening.load(Ordering::Relaxed) == 0)
                                && should_latch_shm_fallback(
                                    real_active,
                                    virtual_pad_active(&vp, is_ex),
                                    since_start_ms(),
                                    &GLOBALS.xinput.dead_since_ms[port],
                                )
                            {
                                let off = raw_pkt.wrapping_add(1).wrapping_sub(vp.packet_number);
                                GLOBALS.xinput.shm_pkt_offset[port].store(off, Ordering::Relaxed);
                                if (k as usize) < 4 {
                                    GLOBALS.xinput.phys_use_shm[k as usize]
                                        .store(true, Ordering::Release);
                                }
                                if !GLOBALS.xinput.use_shm[port].swap(true, Ordering::Release) {
                                    log!(
                                        "input: in-process XInput slot {k} (port {port}) read at rest while the session's input block had live input; serving XInput state from the virtual pad"
                                    );
                                }
                                let mut buf = [0u8; 16];
                                pack_xinput_state_for_slot(
                                    &vp,
                                    is_ex,
                                    off.wrapping_add(pkt_off),
                                    &mut buf,
                                );
                                GLOBALS.xinput.last_pkt[port].store(
                                    u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]),
                                    Ordering::Relaxed,
                                );
                                unsafe { std::ptr::copy_nonoverlapping(buf.as_ptr(), out, 16) };
                            }
                        }
                        if port == 0 {
                            replay_opening(out);
                        }
                        note_xinput_active(out);
                    } else {
                        GLOBALS.xinput.err.fetch_add(1, Ordering::Relaxed);
                        if !STATE.log_once.err.swap(true, Ordering::Relaxed) {
                            log!(
                                "input: XInput real slot {k} (from controller {pad}, hook slot {i}) returned error {rc}"
                            );
                        }
                    }
                    if !GLOBALS.api_usage.xinput.load(Ordering::Relaxed) {
                        let detail = match (rc, xinput_inspect(out)) {
                            (0, Some((pkt, btns, ..))) => {
                                format!("rc=0, pkt={pkt}, buttons={btns:#06x}")
                            }
                            _ => format!("rc={rc}"),
                        };
                        first_use(
                            &GLOBALS.api_usage.xinput,
                            &format!(
                                "XInput (hook slot {i}): controller {pad} -> XInput slot {k} as it is ({detail})"
                            ),
                        );
                    }
                    rc
                }
                Route::Virtual => {
                    prime_xinput14();
                    let port = (pad as usize).min(3);
                    let vp = snap.pad_at(port).copied().unwrap_or(snap.pad);
                    if port == 0 && GLOBALS.xinput.was_standby.swap(false, Ordering::Relaxed) {
                        log!(
                            "input: XInput controller 0 transitioned from cloaked standby to virtual pad (wgi_id={:#x}, hid_key={:#x})",
                            vp.wgi_id,
                            vp.hid_key
                        );
                    }
                    first_use_with(&GLOBALS.api_usage.xinput, || {
                        format!(
                            "XInput (hook slot {i}): controller {pad} is a virtual pad (wgi_id={:#x}, hid_key={:#x})",
                            vp.wgi_id, vp.hid_key
                        )
                    });
                    if !out.is_null() {
                        let mut buf = [0u8; 16];
                        let pkt_off =
                            GLOBALS.xinput.block_all_pkt_offset[port].load(Ordering::Relaxed);
                        pack_xinput_state_for_slot(
                            &vp,
                            GLOBALS.detours.xinput.states_is_ex[i].load(Ordering::Relaxed),
                            pkt_off,
                            &mut buf,
                        );
                        GLOBALS.xinput.last_pkt[port].store(
                            u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]),
                            Ordering::Relaxed,
                        );
                        unsafe { std::ptr::copy_nonoverlapping(buf.as_ptr(), out, 16) };
                        if port == 0 {
                            replay_opening(out);
                        }
                    }
                    GLOBALS.xinput.ok.fetch_add(1, Ordering::Relaxed);
                    note_xinput_active(out);
                    0
                }
                Route::Standby => {
                    prime_xinput14();
                    GLOBALS.xinput.was_standby.store(true, Ordering::Relaxed);
                    let pkt = GLOBALS.xinput.last_pkt[0].load(Ordering::Relaxed).max(1);
                    if !STATE.log_once.standby.swap(true, Ordering::Relaxed) {
                        log!(
                            "input: XInput (hook slot {i}): controller 0 serving cloaked standby pad at rest (frozen pkt={pkt})"
                        );
                    }
                    if !out.is_null() {
                        let mut buf = [0u8; 16];
                        buf[0..4].copy_from_slice(&pkt.to_le_bytes());
                        unsafe { std::ptr::copy_nonoverlapping(buf.as_ptr(), out, 16) };
                    }
                    GLOBALS.xinput.ok.fetch_add(1, Ordering::Relaxed);
                    GLOBALS.xinput.standby.fetch_add(1, Ordering::Relaxed);
                    0
                }
                Route::Absent => {
                    prime_xinput14();
                    GLOBALS.xinput.absent.fetch_add(1, Ordering::Relaxed);
                    GLOBALS.xinput.absent_by_pad[(pad as usize).min(3)]
                        .fetch_add(1, Ordering::Relaxed);
                    if pad == 0 {
                        if !snap.any_pad_connected() {
                            if !STATE.log_once.no_seat.swap(true, Ordering::Relaxed) {
                                log!(
                                    "input: XInput controller 0 polled before a controller took this copy's seat (returning 1167)"
                                );
                            }
                        } else if snap.pad.xinput_slot.is_none()
                            && own_hid_read(snap.pad.hid_key)
                            && !STATE.log_once.yield_hid.swap(true, Ordering::Relaxed)
                        {
                            log!(
                                "input: XInput controller 0 yields to this copy's native HID controller (hid_key={:#x})",
                                snap.pad.hid_key
                            );
                        }
                    }
                    ERROR_DEVICE_NOT_CONNECTED
                }
            }
        }
    }
}

/// Ensures `xinput1_4.dll` is loaded and hooked before third-party overlay DLLs load.
///
/// Legacy XInput wrapper DLLs (`xinput1_3.dll`, `xinput9_1_0.dll`) normally load
/// `xinput1_4.dll` lazily on their first real call. When our hook answers early (in
/// `Route::Standby`, `Route::Absent`, or `Route::Virtual`) without calling into the
/// wrapper, `xinput1_4.dll` stays unloaded; a third-party overlay DLL that hooks the
/// highest-version loaded XInput DLL then patches `xinput1_3.dll` on top of our detour
/// and can swallow subsequent `XInputGetState` / `XInputGetStateEx` calls. Loading and
/// hooking `xinput1_4.dll` once outside the loader lock keeps the legacy wrapper's
/// detours intact.
pub(super) fn prime_xinput14() {
    if STATE.primed_xinput14.load(Ordering::Relaxed) || crate::watch::in_loader() {
        return;
    }
    if STATE.primed_xinput14.swap(true, Ordering::Relaxed) {
        return;
    }
    use windows_sys::Win32::Foundation::{GetLastError, SetLastError};
    use windows_sys::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
    let saved_err = unsafe { GetLastError() };
    if module("xinput1_4.dll").is_none() {
        let wide: Vec<u16> = "xinput1_4.dll".encode_utf16().chain(Some(0)).collect();
        let m = unsafe {
            LoadLibraryExW(
                wide.as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if !m.is_null() {
            let n = hook_xinput("xinput1_4.dll");
            log!("input: primed xinput1_4.dll (extra_hooked={n}) while serving early XInput calls");
        }
    }
    unsafe { SetLastError(saved_err) };
}

pub(super) const REAL_XINPUT_TTL_US: u64 = 2_000;

pub(super) fn since_start_us() -> u64 {
    STATE
        .start
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_micros() as u64
        + 1
}

/// XInput slot `slot`'s state as it is now, `XINPUT_STATE`'s 16 bytes (through the
/// detour's own way to the real call: the hooked export would route it as the copy's).
pub(super) fn real_xinput(slot: u32) -> Option<[u8; 16]> {
    let idx = slot as usize;
    if idx < 4 && GLOBALS.xinput.phys_use_shm[idx].load(Ordering::Acquire) {
        return None;
    }
    let now_us = if idx < 4 {
        let now = since_start_us();
        let c = super::lock_state(&STATE.real_cache[idx], "xinput::real_cache");
        if c.at_us != 0 && now.saturating_sub(c.at_us) < REAL_XINPUT_TTL_US {
            return c.state;
        }
        now
    } else {
        0
    };
    let h = GLOBALS
        .detours
        .xinput
        .states
        .hooks
        .iter()
        .find_map(|h| h.get())?;
    // 20 bytes so calling through an `XInputGetStateEx` slot never overruns the stack.
    let mut s = [0u8; 20];
    let _g = XInputCall::enter();
    let res = (unsafe { h.call(slot, s.as_mut_ptr()) } == 0).then(|| std::array::from_fn(|i| s[i]));
    if idx < 4 {
        let mut c = super::lock_state(&STATE.real_cache[idx], "xinput::real_cache");
        c.at_us = now_us;
        c.state = res;
    }
    res
}

fn note_rumble_state(slot: u32, active: bool) {
    if slot < 4 {
        let bit = 1u8 << slot;
        if active {
            GLOBALS
                .xinput
                .rumble_active
                .fetch_or(bit, Ordering::Relaxed);
        } else {
            GLOBALS
                .xinput
                .rumble_active
                .fetch_and(!bit, Ordering::Relaxed);
        }
    }
}

unsafe fn vibration_is_active(v: *const u8) -> bool {
    if v.is_null() {
        return false;
    }
    let bytes = unsafe { std::slice::from_raw_parts(v, 4) };
    bytes.iter().any(|&b| b != 0)
}

/// Bitmask of physical XInput slots (`0..4`) currently owned by this copy in `snap`.
pub(super) fn owned_xinput_mask(snap: Option<&InputSnapshot>) -> u8 {
    let Some(snap) = snap else {
        return 0;
    };
    let mut owned = 0u8;
    let count = snap.effective_pad_count();
    for port in 0..count {
        if let Some(vp) = snap.pad_at(port)
            && vp.connected
            && let Some(k) = vp.xinput_slot
            && k < 4
        {
            owned |= 1u8 << k;
        }
    }
    owned
}

/// Physical XInput slots that are currently vibrating (`active_mask`) but no longer
/// owned by this copy (`owned_mask`).
pub(super) fn unowned_rumble_mask(active_mask: u8, owned_mask: u8) -> u8 {
    (active_mask & 0x0F) & !owned_mask
}

/// Shakes XInput slot `slot`'s motors (`XINPUT_VIBRATION`), through the detour's own way
/// to the real call.
pub(super) fn real_xinput_vibrate(slot: u32, left: u16, right: u16) {
    let Some(h) = GLOBALS
        .detours
        .xinput
        .set_states
        .hooks
        .iter()
        .find_map(|h| h.get())
    else {
        return;
    };
    let mut v = [0u8; 4];
    v[0..2].copy_from_slice(&left.to_le_bytes());
    v[2..4].copy_from_slice(&right.to_le_bytes());
    let _g = XInputCall::enter();
    let rc = unsafe { h.call(slot, v.as_mut_ptr()) };
    note_rumble_state(slot, rc == 0 && (left | right) != 0);
}

/// Stops active vibration on physical XInput `slot` (`0..4`) if this process last set it
/// to non-zero rumble.
pub(super) fn stop_rumble_slot(slot: u32) {
    if slot >= 4 || in_xinput() || crate::watch::in_loader() {
        return;
    }
    if GLOBALS.xinput.rumble_active.load(Ordering::Relaxed) & (1u8 << slot) != 0 {
        real_xinput_vibrate(slot, 0, 0);
    }
}

/// Stops active vibration on every physical XInput slot (`0..4`) this process last shook.
pub(super) fn stop_all_rumble() {
    let mask = GLOBALS.xinput.rumble_active.load(Ordering::Relaxed) & 0x0F;
    if mask == 0 || in_xinput() || crate::watch::in_loader() {
        return;
    }
    for slot in 0..4u32 {
        if mask & (1u8 << slot) != 0 {
            real_xinput_vibrate(slot, 0, 0);
        }
    }
}

/// Stops active vibration on physical XInput slots that are no longer assigned to this
/// copy (e.g. after a seat swap, unseat to Standby, switch to KBM, or controller unplug).
pub(super) fn stop_unowned_rumble(snap: Option<&InputSnapshot>) {
    let active = GLOBALS.xinput.rumble_active.load(Ordering::Relaxed);
    let to_stop = unowned_rumble_mask(active, owned_xinput_mask(snap));
    if to_stop == 0 || in_xinput() || crate::watch::in_loader() {
        return;
    }
    for slot in 0..4u32 {
        if to_stop & (1u8 << slot) != 0 {
            real_xinput_vibrate(slot, 0, 0);
        }
    }
}

/// `XINPUT_STATE`'s bytes as a virtual pad on slot `slot`.
pub(super) fn pad_of_xinput(slot: u8, s: &[u8; 16]) -> VirtualPad {
    let i16_at = |at: usize| i16::from_le_bytes([s[at], s[at + 1]]);
    VirtualPad {
        connected: true,
        buttons: u32::from(u16::from_le_bytes([s[4], s[5]])),
        left_trigger: s[6],
        right_trigger: s[7],
        thumb_lx: i16_at(8),
        thumb_ly: i16_at(10),
        thumb_rx: i16_at(12),
        thumb_ry: i16_at(14),
        packet_number: u32::from_le_bytes([s[0], s[1], s[2], s[3]]),
        xinput_slot: Some(slot),
        hid_key: 0,
        wgi_id: 0,
    }
}

/// Where a split-screen copy's XInput call for controller `pad` (`0..3`) goes:
/// a real XInput slot (called as it is), a virtual pad (HID or >4 Xbox WGI overflow),
/// a cloaked standby pad at rest (port 0 while unseated with `INPUT_FLAG_PAD_STANDBY`),
/// or absent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Route {
    Real(u32),
    Virtual,
    Standby,
    Absent,
}

pub(super) fn primary_own_hid_read() -> u64 {
    STATE.own_hid_read[0].load(Ordering::Relaxed)
}

pub(super) fn note_own_hid_read(key: u64) {
    if key == 0 {
        return;
    }
    for slot in &STATE.own_hid_read {
        let cur = slot.load(Ordering::Relaxed);
        if cur == key {
            return;
        }
        if cur == 0
            && slot
                .compare_exchange(0, key, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
        {
            return;
        }
    }
    STATE.own_hid_read[0].store(key, Ordering::Relaxed);
}

pub(super) fn own_hid_read(key: u64) -> bool {
    key != 0
        && STATE
            .own_hid_read
            .iter()
            .any(|s| s.load(Ordering::Relaxed) == key)
}

pub(super) fn route(pad: u32, snap: &InputSnapshot) -> Route {
    if pad >= 4 {
        return Route::Absent;
    }
    let Some(vp) = snap.pad_at(pad as usize) else {
        return if pad == 0 && !snap.any_pad_connected() && snap.is_pad_standby() {
            Route::Standby
        } else {
            Route::Absent
        };
    };
    let already_native = own_hid_read(vp.hid_key);
    let waiting = vp.connected
        && vp.xinput_slot.is_none()
        && vp.hid_key != 0
        && !already_native
        && device::game_opens_pads()
        && seat_age().is_some_and(|age| age < NATIVE_WAIT);
    if waiting && pad == 0 && !STATE.log_once.native_wait.swap(true, Ordering::Relaxed) {
        log!(
            "input: XInput controller 0 waits for the game to open this copy's HID controller itself (it opens controllers), up to {} s",
            NATIVE_WAIT.as_secs()
        );
    }
    route_with(
        pad,
        snap,
        if waiting || already_native {
            vp.hid_key
        } else {
            0
        },
    )
}

pub(super) fn route_with(pad: u32, snap: &InputSnapshot, own_hid: u64) -> Route {
    if pad >= 4 {
        return Route::Absent;
    }
    let Some(vp) = snap.pad_at(pad as usize).filter(|p| p.connected) else {
        if pad == 0 && !snap.any_pad_connected() && snap.is_pad_standby() {
            return Route::Standby;
        }
        return Route::Absent;
    };
    match vp.xinput_slot {
        Some(k) => Route::Real(u32::from(k)),
        None if vp.hid_key != 0 && vp.hid_key == own_hid => Route::Absent,
        None => Route::Virtual,
    }
}

/// Vibration: a split-screen copy's goes to its own controller (none for a virtual pad:
/// it would shake another player's). Suppresses rumble and stops active motors while
/// `Policy::BlockAll` (overlay open), and tracks active slots so motors stop on seat swap
/// or disconnect.
pub(super) fn set_state(i: usize, pad: u32, v: *mut u8) -> u32 {
    let Some(h) = GLOBALS.detours.xinput.set_states.hooks[i].get() else {
        return ERROR_DEVICE_NOT_CONNECTED;
    };
    if in_xinput() {
        return unsafe { h.call(pad, v) };
    }
    let blocked = policy() == Policy::BlockAll;
    let slot = match topology() {
        Policy::Virtual(snap) => match route(pad, &snap) {
            Route::Real(k) => k,
            Route::Virtual | Route::Standby => return 0,
            Route::Absent => return ERROR_DEVICE_NOT_CONNECTED,
        },
        _ => pad,
    };
    if blocked {
        if slot >= 4 {
            return ERROR_DEVICE_NOT_CONNECTED;
        }
        stop_rumble_slot(slot);
        return 0;
    }
    let active = unsafe { vibration_is_active(v) };
    let _g = XInputCall::enter();
    let rc = unsafe { h.call(slot, v) };
    note_rumble_state(slot, rc == 0 && active);
    rc
}

/// `XINPUT_CAPABILITIES` for a virtual pad: a gamepad with every button, both triggers
/// and sticks, and vibration.
pub(crate) fn virtual_capabilities(out: &mut [u8; 20]) {
    out.fill(0);
    out[0] = 1; // XINPUT_DEVTYPE_GAMEPAD
    out[1] = 1; // XINPUT_DEVSUBTYPE_GAMEPAD
    out[4..6].copy_from_slice(&0xF3FFu16.to_le_bytes());
    out[6] = 0xFF;
    out[7] = 0xFF;
    for at in [8, 10, 12, 14] {
        out[at..at + 2].copy_from_slice(&0xFFC0u16.to_le_bytes());
    }
    out[16..20].copy_from_slice(&[0xFF; 4]);
}

pub(super) fn caps_log_tag(r: Route, rc: u32) -> u64 {
    let kind: u32 = match r {
        Route::Absent => 0,
        Route::Real(k) => 1 + k,
        Route::Virtual => 10,
        Route::Standby => 11,
    };
    (u64::from(kind) << 32) | u64::from(rc)
}

pub(super) fn capabilities(i: usize, pad: u32, flags: u32, out: *mut u8) -> u32 {
    let Some(h) = GLOBALS.detours.xinput.capabilities.hooks[i].get() else {
        return ERROR_DEVICE_NOT_CONNECTED;
    };
    if in_xinput() {
        return unsafe { h.call(pad, flags, out) };
    }
    match topology() {
        Policy::Virtual(snap) => {
            let r = route(pad, &snap);
            let rc = match r {
                Route::Real(k) => {
                    let _g = XInputCall::enter();
                    unsafe { h.call(k, flags, out) }
                }
                Route::Virtual | Route::Standby => {
                    prime_xinput14();
                    if r == Route::Standby {
                        GLOBALS.xinput.was_standby.store(true, Ordering::Relaxed);
                        GLOBALS.xinput.standby.fetch_add(1, Ordering::Relaxed);
                    }
                    if !out.is_null() {
                        let mut caps = [0u8; 20];
                        virtual_capabilities(&mut caps);
                        unsafe { std::ptr::copy_nonoverlapping(caps.as_ptr(), out, caps.len()) };
                    }
                    0
                }
                Route::Absent => {
                    prime_xinput14();
                    ERROR_DEVICE_NOT_CONNECTED
                }
            };
            let tag = caps_log_tag(r, rc);
            if pad == 0 && STATE.log_once.last_caps.swap(tag, Ordering::Relaxed) != tag {
                log!("input: XInputGetCapabilities(0) -> {r:?}, rc={rc}");
            }
            rc
        }
        _ => {
            let _g = XInputCall::enter();
            unsafe { h.call(pad, flags, out) }
        }
    }
}

/// `XInputGetCapabilitiesEx` (xinput1_4 ordinal 108): 32-byte `XINPUT_CAPABILITIES_EX`
/// (`XINPUT_CAPABILITIES` + VID, PID, version, unk). Routed like `XInputGetCapabilities`
/// so games and input libraries don't see other players' controllers through ordinal 108.
pub(super) fn capabilities_ex(i: usize, reserved: u32, pad: u32, flags: u32, out: *mut u8) -> u32 {
    let Some(h) = GLOBALS.detours.xinput.capabilities_ex.hooks[i].get() else {
        return ERROR_DEVICE_NOT_CONNECTED;
    };
    if in_xinput() {
        return unsafe { h.call(reserved, pad, flags, out) };
    }
    match topology() {
        Policy::Virtual(snap) => {
            let r = route(pad, &snap);
            let rc = match r {
                Route::Real(k) => {
                    let _g = XInputCall::enter();
                    unsafe { h.call(reserved, k, flags, out) }
                }
                Route::Virtual | Route::Standby => {
                    if r == Route::Standby {
                        GLOBALS.xinput.was_standby.store(true, Ordering::Relaxed);
                        GLOBALS.xinput.standby.fetch_add(1, Ordering::Relaxed);
                    }
                    if !out.is_null() {
                        let mut caps_ex = [0u8; 32];
                        let mut caps = [0u8; 20];
                        virtual_capabilities(&mut caps);
                        caps_ex[0..20].copy_from_slice(&caps);
                        caps_ex[20..22].copy_from_slice(&0x045Eu16.to_le_bytes());
                        caps_ex[22..24].copy_from_slice(&0x028Eu16.to_le_bytes());
                        unsafe {
                            std::ptr::copy_nonoverlapping(caps_ex.as_ptr(), out, caps_ex.len())
                        };
                    }
                    0
                }
                Route::Absent => ERROR_DEVICE_NOT_CONNECTED,
            };
            let tag = caps_log_tag(r, rc);
            if pad == 0 && STATE.log_once.last_caps_ex.swap(tag, Ordering::Relaxed) != tag {
                log!("input: XInputGetCapabilitiesEx(0) -> {r:?}, rc={rc}");
            }
            rc
        }
        _ => {
            let _g = XInputCall::enter();
            unsafe { h.call(reserved, pad, flags, out) }
        }
    }
}

/// `XInputEnable`: split-screen game windows sit behind the compositor, so a game calling
/// `XInputEnable(FALSE)` on focus loss would silently zero every `XInputGetState` read
/// across the process. Ignore `FALSE` in split-screen.
pub(super) fn xinput_enable(i: usize, enable: i32) {
    let Some(h) = GLOBALS.detours.xinput.enables.hooks[i].get() else {
        return;
    };
    if in_xinput() {
        unsafe { h.call(enable) };
        return;
    }
    if enable == 0 && (shm::attached() || crate::window::focus_spoofed()) {
        if !STATE.log_once.enable_false.swap(true, Ordering::Relaxed) {
            log!(
                "input: game called XInputEnable(FALSE) in split screen: ignored so controllers stay responsive"
            );
        }
        return;
    }
    let _g = XInputCall::enter();
    unsafe { h.call(enable) };
}

pub(super) fn battery(i: usize, pad: u32, kind: u8, out: *mut u8) -> u32 {
    let Some(h) = GLOBALS.detours.xinput.batteries.hooks[i].get() else {
        return ERROR_DEVICE_NOT_CONNECTED;
    };
    if in_xinput() {
        return unsafe { h.call(pad, kind, out) };
    }
    match topology() {
        Policy::Virtual(snap) => match route(pad, &snap) {
            Route::Real(k) => {
                let _g = XInputCall::enter();
                unsafe { h.call(k, kind, out) }
            }
            Route::Virtual | Route::Standby => {
                if !out.is_null() {
                    // XINPUT_BATTERY_INFORMATION: wired, full.
                    unsafe { std::ptr::copy_nonoverlapping([1u8, 3].as_ptr(), out, 2) };
                }
                0
            }
            Route::Absent => ERROR_DEVICE_NOT_CONNECTED,
        },
        _ => {
            let _g = XInputCall::enter();
            unsafe { h.call(pad, kind, out) }
        }
    }
}

/// A controller's headset (its sound devices): a split-screen copy's goes to its own
/// controller's, a virtual pad has none, the others' aren't there.
pub(super) fn audio_ids(
    i: usize,
    pad: u32,
    render: *mut u16,
    render_n: *mut u32,
    capture: *mut u16,
    capture_n: *mut u32,
) -> u32 {
    let Some(h) = GLOBALS.detours.xinput.audio_ids.hooks[i].get() else {
        return ERROR_DEVICE_NOT_CONNECTED;
    };
    if in_xinput() {
        return unsafe { h.call(pad, render, render_n, capture, capture_n) };
    }
    match topology() {
        Policy::Virtual(snap) => match route(pad, &snap) {
            Route::Real(k) => {
                let _g = XInputCall::enter();
                unsafe { h.call(k, render, render_n, capture, capture_n) }
            }
            Route::Virtual | Route::Standby => {
                // No headset: empty ids, counts 0.
                for (s, n) in [(render, render_n), (capture, capture_n)] {
                    if !s.is_null() && !n.is_null() && unsafe { *n } > 0 {
                        unsafe { *s = 0 };
                    }
                    if !n.is_null() {
                        unsafe { *n = 0 };
                    }
                }
                0
            }
            Route::Absent => ERROR_DEVICE_NOT_CONNECTED,
        },
        _ => {
            let _g = XInputCall::enter();
            unsafe { h.call(pad, render, render_n, capture, capture_n) }
        }
    }
}

/// `XInputGetDSoundAudioDeviceGuids` (the older XInputs'): as `audio_ids`, GUID_NULL for
/// none.
pub(super) fn dsound_guids(
    i: usize,
    pad: u32,
    render: *mut [u8; 16],
    capture: *mut [u8; 16],
) -> u32 {
    let Some(h) = GLOBALS.detours.xinput.dsound_guids.hooks[i].get() else {
        return ERROR_DEVICE_NOT_CONNECTED;
    };
    if in_xinput() {
        return unsafe { h.call(pad, render, capture) };
    }
    match topology() {
        Policy::Virtual(snap) => match route(pad, &snap) {
            Route::Real(k) => {
                let _g = XInputCall::enter();
                unsafe { h.call(k, render, capture) }
            }
            Route::Virtual | Route::Standby => {
                for g in [render, capture] {
                    if !g.is_null() {
                        unsafe { *g = [0; 16] };
                    }
                }
                0
            }
            Route::Absent => ERROR_DEVICE_NOT_CONNECTED,
        },
        _ => {
            let _g = XInputCall::enter();
            unsafe { h.call(pad, render, capture) }
        }
    }
}

pub(super) fn keystroke_detours() -> [GetKeystroke; 6] {
    per_slot!(GetKeystroke, [0, 1, 2, 3, 4, 5], get_keystroke, (pad: u32, reserved: u32, out: *mut u8) -> u32)
}

pub(super) const ERROR_EMPTY: u32 = 0x10D2;
/// `XUSER_INDEX_ANY`.
pub(super) const ANY_USER: u32 = 0xFF;

pub(super) fn get_keystroke(i: usize, pad: u32, reserved: u32, out: *mut u8) -> u32 {
    let Some(h) = GLOBALS.detours.xinput.keystrokes.hooks[i].get() else {
        return ERROR_EMPTY;
    };
    if in_xinput() {
        return unsafe { h.call(pad, reserved, out) };
    }
    match pad_policy() {
        Policy::PassThrough => {
            let _g = XInputCall::enter();
            unsafe { h.call(pad, reserved, out) }
        }
        Policy::BlockAll => ERROR_EMPTY,
        Policy::Virtual(snap) => {
            if pad == ANY_USER {
                let count = snap.effective_pad_count().min(4) as u32;
                for port in 0..count {
                    if let Route::Real(k) = route(port, &snap) {
                        let rc = {
                            let _g = XInputCall::enter();
                            unsafe { h.call(k, reserved, out) }
                        };
                        if rc == 0 {
                            if !out.is_null() {
                                unsafe { *out.add(6) = port as u8 };
                            }
                            return 0;
                        }
                    }
                }
                ERROR_EMPTY
            } else {
                match route(pad, &snap) {
                    Route::Real(k) => {
                        let rc = {
                            let _g = XInputCall::enter();
                            unsafe { h.call(k, reserved, out) }
                        };
                        if rc == 0 && !out.is_null() {
                            unsafe { *out.add(6) = pad as u8 };
                        }
                        rc
                    }
                    Route::Virtual | Route::Standby => ERROR_EMPTY,
                    Route::Absent => ERROR_DEVICE_NOT_CONNECTED,
                }
            }
        }
    }
}
