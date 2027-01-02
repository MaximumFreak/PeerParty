//! HID handle verdict judging, lifecycle resets, and held/standby report buffers.

use super::*;

/// Whether handle `h` was unplugged for this copy (another player's controller).
pub(super) fn is_gone(h: usize) -> bool {
    if !STATE.gone_any.load(Ordering::Acquire) {
        return false;
    }
    let g = lock_state(&STATE.gone, "input.hid.gone");
    !g.is_empty() && g.contains(&h)
}

/// The overlay closed: the reports held for this opening go. In-flight cloaked standby
/// overlapped reads stay tracked so they still get resting bytes on completion.
pub fn hidden() {
    STATE.verdict_cache.epoch.fetch_add(1, Ordering::AcqRel);
    lock_state(&STATE.held, "input.hid.held").clear();
    let mut p = lock_state(&STATE.pending, "input.hid.pending");
    p.retain(|(_, _, _, standby)| *standby);
    STATE.pending_any.store(!p.is_empty(), Ordering::Release);
}

/// Controllers came or went (`HostMsg::DevicesChanged`): every device handle is judged
/// again at its next read, a handle unplugged for this copy too (it may be its own now).
pub fn devices_changed() {
    handle_cache_clear();
    STATE.verdict_cache.epoch.fetch_add(1, Ordering::AcqRel);
    lock_state(&STATE.known, "input.hid.known").clear();
    STATE.known_any.store(false, Ordering::Release);
    lock_state(&STATE.standby_rest, "input.hid.standby_rest").clear();
    let n = {
        let mut g = lock_state(&STATE.gone, "input.hid.gone");
        let n = g.len();
        g.clear();
        STATE.gone_any.store(false, Ordering::Release);
        n
    };
    if n > 0 {
        log!(
            "input: controllers changed: {n} HID handle(s) unplugged for this copy are judged again at their next read"
        );
    }
}

/// A fresh CreateFile returned handle `h`: drop any stale entry from an earlier closed
/// handle that happened to share the same numeric value.
pub(in crate::input) fn reopened(h: usize) {
    let mut touched = handle_cache_remove(h).is_some();
    if STATE.gone_any.load(Ordering::Acquire) {
        let mut g = lock_state(&STATE.gone, "input.hid.gone");
        let before = g.len();
        g.retain(|k| *k != h);
        touched |= g.len() != before;
        STATE.gone_any.store(!g.is_empty(), Ordering::Release);
    }
    if STATE.known_any.load(Ordering::Acquire) {
        let mut k = lock_state(&STATE.known, "input.hid.known");
        let before = k.len();
        k.retain(|(handle, _)| *handle != h);
        touched |= k.len() != before;
        STATE.known_any.store(!k.is_empty(), Ordering::Release);
    }
    {
        let mut last = lock_state(&STATE.last_read, "input.hid.last_read");
        let before = last.len();
        last.retain(|(k, _)| *k != h);
        touched |= last.len() != before;
    }
    {
        let mut held = lock_state(&STATE.held, "input.hid.held");
        let before = held.len();
        held.retain(|(k, _)| *k != h);
        touched |= held.len() != before;
    }
    {
        let mut rest = lock_state(&STATE.standby_rest, "input.hid.standby_rest");
        let before = rest.len();
        rest.retain(|(k, _)| *k != h);
        touched |= rest.len() != before;
    }
    if STATE.pending_any.load(Ordering::Acquire) {
        let mut p = lock_state(&STATE.pending, "input.hid.pending");
        let before = p.len();
        p.retain(|(_, k, _, _)| *k != h);
        touched |= p.len() != before;
        STATE.pending_any.store(!p.is_empty(), Ordering::Release);
    }
    if touched || verdict_cache_has_handle_or_writer(h) {
        STATE.verdict_cache.epoch.fetch_add(1, Ordering::AcqRel);
    }
}

