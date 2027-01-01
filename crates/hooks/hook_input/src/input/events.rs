//! Lifecycle notifications, seat-change classification, diagnostics, and late-loaded
//! DLL handling for `hook_input`.

use std::sync::atomic::Ordering;

use super::seat::{SEAT, SeatStatus, seat_status, since_start_ms, sync_seat_from_shm, topology};
use super::state::GLOBALS;
use super::xinput::primary_own_hid_read;
use super::{
    Policy, STATE, XINPUT, audio, cursor, device, dinput, gameinput, hid, hook_xinput,
    install_objects, joy, policy, reset_xinput_shm_fallback, shm, skipped, wgi, xinput,
};
use crate::log;
use crate::overlay::pads_held_back;

/// What changed in this copy's controller seat for `window::notify_devices_changed`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceChange {
    /// A controller arrived (or replaced an earlier one).
    pub arrived: bool,
    /// An earlier controller went away (unplugged or swapped out).
    pub removed: bool,
    /// Cached HID interface path (NUL-terminated UTF-16) of the arriving controller
    /// when known; falls back to a synthetic HID path when `None`.
    pub arrival_path: Option<Vec<u16>>,
    /// Cached HID interface path (NUL-terminated UTF-16) of the departing controller
    /// when known; falls back to a synthetic HID path when `None`.
    pub removal_path: Option<Vec<u16>>,
    /// Real Raw Input `hDevice` handle for `WM_INPUT_DEVICE_CHANGE` (`GIDC_ARRIVAL`).
    pub arrival_raw_handle: Option<isize>,
    /// Real Raw Input `hDevice` handle for `WM_INPUT_DEVICE_CHANGE` (`GIDC_REMOVAL`).
    pub removal_raw_handle: Option<isize>,
}

/// Classifies a seat transition `(connected, slot_plus_one, hid_key)` into
/// `(arrived, removed)` for `WM_DEVICECHANGE`.
pub(super) fn classify_seat_change(prev: (bool, u32, u64), now: (bool, u32, u64)) -> (bool, bool) {
    let (was, old_slot, old_key) = prev;
    let (is, new_slot, new_key) = now;
    match (was, is) {
        (false, true) => (true, false),
        (true, false) | (false, false) => (false, true),
        (true, true) => {
            // A pure HID-key enrichment (0 -> non-zero on the same XInput slot) is the
            // same physical pad; any other slot or key switch is a removal + arrival.
            let swapped =
                old_slot != new_slot || (old_key != 0 && new_key != 0 && old_key != new_key);
            (true, swapped)
        }
    }
}

