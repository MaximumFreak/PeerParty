//! `IRawGameController` identity resolution (`NonRoamableId` -> `wgi_id`/`hid_inst`)
//! and `GetCurrentReading` hook with axis rest-position learning.

use super::super::{GLOBALS, Policy, first_use, module, policy, proc_addr, release, slot};
use super::abi::{
    IID_IRAW_GAME_CONTROLLER2, add_ref_raw, get_weak_ref, query_interface_raw, weak_ref_alive,
};
use super::gamepad::wgi_buttons;
use super::state::{MAX_HELD_RAW, RawMeta, Rest, STATE, held_axis, own_pad};
use crate::log;

/// Extracts a `hid_instance_key` from a WinRT `IRawGameController2::NonRoamableId` string
/// (e.g. `HID\VID_045E&PID_028E&IG_00\7&1234&0&0000` or `\\?\HID#VID_...#...#{guid}`).
pub(super) fn hid_key_from_non_roamable(vid: u16, pid: u16, non_roamable: &str) -> u64 {
    let trimmed = non_roamable.trim();
    if trimmed.is_empty() {
        return 0;
    }
    if let Some(k) = peerparty_protocol::input_shm::hid_instance_key(vid, pid, trimmed) {
        return k;
    }
    // WinRT `NonRoamableId` commonly uses backslashes (`HID\VID_...&IG_00\7&...&0000`)
    // instead of device-interface `#` delimiters.
    let normalized = trimmed.replace('\\', "#");
    if let Some(k) = peerparty_protocol::input_shm::hid_instance_key(vid, pid, &normalized) {
        return k;
    }
    // Some drivers prefix with `{guid}\HID\...` or `USB\...`; locate an embedded `HID\` segment.
    let lower = trimmed.to_ascii_lowercase();
    if let Some(at) = lower.find("hid\\").or_else(|| lower.find("hid#"))
        && let Some(slice) = trimmed.get(at..)
    {
        let tail = slice.replace('\\', "#");
        if let Some(k) = peerparty_protocol::input_shm::hid_instance_key(vid, pid, &tail) {
            return k;
        }
    }
    0
}

/// Reads and caches `(vid, pid, wgi_id, hid_inst)` for `IRawGameController` object `raw`,
/// validating liveness via `IWeakReference` on cache hit to guard against COM pointer reuse.
fn raw_meta_of(raw: usize) -> Option<RawMeta> {
    STATE.raw_meta.get_or_query(
        raw,
        // SAFETY: `wr` is a live `IWeakReference` cached in `STATE.raw_meta`.
        |wr| unsafe { add_ref_raw(wr) },
        // SAFETY: `wr` is a live `IWeakReference` cached in `STATE.raw_meta`.
        |wr| unsafe { weak_ref_alive(wr) },
        // SAFETY: `wr` is a live `IWeakReference` cached in `STATE.raw_meta`.
        |wr| unsafe { release(wr) },
        // SAFETY: `obj` is a live `IRawGameController` COM object pointer.
        |obj| unsafe { get_weak_ref(obj) },
        // SAFETY: `obj` is a live `IRawGameController` COM object pointer.
        |obj| unsafe { query_raw_meta(obj) },
    )
}