/// Whether `h` is a HID device (not a file, pipe or console, and hid.dll answers for
/// it), and what it is.
pub(super) fn device_of(h: usize) -> Option<device::Hid> {
    {
        let mut known = lock_state(&STATE.known, "input.hid.known");
        if let Some(i) = known.iter().position(|(k, _)| *k == h) {
            let hid = known.get(i).and_then(|&(_, d)| d);
            // Most recently used last: the one dropped when full is the longest unread.
            let last = known.len().saturating_sub(1);
            if i != last
                && let Some(e) = known.remove(i)
            {
                known.push_back(e);
            }
            return hid;
        }
    }
    // A file, pipe or the console: not a device, and not kept in `KNOWN` (a game reads
    // thousands of files; `HANDLE_CACHE` remembers them lock-free until closed).
    if classify_handle(h) != HandleKind::Hid {
        return None;
    }
    let is_hid = module("hid.dll")
        .and_then(|m| proc_addr(m, c"HidD_GetAttributes".as_ptr().cast()))
        .is_some_and(|f| {
            // SAFETY: `HidD_GetAttributes` matches the declared extern "system" signature.
            let get: unsafe extern "system" fn(usize, *mut [u32; 3]) -> u8 =
                unsafe { std::mem::transmute(f) };
            let mut attrs = [12u32, 0, 0];
            // SAFETY: `attrs` is a valid 12-byte `HIDD_ATTRIBUTES` buffer with `Size = 12`.
            unsafe { get(h, &mut attrs) != 0 }
        });
    let d = if is_hid { device::of_handle(h) } else { None };
    {
        let mut known = lock_state(&STATE.known, "input.hid.known");
        if known.len() >= KNOWN_MAX {
            known.pop_front();
        }
        known.push_back((h, d));
        STATE.known_any.store(true, Ordering::Release);
    }
    // Not under `KNOWN`: placing a handle opened before the hook (`may_unplug`) opens
    // the HID devices present, and an open forgets what was known of its handle value
    // (`reopened`), which takes `KNOWN` again (this thread waited on itself for good).
    if let Some(d) = d {
        let what = match super::super::topology() {
            Policy::Virtual(snap) if device::is_standby_handle(h, &d, &snap) => {
                "cloaked &IG_ standby anchor: reads at rest until a controller claims this seat"
            }
            Policy::Virtual(snap)
                if device::is_others(&d, &snap) && device::may_unplug_for(h, &d, &snap) =>
            {
                "a controller that isn't this copy's: unplugged for this copy"
            }
            Policy::Virtual(snap) if device::is_others(&d, &snap) => {
                "a controller that isn't this copy's, but an unmapped XInput controller's HID side (or one the hook can't place): as it is"
            }
            Policy::Virtual(_) if d.controller && crate::overlay::pads_held_back() => {
                "this copy's own controller: held at a report while the overlay has the controllers"
            }
            Policy::Virtual(_) if d.controller => "this copy's own controller: as it is",
            Policy::Virtual(_) => "not a controller: as it is",
            _ => "held at its first report while the overlay has the controllers",
        };
        log!(
            "input: the game reads HID {:04x}:{:04x} directly (handle {h:#x}): {what}",
            d.vid,
            d.pid
        );
    }
    d
}

/// What a read from `h` gets now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Read {
    /// The device's own report.
    Real,
    /// The first report read while the overlay has the controllers.
    Held,
    /// Cloaked `&IG_` standby anchor while unseated: neutral resting report, zero live input.
    Standby,
    /// Nothing: another player's controller, unplugged for this split-screen copy.
    Unplugged,
}

fn mark_gone_unplugged(h: usize) {
    let mut g = lock_state(&STATE.gone, "input.hid.gone");
    if !g.contains(&h) && g.len() < 64 {
        g.push(h);
    }
    STATE.gone_any.store(true, Ordering::Release);
    STATE
        .counters
        .unplugged_reads
        .fetch_add(1, Ordering::Relaxed);
}