/// Controllers came or went (`HostMsg::DevicesChanged`, the session's seat changes too):
/// refreshes the seat from SHM, forgets stale device caches, and hooks Windows.Gaming.Input
/// if it had no controller to hook through before.
pub fn devices_changed() -> DeviceChange {
    reset_xinput_shm_fallback();
    sync_seat_from_shm(pads_held_back());
    if let Policy::Virtual(snap) = topology() {
        xinput::stop_unowned_rumble(Some(&snap));
    }
    let change = if shm::attached() {
        let mut now = [(false, 0u32, 0u64); peerparty_protocol::input_shm::MAX_PADS_PER_INSTANCE];
        if let Some((pads, count)) = *super::lock_state(&SEAT.pads, "input.seat.pads") {
            let n = (count as usize).min(now.len());
            for (dst, p) in now.iter_mut().zip(pads.iter()).take(n) {
                *dst = (
                    p.connected,
                    p.xinput_slot.map_or(0, |k| u32::from(k) + 1),
                    p.hid_key,
                );
            }
        } else {
            now[0] = (
                seat_status() == SeatStatus::Controller,
                SEAT.slot.load(Ordering::Relaxed),
                SEAT.key.load(Ordering::Relaxed),
            );
        }
        let prev = {
            let mut last = super::lock_state(&STATE.last_notified_seat, "input.last_notified_seat");
            std::mem::replace(&mut *last, now)
        };
        let mut arrived = false;
        let mut removed = false;
        let mut arrival_path = None;
        let mut removal_path = None;
        let mut arrival_raw_handle = None;
        let mut removal_raw_handle = None;
        let staying_in_standby = !now.iter().any(|p| p.0)
            && matches!(topology(), Policy::Virtual(s) if s.is_pad_standby());
        let keeping_carrier =
            matches!(topology(), Policy::Virtual(s) if device::needs_carrier_anchor(&s));
        let old_standby_raw = if !keeping_carrier {
            device::set_standby_anchor(None);
            GLOBALS.raw_counters.clear_standby_handle()
        } else {
            0
        };
        if now.iter().any(|p| p.0) {
            if GLOBALS.xinput.was_standby.swap(false, Ordering::Relaxed) {
                let absent = GLOBALS
                    .xinput
                    .absent_by_pad
                    .each_ref()
                    .map(|a| a.load(Ordering::Relaxed));
                log!(
                    "input: seat transitioned from cloaked standby to connected controller (xinput_slot={:?}, hid_key={:#x}, standby_xinput_calls={}, total_xinput_calls={}, absent_by_pad={:?})",
                    now[0].1.checked_sub(1),
                    now[0].2,
                    GLOBALS.xinput.standby.load(Ordering::Relaxed),
                    GLOBALS.xinput.calls.load(Ordering::Relaxed),
                    absent,
                );
            }
        } else if !staying_in_standby {
            GLOBALS.xinput.was_standby.store(false, Ordering::Relaxed);
        }
        let all_prev_down = prev.iter().all(|p| !p.0);
        let all_now_down = now.iter().all(|p| !p.0);
        for (i, (&p_entry, &n_entry)) in prev.iter().zip(now.iter()).enumerate() {
            if p_entry == n_entry && !(i == 0 && !n_entry.0 && all_prev_down && all_now_down) {
                continue;
            }
            let (a, r) = classify_seat_change(p_entry, n_entry);
            if a {
                arrived = true;
                if arrival_path.is_none() {
                    arrival_path = device::cached_path_for(n_entry.2);
                }
                if arrival_raw_handle.is_none() {
                    arrival_raw_handle = device::raw_handle_for_hid(n_entry.2);
                }
            }
            if r && !staying_in_standby {
                removed = true;
                if removal_path.is_none() {
                    removal_path = device::cached_path_for(p_entry.2);
                }
                if removal_raw_handle.is_none() {
                    removal_raw_handle = device::raw_handle_for_hid(p_entry.2);
                }
            }
        }
        if old_standby_raw != 0 && Some(old_standby_raw) != arrival_raw_handle {
            removed = true;
            if removal_raw_handle.is_none() {
                removal_raw_handle = Some(old_standby_raw);
            }
        }
        DeviceChange {
            arrived,
            removed,
            arrival_path,
            removal_path,
            arrival_raw_handle,
            removal_raw_handle,
        }
    } else {
        DeviceChange {
            arrived: true,
            ..Default::default()
        }
    };
    if skipped() || !STATE.installed.load(Ordering::Relaxed) {
        return change;
    }
    device::forget_devices();
    hid::devices_changed();
    dinput::devices_changed();
    audio::devices_changed();
    wgi::devices_changed();
    gameinput::devices_changed();
    if !crate::watch::in_loader() {
        install_objects();
    }
    change
}