/// Queries VID, PID, and `NonRoamableId` metadata from a live `IRawGameController` pointer.
///
/// # Safety
/// `raw` must be a valid, live `IRawGameController` COM interface pointer.
unsafe fn query_raw_meta(raw: usize) -> Option<RawMeta> {
    // SAFETY: Caller guarantees `raw` is a live `IRawGameController`; slots 9 and 10 are `get_HardwareProductId` / `get_HardwareVendorId`.
    let get_pid: unsafe extern "system" fn(usize, *mut u16) -> i32 =
        unsafe { std::mem::transmute(slot(raw, 9)) };
    // SAFETY: Caller guarantees `raw` is a live `IRawGameController`; slot 10 is `get_HardwareVendorId`.
    let get_vid: unsafe extern "system" fn(usize, *mut u16) -> i32 =
        unsafe { std::mem::transmute(slot(raw, 10)) };
    let (mut vid, mut pid) = (0u16, 0u16);
    // SAFETY: `raw` is live and `&mut vid` / `&mut pid` are valid writable `u16` out-pointers.
    if unsafe { get_vid(raw, &mut vid) } < 0 || unsafe { get_pid(raw, &mut pid) } < 0 {
        return None;
    }
    let mut nrid = String::new();
    // SAFETY: `raw` is a live COM object pointer.
    let raw2 = unsafe { query_interface_raw(raw, &IID_IRAW_GAME_CONTROLLER2) };
    if raw2 != 0 {
        // SAFETY: `raw2` is a live `IRawGameController2`; slot 7 is `get_NonRoamableId`.
        let get_id: unsafe extern "system" fn(usize, *mut usize) -> i32 =
            unsafe { std::mem::transmute(slot(raw2, 7)) };
        let mut hs = 0usize;
        // SAFETY: `raw2` is live and `&mut hs` is a valid writable `HSTRING` out-pointer.
        if unsafe { get_id(raw2, &mut hs) } >= 0
            && hs != 0
            && let Some(combase) = module("combase.dll")
        {
            type GetBuf = unsafe extern "system" fn(usize, *mut u32) -> *const u16;
            type DelStr = unsafe extern "system" fn(usize) -> i32;
            if let (Some(buf_a), Some(del_a)) = (
                proc_addr(combase, c"WindowsGetStringRawBuffer".as_ptr().cast()),
                proc_addr(combase, c"WindowsDeleteString".as_ptr().cast()),
            ) {
                // SAFETY: `buf_a` was resolved from `combase.dll!WindowsGetStringRawBuffer`.
                let get_buf: GetBuf = unsafe { std::mem::transmute(buf_a) };
                // SAFETY: `del_a` was resolved from `combase.dll!WindowsDeleteString`.
                let del_str: DelStr = unsafe { std::mem::transmute(del_a) };
                let mut len = 0u32;
                // SAFETY: `hs` is a valid `HSTRING` returned by `get_NonRoamableId`.
                let ptr = unsafe { get_buf(hs, &mut len) };
                if !ptr.is_null() && len > 0 {
                    // SAFETY: `WindowsGetStringRawBuffer` guarantees `ptr` is valid for `len` UTF-16 code units until `WindowsDeleteString`.
                    nrid = String::from_utf16_lossy(unsafe {
                        std::slice::from_raw_parts(ptr, len as usize)
                    });
                }
                // SAFETY: `hs` is owned by this function and released once after reading its buffer.
                unsafe { del_str(hs) };
            }
        }
        // SAFETY: `raw2` is a live `IRawGameController2` returned by `QueryInterface`.
        unsafe { release(raw2) };
    }
    let wgi_id = if nrid.trim().is_empty() {
        0
    } else {
        peerparty_protocol::input_shm::wgi_stable_id(&nrid, vid, pid, 0)
    };
    let hid_inst = hid_key_from_non_roamable(vid, pid, &nrid);
    Some(RawMeta {
        vid,
        pid,
        wgi_id,
        hid_inst,
    })
}