pub(super) fn judge(h: usize) -> Read {
    if super::super::in_xinput() {
        return Read::Real;
    }
    if !STATE.counters.dll_loaded.load(Ordering::Acquire)
        && !STATE.gone_any.load(Ordering::Acquire)
        && !STATE.known_any.load(Ordering::Acquire)
        && !device::opened_any()
    {
        return Read::Real;
    }
    // Fast path: disk files, pipes, and console handles (`GetFileType != 0`) are never
    // HID controllers; bypass all HID checks, mutexes, and SHM snapshot copies on asset I/O.
    let hc_epoch = STATE.handle_cache.epoch.load(Ordering::Acquire);
    if classify_handle(h) != HandleKind::Hid {
        return Read::Real;
    }
    if device::is_wine_xinput_thread() || device::is_winexinput_handle(h) {
        return Read::Real;
    }
    let epoch = STATE.verdict_cache.epoch.load(Ordering::Acquire);
    let pol = policy();
    let stamp = verdict_stamp(&pol);
    if let Some(st) = stamp
        && let Some((r, own_key)) = verdict_cache_get(h, epoch, st)
    {
        if own_key != 0 {
            super::super::note_own_hid_read(own_key);
            STATE.counters.own_reads.fetch_add(1, Ordering::Relaxed);
        } else if r == Read::Unplugged {
            STATE
                .counters
                .unplugged_reads
                .fetch_add(1, Ordering::Relaxed);
        }
        return r;
    }
    if is_gone(h) {
        // Leaving split screen (PassThrough) or seat change making this handle our own
        // plugs it back in.
        let topo_override = if matches!(pol, Policy::BlockAll) {
            Some(super::super::topology())
        } else {
            None
        };
        let topo = topo_override.as_ref().unwrap_or(&pol);
        if matches!(topo, Policy::PassThrough) {
            let mut g = lock_state(&STATE.gone, "input.hid.gone");
            g.retain(|k| *k != h);
            STATE.gone_any.store(!g.is_empty(), Ordering::Release);
        } else {
            let own = match (topo, device_of(h)) {
                (Policy::Virtual(snap), Some(d)) => device::is_own(&d, snap).then_some(d),
                _ => None,
            };
            let Some(d) = own else {
                STATE
                    .counters
                    .unplugged_reads
                    .fetch_add(1, Ordering::Relaxed);
                if let Some(st) = stamp
                    && STATE.verdict_cache.epoch.load(Ordering::Acquire) == epoch
                    && STATE.handle_cache.epoch.load(Ordering::Acquire) == hc_epoch
                {
                    verdict_cache_put(h, epoch, hc_epoch, st, Read::Unplugged, 0);
                }
                return Read::Unplugged;
            };
            let mut g = lock_state(&STATE.gone, "input.hid.gone");
            g.retain(|k| *k != h);
            STATE.gone_any.store(!g.is_empty(), Ordering::Release);
            drop(g);
            log!(
                "input: HID {:04x}:{:04x} (handle {h:#x}) is this copy's own controller now: plugged back in",
                d.vid,
                d.pid
            );
        }
    }
    let (r, own_key) = match pol {
        Policy::PassThrough => (Read::Real, 0),
        Policy::BlockAll => {
            let r = match (device_of(h), super::super::seat_or_nothing()) {
                // A split-screen copy: another player's controller stays unplugged (except the
                // cloaked standby anchor which stays at rest), and only its own is held.
                (Some(d), Some(seat)) if device::is_standby_handle(h, &d, &seat) => Read::Standby,
                (Some(d), Some(seat))
                    if device::is_others(&d, &seat) && device::may_unplug_for(h, &d, &seat) =>
                {
                    mark_gone_unplugged(h);
                    Read::Unplugged
                }
                (Some(d), Some(_)) if !d.controller => Read::Real,
                (Some(_), _) => Read::Held,
                (None, _) => Read::Real,
            };
            (r, 0)
        }
        Policy::Virtual(snap) => {
            let Some(d) = device_of(h) else {
                if let Some(st) = stamp
                    && STATE.verdict_cache.epoch.load(Ordering::Acquire) == epoch
                    && STATE.handle_cache.epoch.load(Ordering::Acquire) == hc_epoch
                {
                    verdict_cache_put(h, epoch, hc_epoch, st, Read::Real, 0);
                }
                return Read::Real;
            };
            let own_key = device::own_hid_key(&d, &snap);
            let (r, why) = if own_key != 0 {
                super::super::note_own_hid_read(own_key);
                STATE.counters.own_reads.fetch_add(1, Ordering::Relaxed);
                (Read::Real, "this copy's own controller")
            } else if !d.controller {
                (Read::Real, "not a game controller")
            } else if device::is_standby_handle(h, &d, &snap) {
                (Read::Standby, "cloaked &IG_ standby anchor at rest")
            } else if device::may_unplug_for(h, &d, &snap) {
                mark_gone_unplugged(h);
                (
                    Read::Unplugged,
                    if snap.any_pad_connected() {
                        "another player's controller"
                    } else {
                        "a controller, while this copy has none of its own yet"
                    },
                )
            } else {
                (
                    Read::Real,
                    "not this copy's, but the hook can't place which physical device it is",
                )
            };
            note_read(h, &d, r, why);
            (r, own_key)
        }
    };
    if let Some(st) = stamp
        && STATE.verdict_cache.epoch.load(Ordering::Acquire) == epoch
        && STATE.handle_cache.epoch.load(Ordering::Acquire) == hc_epoch
    {
        verdict_cache_put(h, epoch, hc_epoch, st, r, own_key);
    }
    r
}

