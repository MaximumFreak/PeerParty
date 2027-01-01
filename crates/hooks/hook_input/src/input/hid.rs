//! HID devices read directly (SDL's HIDAPI, the way SDL games read PlayStation and
//! Switch pads): while the overlay has the controllers (`Policy::BlockAll`), each read
//! from a HID device hands back the first report read after it opened, over and over;
//! when it opened with a button down (`overlay::hid_reports_fresh`), the first one read
//! once that button is up, the reports before it passing as they are (held with it down,
//! the game would read it held the whole time and press what it's on again and again).
//! In a split-screen copy (`Policy::Virtual`) its own controller (`device::is_own`) is
//! read as it is, and another player's game controller reads as unplugged
//! (ERROR_DEVICE_NOT_CONNECTED, at once): the game lets it go, and can't open it again
//! (`device::refuse_open`). It used to be held at its first report too, and a stick
//! that was off-centre then stayed that way in this copy for good.
//!
//! `ReadFile` and `ReadFileEx` are hooked here (and the writes: `WriteFile`,
//! `WriteFileEx`, HID's control codes); `GetOverlappedResult(Ex)` completions arrive
//! through the shared `crate::overlapped` dispatcher (`on_overlapped_result`), breaking
//! the old cycle between `net::ipfwd` and `padblock`. An overlapped read held still is
//! the device's own read, its report swapped for the held one when it completes: never
//! answered at once, or a loop reading until nothing is left (HIDAPI's) never ends. One
//! completed through a completion port isn't seen, and gets the device's own report.
//!
//! ## Lock Discipline
//! `HidState` owns seven leaf mutexes (`known`, `gone`, `held`, `standby_rest`, `pending`,
//! `ex_pending`, `last_read`):
//! - Never nest any two `HidState` locks, and never hold a `HidState` lock across Win32
//!   file/HID I/O (`ReadFile`, `ReadFileEx`, `WriteFile`, `DeviceIoControl`, `CloseHandle`,
//!   `HidD_GetAttributes`, `device::of_handle`, `device::build_rest_report`,
//!   `device::may_unplug_for`) or game APC completion callbacks (`held_done`).
//! - Lock-free fast paths: `counters.dll_loaded`, `known_any`, `gone_any`, `pending_any`,
//!   `ex_pending_any` (`Acquire`/`Release`), `handle_cache` (wait-free 8-way set-associative `AtomicU64`
//!   handle classifier safe inside `CloseHandle` and under the loader lock), and
//!   `verdict_cache` (lock-free seqlock `judge(h)` cache for steady-state polling).

mod io;
mod judge;
#[cfg(test)]
mod tests;

pub(crate) use io::on_overlapped_result;
use io::{device_io_control, read_file, read_file_ex, write_file, write_file_ex};
#[cfg(test)]
use io::{ex_forget, ex_track, held_done, track_pending};
#[cfg(test)]
use judge::device_of;
pub(in crate::input) use judge::reopened;
use judge::{Read, hold, is_gone, judge, overwrite_standby_rest, serve_held, serve_standby_rest};
pub use judge::{devices_changed, hidden};

use peerparty_base::seqlock::SeqLock;
use peerparty_base::sync::traced::Mutex;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use super::{Policy, arm_detour as arm, device, lock_state, module, policy, proc_addr};
use crate::log;
use crate::overlapped::Overlapped;
use crate::sys::detour::DetourSlot;
use crate::sys::win::LastErrorGuard;

type ReadFile = unsafe extern "system" fn(usize, *mut u8, u32, *mut u32, *mut Overlapped) -> i32;
type CloseHandleFn = unsafe extern "system" fn(usize) -> i32;

struct HidDetours {
    read: DetourSlot<ReadFile>,
    write: DetourSlot<WriteFile>,
    ioctl: DetourSlot<DeviceIoControl>,
    read_ex: DetourSlot<ReadFileEx>,
    write_ex: DetourSlot<WriteFileEx>,
    close: DetourSlot<CloseHandleFn>,
}

impl HidDetours {
    const fn new() -> Self {
        Self {
            read: DetourSlot::new(),
            write: DetourSlot::new(),
            ioctl: DetourSlot::new(),
            read_ex: DetourSlot::new(),
            write_ex: DetourSlot::new(),
            close: DetourSlot::new(),
        }
    }
}

