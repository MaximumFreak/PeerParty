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

use peerparty_base::sync::traced::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use retour::GenericDetour;

use super::{Policy, arm_once as arm, device, module, policy, proc_addr};
use crate::log;
use crate::overlapped::Overlapped;

type ReadFile = unsafe extern "system" fn(usize, *mut u8, u32, *mut u32, *mut Overlapped) -> i32;
type CloseHandleFn = unsafe extern "system" fn(usize) -> i32;

struct HidDetours {
    read: OnceLock<GenericDetour<ReadFile>>,
    write: OnceLock<GenericDetour<WriteFile>>,
    ioctl: OnceLock<GenericDetour<DeviceIoControl>>,
    read_ex: OnceLock<GenericDetour<ReadFileEx>>,
    write_ex: OnceLock<GenericDetour<WriteFileEx>>,
    close: OnceLock<GenericDetour<CloseHandleFn>>,
}

impl HidDetours {
    const fn new() -> Self {
        Self {
            read: OnceLock::new(),
            write: OnceLock::new(),
            ioctl: OnceLock::new(),
            read_ex: OnceLock::new(),
            write_ex: OnceLock::new(),
            close: OnceLock::new(),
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

static COUNTERS: HidCounters = HidCounters::new();

/// Which device handles are HID devices (`device::of_handle`), most recently used last;
/// files, pipes and the console are never kept (`GetFileType` tells them apart at once).
static KNOWN: Mutex<Vec<(usize, Option<device::Hid>)>> = Mutex::new("input.hid.known", Vec::new());
/// How many device handles `KNOWN` keeps; the least recently used goes.
const KNOWN_MAX: usize = 128;
/// Handles of other players' controllers, unplugged for this copy (until one turns out
/// to be its own after all: `judge`).
static GONE: Mutex<Vec<usize>> = Mutex::new("input.hid.gone", Vec::new());
static GONE_ANY: AtomicBool = AtomicBool::new(false);
static KNOWN_ANY: AtomicBool = AtomicBool::new(false);
static HELD: Mutex<Vec<(usize, Vec<u8>)>> = Mutex::new("input.hid.held", Vec::new());
/// Neutral resting HID input reports built from `HidP_GetValueCaps` for cloaked `&IG_`
/// standby handles, so reads never leak another player's live inputs while unseated.
static STANDBY_REST: Mutex<Vec<(usize, Vec<u8>)>> =
    Mutex::new("input.hid.standby_rest", Vec::new());
/// Overlapped reads in flight: `(overlapped, handle, buffer, is_standby)`.
static PENDING: Mutex<Vec<(usize, usize, usize, bool)>> =
    Mutex::new("input.hid.pending", Vec::new());
static PENDING_ANY: AtomicBool = AtomicBool::new(false);

/// How long a read answered with the held report takes: about a controller's report
/// interval, so a game reading in a loop doesn't spin.
const HELD_PACE: std::time::Duration = std::time::Duration::from_millis(4);

pub(super) fn take_held() -> u32 {
    COUNTERS.held_reads.swap(0, Ordering::Relaxed)
}

pub(super) fn take_counts() -> (u32, u32) {
    (
        COUNTERS.own_reads.swap(0, Ordering::Relaxed),
        COUNTERS.unplugged_reads.swap(0, Ordering::Relaxed),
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

/// 256-entry lock-free 8-way set-associative handle cache (32 cache-line-aligned buckets
/// of 8 `AtomicU64` slots). Each non-zero slot packs `(handle << 2) | (kind as u64)`,
/// eliminating torn reads and allowing wait-free lookup, insert, and invalidation without
/// any mutex (safe even inside `CloseHandle` or under the loader lock).
const HANDLE_CACHE_BUCKETS: usize = 32;
const HANDLE_CACHE_WAYS: usize = 8;
const HANDLE_CACHE_CAP: usize = HANDLE_CACHE_BUCKETS * HANDLE_CACHE_WAYS;
const HANDLE_CACHE_MAX_HANDLE: u64 = (1u64 << 62) - 1;
static HANDLE_CACHE: [AtomicU64; HANDLE_CACHE_CAP] =
    [const { AtomicU64::new(0) }; HANDLE_CACHE_CAP];
/// Monotonic epoch bumped on `CloseHandle`, `reopened`, and `devices_changed` so an
/// in-flight `GetFileType(h)` can never insert a stale classification after handle reuse.
static HANDLE_CACHE_EPOCH: AtomicU32 = AtomicU32::new(0);
/// Rotating victim cursor for evicting a slot when an 8-way bucket is full.
static HANDLE_CACHE_VICTIM: AtomicUsize = AtomicUsize::new(0);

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
    for i in 0..HANDLE_CACHE_WAYS {
        let entry = HANDLE_CACHE[base + i].load(Ordering::Acquire);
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
    let mut empty_idx = None;
    let mut non_hid_idx = None;
    let cursor = HANDLE_CACHE_VICTIM.load(Ordering::Relaxed);
    for offset in 0..HANDLE_CACHE_WAYS {
        let i = (cursor + offset) & (HANDLE_CACHE_WAYS - 1);
        let entry = HANDLE_CACHE[base + i].load(Ordering::Relaxed);
        if entry == 0 {
            if empty_idx.is_none() {
                empty_idx = Some(base + i);
            }
            continue;
        }
        if (entry >> 2) == key {
            HANDLE_CACHE[base + i].store(packed, Ordering::Release);
            return;
        }
        if non_hid_idx.is_none() && (entry & 0b11) == u64::from(HandleKind::NonHid as u8) {
            non_hid_idx = Some(base + i);
        }
    }
    if let Some(idx) = empty_idx
        && HANDLE_CACHE[idx]
            .compare_exchange(0, packed, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
    {
        return;
    }
    // Prefer evicting a NonHid slot over an active Hid controller slot.
    let victim = non_hid_idx.map_or_else(
        || {
            let v = HANDLE_CACHE_VICTIM.fetch_add(1, Ordering::Relaxed) & (HANDLE_CACHE_WAYS - 1);
            base + v
        },
        |idx| {
            HANDLE_CACHE_VICTIM.fetch_add(1, Ordering::Relaxed);
            idx
        },
    );
    HANDLE_CACHE[victim].store(packed, Ordering::Release);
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
    for i in 0..HANDLE_CACHE_WAYS {
        let entry = HANDLE_CACHE[base + i].load(Ordering::Acquire);
        if entry != 0
            && (entry >> 2) == key
            && HANDLE_CACHE[base + i]
                .compare_exchange(entry, 0, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
            && removed.is_none()
        {
            removed = unpack_handle_kind(entry);
        }
    }
    HANDLE_CACHE_EPOCH.fetch_add(1, Ordering::AcqRel);
    removed
}

fn handle_cache_clear() {
    HANDLE_CACHE_EPOCH.fetch_add(1, Ordering::AcqRel);
    for slot in &HANDLE_CACHE {
        slot.store(0, Ordering::Release);
    }
    HANDLE_CACHE_EPOCH.fetch_add(1, Ordering::AcqRel);
}

/// Invalidates any cached handle classification (and verdict if `h` was a HID handle).
fn invalidate_handle(h: usize) {
    if handle_cache_remove(h) == Some(HandleKind::Hid) {
        VERDICT_EPOCH.fetch_add(1, Ordering::AcqRel);
    }
}

/// Classifies `h` as `NonHid` or `Hid` using the lock-free handle cache, falling back to
/// `GetFileType(h)` once on miss while preserving the calling thread's `GetLastError()`.
fn classify_handle(h: usize) -> HandleKind {
    if let Some(kind) = handle_cache_get(h) {
        return kind;
    }
    let epoch = HANDLE_CACHE_EPOCH.load(Ordering::Acquire);
    let err_before = last_error();
    set_last_error(0);
    let ft = unsafe { windows_sys::Win32::Storage::FileSystem::GetFileType(h as _) };
    let ft_err = if ft == 0 { last_error() } else { 0 };
    set_last_error(err_before);
    let kind = if ft != 0 {
        HandleKind::NonHid
    } else {
        HandleKind::Hid
    };
    if (ft != 0 || ft_err == 0) && HANDLE_CACHE_EPOCH.load(Ordering::Acquire) == epoch {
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

const VERDICT_CACHE_BUCKETS: usize = 8;
const VERDICT_CACHE_WAYS: usize = 4;
const VERDICT_CACHE_CAP: usize = VERDICT_CACHE_BUCKETS * VERDICT_CACHE_WAYS;
static VERDICT_CACHE: [VerdictSlot; VERDICT_CACHE_CAP] =
    [const { VerdictSlot::new() }; VERDICT_CACHE_CAP];
static VERDICT_EPOCH: AtomicU32 = AtomicU32::new(1);
static VERDICT_VICTIM: AtomicUsize = AtomicUsize::new(0);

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
    for i in 0..VERDICT_CACHE_WAYS {
        let slot = &VERDICT_CACHE[base + i];
        let s1 = slot.seq.load(Ordering::Acquire);
        if s1 == 0 || (s1 & 1) != 0 {
            continue;
        }
        if slot.handle.load(Ordering::Relaxed) != h
            || slot.epoch.load(Ordering::Relaxed) != epoch
            || slot.stamp.load(Ordering::Relaxed) != stamp
        {
            continue;
        }
        let v = slot.verdict.load(Ordering::Relaxed);
        let own_key = slot.own_key.load(Ordering::Relaxed);
        std::sync::atomic::fence(Ordering::Acquire);
        if slot.seq.load(Ordering::Relaxed) == s1 {
            return decode_read(v).map(|r| (r, own_key));
        }
    }
    None
}

fn verdict_cache_put(h: usize, epoch: u32, stamp: u64, r: Read, own_key: u64) {
    if h == 0 || stamp == 0 {
        return;
    }
    let base = (handle_hash(h) & (VERDICT_CACHE_BUCKETS - 1)) * VERDICT_CACHE_WAYS;
    let mut target = None;
    let mut stale_idx = None;
    for i in 0..VERDICT_CACHE_WAYS {
        let slot = &VERDICT_CACHE[base + i];
        let s = slot.seq.load(Ordering::Acquire);
        if (s & 1) != 0 {
            continue;
        }
        if s == 0 {
            if stale_idx.is_none() {
                stale_idx = Some(base + i);
            }
            continue;
        }
        if slot.handle.load(Ordering::Relaxed) == h {
            target = Some(base + i);
            break;
        }
        if stale_idx.is_none() && slot.epoch.load(Ordering::Relaxed) != epoch {
            stale_idx = Some(base + i);
        }
    }
    let idx = target.or(stale_idx).unwrap_or_else(|| {
        let v = VERDICT_VICTIM.fetch_add(1, Ordering::Relaxed) & (VERDICT_CACHE_WAYS - 1);
        base + v
    });
    let slot = &VERDICT_CACHE[idx];
    let s = slot.seq.load(Ordering::Acquire);
    if (s & 1) != 0 {
        return;
    }
    let odd = s.wrapping_add(1);
    if slot
        .seq
        .compare_exchange(s, odd, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        return;
    }
    slot.handle.store(h, Ordering::Relaxed);
    slot.epoch.store(epoch, Ordering::Relaxed);
    slot.stamp.store(stamp, Ordering::Relaxed);
    slot.own_key.store(own_key, Ordering::Relaxed);
    slot.verdict.store(encode_read(r), Ordering::Relaxed);
    let next = odd.wrapping_add(1);
    slot.seq
        .store(if next == 0 { 2 } else { next }, Ordering::Release);
}

/// Computes a lock-free stamp covering all policy, overlay, and seat inputs that determine
/// `judge(h)`'s verdict. Returns `None` when caching must be bypassed (e.g. under the
/// loader lock, while seat is still unknown in `BlockAll`, or when a unit test overrides
/// `TEST_POLICY`).
fn verdict_stamp(pol: &Policy) -> Option<u64> {
    #[cfg(test)]
    if super::TEST_POLICY.lock().is_some() {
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
    COUNTERS.dll_loaded.store(true, Ordering::Release);
    VERDICT_EPOCH.fetch_add(1, Ordering::AcqRel);
}

pub fn install() -> usize {
    if module("hid.dll").is_some() {
        COUNTERS.dll_loaded.store(true, Ordering::Release);
    }
    let Some(kb) = module("kernelbase.dll") else {
        return 0;
    };
    let mut n = 0;
    if let Some(a) = proc_addr(kb, c"ReadFile".as_ptr().cast()) {
        n += arm(&DETOURS.read, a, read_file as ReadFile, "ReadFile");
    }
    if let Some(a) = proc_addr(kb, c"ReadFileEx".as_ptr().cast()) {
        n += arm(
            &DETOURS.read_ex,
            a,
            read_file_ex as ReadFileEx,
            "ReadFileEx",
        );
    }
    if let Some(a) = proc_addr(kb, c"WriteFile".as_ptr().cast()) {
        n += arm(&DETOURS.write, a, write_file as WriteFile, "WriteFile");
    }
    if let Some(a) = proc_addr(kb, c"WriteFileEx".as_ptr().cast()) {
        n += arm(
            &DETOURS.write_ex,
            a,
            write_file_ex as WriteFileEx,
            "WriteFileEx",
        );
    }
    if let Some(a) = proc_addr(kb, c"DeviceIoControl".as_ptr().cast()) {
        n += arm(
            &DETOURS.ioctl,
            a,
            device_io_control as DeviceIoControl,
            "DeviceIoControl",
        );
    }
    if let Some(a) = proc_addr(kb, c"CloseHandle".as_ptr().cast()) {
        n += arm(
            &DETOURS.close,
            a,
            close_handle as CloseHandleFn,
            "CloseHandle",
        );
    }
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
            invalidate_handle(h);
        }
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

/// `ReadFileEx` reads held still in flight: (overlapped, handle, buffer, the game's
/// completion routine).
static EX_PENDING: Mutex<Vec<(usize, usize, usize, usize)>> =
    Mutex::new("input.hid.ex_pending", Vec::new());

pub(super) fn take_blocked_writes() -> u32 {
    COUNTERS.blocked_writes.swap(0, Ordering::Relaxed)
}

fn known_hid(h: usize) -> bool {
    if !GONE_ANY.load(Ordering::Acquire)
        && !KNOWN_ANY.load(Ordering::Acquire)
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
    if KNOWN_ANY.load(Ordering::Acquire) && KNOWN.lock().iter().any(|(k, d)| *k == h && d.is_some())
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
    let r = judge(h);
    if matches!(r, Read::Unplugged | Read::Standby) {
        if COUNTERS.blocked_writes.fetch_add(1, Ordering::Relaxed) == 0 {
            log!(
                "input: the game writes to another player's controller (handle {h:#x}: rumble, lights or sound): held back from it"
            );
        }
        Some(r)
    } else {
        None
    }
}

const ERROR_NOT_SUPPORTED: u32 = 50;

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn write_file(h: usize, buf: *const u8, len: u32, written: *mut u32, ol: *mut Overlapped) -> i32 {
        match write_blocked(h) {
            Some(Read::Unplugged) => {
                if !written.is_null() {
                    unsafe { *written = 0 };
                }
                set_last_error(ERROR_DEVICE_NOT_CONNECTED);
                return 0;
            }
            Some(Read::Standby) => {
                if ol.is_null() {
                    if !written.is_null() {
                        unsafe { *written = len };
                    }
                    set_last_error(0);
                    return 1;
                }
                if !written.is_null() {
                    unsafe { *written = 0 };
                }
                // Non-removal error so engines don't discard the standby handle on overlapped writes.
                set_last_error(ERROR_NOT_SUPPORTED);
                return 0;
            }
            _ => {}
        }
        unsafe { DETOURS.write.get().unwrap().call(h, buf, len, written, ol) }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn write_file_ex(h: usize, buf: *const u8, len: u32, ol: *mut Overlapped, done: Option<Completion>) -> i32 {
        match write_blocked(h) {
            Some(Read::Unplugged) => {
                set_last_error(ERROR_DEVICE_NOT_CONNECTED);
                return 0;
            }
            Some(Read::Standby) => {
                set_last_error(ERROR_NOT_SUPPORTED);
                return 0;
            }
            _ => {}
        }
        unsafe { DETOURS.write_ex.get().unwrap().call(h, buf, len, ol, done) }
    }
}

/// Whether handle `h` was unplugged for this copy (another player's controller).
fn is_gone(h: usize) -> bool {
    if !GONE_ANY.load(Ordering::Acquire) {
        return false;
    }
    let g = GONE.lock();
    !g.is_empty() && g.contains(&h)
}

crate::sys::ffi::ffi_fn! {
    /// HID's own control codes (`FILE_DEVICE_KEYBOARD`, which hid.dll's `HidD_SetOutputReport`
    /// and `HidD_SetFeature` send): judged as writes. A device unplugged for this copy
    /// answers no control code at all (its reports, features and strings read through
    /// `HidD_GetInputReport`, `HidD_GetFeature` and the like are another player's). Every
    /// other handle's codes pass untouched.
    unsafe extern "system" fn device_io_control(h: usize, code: u32, inb: *const u8, inl: u32, outb: *mut u8, outl: u32, ret: *mut u32, ol: *mut Overlapped) -> i32 {
        // IOCTL_HID_GET_INPUT_REPORT (0xB01A2): in Standby, serve/overwrite with the neutral
        // resting report (sync or overlapped) so live inputs from another player never leak.
        if code == 0x000B_01A2 && super::shm::attached() && known_hid(h) && judge(h) == Read::Standby {
            if ol.is_null() {
                if let Some(n) = unsafe { serve_standby_rest(h, outb, outl) } {
                    if !ret.is_null() {
                        unsafe { *ret = n };
                    }
                    set_last_error(0);
                    return 1;
                }
                if !ret.is_null() {
                    unsafe { *ret = 0 };
                }
                set_last_error(ERROR_NOT_SUPPORTED);
                return 0;
            }
            let ok = unsafe { DETOURS.ioctl.get().unwrap().call(h, code, inb, inl, outb, outl, ret, ol) };
            let err = last_error();
            forget(ol);
            if ok != 0 {
                let n = if !ret.is_null() {
                    unsafe { *ret }
                } else {
                    unsafe { (*ol).internal_high as u32 }
                };
                overwrite_standby_rest(h, outb, n);
            } else if err == ERROR_IO_PENDING {
                let mut p = PENDING.lock();
                p.retain(|(o, _, _, _)| *o != ol as usize);
                if p.len() >= 64 {
                    p.remove(0);
                }
                p.push((ol as usize, h, outb as usize, true));
                PENDING_ANY.store(true, Ordering::Release);
            }
            set_last_error(err);
            return ok;
        }
        // IOCTL_HID_SET_FEATURE (0xB0191), IOCTL_HID_SET_OUTPUT_REPORT (0xB0195).
        let unplugged = super::shm::attached() && ((code >> 16) == 0xB && is_gone(h) && judge(h) == Read::Unplugged);
        if unplugged {
            if !ret.is_null() {
                unsafe { *ret = 0 };
            }
            set_last_error(ERROR_DEVICE_NOT_CONNECTED);
            return 0;
        }
        if matches!(code, 0x000B_0191 | 0x000B_0195) {
            match write_blocked(h) {
                Some(Read::Unplugged) => {
                    if !ret.is_null() {
                        unsafe { *ret = 0 };
                    }
                    set_last_error(ERROR_DEVICE_NOT_CONNECTED);
                    return 0;
                }
                Some(Read::Standby) => {
                    if !ret.is_null() {
                        unsafe { *ret = 0 };
                    }
                    if ol.is_null() {
                        set_last_error(0);
                        return 1;
                    }
                    set_last_error(ERROR_NOT_SUPPORTED);
                    return 0;
                }
                _ => {}
            }
        }
        unsafe { DETOURS.ioctl.get().unwrap().call(h, code, inb, inl, outb, outl, ret, ol) }
    }
}

/// The overlay closed: the reports held for this opening go. In-flight cloaked standby
/// overlapped reads stay tracked so they still get resting bytes on completion.
pub fn hidden() {
    VERDICT_EPOCH.fetch_add(1, Ordering::AcqRel);
    HELD.lock().clear();
    let mut p = PENDING.lock();
    p.retain(|(_, _, _, standby)| *standby);
    PENDING_ANY.store(!p.is_empty(), Ordering::Release);
}

/// Controllers came or went (`HostMsg::DevicesChanged`): every device handle is judged
/// again at its next read, a handle unplugged for this copy too (it may be its own now).
pub fn devices_changed() {
    handle_cache_clear();
    VERDICT_EPOCH.fetch_add(1, Ordering::AcqRel);
    KNOWN.lock().clear();
    KNOWN_ANY.store(false, Ordering::Release);
    STANDBY_REST.lock().clear();
    let n = {
        let mut g = GONE.lock();
        let n = g.len();
        g.clear();
        GONE_ANY.store(false, Ordering::Release);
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
pub(super) fn reopened(h: usize) {
    let _ = handle_cache_remove(h);
    VERDICT_EPOCH.fetch_add(1, Ordering::AcqRel);
    {
        let mut g = GONE.lock();
        g.retain(|k| *k != h);
        GONE_ANY.store(!g.is_empty(), Ordering::Release);
    }
    {
        let mut k = KNOWN.lock();
        k.retain(|(handle, _)| *handle != h);
        KNOWN_ANY.store(!k.is_empty(), Ordering::Release);
    }
    LAST_READ.lock().retain(|(k, _)| *k != h);
    HELD.lock().retain(|(k, _)| *k != h);
    STANDBY_REST.lock().retain(|(k, _)| *k != h);
    if PENDING_ANY.load(Ordering::Acquire) {
        let mut p = PENDING.lock();
        p.retain(|(_, k, _, _)| *k != h);
        PENDING_ANY.store(!p.is_empty(), Ordering::Release);
    }
}

/// Whether `h` is a HID device (not a file, pipe or console, and hid.dll answers for
/// it), and what it is.
fn device_of(h: usize) -> Option<device::Hid> {
    {
        let mut known = KNOWN.lock();
        if let Some(i) = known.iter().position(|(k, _)| *k == h) {
            let hid = known[i].1;
            // Most recently used last: the one dropped when full is the longest unread.
            let last = known.len() - 1;
            if i != last {
                let e = known.remove(i);
                known.push(e);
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
            let get: unsafe extern "system" fn(usize, *mut [u32; 3]) -> u8 =
                unsafe { std::mem::transmute(f) };
            let mut attrs = [12u32, 0, 0];
            unsafe { get(h, &mut attrs) != 0 }
        });
    let d = if is_hid { device::of_handle(h) } else { None };
    {
        let mut known = KNOWN.lock();
        if known.len() >= KNOWN_MAX {
            known.remove(0);
        }
        known.push((h, d));
        KNOWN_ANY.store(true, Ordering::Release);
    }
    // Not under `KNOWN`: placing a handle opened before the hook (`may_unplug`) opens
    // the HID devices present, and an open forgets what was known of its handle value
    // (`reopened`), which takes `KNOWN` again (this thread waited on itself for good).
    if let Some(d) = d {
        let what = match super::topology() {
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
enum Read {
    /// The device's own report.
    Real,
    /// The first report read while the overlay has the controllers.
    Held,
    /// Cloaked `&IG_` standby anchor while unseated: neutral resting report, zero live input.
    Standby,
    /// Nothing: another player's controller, unplugged for this split-screen copy.
    Unplugged,
}

fn judge(h: usize) -> Read {
    if super::in_xinput() {
        return Read::Real;
    }
    if !COUNTERS.dll_loaded.load(Ordering::Acquire)
        && !GONE_ANY.load(Ordering::Acquire)
        && !KNOWN_ANY.load(Ordering::Acquire)
        && !device::opened_any()
    {
        return Read::Real;
    }
    // Fast path: disk files, pipes, and console handles (`GetFileType != 0`) are never
    // HID controllers; bypass all HID mutexes and SHM snapshot copies on asset I/O.
    if classify_handle(h) != HandleKind::Hid {
        return Read::Real;
    }
    let epoch = VERDICT_EPOCH.load(Ordering::Acquire);
    let pol = policy();
    let stamp = verdict_stamp(&pol);
    if let Some(st) = stamp
        && let Some((r, own_key)) = verdict_cache_get(h, epoch, st)
    {
        if own_key != 0 {
            super::note_own_hid_read(own_key);
            COUNTERS.own_reads.fetch_add(1, Ordering::Relaxed);
        } else if r == Read::Unplugged {
            COUNTERS.unplugged_reads.fetch_add(1, Ordering::Relaxed);
        }
        return r;
    }
    if is_gone(h) {
        // Leaving split screen (PassThrough) or seat change making this handle our own
        // plugs it back in.
        let topo = super::topology();
        if matches!(topo, Policy::PassThrough) {
            let mut g = GONE.lock();
            g.retain(|k| *k != h);
            GONE_ANY.store(!g.is_empty(), Ordering::Release);
        } else {
            let own = match (topo, device_of(h)) {
                (Policy::Virtual(snap), Some(d)) => device::is_own(&d, &snap).then_some(d),
                _ => None,
            };
            let Some(d) = own else {
                COUNTERS.unplugged_reads.fetch_add(1, Ordering::Relaxed);
                if let Some(st) = stamp
                    && VERDICT_EPOCH.load(Ordering::Acquire) == epoch
                {
                    verdict_cache_put(h, epoch, st, Read::Unplugged, 0);
                }
                return Read::Unplugged;
            };
            let mut g = GONE.lock();
            g.retain(|k| *k != h);
            GONE_ANY.store(!g.is_empty(), Ordering::Release);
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
            let r = match (device_of(h), super::seat_or_nothing()) {
                // A split-screen copy: another player's controller stays unplugged (except the
                // cloaked standby anchor which stays at rest), and only its own is held.
                (Some(d), Some(seat)) if device::is_standby_handle(h, &d, &seat) => Read::Standby,
                (Some(d), Some(seat))
                    if device::is_others(&d, &seat) && device::may_unplug_for(h, &d, &seat) =>
                {
                    let mut g = GONE.lock();
                    if !g.contains(&h) && g.len() < 64 {
                        g.push(h);
                    }
                    GONE_ANY.store(true, Ordering::Release);
                    COUNTERS.unplugged_reads.fetch_add(1, Ordering::Relaxed);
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
                    && VERDICT_EPOCH.load(Ordering::Acquire) == epoch
                {
                    verdict_cache_put(h, epoch, st, Read::Real, 0);
                }
                return Read::Real;
            };
            let own_key = device::own_hid_key(&d, &snap);
            let (r, why) = if own_key != 0 {
                super::note_own_hid_read(own_key);
                COUNTERS.own_reads.fetch_add(1, Ordering::Relaxed);
                (Read::Real, "this copy's own controller")
            } else if !d.controller {
                (Read::Real, "not a game controller")
            } else if device::is_standby_handle(h, &d, &snap) {
                (Read::Standby, "cloaked &IG_ standby anchor at rest")
            } else if device::may_unplug_for(h, &d, &snap) {
                let mut g = GONE.lock();
                if !g.contains(&h) && g.len() < 64 {
                    g.push(h);
                }
                GONE_ANY.store(true, Ordering::Release);
                COUNTERS.unplugged_reads.fetch_add(1, Ordering::Relaxed);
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
        && VERDICT_EPOCH.load(Ordering::Acquire) == epoch
    {
        verdict_cache_put(h, epoch, st, r, own_key);
    }
    r
}

/// What each HID handle read last (`judge`, split screen), so a change goes in the log.
static LAST_READ: Mutex<Vec<(usize, Read)>> = Mutex::new("input.hid.last_read", Vec::new());

/// Into the log when handle `h` (device `d`) starts reading as `r`, and why.
fn note_read(h: usize, d: &device::Hid, r: Read, why: &str) {
    let mut last = LAST_READ.lock();
    match last.iter_mut().find(|(k, _)| *k == h) {
        Some((_, was)) if *was == r => return,
        Some((_, was)) => *was = r,
        None => {
            if last.len() >= 64 {
                last.remove(0);
            }
            last.push((h, r));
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

fn hold(h: usize, buf: *mut u8, n: u32) {
    if buf.is_null() || n == 0 {
        return;
    }
    let fresh = crate::overlay::hid_reports_fresh();
    let mut held = HELD.lock();
    match held.iter_mut().find(|(k, _)| *k == h) {
        Some((_, r)) if fresh => {
            r.clear();
            r.extend_from_slice(unsafe { std::slice::from_raw_parts(buf, n as usize) });
        }
        Some((_, r)) => {
            let copy_len = r.len().min(n as usize);
            unsafe {
                std::ptr::copy_nonoverlapping(r.as_ptr(), buf, copy_len);
                if copy_len < n as usize {
                    std::ptr::write_bytes(buf.add(copy_len), 0, n as usize - copy_len);
                }
            }
        }
        None => {
            if held.len() >= 64 {
                held.remove(0);
            }
            held.push((
                h,
                unsafe { std::slice::from_raw_parts(buf, n as usize) }.to_vec(),
            ));
        }
    }
}

/// Copies `h`'s held report into `buf` (room for `len`): its size, or None when there's
/// none yet or it doesn't fit.
///
/// # Safety
/// `buf` holds `len` bytes.
unsafe fn serve_held(h: usize, buf: *mut u8, len: u32) -> Option<u32> {
    if buf.is_null() {
        return None;
    }
    let held = HELD.lock();
    let (_, r) = held.iter().find(|(k, _)| *k == h)?;
    if r.is_empty() || r.len() > len as usize {
        return None;
    }
    unsafe { std::ptr::copy_nonoverlapping(r.as_ptr(), buf, r.len()) };
    Some(r.len() as u32)
}

/// Returns (and caches) a neutral resting HID input report for standby handle `h`.
fn standby_rest_for(h: usize) -> Option<Vec<u8>> {
    if let Some((_, r)) = STANDBY_REST.lock().iter().find(|(k, _)| *k == h) {
        return Some(r.clone());
    }
    let built = device::build_rest_report(h)?;
    let mut cache = STANDBY_REST.lock();
    if let Some((_, r)) = cache.iter().find(|(k, _)| *k == h) {
        return Some(r.clone());
    }
    if cache.len() >= 64 {
        cache.remove(0);
    }
    cache.push((h, built.clone()));
    Some(built)
}

/// Copies `h`'s neutral resting standby report into `buf` (room for `len`).
///
/// # Safety
/// `buf` holds `len` bytes.
unsafe fn serve_standby_rest(h: usize, buf: *mut u8, len: u32) -> Option<u32> {
    if buf.is_null() {
        return None;
    }
    let rest = standby_rest_for(h)?;
    if rest.is_empty() || rest.len() > len as usize {
        return None;
    }
    unsafe { std::ptr::copy_nonoverlapping(rest.as_ptr(), buf, rest.len()) };
    Some(rest.len() as u32)
}

/// Overwrites a completed read buffer `buf[..n]` on standby handle `h` with its neutral
/// resting report (zeroing any trailing bytes), so another player's live inputs never leak.
fn overwrite_standby_rest(h: usize, buf: *mut u8, n: u32) {
    if buf.is_null() || n == 0 {
        return;
    }
    if let Some(rest) = standby_rest_for(h) {
        let copy_len = rest.len().min(n as usize);
        unsafe {
            std::ptr::copy_nonoverlapping(rest.as_ptr(), buf, copy_len);
            if copy_len < n as usize {
                std::ptr::write_bytes(buf.add(copy_len), 0, n as usize - copy_len);
            }
        }
    } else {
        unsafe { std::ptr::write_bytes(buf, 0, n as usize) };
    }
}

fn last_error() -> u32 {
    unsafe { windows_sys::Win32::Foundation::GetLastError() }
}

fn set_last_error(e: u32) {
    unsafe { windows_sys::Win32::Foundation::SetLastError(e) }
}

const ERROR_DEVICE_NOT_CONNECTED: u32 = 1167;

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn read_file(h: usize, buf: *mut u8, len: u32, read: *mut u32, ol: *mut Overlapped) -> i32 {
        let real = DETOURS.read.get().unwrap();
        // Most reads are of files: the policy is only asked when an input block or the
        // overlay could change anything.
        let read_now = if super::shm::attached() || crate::overlay::pads_held_back() { judge(h) } else { Read::Real };
        if read_now == Read::Unplugged {
            if !read.is_null() {
                unsafe { *read = 0 };
            }
            set_last_error(ERROR_DEVICE_NOT_CONNECTED);
            return 0;
        }
        if read_now == Read::Standby
            && ol.is_null()
            && let Some(n) = unsafe { serve_standby_rest(h, buf, len) }
        {
            std::thread::sleep(HELD_PACE);
            if !read.is_null() {
                unsafe { *read = n };
            }
            COUNTERS.held_reads.fetch_add(1, Ordering::Relaxed);
            set_last_error(0);
            return 1;
        }
        // Held, with its report in hand, read and waited for (no OVERLAPPED): answered with
        // it, about a report's time later, and no real one is started. An overlapped read
        // isn't answered at once: a loop that reads until a read finds nothing (HIDAPI's
        // `hid_read_timeout(0)` drain) would never end, and the game's thread with it. It is
        // the device's own read, which ends when the device sends its next report, and takes
        // the held report then (`hold`, at once or through `GetOverlappedResult`).
        if read_now == Read::Held
            && ol.is_null()
            && !crate::overlay::hid_reports_fresh()
            && let Some(n) = unsafe { serve_held(h, buf, len) }
        {
            std::thread::sleep(HELD_PACE);
            if !read.is_null() {
                unsafe { *read = n };
            }
            COUNTERS.held_reads.fetch_add(1, Ordering::Relaxed);
            set_last_error(0);
            return 1;
        }
        let ok = unsafe { real.call(h, buf, len, read, ol) };
        let err = last_error();
        if !ol.is_null() && PENDING_ANY.load(Ordering::Acquire) {
            forget(ol);
            set_last_error(err);
        }
        if matches!(read_now, Read::Held | Read::Standby) {
            if ok != 0 {
                let n = if !read.is_null() {
                    unsafe { *read }
                } else if !ol.is_null() {
                    unsafe { (*ol).internal_high as u32 }
                } else {
                    0
                };
                if read_now == Read::Standby {
                    overwrite_standby_rest(h, buf, n);
                } else {
                    hold(h, buf, n);
                }
            } else if err == ERROR_IO_PENDING && !ol.is_null() {
                let mut p = PENDING.lock();
                p.retain(|(o, _, _, _)| *o != ol as usize);
                if p.len() >= 64 {
                    p.remove(0);
                }
                p.push((ol as usize, h, buf as usize, read_now == Read::Standby));
                PENDING_ANY.store(true, Ordering::Release);
            }
        }
        set_last_error(err);
        ok
    }
}

fn forget(ol: *mut Overlapped) {
    if !PENDING_ANY.load(Ordering::Acquire) {
        return;
    }
    let mut p = PENDING.lock();
    if !p.is_empty() {
        p.retain(|(o, _, _, _)| *o != ol as usize);
        PENDING_ANY.store(!p.is_empty(), Ordering::Release);
    }
}

fn ex_track(ol: *mut Overlapped, h: usize, buf: *mut u8, f: Completion) {
    let mut p = EX_PENDING.lock();
    p.retain(|(o, _, _, _)| *o != ol as usize);
    p.push((ol as usize, h, buf as usize, f as usize));
}

fn ex_forget(ol: *mut Overlapped) {
    let mut p = EX_PENDING.lock();
    if !p.is_empty() {
        p.retain(|(o, _, _, _)| *o != ol as usize);
    }
}

fn ex_take(ol: *mut Overlapped) -> Option<(usize, usize, usize, usize)> {
    let mut p = EX_PENDING.lock();
    p.iter()
        .position(|(o, _, _, _)| *o == ol as usize)
        .map(|i| p.swap_remove(i))
}

crate::sys::ffi::ffi_fn! {
    /// `ReadFileEx`: the read's completion routine runs as an APC on the reading thread. A
    /// controller unplugged for this copy fails at once; one held still or in cloaked standby
    /// is read as it is, its report swapped for the held/resting one before the game's
    /// routine sees it (`held_done`).
    unsafe extern "system" fn read_file_ex(h: usize, buf: *mut u8, len: u32, ol: *mut Overlapped, done: Option<Completion>) -> i32 {
        let real = DETOURS.read_ex.get().unwrap();
        let read_now = if super::shm::attached() || crate::overlay::pads_held_back() { judge(h) } else { Read::Real };
        match (read_now, done) {
            (Read::Unplugged, _) => {
                set_last_error(ERROR_DEVICE_NOT_CONNECTED);
                0
            }
            (Read::Held | Read::Standby, Some(f)) if !ol.is_null() => {
                ex_track(ol, h, buf, f);
                let ok = unsafe { real.call(h, buf, len, ol, Some(held_done)) };
                if ok == 0 {
                    let err = last_error();
                    ex_forget(ol);
                    set_last_error(err);
                }
                ok
            }
            _ => unsafe { real.call(h, buf, len, ol, done) },
        }
    }
}

crate::sys::ffi::ffi_fn! {
    /// A held or standby `ReadFileEx` read finished: swap the buffer for the held/resting
    /// report before invoking the game's own completion routine.
    unsafe extern "system" fn held_done(err: u32, n: u32, ol: *mut Overlapped) {
        let Some((_, h, buf, f)) = ex_take(ol) else { return };
        if err == 0 {
            match judge(h) {
                Read::Held => {
                    hold(h, buf as *mut u8, n);
                    COUNTERS.held_reads.fetch_add(1, Ordering::Relaxed);
                }
                Read::Standby | Read::Unplugged => {
                    overwrite_standby_rest(h, buf as *mut u8, n);
                    COUNTERS.held_reads.fetch_add(1, Ordering::Relaxed);
                }
                Read::Real => {}
            }
        }
        let f: Completion = unsafe { std::mem::transmute(f) };
        unsafe { f(err, n, ol) };
    }
}

const ERROR_IO_INCOMPLETE: u32 = 996;
const WAIT_TIMEOUT_ERR: u32 = 258;
const WAIT_IO_COMPLETION_ERR: u32 = 192;

fn finished(h: usize, ol: *mut Overlapped, n: *mut u32, standby: bool) {
    let entry = {
        let mut p = PENDING.lock();
        let i = p
            .iter()
            .position(|(o, k, _, _)| *o == ol as usize && *k == h);
        let entry = i.map(|i| p.swap_remove(i));
        if entry.is_some() {
            PENDING_ANY.store(!p.is_empty(), Ordering::Release);
        }
        entry
    };
    if let (Some((_, _, buf, _)), false) = (entry, n.is_null()) {
        if standby {
            overwrite_standby_rest(h, buf as *mut u8, unsafe { *n });
        } else {
            hold(h, buf as *mut u8, unsafe { *n });
        }
    }
}

/// Called by `crate::overlapped` whenever `GetOverlappedResult` or `GetOverlappedResultEx`
/// returns. Preserves the calling thread's `GetLastError()`.
pub(crate) fn on_overlapped_result(h: usize, ol: *mut Overlapped, n: *mut u32, ok: bool) {
    if !PENDING_ANY.load(Ordering::Acquire) {
        return;
    }
    if !ok && !ol.is_null() {
        let err = last_error();
        if !matches!(
            err,
            ERROR_IO_INCOMPLETE | WAIT_TIMEOUT_ERR | WAIT_IO_COMPLETION_ERR
        ) {
            forget(ol);
        }
        set_last_error(err);
    }
    if ok && PENDING_ANY.load(Ordering::Acquire) {
        let err = last_error();
        match judge(h) {
            Read::Held => finished(h, ol, n, false),
            Read::Standby | Read::Unplugged => finished(h, ol, n, true),
            Read::Real => {
                // Read while it was held/standby, finished once it isn't: the report is
                // the device's own.
                forget(ol);
            }
        }
        set_last_error(err);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Files aren't devices, and aren't remembered: a game reading thousands of files
    /// never fills `KNOWN`, pushing its controllers out.
    #[test]
    fn files_are_not_devices_and_not_kept() {
        use std::os::windows::io::AsRawHandle;
        let path =
            std::env::temp_dir().join(format!("peerparty-hid-test-{}.bin", std::process::id()));
        std::fs::write(&path, b"not a controller").unwrap();
        let files: Vec<std::fs::File> = (0..KNOWN_MAX + 8)
            .map(|_| std::fs::File::open(&path).unwrap())
            .collect();
        for f in &files {
            assert!(device_of(f.as_raw_handle() as usize).is_none());
        }
        let known = KNOWN.lock();
        assert!(
            !files
                .iter()
                .any(|f| known.iter().any(|(k, _)| *k == f.as_raw_handle() as usize)),
            "no file handle is kept"
        );
        drop(known);
        drop(files);
        let _ = std::fs::remove_file(&path);
    }

    /// While the overlay holds the controllers, a read of a held device gets the report
    /// kept for it, the same each time, and only one that fits; a device with none kept
    /// yet gets none (its first real read is kept).
    #[test]
    fn a_held_device_reads_its_kept_report() {
        let h = 0x7000_1234usize;
        let mut buf = [0u8; 8];
        assert_eq!(
            unsafe { serve_held(h, buf.as_mut_ptr(), 8) },
            None,
            "nothing kept yet"
        );
        let first = [1u8, 2, 3, 4];
        let mut got = first;
        hold(h, got.as_mut_ptr(), 4);
        // A later report is overwritten with the kept one.
        let mut later = [9u8, 9, 9, 9];
        hold(h, later.as_mut_ptr(), 4);
        assert_eq!(later, first);
        assert_eq!(unsafe { serve_held(h, buf.as_mut_ptr(), 8) }, Some(4));
        assert_eq!(&buf[..4], &first);
        let mut small = [0u8; 2];
        assert_eq!(
            unsafe { serve_held(h, small.as_mut_ptr(), 2) },
            None,
            "doesn't fit"
        );
        // A larger completed read buffer gets the held report and zeroes trailing bytes.
        let mut larger = [7u8; 6];
        hold(h, larger.as_mut_ptr(), 6);
        assert_eq!(larger, [1, 2, 3, 4, 0, 0]);
        reopened(h);
        assert_eq!(
            unsafe { serve_held(h, buf.as_mut_ptr(), 8) },
            None,
            "cleared on reopen"
        );
    }

    /// More than 64 in-flight `ReadFileEx` reads never evict earlier entries, and
    /// forgetting a failed read removes its entry so its stale callback never fires.
    #[test]
    fn ex_pending_retains_over_64_and_forgets_on_failure() {
        static CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        unsafe extern "system" fn count_done(_err: u32, _n: u32, _ol: *mut Overlapped) {
            CALLS.fetch_add(1, Ordering::Relaxed);
        }

        CALLS.store(0, Ordering::Relaxed);
        let mut ols: Vec<Overlapped> = (0..80).map(|_| unsafe { std::mem::zeroed() }).collect();
        for (i, ol) in ols.iter_mut().enumerate() {
            ex_track(ol, 0x1000 + i, std::ptr::null_mut(), count_done);
        }

        // Simulates `real.call(...) == 0`: forgetting removes the entry so `held_done` won't fire.
        ex_forget(&mut ols[0]);
        unsafe { held_done(1, 0, &mut ols[0]) };
        assert_eq!(CALLS.load(Ordering::Relaxed), 0);

        // Re-track slot 0 and complete all 80 in-flight reads; none of the >64 entries are dropped.
        ex_track(&mut ols[0], 0x1000, std::ptr::null_mut(), count_done);
        for ol in &mut ols {
            unsafe { held_done(1, 0, ol) };
        }
        assert_eq!(CALLS.load(Ordering::Relaxed), 80);

        let p = EX_PENDING.lock();
        assert!(!ols.iter().any(|ol| {
            let ptr = ol as *const Overlapped as usize;
            p.iter().any(|(o, _, _, _)| *o == ptr)
        }));
    }

    /// Closing the overlay clears overlay-held overlapped reads while keeping in-flight
    /// cloaked standby reads tracked so they still receive resting bytes on completion.
    #[test]
    fn hidden_preserves_standby_pending_reads_and_devices_changed_clears_flags() {
        let _turn = crate::overlay::test_turn();
        {
            let mut p = PENDING.lock();
            p.clear();
            p.push((0x1111, 0xAAAA, 0x2000, false));
            p.push((0x2222, 0xBBBB, 0x3000, true));
            PENDING_ANY.store(true, Ordering::Release);
        }
        hidden();
        assert!(PENDING_ANY.load(Ordering::Acquire));
        {
            let mut p = PENDING.lock();
            assert_eq!(*p, vec![(0x2222, 0xBBBB, 0x3000, true)]);
            p.clear();
            PENDING_ANY.store(false, Ordering::Release);
        }

        GONE.lock().push(0xCCCC);
        GONE_ANY.store(true, Ordering::Release);
        KNOWN.lock().push((0xCCCC, None));
        KNOWN_ANY.store(true, Ordering::Release);
        devices_changed();
        assert!(!GONE_ANY.load(Ordering::Acquire));
        assert!(!KNOWN_ANY.load(Ordering::Acquire));
    }

    /// Lock-free handle cache hits, misses, bucket eviction preferring `NonHid` over `Hid`,
    /// sentinel rejection, and invalidation on `invalidate_handle`, `reopened`, and `devices_changed`.
    #[test]
    fn handle_cache_hit_miss_eviction_and_invalidation() {
        let _turn = crate::overlay::test_turn();
        handle_cache_clear();

        // Sentinel handles are never cached.
        handle_cache_put(0, HandleKind::NonHid);
        handle_cache_put(usize::MAX, HandleKind::Hid);
        assert_eq!(handle_cache_get(0), None);
        assert_eq!(handle_cache_get(usize::MAX), None);

        let h_file = 0x5100_0004usize;
        let h_pad = 0x5100_0008usize;
        assert_eq!(handle_cache_get(h_file), None);
        assert_eq!(handle_cache_get(h_pad), None);

        handle_cache_put(h_file, HandleKind::NonHid);
        handle_cache_put(h_pad, HandleKind::Hid);
        assert_eq!(handle_cache_get(h_file), Some(HandleKind::NonHid));
        assert_eq!(handle_cache_get(h_pad), Some(HandleKind::Hid));

        // Reclassifying the same handle updates in place.
        handle_cache_put(h_file, HandleKind::Hid);
        assert_eq!(handle_cache_get(h_file), Some(HandleKind::Hid));

        // Closing a handle drops its classification and bumps the cache epoch.
        let epoch_before = HANDLE_CACHE_EPOCH.load(Ordering::Acquire);
        let verdict_epoch_before = VERDICT_EPOCH.load(Ordering::Acquire);
        invalidate_handle(h_file);
        assert_eq!(handle_cache_get(h_file), None);
        assert_ne!(HANDLE_CACHE_EPOCH.load(Ordering::Acquire), epoch_before);
        // Invalidating a Hid entry also bumps VERDICT_EPOCH.
        assert_ne!(VERDICT_EPOCH.load(Ordering::Acquire), verdict_epoch_before);

        // `reopened` drops both handle cache and verdict epoch.
        let ve = VERDICT_EPOCH.load(Ordering::Acquire);
        reopened(h_pad);
        assert_eq!(handle_cache_get(h_pad), None);
        assert_ne!(VERDICT_EPOCH.load(Ordering::Acquire), ve);

        // Fill a single bucket with 1 Hid handle + 16 NonHid handles: the Hid handle must
        // survive eviction because NonHid slots are evicted first.
        let target_bucket = handle_cache_bucket(0x5200_0004);
        let mut same_bucket = Vec::new();
        let mut cand = 0x5200_0004usize;
        while same_bucket.len() < HANDLE_CACHE_WAYS * 2 + 2 {
            if handle_cache_bucket(cand) == target_bucket {
                same_bucket.push(cand);
            }
            cand += 4;
        }
        let pinned_hid = same_bucket[0];
        handle_cache_put(pinned_hid, HandleKind::Hid);
        for &h in &same_bucket[1..] {
            handle_cache_put(h, HandleKind::NonHid);
        }
        assert_eq!(
            handle_cache_get(pinned_hid),
            Some(HandleKind::Hid),
            "active Hid handle should not be evicted by NonHid churn"
        );

        // `devices_changed` clears the entire handle cache.
        devices_changed();
        assert_eq!(handle_cache_get(pinned_hid), None);
    }

    /// Real disk file handles are classified as `NonHid`, cached in `HANDLE_CACHE`,
    /// preserve `GetLastError()`, and clear cleanly on invalidation.
    #[test]
    fn classify_handle_caches_real_file_and_preserves_last_error() {
        use std::os::windows::io::AsRawHandle;
        let _turn = crate::overlay::test_turn();
        handle_cache_clear();

        let path = std::env::temp_dir().join(format!(
            "peerparty-hid-cache-test-{}.bin",
            std::process::id()
        ));
        std::fs::write(&path, b"cache test").unwrap();
        let file = std::fs::File::open(&path).unwrap();
        let h = file.as_raw_handle() as usize;

        set_last_error(0x1234);
        assert_eq!(classify_handle(h), HandleKind::NonHid);
        assert_eq!(last_error(), 0x1234);
        assert_eq!(handle_cache_get(h), Some(HandleKind::NonHid));

        invalidate_handle(h);
        assert_eq!(handle_cache_get(h), None);
        assert_eq!(classify_handle(h), HandleKind::NonHid);
        assert_eq!(handle_cache_get(h), Some(HandleKind::NonHid));

        drop(file);
        invalidate_handle(h);
        let _ = std::fs::remove_file(&path);
    }

    /// Lock-free verdict cache hits, misses on stamp/epoch changes, and concurrent
    /// read/write/invalidation stress without torn verdicts.
    #[test]
    fn verdict_cache_correctness_and_concurrency() {
        let _turn = crate::overlay::test_turn();
        handle_cache_clear();
        let epoch = VERDICT_EPOCH.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        let h = 0x5300_0040usize;
        let stamp = 0xDEAD_BEEF_CAFE_0001u64;

        assert_eq!(verdict_cache_get(h, epoch, stamp), None);
        for (r, key) in [
            (Read::Real, 0x1111_2222_3333_4444u64),
            (Read::Held, 0),
            (Read::Standby, 0),
            (Read::Unplugged, 0),
        ] {
            verdict_cache_put(h, epoch, stamp, r, key);
            assert_eq!(verdict_cache_get(h, epoch, stamp), Some((r, key)));
            assert_eq!(verdict_cache_get(h, epoch, stamp ^ 1), None);
            assert_eq!(verdict_cache_get(h, epoch.wrapping_add(1), stamp), None);
        }

        // `hidden()`, `reopened()`, and `devices_changed()` each bump VERDICT_EPOCH.
        let e1 = VERDICT_EPOCH.load(Ordering::Acquire);
        hidden();
        let e2 = VERDICT_EPOCH.load(Ordering::Acquire);
        assert_ne!(e1, e2);
        reopened(h);
        let e3 = VERDICT_EPOCH.load(Ordering::Acquire);
        assert_ne!(e2, e3);
        devices_changed();
        let e4 = VERDICT_EPOCH.load(Ordering::Acquire);
        assert_ne!(e3, e4);

        // Concurrent writers, readers, and invalidators must never observe torn pairs.
        let stress_epoch = VERDICT_EPOCH.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        let stress_stamp = 0xABCD_0123_4567_89EFu64;
        let handles: Vec<usize> = (0..16).map(|i| 0x5400_0004 + i * 4).collect();
        std::thread::scope(|s| {
            for t in 0..4usize {
                let hs = &handles;
                s.spawn(move || {
                    for iter in 0..2000usize {
                        let h = hs[(iter + t) & 15];
                        if iter & 1 == 0 {
                            handle_cache_put(h, HandleKind::Hid);
                            verdict_cache_put(h, stress_epoch, stress_stamp, Read::Real, h as u64);
                        } else {
                            handle_cache_put(h, HandleKind::NonHid);
                            verdict_cache_put(h, stress_epoch, stress_stamp, Read::Unplugged, 0);
                        }
                        if iter & 15 == 0 {
                            let _ = handle_cache_remove(h);
                        }
                        if let Some((r, key)) = verdict_cache_get(h, stress_epoch, stress_stamp) {
                            match r {
                                Read::Real => assert_eq!(key, h as u64, "torn own_key"),
                                Read::Unplugged => assert_eq!(key, 0, "torn unplugged own_key"),
                                _ => panic!("unexpected verdict {r:?}"),
                            }
                        }
                    }
                });
            }
        });
        handle_cache_clear();
        VERDICT_EPOCH.fetch_add(1, Ordering::AcqRel);
    }
}