/// Into the log every 30 s in split screen: how the game read controllers and what the
/// copy's virtual input block currently holds.
pub fn log_summary() {
    if !shm::attached() {
        return;
    }
    // Windows.Gaming.Input not hooked yet (no controller in its lists before): again.
    if STATE.installed.load(Ordering::Relaxed) {
        wgi::install();
    }
    let xi = GLOBALS.xinput.take_diagnostics();
    let (calls, ok, err, active, absent, standby, reent, absent_by_pad) = (
        xi.calls,
        xi.ok,
        xi.err,
        xi.active,
        xi.absent,
        xi.standby,
        xi.reentrant,
        xi.absent_by_pad,
    );
    let (raw_kept, raw_drop, raw_list, winmm) = GLOBALS.raw_counters.take_diagnostics();
    let di = dinput::COUNTERS.reads.swap(0, Ordering::Relaxed);
    let (hid_own, hid_unplugged) = hid::take_counts();
    let hid_blocked = hid::take_blocked_writes();
    let wgi_reads = wgi::take_reads();
    let own_hid = primary_own_hid_read();
    let policy = policy();
    let unasked = match &policy {
        Policy::Virtual(s) => pad0_unasked(
            s.pad.connected,
            SEAT.at_ms.load(Ordering::Relaxed),
            GLOBALS.xinput.pad0_at_ms.load(Ordering::Relaxed),
            since_start_ms(),
        ),
        _ => None,
    };
    let unasked = unasked.map_or(String::new(), |(age, before)| {
        format!("; the game hasn't asked XInput for its controller 0 since this copy's controller came {age} s ago (it last asked {before} s before that, and looks again only on a change it notices itself)")
    });
    let state = match policy {
        Policy::Virtual(s) => format!(
            "Virtual(connected={}, standby={}, xinput_slot={:?}, hid_key={:#x}, pkt={}, btns={:#06x})",
            s.pad.connected,
            s.is_pad_standby(),
            s.pad.xinput_slot,
            s.pad.hid_key,
            s.pad.packet_number,
            s.pad.xinput_buttons(),
        ),
        Policy::BlockAll => "BlockAll".into(),
        Policy::PassThrough => "PassThrough".into(),
    };
    let real_pkt = GLOBALS.xinput.real_pkt[0].load(Ordering::Relaxed);
    let shm_fb = if GLOBALS
        .xinput
        .use_shm
        .iter()
        .any(|b| b.load(Ordering::Relaxed))
    {
        ", shm_fallback=true"
    } else {
        ""
    };
    let standby_note = if standby > 0 {
        format!(", {standby} standby")
    } else {
        String::new()
    };
    log!(
        "input: last 30 s: XInput {calls} calls ({ok} ok, {err} err, {active} active, {absent} absent [controllers 0-3: {}/{}/{}/{}]{standby_note}, {reent} nested, real_pkt={real_pkt}{shm_fb}), HID {hid_own} own/{hid_unplugged} unplugged/{hid_blocked} writes held back, RawInput HID {raw_kept} kept/{raw_drop} dropped (list={raw_list}), WinMM {winmm}, DirectInput {di}, WGI {wgi_reads} ({}); state={state}, own_hid={own_hid:#x}{unasked}",
        absent_by_pad[0],
        absent_by_pad[1],
        absent_by_pad[2],
        absent_by_pad[3],
        wgi::status()
    );
}

/// A split-screen copy whose seat got its controller while the game ran, when the game
/// asked XInput for its controller 0 before that but not since: it looked for controllers
/// at the wrong moment (the seat came just after) and hasn't looked again. The seat's
/// age and how long before it the game last asked, in seconds; None otherwise (no
/// controller, asked since, never asked: it reads controllers some other way, or the
/// seat is under 5 s old).
pub(super) fn pad0_unasked(
    connected: bool,
    seat_at_ms: u64,
    pad0_at_ms: u64,
    now_ms: u64,
) -> Option<(u64, u64)> {
    if !connected || seat_at_ms == 0 || pad0_at_ms == 0 || pad0_at_ms >= seat_at_ms {
        return None;
    }
    let age = now_ms.saturating_sub(seat_at_ms);
    (age >= 5000).then(|| (age / 1000, (seat_at_ms - pad0_at_ms).div_ceil(1000)))
}