static DETOURS: HidDetours = HidDetours::new();

struct HidCounters {
    own_reads: AtomicU32,
    held_reads: AtomicU32,
    unplugged_reads: AtomicU32,
    blocked_writes: AtomicU32,
    dll_loaded: AtomicBool,
}

impl HidCounters {
    const fn new() -> Self {
        Self {
            own_reads: AtomicU32::new(0),
            held_reads: AtomicU32::new(0),
            unplugged_reads: AtomicU32::new(0),
            blocked_writes: AtomicU32::new(0),
            dll_loaded: AtomicBool::new(false),
        }
    }
}

/// How many device handles `STATE.known` keeps; the least recently used goes.
const KNOWN_MAX: usize = 128;

/// 256-entry lock-free 8-way set-associative handle cache (32 buckets of 8 `AtomicU64`
/// slots). Each non-zero slot packs `(handle << 2) | (kind as u64)`, allowing wait-free
/// lookup, insert, and invalidation without any mutex (safe inside `CloseHandle` and
/// under the loader lock).
const HANDLE_CACHE_BUCKETS: usize = 32;
const HANDLE_CACHE_WAYS: usize = 8;
const HANDLE_CACHE_CAP: usize = HANDLE_CACHE_BUCKETS * HANDLE_CACHE_WAYS;
const HANDLE_CACHE_MAX_HANDLE: u64 = (1u64 << 62) - 1;

struct HandleTypeCache {
    slots: [AtomicU64; HANDLE_CACHE_CAP],
    /// Monotonic epoch bumped on `CloseHandle`, `reopened`, and `devices_changed` so an
    /// in-flight `GetFileType(h)` can never insert a stale classification after handle reuse.
    epoch: AtomicU32,
    /// Rotating victim cursor for evicting a slot when an 8-way bucket is full.
    victim: AtomicUsize,
}

impl HandleTypeCache {
    const fn new() -> Self {
        Self {
            slots: [const { AtomicU64::new(0) }; HANDLE_CACHE_CAP],
            epoch: AtomicU32::new(0),
            victim: AtomicUsize::new(0),
        }
    }
}

const VERDICT_CACHE_BUCKETS: usize = 8;
const VERDICT_CACHE_WAYS: usize = 4;
const VERDICT_CACHE_CAP: usize = VERDICT_CACHE_BUCKETS * VERDICT_CACHE_WAYS;

struct VerdictCache {
    slots: [VerdictSlot; VERDICT_CACHE_CAP],
    epoch: AtomicU32,
    victim: AtomicUsize,
}

impl VerdictCache {
    const fn new() -> Self {
        Self {
            slots: [const { VerdictSlot::new() }; VERDICT_CACHE_CAP],
            epoch: AtomicU32::new(1),
            victim: AtomicUsize::new(0),
        }
    }
}

/// Consolidated process-global runtime state for direct HID file/ioctl hooks.
struct HidState {
    counters: HidCounters,
    /// Which device handles are HID devices (`device::of_handle`), most recently used last;
    /// files, pipes and the console are never kept (`GetFileType` tells them apart at once).
    known: Mutex<VecDeque<(usize, Option<device::Hid>)>>,
    known_any: AtomicBool,
    /// Handles of other players' controllers, unplugged for this copy (until one turns out
    /// to be its own after all: `judge`).
    gone: Mutex<Vec<usize>>,
    gone_any: AtomicBool,
    held: Mutex<VecDeque<(usize, Vec<u8>)>>,
    /// Neutral resting HID input reports built from `HidP_GetValueCaps` for cloaked `&IG_`
    /// standby handles, so reads never leak another player's live inputs while unseated.
    standby_rest: Mutex<VecDeque<(usize, Vec<u8>)>>,
    /// Overlapped reads in flight: `(overlapped, handle, buffer, is_standby)`.
    pending: Mutex<std::collections::VecDeque<(usize, usize, usize, bool)>>,
    pending_any: AtomicBool,
    /// `ReadFileEx` reads held still in flight: `(overlapped, handle, buffer, completion)`.
    ex_pending: Mutex<VecDeque<(usize, usize, usize, usize)>>,
    ex_pending_any: AtomicBool,
    /// What each HID handle read last (`judge`, split screen), so transitions are logged.
    last_read: Mutex<VecDeque<(usize, Read)>>,
    /// Wait-free handle classification cache (`NonHid` vs `Hid`).
    handle_cache: HandleTypeCache,
    /// Lock-free seqlock cache of `judge(h)` verdicts for steady-state polling.
    verdict_cache: VerdictCache,
}

