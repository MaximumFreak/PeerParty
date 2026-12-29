//! XInput export hooks and consolidated process-global hook state.
//!
//! ## Lock Discipline
//! - `STATE.real_cache[0..4]` are independent leaf locks (`peerparty_base::sync::traced::Mutex`),
//!   never nested with each other or with any other `hook_input` lock, and never held
//!   across real XInput FFI calls (`real_xinput` releases the slot lock before invoking
//!   the detour target and re-acquires it to store the result).
//! - `STATE.own_hid_read`, `STATE.log_once`, and `XINPUT_STATE`
//!   (in `state.rs`) are lock-free atomics on the per-frame XInput polling fast path.
//! - `STATE.start` is a write-once `OnceLock<Instant>`.
//! - `IN_XINPUT` is a thread-local re-entrancy guard preventing wrapper DLL forwarding
//!   (`xinput1_3.dll` / `xinput9_1_0.dll` -> `xinput1_4.dll`) from double-routing.

mod exports;

pub(super) use exports::*;

use super::seat::*;
use super::xinput_prime::prime_xinput14;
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
                        if let Some(flag) = GLOBALS.detours.xinput.states_is_ex.get(slot) {
                            flag.store(is_ex, Ordering::Relaxed);
                        }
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

pub(super) type XInputSummary = (u32, u16, u8, u8, i16, i16, i16, i16, bool);