/// Into the log when handle `h` (device `d`) starts reading as `r`, and why.
fn note_read(h: usize, d: &device::Hid, r: Read, why: &str) {
    let mut last = lock_state(&STATE.last_read, "input.hid.last_read");
    match last.iter_mut().find(|(k, _)| *k == h) {
        Some((_, was)) if *was == r => return,
        Some((_, was)) => *was = r,
        None => {
            if last.len() >= 64 {
                last.pop_front();
            }
            last.push_back((h, r));
        }
    }
    drop(last);
    let how = match r {
        Read::Real => "as it is",
        Read::Held => "held still",
        Read::Standby => "at rest (cloaked standby)",
        Read::Unplugged => "unplugged",
    };
    let opened = match device::opened_seen(h) {
        Some(_) => "opened where the hook saw it",
        None => "opened before the hook could see it",
    };
    log!(
        "input: HID {:04x}:{:04x} (handle {h:#x}, {opened}) now reads {how}: {why}",
        d.vid,
        d.pid
    );
}

/// Upper bound on a single cached HID input report.
const MAX_HID_REPORT: usize = 64 * 1024;

pub(super) fn hold(h: usize, buf: *mut u8, n: u32) {
    let len = n as usize;
    if buf.is_null()
        || len == 0
        || len > MAX_HID_REPORT
        || !crate::sys::read::readable(buf as usize, len)
    {
        return;
    }
    let fresh = crate::overlay::hid_reports_fresh();
    let mut held = lock_state(&STATE.held, "input.hid.held");
    match held.iter_mut().find(|(k, _)| *k == h) {
        Some((_, r)) if fresh => {
            // SAFETY: `readable(buf, len)` succeeded and `len <= MAX_HID_REPORT`.
            if let Some(src) = unsafe { crate::sys::ffi::bounded_bytes(buf, len, MAX_HID_REPORT) } {
                r.clear();
                r.extend_from_slice(src);
            }
        }
        Some((_, r)) => {
            let copy_len = r.len().min(len);
            // SAFETY: `buf` is valid for `len` writable bytes (completed read buffer) and
            // `r` holds at least `copy_len` bytes.
            unsafe {
                std::ptr::copy_nonoverlapping(r.as_ptr(), buf, copy_len);
                if copy_len < len {
                    std::ptr::write_bytes(buf.add(copy_len), 0, len - copy_len);
                }
            }
        }
        None => {
            // SAFETY: `readable(buf, len)` succeeded and `len <= MAX_HID_REPORT`.
            let Some(src) = (unsafe { crate::sys::ffi::bounded_bytes(buf, len, MAX_HID_REPORT) })
            else {
                return;
            };
            if held.len() >= 64 {
                held.pop_front();
            }
            held.push_back((h, src.to_vec()));
        }
    }
}