impl HidState {
    const fn new() -> Self {
        Self {
            counters: HidCounters::new(),
            known: Mutex::new("input.hid.known", VecDeque::new()),
            known_any: AtomicBool::new(false),
            gone: Mutex::new("input.hid.gone", Vec::new()),
            gone_any: AtomicBool::new(false),
            held: Mutex::new("input.hid.held", VecDeque::new()),
            standby_rest: Mutex::new("input.hid.standby_rest", VecDeque::new()),
            pending: Mutex::new("input.hid.pending", VecDeque::new()),
            pending_any: AtomicBool::new(false),
            ex_pending: Mutex::new("input.hid.ex_pending", VecDeque::new()),
            ex_pending_any: AtomicBool::new(false),
            last_read: Mutex::new("input.hid.last_read", VecDeque::new()),
            handle_cache: HandleTypeCache::new(),
            verdict_cache: VerdictCache::new(),
        }
    }
}

static STATE: HidState = HidState::new();

/// How long a read answered with the held report takes: about a controller's report
/// interval, so a game reading in a loop doesn't spin.
const HELD_PACE: std::time::Duration = std::time::Duration::from_millis(4);

pub(super) fn take_held() -> u32 {
    STATE.counters.held_reads.swap(0, Ordering::Relaxed)
}

pub(super) fn take_counts() -> (u32, u32) {
    (
        STATE.counters.own_reads.swap(0, Ordering::Relaxed),
        STATE.counters.unplugged_reads.swap(0, Ordering::Relaxed),
    )
}

const ERROR_IO_PENDING: u32 = 997;

/// Classification of an open Win32 handle cached in `HANDLE_CACHE`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum HandleKind {
    /// Confirmed non-HID handle (`GetFileType(h) != 0`: disk file, pipe, or console).
    NonHid = 1,
    /// Unknown-type device handle (`GetFileType(h) == 0`), candidate for HID.
    Hid = 2,
}