/// Summarizes an `XINPUT_STATE` buffer's contents and whether any button, trigger, or
/// stick is active past a small deadzone.
pub(super) fn xinput_inspect(out: *mut u8) -> Option<XInputSummary> {
    if out.is_null() {
        return None;
    }
    // SAFETY: Caller passes either null (checked above) or a valid readable 16-byte
    // `XINPUT_STATE` buffer returned by `XInputGetState`/`XInputGetStateEx`.
    let s = unsafe { std::slice::from_raw_parts(out, 16) };
    let &[
        p0,
        p1,
        p2,
        p3,
        b0,
        b1,
        lt,
        rt,
        lx0,
        lx1,
        ly0,
        ly1,
        rx0,
        rx1,
        ry0,
        ry1,
    ] = s.first_chunk::<16>()?;
    let pkt = u32::from_le_bytes([p0, p1, p2, p3]);
    let btns = u16::from_le_bytes([b0, b1]);
    let (lx, ly, rx, ry) = (
        i16::from_le_bytes([lx0, lx1]),
        i16::from_le_bytes([ly0, ly1]),
        i16::from_le_bytes([rx0, rx1]),
        i16::from_le_bytes([ry0, ry1]),
    );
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

fn get_state_passthrough(i: usize, pad: u32, out: *mut u8) -> u32 {
    if let (Some(bump), Some(off)) = (
        GLOBALS.xinput.block_all_bump.get(pad as usize),
        GLOBALS.xinput.block_all_pkt_offset.get(pad as usize),
    ) {
        leave_block_all(bump, off);
    }
    let Some(h) = GLOBALS
        .detours
        .xinput
        .states
        .hooks
        .get(i)
        .and_then(|s| s.get())
    else {
        return ERROR_DEVICE_NOT_CONNECTED;
    };
    let rc = {
        let _g = XInputCall::enter();
        // SAFETY: `h` is the live detour target for `XInputGetState`/`XInputGetStateEx`.
        unsafe { h.call(pad, out) }
    };
    if rc == 0 && !out.is_null() {
        let port = (pad as usize).min(3);
        // SAFETY: Non-null `out` was just populated by a successful `XInputGetState`
        // call, so the leading 4-byte `dwPacketNumber` is initialized and writable.
        let raw_pkt = unsafe { u32::from_le_bytes(*(out as *const [u8; 4])) };
        let pkt_off = GLOBALS
            .xinput
            .block_all_pkt_offset
            .get(port)
            .map_or(0, |a| a.load(Ordering::Relaxed));
        let pkt = raw_pkt.wrapping_add(pkt_off);
        if pkt_off != 0 {
            // SAFETY: Non-null `out` is a writable 16-byte `XINPUT_STATE` buffer.
            unsafe { std::ptr::copy_nonoverlapping(pkt.to_le_bytes().as_ptr(), out, 4) };
        }
        if let Some(last) = GLOBALS.xinput.last_pkt.get(port) {
            last.store(pkt, Ordering::Relaxed);
        }
    }
    rc
}

fn write_block_all_rest(port: usize, out: *mut u8) {
    if !out.is_null()
        && let (Some(last), Some(bump)) = (
            GLOBALS.xinput.last_pkt.get(port),
            GLOBALS.xinput.block_all_bump.get(port),
        )
    {
        let mut buf = [0u8; 16];
        let pkt = block_all_packet_number(last, bump, None);
        buf[0..4].copy_from_slice(&pkt.to_le_bytes());
        // SAFETY: Non-null `out` points to a writable 16-byte `XINPUT_STATE` buffer.
        unsafe { std::ptr::copy_nonoverlapping(buf.as_ptr(), out, 16) };
    }
    GLOBALS
        .overlay_hold
        .held_xinput
        .fetch_add(1, Ordering::Relaxed);
}

fn get_state_block_all(i: usize, pad: u32, out: *mut u8) -> u32 {
    let port = (pad as usize).min(3);
    let Some(h) = GLOBALS
        .detours
        .xinput
        .states
        .hooks
        .get(i)
        .and_then(|s| s.get())
    else {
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
            write_block_all_rest(port, out);
            return 0;
        }
        Some(Route::Virtual) => {
            prime_xinput14();
            write_block_all_rest(port, out);
            return 0;
        }
    };
    let rc = {
        let _g = XInputCall::enter();
        // SAFETY: `h` is the live detour target for `XInputGetState`/`XInputGetStateEx`.
        unsafe { h.call(real, out) }
    };
    if rc == 0
        && !out.is_null()
        && let (Some(last), Some(bump), Some(off)) = (
            GLOBALS.xinput.last_pkt.get(port),
            GLOBALS.xinput.block_all_bump.get(port),
            GLOBALS.xinput.block_all_pkt_offset.get(port),
        )
    {
        // XINPUT_STATE: bumped rest packet number, then zeroed 12-byte XINPUT_GAMEPAD.
        // SAFETY: Non-null `out` was populated by a successful `XInputGetState` call.
        let real_pkt = unsafe { u32::from_le_bytes(*(out as *const [u8; 4])) };
        let pkt_off = off.load(Ordering::Relaxed);
        let pkt = block_all_packet_number(last, bump, Some(real_pkt.wrapping_add(pkt_off)));
        // SAFETY: Non-null `out` points to a writable 16-byte `XINPUT_STATE` buffer.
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

fn get_state_virtual_real(i: usize, pad: u32, k: u32, out: *mut u8, snap: &InputSnapshot) -> u32 {
    let port = (pad as usize).min(3);
    let vp = snap.pad_at(port).copied().unwrap_or(snap.pad);
    let is_ex = GLOBALS
        .detours
        .xinput
        .states_is_ex
        .get(i)
        .is_some_and(|f| f.load(Ordering::Relaxed));
    let pkt_off = GLOBALS
        .xinput
        .block_all_pkt_offset
        .get(port)
        .map_or(0, |a| a.load(Ordering::Relaxed));
    if port == 0 && GLOBALS.xinput.was_standby.swap(false, Ordering::Relaxed) {
        log!(
            "input: XInput controller 0 transitioned from cloaked standby to real XInput slot {k}"
        );
    }
    if GLOBALS
        .xinput
        .use_shm
        .get(port)
        .is_some_and(|f| f.load(Ordering::Acquire))
    {
        if !out.is_null() {
            let mut buf = [0u8; 16];
            let off = GLOBALS
                .xinput
                .shm_pkt_offset
                .get(port)
                .map_or(0, |a| a.load(Ordering::Relaxed))
                .wrapping_add(pkt_off);
            pack_xinput_state_for_slot(&vp, is_ex, off, &mut buf);
            if let Some(last) = GLOBALS.xinput.last_pkt.get(port) {
                last.store(
                    u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]),
                    Ordering::Relaxed,
                );
            }
            // SAFETY: Non-null `out` points to a writable 16-byte `XINPUT_STATE` buffer.
            unsafe { std::ptr::copy_nonoverlapping(buf.as_ptr(), out, 16) };
            if port == 0 {
                replay_opening(out);
            }
        }
        GLOBALS.xinput.ok.fetch_add(1, Ordering::Relaxed);
        note_xinput_active(out);
        return 0;
    }
    let Some(h) = GLOBALS
        .detours
        .xinput
        .states
        .hooks
        .get(i)
        .and_then(|s| s.get())
    else {
        return ERROR_DEVICE_NOT_CONNECTED;
    };
    let rc = {
        let _g = XInputCall::enter();
        // SAFETY: `h` is the live detour target for `XInputGetState`/`XInputGetStateEx`.
        unsafe { h.call(k, out) }
    };
    if rc == 0 {
        GLOBALS.xinput.ok.fetch_add(1, Ordering::Relaxed);
        if let Some((raw_pkt, .., real_active)) = xinput_inspect(out) {
            let pkt = raw_pkt.wrapping_add(pkt_off);
            if pkt_off != 0 {
                // SAFETY: `xinput_inspect(out)` returned `Some`, confirming `out` is
                // non-null and writable for the 4-byte `dwPacketNumber` prefix.
                unsafe { std::ptr::copy_nonoverlapping(pkt.to_le_bytes().as_ptr(), out, 4) };
            }
            if let Some(rp) = GLOBALS.xinput.real_pkt.get(port) {
                rp.store(raw_pkt, Ordering::Relaxed);
            }
            if let Some(lp) = GLOBALS.xinput.last_pkt.get(port) {
                lp.store(pkt, Ordering::Relaxed);
            }
            if (port != 0 || SEAT.opening.load(Ordering::Relaxed) == 0)
                && let Some(dead) = GLOBALS.xinput.dead_since_ms.get(port)
                && if !real_active && virtual_pad_active(&vp, is_ex) {
                    should_latch_shm_fallback(real_active, true, since_start_ms(), dead)
                } else {
                    if dead.load(Ordering::Relaxed) != 0 {
                        dead.store(0, Ordering::Relaxed);
                    }
                    false
                }
            {
                let off = raw_pkt.wrapping_add(1).wrapping_sub(vp.packet_number);
                if let Some(so) = GLOBALS.xinput.shm_pkt_offset.get(port) {
                    so.store(off, Ordering::Relaxed);
                }
                if let Some(pu) = GLOBALS.xinput.phys_use_shm.get(k as usize) {
                    pu.store(true, Ordering::Release);
                }
                if GLOBALS
                    .xinput
                    .use_shm
                    .get(port)
                    .is_some_and(|u| !u.swap(true, Ordering::Release))
                {
                    log!(
                        "input: in-process XInput slot {k} (port {port}) read at rest while the session's input block had live input; serving XInput state from the virtual pad"
                    );
                }
                let mut buf = [0u8; 16];
                pack_xinput_state_for_slot(&vp, is_ex, off.wrapping_add(pkt_off), &mut buf);
                if let Some(lp) = GLOBALS.xinput.last_pkt.get(port) {
                    lp.store(
                        u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]),
                        Ordering::Relaxed,
                    );
                }
                // SAFETY: `xinput_inspect(out)` confirmed `out` is non-null and writable
                // for the 16-byte `XINPUT_STATE` buffer.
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
            (0, Some((pkt, btns, ..))) => format!("rc=0, pkt={pkt}, buttons={btns:#06x}"),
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

fn get_state_virtual_pad(i: usize, pad: u32, out: *mut u8, snap: &InputSnapshot) -> u32 {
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
        let pkt_off = GLOBALS
            .xinput
            .block_all_pkt_offset
            .get(port)
            .map_or(0, |a| a.load(Ordering::Relaxed));
        let is_ex = GLOBALS
            .detours
            .xinput
            .states_is_ex
            .get(i)
            .is_some_and(|f| f.load(Ordering::Relaxed));
        pack_xinput_state_for_slot(&vp, is_ex, pkt_off, &mut buf);
        if let Some(lp) = GLOBALS.xinput.last_pkt.get(port) {
            lp.store(
                u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]),
                Ordering::Relaxed,
            );
        }
        // SAFETY: Non-null `out` points to a writable 16-byte `XINPUT_STATE` buffer.
        unsafe { std::ptr::copy_nonoverlapping(buf.as_ptr(), out, 16) };
        if port == 0 {
            replay_opening(out);
        }
    }
    GLOBALS.xinput.ok.fetch_add(1, Ordering::Relaxed);
    note_xinput_active(out);
    0
}