/// The overlay closed: what was held for this opening goes.
pub fn hidden() {
    GLOBALS.overlay_hotkeys.reset_suppressed();
    cursor::reset_anchor_base();
    if STATE.installed.load(Ordering::Relaxed) {
        dinput::hidden();
        wgi::hidden();
        gameinput::hidden();
        hid::hidden();
    }
    log!("{}", take_held());
    log!("{}", take_reached());
}

/// The "held back" log line for the opening that ended, and a fresh start for the next.
pub(super) fn take_held() -> String {
    let (x, r, rk, rm) = GLOBALS.overlay_hold.take_held();
    let (d, h) = (
        dinput::COUNTERS.held.swap(0, Ordering::Relaxed),
        hid::take_held(),
    );
    format!(
        "input: held back while the overlay showed: {x} XInput reads, {r} raw-input reports, {rk} raw-input keyboard reports, {rm} raw-input mouse reports, {d} DirectInput reads, {h} HID reads"
    )
}

/// The "reached the game" log line for the opening that ended, and a fresh start for the
/// next (the counts, and the keys' and the cursor's state of it).
pub(super) fn take_reached() -> String {
    let [gk, gm, gp] = gameinput::take_reached();
    let (rk, rm, ks, cur) = GLOBALS.overlay_hold.take_reached();
    format!(
        "input: reached the game while the overlay showed: GameInput {gk} keyboard/{gm} mouse/{gp} controller readings, {rk} raw-input keyboard reports, {rm} raw-input mouse reports, {ks} key-state presses, {cur} cursor moves"
    )
}

/// A controller module loaded (`watch.rs`): GameInput and XInput at once in a game with
/// the overlay or input SHM on, DirectInput after hooks first installed.
/// Windows' sound device API loaded (mmdevapi.dll, watch.rs): in a copy in a pane, the
/// other players' controllers' sound devices are left out of what the game finds
/// (audio.rs). Hooked at once: games pick their sound devices at start.
pub fn audio_loaded() {
    if crate::window::in_pane() && !skipped() {
        audio::install();
    }
}

/// Handles late-loaded input DLLs (`hid.dll`, `combase.dll`, `windows.gaming.input.dll`).
pub fn module_loaded(name: &str) {
    let lower = name.to_ascii_lowercase();
    if matches!(lower.as_str(), "hid.dll" | "hid") {
        hid::module_loaded();
        return;
    }
    let early = (crate::ipc::enabled() || shm::attached()) && !skipped();
    if lower == "combase.dll" {
        if early || STATE.installed.load(Ordering::Relaxed) {
            wgi::hook_factory();
        }
        return;
    }
    if lower == "windows.gaming.input.dll" {
        // Loaded after the other hooks went in (a split-screen copy's go in when its
        // input block comes, often before the game starts on its controllers): without
        // this its reads stay unhooked, and every copy gets every controller.
        if early || STATE.installed.load(Ordering::Relaxed) {
            wgi::hook_factory();
            wgi::install();
        }
        return;
    }
    if lower.starts_with("gameinput") {
        if early {
            gameinput::module_loaded(&lower);
        }
        return;
    }
    if !STATE.installed.load(Ordering::Relaxed)
        && !(early
            && (XINPUT.contains(&lower.as_str())
                || matches!(lower.as_str(), "dinput8.dll" | "dinput.dll" | "winmm.dll")))
    {
        return;
    }
    let n = if XINPUT.contains(&lower.as_str()) {
        hook_xinput(&lower)
    } else if lower == "dinput8.dll" || lower == "dinput.dll" {
        // By its export alone: calling into it (DirectInput8Create) can't be done from
        // a load notification, where the loader lock is held and dinput8's own start-up
        // hasn't run.
        dinput::module_loaded()
    } else if lower == "winmm.dll" {
        joy::module_loaded()
    } else {
        return;
    };
    log!("input: {name} loaded, {n} hooked");
}