#[inline]
fn handle_hash(h: usize) -> usize {
    ((h as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 56) as usize
}

#[inline]
fn handle_cache_bucket(h: usize) -> usize {
    (handle_hash(h) & (HANDLE_CACHE_BUCKETS - 1)) * HANDLE_CACHE_WAYS
}

#[inline]
fn pack_handle_entry(h: usize, kind: HandleKind) -> Option<u64> {
    if h == 0 || h == usize::MAX || (h as u64) > HANDLE_CACHE_MAX_HANDLE {
        return None;
    }
    Some(((h as u64) << 2) | u64::from(kind as u8))
}

#[inline]
fn unpack_handle_kind(entry: u64) -> Option<HandleKind> {
    match (entry & 0b11) as u8 {
        1 => Some(HandleKind::NonHid),
        2 => Some(HandleKind::Hid),
        _ => None,
    }
}

fn handle_cache_get(h: usize) -> Option<HandleKind> {
    if h == 0 || h == usize::MAX || (h as u64) > HANDLE_CACHE_MAX_HANDLE {
        return None;
    }
    let key = h as u64;
    let base = handle_cache_bucket(h);
    let bucket = STATE
        .handle_cache
        .slots
        .get(base..base + HANDLE_CACHE_WAYS)?;
    for slot in bucket {
        let entry = slot.load(Ordering::Acquire);
        if entry != 0 && (entry >> 2) == key {
            return unpack_handle_kind(entry);
        }
    }
    None
}

fn handle_cache_put(h: usize, kind: HandleKind) {
    let Some(packed) = pack_handle_entry(h, kind) else {
        return;
    };
    let key = h as u64;
    let base = handle_cache_bucket(h);
    let Some(bucket) = STATE.handle_cache.slots.get(base..base + HANDLE_CACHE_WAYS) else {
        return;
    };
    let mut empty_idx = None;
    let mut non_hid_idx = None;
    let cursor = STATE.handle_cache.victim.load(Ordering::Relaxed);
    for offset in 0..HANDLE_CACHE_WAYS {
        let i = (cursor + offset) & (HANDLE_CACHE_WAYS - 1);
        let Some(slot) = bucket.get(i) else { continue };
        let entry = slot.load(Ordering::Relaxed);
        if entry == 0 {
            if empty_idx.is_none() {
                empty_idx = Some(i);
            }
            continue;
        }
        if (entry >> 2) == key {
            slot.store(packed, Ordering::Release);
            return;
        }
        if non_hid_idx.is_none() && (entry & 0b11) == u64::from(HandleKind::NonHid as u8) {
            non_hid_idx = Some(i);
        }
    }
    if let Some(idx) = empty_idx
        && let Some(slot) = bucket.get(idx)
        && slot
            .compare_exchange(0, packed, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
    {
        return;
    }
    // Prefer evicting a NonHid slot over an active Hid controller slot.
    let victim = non_hid_idx.map_or_else(
        || STATE.handle_cache.victim.fetch_add(1, Ordering::Relaxed) & (HANDLE_CACHE_WAYS - 1),
        |idx| {
            STATE.handle_cache.victim.fetch_add(1, Ordering::Relaxed);
            idx
        },
    );
    if let Some(slot) = bucket.get(victim) {
        slot.store(packed, Ordering::Release);
    }
}

/// Removes `h` from `HANDLE_CACHE`, bumps `HANDLE_CACHE_EPOCH`, and returns the evicted
/// kind if `h` was present. Scans the full bucket so even duplicate concurrent inserts are
/// cleared.
fn handle_cache_remove(h: usize) -> Option<HandleKind> {
    if h == 0 || h == usize::MAX || (h as u64) > HANDLE_CACHE_MAX_HANDLE {
        return None;
    }
    let key = h as u64;
    let base = handle_cache_bucket(h);
    let mut removed = None;
    if let Some(bucket) = STATE.handle_cache.slots.get(base..base + HANDLE_CACHE_WAYS) {
        for slot in bucket {
            let entry = slot.load(Ordering::Acquire);
            if entry != 0
                && (entry >> 2) == key
                && slot
                    .compare_exchange(entry, 0, Ordering::AcqRel, Ordering::Relaxed)
                    .is_ok()
                && removed.is_none()
            {
                removed = unpack_handle_kind(entry);
            }
        }
    }
    STATE.handle_cache.epoch.fetch_add(1, Ordering::AcqRel);
    removed
}

fn handle_cache_clear() {
    STATE.handle_cache.epoch.fetch_add(1, Ordering::AcqRel);
    for slot in &STATE.handle_cache.slots {
        slot.store(0, Ordering::Release);
    }
    STATE.handle_cache.epoch.fetch_add(1, Ordering::AcqRel);
}

/// Invalidates any cached handle classification (and verdict if `h` was cached as a HID
/// handle or is present/mid-write in `VERDICT_CACHE`).
fn invalidate_handle(h: usize) {
    let removed = handle_cache_remove(h);
    if removed == Some(HandleKind::Hid) || verdict_cache_has_handle_or_writer(h) {
        STATE.verdict_cache.epoch.fetch_add(1, Ordering::AcqRel);
    }
}

fn verdict_cache_has_handle_or_writer(h: usize) -> bool {
    if h == 0 {
        return false;
    }
    let base = (handle_hash(h) & (VERDICT_CACHE_BUCKETS - 1)) * VERDICT_CACHE_WAYS;
    let Some(bucket) = STATE
        .verdict_cache
        .slots
        .get(base..base + VERDICT_CACHE_WAYS)
    else {
        return false;
    };
    for slot in bucket {
        let s = slot.seq.load(Ordering::Acquire);
        if (s & 1) != 0 || (s != 0 && slot.handle.load(Ordering::Relaxed) == h) {
            return true;
        }
    }
    false
}

/// Classifies `h` as `NonHid` or `Hid` using the lock-free handle cache, falling back to
/// `GetFileType(h)` once on miss while preserving the calling thread's `GetLastError()`.
fn classify_handle(h: usize) -> HandleKind {
    if let Some(kind) = handle_cache_get(h) {
        return kind;
    }
    let epoch = STATE.handle_cache.epoch.load(Ordering::Acquire);
    let _err = LastErrorGuard::new();
    set_last_error(0);
    // SAFETY: `GetFileType` safely returns `FILE_TYPE_UNKNOWN` (0) for invalid handles.
    let ft = unsafe { windows_sys::Win32::Storage::FileSystem::GetFileType(h as _) };
    let ft_err = if ft == 0 { last_error() } else { 0 };
    drop(_err);
    let kind = if ft != 0 {
        HandleKind::NonHid
    } else {
        HandleKind::Hid
    };
    if (ft != 0 || ft_err == 0) && STATE.handle_cache.epoch.load(Ordering::Acquire) == epoch {
        handle_cache_put(h, kind);
    }
    kind
}

/// Per-slot seqlock entry caching a HID handle's `judge(h)` verdict for steady-state
/// 250-1000 Hz controller polling without taking `GONE`, `KNOWN`, or `LAST_READ` mutexes.
struct VerdictSlot {
    /// 0 = empty; odd = write in progress; even (>0) = stable.
    seq: AtomicU32,
    epoch: AtomicU32,
    handle: AtomicUsize,
    stamp: AtomicU64,
    own_key: AtomicU64,
    verdict: AtomicU8,
}

impl VerdictSlot {
    const fn new() -> Self {
        Self {
            seq: AtomicU32::new(0),
            epoch: AtomicU32::new(0),
            handle: AtomicUsize::new(0),
            stamp: AtomicU64::new(0),
            own_key: AtomicU64::new(0),
            verdict: AtomicU8::new(0),
        }
    }
}

#[inline]
fn encode_read(r: Read) -> u8 {
    match r {
        Read::Real => 1,
        Read::Held => 2,
        Read::Standby => 3,
        Read::Unplugged => 4,
    }
}

#[inline]
fn decode_read(v: u8) -> Option<Read> {
    match v {
        1 => Some(Read::Real),
        2 => Some(Read::Held),
        3 => Some(Read::Standby),
        4 => Some(Read::Unplugged),
        _ => None,
    }
}

fn verdict_cache_get(h: usize, epoch: u32, stamp: u64) -> Option<(Read, u64)> {
    if h == 0 || stamp == 0 {
        return None;
    }
    let base = (handle_hash(h) & (VERDICT_CACHE_BUCKETS - 1)) * VERDICT_CACHE_WAYS;
    let bucket = STATE
        .verdict_cache
        .slots
        .get(base..base + VERDICT_CACHE_WAYS)?;
    for slot in bucket {
        if let Some((v, own_key)) = SeqLock::new(&slot.seq).try_read_once(true, |_| {
            if slot.handle.load(Ordering::Relaxed) != h
                || slot.epoch.load(Ordering::Relaxed) != epoch
                || slot.stamp.load(Ordering::Relaxed) != stamp
            {
                return None;
            }
            Some((
                slot.verdict.load(Ordering::Relaxed),
                slot.own_key.load(Ordering::Relaxed),
            ))
        }) {
            return decode_read(v).map(|r| (r, own_key));
        }
    }
    None
}

fn verdict_cache_put(h: usize, epoch: u32, hc_epoch: u32, stamp: u64, r: Read, own_key: u64) {
    if h == 0 || stamp == 0 {
        return;
    }
    let base = (handle_hash(h) & (VERDICT_CACHE_BUCKETS - 1)) * VERDICT_CACHE_WAYS;
    let Some(bucket) = STATE
        .verdict_cache
        .slots
        .get(base..base + VERDICT_CACHE_WAYS)
    else {
        return;
    };
    let mut target = None;
    let mut stale_idx = None;
    for (i, slot) in bucket.iter().enumerate() {
        let s = slot.seq.load(Ordering::Acquire);
        if (s & 1) != 0 {
            continue;
        }
        if s == 0 {
            if stale_idx.is_none() {
                stale_idx = Some(i);
            }
            continue;
        }
        if slot.handle.load(Ordering::Relaxed) == h {
            target = Some(i);
            break;
        }
        if stale_idx.is_none() && slot.epoch.load(Ordering::Relaxed) != epoch {
            stale_idx = Some(i);
        }
    }
    let idx = target.or(stale_idx).unwrap_or_else(|| {
        STATE.verdict_cache.victim.fetch_add(1, Ordering::Relaxed) & (VERDICT_CACHE_WAYS - 1)
    });
    let Some(slot) = bucket.get(idx) else {
        return;
    };
    SeqLock::new(&slot.seq).try_write(|| {
        if STATE.handle_cache.epoch.load(Ordering::Acquire) != hc_epoch
            || STATE.verdict_cache.epoch.load(Ordering::Acquire) != epoch
        {
            slot.handle.store(0, Ordering::Relaxed);
            return;
        }
        slot.handle.store(h, Ordering::Relaxed);
        slot.epoch.store(epoch, Ordering::Relaxed);
        slot.stamp.store(stamp, Ordering::Relaxed);
        slot.own_key.store(own_key, Ordering::Relaxed);
        slot.verdict.store(encode_read(r), Ordering::Relaxed);
    });
}

/// Computes a lock-free stamp covering all policy, overlay, and seat inputs that determine
/// `judge(h)`'s verdict. Returns `None` when caching must be bypassed (e.g. under the
/// loader lock, while seat is still unknown in `BlockAll`, or when a unit test overrides
/// `TEST_POLICY`).
fn verdict_stamp(pol: &Policy) -> Option<u64> {
    #[cfg(test)]
    if super::test_policy().lock().is_some() {
        return None;
    }
    if crate::watch::in_loader() {
        return None;
    }
    let (tag, flags, connected) = match pol {
        Policy::PassThrough => (1u64, 0u64, 0u64),
        Policy::BlockAll => {
            if super::seat_status() == super::SeatStatus::Unknown {
                return None;
            }
            let f = u64::from(
                super::SEAT.flags.load(Ordering::Relaxed) & super::INPUT_FLAG_PAD_STANDBY,
            );
            (2u64, f, 0u64)
        }
        Policy::Virtual(snap) => (
            3u64,
            u64::from(snap.flags & super::INPUT_FLAG_PAD_STANDBY),
            u64::from(snap.any_pad_connected()),
        ),
    };
    let seat = super::seat_stamp();
    let status = super::seat_status() as u64;
    let stamp = seat
        ^ tag.wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ flags.rotate_left(23)
        ^ (connected << 62)
        ^ (status << 59);
    Some(if stamp == 0 { 1 } else { stamp })
}

pub(super) fn module_loaded() {
    STATE.counters.dll_loaded.store(true, Ordering::Release);
    STATE.verdict_cache.epoch.fetch_add(1, Ordering::AcqRel);
}

pub fn install() -> usize {
    if module("hid.dll").is_some() {
        STATE.counters.dll_loaded.store(true, Ordering::Release);
    }
    let Some(kb) = module("kernelbase.dll") else {
        return 0;
    };
    let read_addr = proc_addr(kb, c"ReadFile".as_ptr().cast());
    let read_ex_addr = proc_addr(kb, c"ReadFileEx".as_ptr().cast());
    let write_addr = proc_addr(kb, c"WriteFile".as_ptr().cast());
    let write_ex_addr = proc_addr(kb, c"WriteFileEx".as_ptr().cast());
    let ioctl_addr = proc_addr(kb, c"DeviceIoControl".as_ptr().cast());
    let close_addr = proc_addr(kb, c"CloseHandle".as_ptr().cast());
    let mut n = 0;
    crate::sys::detour::batch(|| {
        if let Some(a) = read_addr {
            n += arm(&DETOURS.read, a, read_file as ReadFile, "ReadFile");
        }
        if let Some(a) = read_ex_addr {
            n += arm(
                &DETOURS.read_ex,
                a,
                read_file_ex as ReadFileEx,
                "ReadFileEx",
            );
        }
        if let Some(a) = write_addr {
            n += arm(&DETOURS.write, a, write_file as WriteFile, "WriteFile");
        }
        if let Some(a) = write_ex_addr {
            n += arm(
                &DETOURS.write_ex,
                a,
                write_file_ex as WriteFileEx,
                "WriteFileEx",
            );
        }
        if let Some(a) = ioctl_addr {
            n += arm(
                &DETOURS.ioctl,
                a,
                device_io_control as DeviceIoControl,
                "DeviceIoControl",
            );
        }
        if let Some(a) = close_addr {
            n += arm(
                &DETOURS.close,
                a,
                close_handle as CloseHandleFn,
                "CloseHandle",
            );
        }
    });
    n + crate::overlapped::install()
}

crate::sys::ffi::ffi_fn! {
    /// Invalidates the lock-free handle cache before and after `CloseHandle` so Windows
    /// handle reuse can never serve a stale `NonHid` or `Hid` classification. Strictly
    /// lock-free and Win32-call-free so it preserves `GetLastError()` and cannot deadlock.
    unsafe extern "system" fn close_handle(h: usize) -> i32 {
        let Some(real) = DETOURS.close.get() else {
            return 0;
        };
        if h != 0 && h != usize::MAX {
            device::untrack_winexinput_handle(h);
            invalidate_handle(h);
        }
        // SAFETY: `real` is the live detour target for `CloseHandle`.
        let ok = unsafe { real.call(h) };
        if ok != 0 && h != 0 && h != usize::MAX {
            invalidate_handle(h);
        }
        ok
    }
}

type WriteFile = unsafe extern "system" fn(usize, *const u8, u32, *mut u32, *mut Overlapped) -> i32;
type DeviceIoControl = unsafe extern "system" fn(
    usize,
    u32,
    *const u8,
    u32,
    *mut u8,
    u32,
    *mut u32,
    *mut Overlapped,
) -> i32;
/// `LPOVERLAPPED_COMPLETION_ROUTINE`: error, bytes, the read's OVERLAPPED.
type Completion = unsafe extern "system" fn(u32, u32, *mut Overlapped);
type ReadFileEx =
    unsafe extern "system" fn(usize, *mut u8, u32, *mut Overlapped, Option<Completion>) -> i32;
type WriteFileEx =
    unsafe extern "system" fn(usize, *const u8, u32, *mut Overlapped, Option<Completion>) -> i32;

pub(super) fn take_blocked_writes() -> u32 {
    STATE.counters.blocked_writes.swap(0, Ordering::Relaxed)
}

fn last_error() -> u32 {
    // SAFETY: `GetLastError` reads the calling thread's error slot without preconditions.
    unsafe { windows_sys::Win32::Foundation::GetLastError() }
}

fn set_last_error(e: u32) {
    // SAFETY: `SetLastError` writes the calling thread's error slot without preconditions.
    unsafe { windows_sys::Win32::Foundation::SetLastError(e) }
}

fn known_hid(h: usize) -> bool {
    if !STATE.gone_any.load(Ordering::Acquire)
        && !STATE.known_any.load(Ordering::Acquire)
        && !device::opened_any()
    {
        return false;
    }
    // Fast path: disk files, pipes, and console handles are never HID devices (GetFileType != 0).
    if classify_handle(h) != HandleKind::Hid {
        return false;
    }
    if is_gone(h) {
        return true;
    }
    if STATE.known_any.load(Ordering::Acquire)
        && lock_state(&STATE.known, "input.hid.known")
            .iter()
            .any(|(k, d)| *k == h && d.is_some())
    {
        return true;
    }
    device::opened_seen(h).is_some()
}

/// Whether a write to `h` must be blocked: either an unplugged controller (`Read::Unplugged`)
/// or a cloaked `&IG_` standby anchor (`Read::Standby`). Only handles already known as HID
/// devices (read from, or seen opened) are judged: every file write passes here, the log's
/// own among them.
fn write_blocked(h: usize) -> Option<Read> {
    if !super::shm::attached() || !known_hid(h) {
        return None;
    }
    let _err = LastErrorGuard::new();
    let r = judge(h);
    if matches!(r, Read::Unplugged | Read::Standby) {
        if STATE
            .counters
            .blocked_writes
            .fetch_add(1, Ordering::Relaxed)
            == 0
        {
            log!(
                "input: the game writes to another player's controller (handle {h:#x}: rumble, lights or sound): held back from it"
            );
        }
        Some(r)
    } else {
        None
    }
}