/// Copies `h`'s held report into `buf` (room for `len`): its size, or None when there's
/// none yet or it doesn't fit.
///
/// # Safety
/// `buf` holds `len` bytes.
pub(super) unsafe fn serve_held(h: usize, buf: *mut u8, len: u32) -> Option<u32> {
    if buf.is_null() {
        return None;
    }
    let held = lock_state(&STATE.held, "input.hid.held");
    let (_, r) = held.iter().find(|(k, _)| *k == h)?;
    if r.is_empty() || r.len() > len as usize {
        return None;
    }
    // SAFETY: Caller guarantees `buf` holds `len` writable bytes and `r.len() <= len`.
    unsafe { std::ptr::copy_nonoverlapping(r.as_ptr(), buf, r.len()) };
    Some(r.len() as u32)
}

/// Copies `h`'s cached neutral resting HID input report directly into `buf` (room for
/// `len`) without cloning a `Vec<u8>` on every read. Builds and caches the report
/// outside the lock on first miss.
///
/// When `zero_tail` is `false`, returns `None` if the report is empty or exceeds `len`.
/// When `zero_tail` is `true`, copies `min(report.len(), len)` bytes and zeroes any
/// trailing bytes up to `len`.
///
/// # Safety
/// `buf` must be writable for `len` bytes.
unsafe fn copy_standby_rest(h: usize, buf: *mut u8, len: u32, zero_tail: bool) -> Option<u32> {
    if buf.is_null() || len == 0 {
        return None;
    }
    let write_from = |r: &[u8]| -> Option<u32> {
        let cap = len as usize;
        if !zero_tail {
            if r.is_empty() || r.len() > cap {
                return None;
            }
            // SAFETY: Caller guarantees `buf` holds `len` writable bytes and `r.len() <= cap`.
            unsafe { std::ptr::copy_nonoverlapping(r.as_ptr(), buf, r.len()) };
            Some(r.len() as u32)
        } else {
            let copy_len = r.len().min(cap);
            // SAFETY: Caller guarantees `buf` holds `len` writable bytes.
            unsafe {
                if copy_len > 0 {
                    std::ptr::copy_nonoverlapping(r.as_ptr(), buf, copy_len);
                }
                if copy_len < cap {
                    std::ptr::write_bytes(buf.add(copy_len), 0, cap - copy_len);
                }
            }
            Some(copy_len as u32)
        }
    };
    {
        let cache = lock_state(&STATE.standby_rest, "input.hid.standby_rest");
        if let Some((_, r)) = cache.iter().find(|(k, _)| *k == h) {
            return write_from(r);
        }
    }
    let built = device::build_rest_report(h)?;
    let mut cache = lock_state(&STATE.standby_rest, "input.hid.standby_rest");
    if let Some((_, r)) = cache.iter().find(|(k, _)| *k == h) {
        return write_from(r);
    }
    if cache.len() >= 64 {
        cache.pop_front();
    }
    cache.push_back((h, built));
    cache.back().and_then(|(_, r)| write_from(r))
}

/// Copies `h`'s neutral resting standby report into `buf` (room for `len`).
///
/// # Safety
/// `buf` holds `len` bytes.
pub(super) unsafe fn serve_standby_rest(h: usize, buf: *mut u8, len: u32) -> Option<u32> {
    // SAFETY: Caller guarantees `buf` holds `len` writable bytes.
    unsafe { copy_standby_rest(h, buf, len, false) }
}

/// Overwrites a completed read buffer `buf[..n]` on standby handle `h` with its neutral
/// resting report (zeroing any trailing bytes), so another player's live inputs never leak.
pub(super) fn overwrite_standby_rest(h: usize, buf: *mut u8, n: u32) {
    if buf.is_null() || n == 0 {
        return;
    }
    // SAFETY: `buf` is a completed read buffer writable for `n` bytes.
    if unsafe { copy_standby_rest(h, buf, n, true) }.is_none() {
        // SAFETY: `buf` is a completed read buffer writable for `n` bytes.
        unsafe { std::ptr::write_bytes(buf, 0, n as usize) };
    }
}