fn get_state_virtual_standby(i: usize, out: *mut u8) -> u32 {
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
        // SAFETY: Non-null `out` points to a writable 16-byte `XINPUT_STATE` buffer.
        unsafe { std::ptr::copy_nonoverlapping(buf.as_ptr(), out, 16) };
    }
    GLOBALS.xinput.ok.fetch_add(1, Ordering::Relaxed);
    GLOBALS.xinput.standby.fetch_add(1, Ordering::Relaxed);
    0
}

fn get_state_virtual(i: usize, pad: u32, out: *mut u8, snap: &InputSnapshot) -> u32 {
    if let (Some(bump), Some(off)) = (
        GLOBALS.xinput.block_all_bump.get(pad as usize),
        GLOBALS.xinput.block_all_pkt_offset.get(pad as usize),
    ) {
        leave_block_all(bump, off);
    }
    GLOBALS.xinput.calls.fetch_add(1, Ordering::Relaxed);
    if pad == 0 {
        GLOBALS
            .xinput
            .pad0_at_ms
            .store(since_start_ms(), Ordering::Relaxed);
    }
    match route(pad, snap) {
        Route::Real(k) => get_state_virtual_real(i, pad, k, out, snap),
        Route::Virtual => get_state_virtual_pad(i, pad, out, snap),
        Route::Standby => get_state_virtual_standby(i, out),
        Route::Absent => {
            prime_xinput14();
            GLOBALS.xinput.absent.fetch_add(1, Ordering::Relaxed);
            if let Some(cnt) = GLOBALS.xinput.absent_by_pad.get((pad as usize).min(3)) {
                cnt.fetch_add(1, Ordering::Relaxed);
            }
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

pub(super) fn get_state(i: usize, pad: u32, out: *mut u8) -> u32 {
    if in_xinput() {
        GLOBALS.xinput.reentrant.fetch_add(1, Ordering::Relaxed);
        let Some(h) = GLOBALS
            .detours
            .xinput
            .states
            .hooks
            .get(i)
            .and_then(|s| s.get())
        else {
            return ERROR_DEVICE_NOT_CONNECTED;
        };
        // SAFETY: `h` is the live detour target for `XInputGetState`/`XInputGetStateEx`.
        return unsafe { h.call(pad, out) };
    }
    match pad_policy() {
        Policy::PassThrough => get_state_passthrough(i, pad, out),
        Policy::BlockAll => get_state_block_all(i, pad, out),
        Policy::Virtual(snap) => get_state_virtual(i, pad, out, &snap),
    }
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
    if GLOBALS
        .xinput
        .phys_use_shm
        .get(idx)
        .is_some_and(|f| f.load(Ordering::Acquire))
    {
        return None;
    }
    let cache_slot = STATE.real_cache.get(idx);
    let now_us = if let Some(slot_mutex) = cache_slot {
        let now = since_start_us();
        let c = super::lock_state(slot_mutex, "xinput::real_cache");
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
    // SAFETY: `s` is a valid writable 20-byte stack buffer, large enough for both
    // `XInputGetState` and `XInputGetStateEx`.
    let res = (unsafe { h.call(slot, s.as_mut_ptr()) } == 0)
        .then(|| s.first_chunk::<16>().copied())
        .flatten();
    if let Some(slot_mutex) = cache_slot {
        let mut c = super::lock_state(slot_mutex, "xinput::real_cache");
        c.at_us = now_us;
        c.state = res;
    }
    res
}

/// `XINPUT_STATE`'s bytes as a virtual pad on slot `slot`.
pub(super) fn pad_of_xinput(slot: u8, s: &[u8; 16]) -> VirtualPad {
    let &[
        p0,
        p1,
        p2,
        p3,
        b0,
        b1,
        lt,
        rt,
        lx0,
        lx1,
        ly0,
        ly1,
        rx0,
        rx1,
        ry0,
        ry1,
    ] = s;
    VirtualPad {
        connected: true,
        buttons: u32::from(u16::from_le_bytes([b0, b1])),
        left_trigger: lt,
        right_trigger: rt,
        thumb_lx: i16::from_le_bytes([lx0, lx1]),
        thumb_ly: i16::from_le_bytes([ly0, ly1]),
        thumb_rx: i16::from_le_bytes([rx0, rx1]),
        thumb_ry: i16::from_le_bytes([ry0, ry1]),
        packet_number: u32::from_le_bytes([p0, p1, p2, p3]),
        xinput_slot: Some(slot),
        non_xinput_slot: None,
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
        if cur == 0 {
            match slot.compare_exchange(0, key, Ordering::Relaxed, Ordering::Relaxed) {
                Ok(_) => return,
                Err(actual) if actual == key => return,
                Err(_) => {}
            }
        }
    }
    // Table is full: never overwrite slot 0 (which `primary_own_hid_read` reads) or evict
    // an already-recorded native controller key.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn note_own_hid_read_does_not_overwrite_slot_zero_when_full() {
        let _turn = crate::overlay::test_turn();
        let saved: Vec<u64> = STATE
            .own_hid_read
            .iter()
            .map(|s| s.swap(0, Ordering::Relaxed))
            .collect();
        let cap = STATE.own_hid_read.len();
        for i in 1..=cap {
            note_own_hid_read(i as u64);
        }
        assert_eq!(primary_own_hid_read(), 1);
        for i in 1..=cap {
            assert!(own_hid_read(i as u64));
        }

        // Duplicate key is ignored; overflow key must not clobber slot 0 or any existing slot.
        note_own_hid_read(1);
        note_own_hid_read((cap + 1) as u64);
        assert_eq!(primary_own_hid_read(), 1);
        assert!(!own_hid_read((cap + 1) as u64));
        for i in 1..=cap {
            assert!(own_hid_read(i as u64));
        }

        for (slot, val) in STATE.own_hid_read.iter().zip(saved) {
            slot.store(val, Ordering::Relaxed);
        }
    }
}