fn record_rest_samples(rest: &mut Vec<(usize, Vec<Rest>)>, this: usize, now: &[f64]) -> bool {
    let idx = match rest.iter().position(|(c, _)| *c == this) {
        Some(i) => i,
        None if rest.len() < 16 => {
            let i = rest.len();
            rest.push((this, vec![Rest::default(); now.len()]));
            i
        }
        None => return false,
    };
    let Some((_, r)) = rest.get_mut(idx) else {
        return false;
    };
    if r.len() != now.len() {
        return false;
    }
    for (r, v) in r.iter_mut().zip(now) {
        r.saw(*v);
    }
    true
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn raw_reading(
        this: usize,
        n_buttons: u32,
        buttons: *mut u8,
        n_switches: u32,
        switches: *mut i32,
        n_axes: u32,
        axes: *mut f64,
        timestamp: *mut u64,
    ) -> i32 {
        let Some(h) = STATE.detours.raw.get() else { return -1 };
        // SAFETY: Forwards the caller's `IRawGameController::GetCurrentReading` arguments verbatim.
        let hr = unsafe {
            h.call(
                this, n_buttons, buttons, n_switches, switches, n_axes, axes, timestamp,
            )
        };
        if hr < 0 {
            return hr;
        }
        let p = policy();
        if matches!(p, Policy::PassThrough) {
            if !axes.is_null()
                && n_axes > 0
                && n_axes <= 64
                && let Some(mut rest) = STATE.rest.try_lock()
            {
                // SAFETY: `axes` is non-null and holds `n_axes` `f64` values per `GetCurrentReading`.
                let now = unsafe { std::slice::from_raw_parts(axes, n_axes as usize) };
                if record_rest_samples(&mut rest, this, now) {
                    STATE.rest_gen.fetch_add(1, std::sync::atomic::Ordering::Release);
                }
            }
            return hr;
        }
        if let Policy::Virtual(snap) = p {
            first_use(
                &GLOBALS.api_usage.wgi_raw,
                "Windows.Gaming.Input raw controllers (its own reads as it is, the others at rest)",
            );
            if snap.any_pad_connected() {
                // Deterministic match first across ALL 0..8 assigned pads: check `wgi_id`
                // (including >4 Xbox/GIP overflow pads) AND `hid_inst` from `NonRoamableId`.
                // Only reject deterministically when every connected pad has a `wgi_id` AND
                // `meta.wgi_id != 0` — serial-keyed HID pads carry `hid_key != hid_inst` and
                // mixed multi-pad seats must fall through to `STATE.raws.learn`.
                let mut deterministic_reject = false;
                if let Some(meta) = raw_meta_of(this)
                    && (meta.wgi_id != 0 || meta.hid_inst != 0)
                {
                    if snap.port_for_wgi(meta.wgi_id).is_some()
                        || snap.port_for_hid(meta.hid_inst).is_some()
                    {
                        crate::log_throttled!(1, |_| {
                            log!(
                                "input: Windows.Gaming.Input raw controller {this:#x} ({:04x}:{:04x}) matched this copy deterministically via NonRoamableId",
                                meta.vid,
                                meta.pid
                            );
                        });
                        return hr;
                    }
                    let all_wgi_ident = meta.wgi_id != 0
                        && (0..snap.effective_pad_count())
                            .all(|i| snap.pad_at(i).is_none_or(|p| !p.connected || p.wgi_id != 0));
                    if all_wgi_ident {
                        deterministic_reject = true;
                    }
                }
                if !deterministic_reject {
                    // Fallback correlation when `hid_key == 0` or `NonRoamableId` is non-HID:
                    // combine button count, D-pad/switch state, and stick-deflection bit so
                    // sticks/d-pad learn too and two players pressing different inputs don't collide.
                    let pad = own_pad(&snap);
                    let own_btns = pad.xinput_buttons();
                    let own_down = (wgi_buttons(own_btns) & !0x03C0).count_ones(); // non-dpad buttons
                    let own_dpad = u32::from((own_btns & 0x000F) != 0);
                    let own_axis = u32::from(
                        pad.thumb_lx.unsigned_abs() > 14_000
                            || pad.thumb_ly.unsigned_abs() > 14_000
                            || pad.thumb_rx.unsigned_abs() > 14_000
                            || pad.thumb_ry.unsigned_abs() > 14_000,
                    );
                    let own_sig = (own_down & 0x3F) | (own_dpad << 8) | (own_axis << 9);

                    let real_down = if buttons.is_null() || n_buttons > 1024 {
                        0
                    } else {
                        // SAFETY: `buttons` is non-null and holds `n_buttons` bytes per `GetCurrentReading`.
                        unsafe { std::slice::from_raw_parts(buttons, n_buttons as usize) }
                            .iter()
                            .filter(|b| **b != 0)
                            .count() as u32
                    };
                    let real_dpad = if switches.is_null() || n_switches == 0 || n_switches > 16 {
                        0
                    } else {
                        u32::from(
                            // SAFETY: `switches` is non-null and holds `n_switches` `i32` values per `GetCurrentReading`.
                            unsafe { std::slice::from_raw_parts(switches, n_switches as usize) }
                                .iter()
                                .any(|&s| s != 0),
                        )
                    };
                    let real_axis = if axes.is_null() || n_axes == 0 || n_axes > 64 {
                        0
                    } else {
                        // SAFETY: `axes` is non-null and holds `n_axes` `f64` values per `GetCurrentReading`.
                        let s = unsafe { std::slice::from_raw_parts(axes, n_axes as usize) };
                        u32::from(s.iter().take(4).any(|&v| (v - 0.5).abs() > 0.42))
                    };
                    let real_sig = (real_down & 0x3F) | (real_dpad << 8) | (real_axis << 9);
                    if own_sig != 0 || real_sig != 0 {
                        STATE.raws.learn(this, real_sig, own_sig);
                    }
                    if STATE.raws.is(this) == Some(true) {
                        return hr;
                    }
                }
            }
        }
        if !buttons.is_null() {
            // SAFETY: `buttons` is non-null and writable for `n_buttons` bytes per `GetCurrentReading`.
            unsafe { std::ptr::write_bytes(buttons, 0, n_buttons as usize) };
        }
        if !switches.is_null() {
            // SAFETY: `switches` is non-null and writable for `n_switches` `i32` values per `GetCurrentReading`.
            unsafe { std::ptr::write_bytes(switches, 0, n_switches as usize) };
        }
        if !axes.is_null() && n_axes > 0 && n_axes <= 64 {
            // SAFETY: `axes` is non-null and writable for `n_axes` `f64` values per `GetCurrentReading`.
            let now = unsafe { std::slice::from_raw_parts_mut(axes, n_axes as usize) };
            // Read under `axes`, locking `rest` only when `rest_gen` has advanced since this
            // controller's held baseline was last resolved (or on first sight / axis-count change).
            let mut held = super::super::lock_state(&STATE.axes, "wgi::axes");
            let at = match held.iter().position(|(c, _, _)| *c == this) {
                Some(i) if held.get(i).is_some_and(|e| e.1.len() == now.len()) => i,
                Some(i) => {
                    // Pointer reused for a controller with a different axis count: refresh
                    // the baseline instead of leaking live axes.
                    if let Some(entry) = held.get_mut(i) {
                        entry.1 = now.to_vec();
                        entry.2 = 0;
                    }
                    i
                }
                None => {
                    // A game that makes a new controller object for each read can't grow the
                    // list without end: the oldest goes.
                    if held.len() >= MAX_HELD_RAW {
                        held.remove(0);
                    }
                    held.push((this, now.to_vec(), 0));
                    held.len() - 1
                }
            };
            if let Some((_, cached, settled_gen)) = held.get_mut(at) {
                let cur_gen = STATE.rest_gen.load(std::sync::atomic::Ordering::Acquire);
                if *settled_gen != cur_gen {
                    let rest = STATE.rest.lock();
                    let learnt = rest
                        .iter()
                        .find(|(c, r)| *c == this && r.len() == now.len())
                        .map(|(_, r)| r);
                    for (i, v) in cached.iter_mut().enumerate() {
                        let known_rest = learnt.and_then(|r| r.get(i)).and_then(Rest::rest);
                        *v = held_axis(known_rest, *v);
                    }
                    *settled_gen = cur_gen;
                }
                if cached.len() == now.len() {
                    now.copy_from_slice(cached);
                }
            }
        }
        hr
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_rest_samples_deduplicates_updates_and_respects_cap() {
        let mut rest = Vec::new();
        assert!(record_rest_samples(&mut rest, 1, &[0.5, 0.25]));
        assert_eq!(rest.len(), 1);
        assert_eq!(rest[0].0, 1);
        assert_eq!(rest[0].1.len(), 2);

        // Updating the same pointer must reuse its existing slot without duplicating.
        assert!(record_rest_samples(&mut rest, 1, &[0.5, 0.25]));
        assert_eq!(rest.len(), 1);

        // Same pointer with mismatched axis count does not allocate a duplicate slot.
        assert!(!record_rest_samples(&mut rest, 1, &[0.1, 0.2, 0.3]));
        assert_eq!(rest.len(), 1);
        assert_eq!(rest[0].1.len(), 2);

        // Fill up to the 16-entry cap; a 17th distinct pointer is ignored.
        for ptr in 2..=16 {
            assert!(record_rest_samples(&mut rest, ptr, &[0.0]));
        }
        assert_eq!(rest.len(), 16);
        assert!(!record_rest_samples(&mut rest, 17, &[0.0]));
        assert_eq!(rest.len(), 16);
        assert!(!rest.iter().any(|(c, _)| *c == 17));
    }
}
