use std::collections::HashMap;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use peerparty_core::sync::traced::Mutex;

use super::addr::fix_from;
use super::hooks::{
    Completion, CreateTpIo, HOOKS, OverlappedEntry, TpIoCallback, TpWrap, WSA_IO_INCOMPLETE,
    WSA_IO_PENDING,
};
use super::state::STATE;
use crate::log;
use crate::sys::detour::DetourSlot;
use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::sys::win::LastErrorGuard;

/// OVERLAPPED's hEvent, after Internal, InternalHigh and the 8-byte offset.
pub(super) const OV_EVENT: usize = 2 * size_of::<usize>() + 8;
/// STATUS_PENDING in OVERLAPPED.Internal: not finished yet.
pub(super) const STATUS_PENDING: usize = 0x103;
/// More than this many in flight: the game collects them some way that isn't hooked,
/// so the table is cleared rather than grown.
pub(super) const MAX_PENDING: usize = 4096;

/// An overlapped WSARecvFrom still in flight: its socket, where the game wants the
/// sender written (and that buffer's size), and its completion routine if it gave one.
///
/// A receive the game collects some way that isn't hooked leaves its entry behind, and
/// the OVERLAPPED may then carry another operation: an entry goes when the same
/// OVERLAPPED starts a send or a ConnectEx, a completion that names a socket must be
/// on this one, and the sender buffer must still be there to be read (L-93).
#[derive(Clone, Copy)]
pub(super) struct Pending {
    pub(super) socket: usize,
    pub(super) from: usize,
    pub(super) cap: i32,
    pub(super) routine: Option<Completion>,
    /// The OVERLAPPED's hEvent when it had one: a game that waits on that event and then
    /// reads the result itself is seen through its wait (`completed_by_events`).
    pub(super) event: usize,
}

#[inline]
pub(super) fn event_bit_index(h: usize) -> usize {
    let x = (h as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    (x >> 58) as usize
}

#[inline]
pub(super) fn event_bit(h: usize) -> u64 {
    1u64 << event_bit_index(h)
}

/// NTSTATUS success check for `OVERLAPPED.Internal`: values below `0x8000_0000`
/// are success/informational (`NT_SUCCESS`).
#[inline]
pub(super) fn nt_status_ok(internal: usize) -> bool {
    (internal as u32) < 0x8000_0000
}

/// The event an OVERLAPPED names (0 for none or one we can't read).
///
/// # Safety
/// If `ov` is non-null, it is checked with `sys::read::readable` before reading `hEvent`.
pub(super) unsafe fn ov_event(ov: *mut u8) -> usize {
    if ov.is_null() || !crate::sys::read::readable(ov as usize, OV_EVENT + size_of::<usize>()) {
        return 0;
    }
    // The low bit only says "no completion port packet" for that call.
    // SAFETY: Verified `ov` is non-null and readable for `OV_EVENT + sizeof(usize)` bytes.
    unsafe { std::ptr::read_unaligned(ov.add(OV_EVENT).cast::<usize>()) & !1 }
}

struct PendingTable {
    map: HashMap<usize, Pending>,
    /// Per-bit refcount for `event_mask` (one bucket per bit of the 64-bit bloom filter).
    event_buckets: [u32; 64],
    /// Total entries in `map` with `event != 0`.
    event_count: usize,
    /// Cached 64-bit mask matching non-zero entries of `event_buckets`.
    event_mask: u64,
}

impl PendingTable {
    fn new() -> Self {
        Self {
            map: HashMap::new(),
            event_buckets: [0; 64],
            event_count: 0,
            event_mask: 0,
        }
    }

    fn inc_event(&mut self, event: usize) {
        if event == 0 {
            return;
        }
        let idx = event_bit_index(event);
        if let Some(slot) = self.event_buckets.get_mut(idx) {
            let prev = *slot;
            *slot = prev.saturating_add(1);
            self.event_count += 1;
            if prev == 0 {
                self.event_mask |= 1u64 << idx;
            }
        }
    }

    fn dec_event_fields(
        buckets: &mut [u32; 64],
        count: &mut usize,
        mask: &mut u64,
        event: usize,
    ) -> bool {
        if event == 0 {
            return false;
        }
        let idx = event_bit_index(event);
        let Some(slot) = buckets.get_mut(idx) else {
            return false;
        };
        let next = slot.saturating_sub(1);
        *slot = next;
        *count = count.saturating_sub(1);
        if next == 0 {
            *mask &= !(1u64 << idx);
        }
        true
    }

    fn dec_event(&mut self, event: usize) {
        Self::dec_event_fields(
            &mut self.event_buckets,
            &mut self.event_count,
            &mut self.event_mask,
            event,
        );
    }

    /// Inserts `p` for `ov`. Returns `true` if event counts/mask changed.
    fn insert(&mut self, ov: usize, p: Pending) -> bool {
        let new_event = p.event;
        let old_event = self.map.insert(ov, p).map_or(0, |o| o.event);
        if old_event != new_event {
            self.dec_event(old_event);
            self.inc_event(new_event);
            true
        } else {
            false
        }
    }

    fn remove(&mut self, ov: usize) -> Option<Pending> {
        let p = self.map.remove(&ov)?;
        if p.event != 0 {
            self.dec_event(p.event);
        }
        Some(p)
    }

    /// Drops entries without a completion routine. Returns `true` if counts/mask should be republished.
    fn retain_routines(&mut self) -> bool {
        let mut dropped_events = false;
        let buckets = &mut self.event_buckets;
        let count = &mut self.event_count;
        let mask = &mut self.event_mask;
        self.map.retain(|_, p| {
            if p.routine.is_some() {
                true
            } else {
                dropped_events |= Self::dec_event_fields(buckets, count, mask, p.event);
                false
            }
        });
        dropped_events || self.map.is_empty()
    }

    #[cfg(test)]
    fn clear(&mut self) {
        self.map.clear();
        self.event_buckets = [0; 64];
        self.event_count = 0;
        self.event_mask = 0;
    }
}

/// Consolidated state for in-flight overlapped receives, their O(1) wait-hook fast-path
/// atomics, and wrapped completion routines.
///
/// Lock discipline:
/// - `table` (`net.ipfwd.pending`) and `routines` (`net.ipfwd.routines`) are never held
///   simultaneously; acquire one, release it, then acquire the other if needed.
/// - `any_pending`, `event_pending`, and `event_mask` are mutated exclusively while holding
///   `table` (`publish_counts`), with `Release` stores on `event_mask`/`event_pending` paired
///   with `Acquire` loads in `handles_may_match`.
/// - `routines` is kept separate from `table` because a receive can be collected first via
///   `WSAGetOverlappedResult` while its completion routine is still queued to run; only
///   `completion_shim` (or an immediate failure) removes an entry from `routines`.
pub(super) struct PendingState {
    /// Spares completion hooks a lock when no overlapped receives are in flight.
    any_pending: AtomicBool,
    /// How many in-flight receives name an event (`Pending::event`): only then can a wait finish one.
    event_pending: AtomicUsize,
    /// 64-bit bloom filter over active `Pending::event` handles so unrelated waits skip `table`.
    event_mask: AtomicU64,
    table: LazyLock<Mutex<PendingTable>>,
    routines: LazyLock<Mutex<HashMap<usize, Completion>>>,
}

impl PendingState {
    pub(super) const fn new() -> Self {
        Self {
            any_pending: AtomicBool::new(false),
            event_pending: AtomicUsize::new(0),
            event_mask: AtomicU64::new(0),
            table: LazyLock::new(|| Mutex::new("net.ipfwd.pending", PendingTable::new())),
            routines: LazyLock::new(|| Mutex::new("net.ipfwd.routines", HashMap::new())),
        }
    }

    fn publish_counts(&self, t: &PendingTable) {
        self.event_mask.store(t.event_mask, Ordering::Release);
        self.event_pending.store(t.event_count, Ordering::Release);
        self.any_pending.store(!t.map.is_empty(), Ordering::Relaxed);
    }

    #[inline]
    pub(super) fn any_pending(&self) -> bool {
        self.any_pending.load(Ordering::Relaxed)
    }

    /// Whether a wait could have finished a receive we track: one noted with an event is
    /// pending. Every wait in the game goes through these hooks (render, audio and pool
    /// threads, thousands a second), and nearly always there's none: one atomic load.
    #[inline]
    pub(super) fn waits_matter(&self) -> bool {
        self.event_pending.load(Ordering::Relaxed) != 0
    }

    #[inline]
    pub(super) fn handles_may_match(&self, handles: &[usize]) -> bool {
        let mask = self.event_mask.load(Ordering::Acquire);
        mask != 0
            && handles
                .iter()
                .any(|&h| h != 0 && (mask & event_bit(h)) != 0)
    }

    pub(super) fn note_pending(&self, ov: usize, p: Pending) {
        let mut t = lock_ordered(&self.table, LockLevel::Net, "net.ipfwd.pending");
        if t.map.len() >= MAX_PENDING && !t.map.contains_key(&ov) {
            log!(
                "ipfwd: {MAX_PENDING} overlapped receives never collected through a hooked call; forgetting them"
            );
            // First drop entries without a completion routine.
            if t.retain_routines() {
                self.publish_counts(&t);
            }
            // If routine-bearing entries alone still fill the table, keep them and their
            // `routines` entries intact so in-flight OS completion callbacks are never dropped.
            if t.map.len() >= MAX_PENDING {
                log!(
                    "ipfwd: {MAX_PENDING} routine-bearing overlapped receives still pending; skipping sender tracking for new receive"
                );
                return;
            }
        }
        if t.insert(ov, p) {
            self.publish_counts(&t);
        } else {
            self.any_pending.store(true, Ordering::Relaxed);
        }
    }

    /// Drops any tracked pending receives on socket `s` when it is closed via `closesocket`.
    ///
    /// Saved completion routines stay in `routines` because closing a socket cancels
    /// pending overlapped receives and queues `WSA_OPERATION_ABORTED` to `completion_shim`;
    /// only `completion_shim` (or an immediate failure) removes them.
    pub(super) fn forget_socket(&self, s: usize) {
        if s == 0 || !self.any_pending() {
            return;
        }
        let mut guard = lock_ordered(&self.table, LockLevel::Net, "net.ipfwd.pending");
        let t = &mut *guard;
        let mut removed_events = false;
        let buckets = &mut t.event_buckets;
        let count = &mut t.event_count;
        let mask = &mut t.event_mask;
        t.map.retain(|_, p| {
            if p.socket == s {
                removed_events |= PendingTable::dec_event_fields(buckets, count, mask, p.event);
                false
            } else {
                true
            }
        });
        if removed_events || t.map.is_empty() {
            self.publish_counts(t);
        }
    }

    pub(super) fn take_pending(&self, ov: usize) -> Option<Pending> {
        if ov == 0 || !self.any_pending() {
            return None;
        }
        let mut t = lock_ordered(&self.table, LockLevel::Net, "net.ipfwd.pending");
        let p = t.remove(ov)?;
        if p.event != 0 {
            self.publish_counts(&t);
        } else if t.map.is_empty() {
            self.any_pending.store(false, Ordering::Relaxed);
        }
        Some(p)
    }

    pub(super) fn take_pending_on(&self, s: usize, ov: usize) -> Option<Pending> {
        if ov == 0 || !self.any_pending() {
            return None;
        }
        let mut t = lock_ordered(&self.table, LockLevel::Net, "net.ipfwd.pending");
        if let std::collections::hash_map::Entry::Occupied(entry) = t.map.entry(ov)
            && entry.get().socket == s
        {
            let p = entry.remove();
            if p.event != 0 {
                t.dec_event(p.event);
                self.publish_counts(&t);
            } else if t.map.is_empty() {
                self.any_pending.store(false, Ordering::Relaxed);
            }
            Some(p)
        } else {
            None
        }
    }

    /// An OVERLAPPED starts another operation: a receive noted for it was collected some
    /// way we didn't see, and is forgotten (one with a routine of ours ran it already).
    pub(super) fn overlapped_reused(&self, ov: usize) {
        if ov != 0 && self.any_pending() {
            let mut t = lock_ordered(&self.table, LockLevel::Net, "net.ipfwd.pending");
            if let std::collections::hash_map::Entry::Occupied(entry) = t.map.entry(ov)
                && entry.get().routine.is_none()
            {
                let p = entry.remove();
                if p.event != 0 {
                    t.dec_event(p.event);
                    self.publish_counts(&t);
                } else if t.map.is_empty() {
                    self.any_pending.store(false, Ordering::Relaxed);
                }
            }
        }
    }

    pub(super) fn insert_routine(&self, ov: usize, f: Completion) {
        let mut routines = lock_ordered(&self.routines, LockLevel::Net, "net.ipfwd.routines");
        if routines.len() >= MAX_PENDING && !routines.contains_key(&ov) {
            crate::log_throttled!(4, |n| {
                log!(
                    "ipfwd: {MAX_PENDING}+ completion routines still in flight; retaining active entries (n={n})"
                );
            });
        }
        routines.insert(ov, f);
    }

    pub(super) fn take_routine(&self, ov: usize) -> Option<Completion> {
        lock_ordered(&self.routines, LockLevel::Net, "net.ipfwd.routines").remove(&ov)
    }

    /// An overlapped receive finished (`ok`: successfully): its sender is fixed.
    pub(super) fn completed(&self, ov: usize, ok: bool) -> Option<Pending> {
        // SAFETY: `finish_pending` checks `from` writability for `cap` bytes before calling `fix_from`.
        self.completed_with(ov, ok, |s, from, fromlen| unsafe {
            fix_from(s, from, fromlen);
        })
    }

    pub(super) fn completed_with(
        &self,
        ov: usize,
        ok: bool,
        fix: impl FnOnce(usize, *mut u8, *mut i32),
    ) -> Option<Pending> {
        let p = self.take_pending(ov)?;
        Some(finish_pending(p, ok, fix))
    }

    /// A completion on socket `s`: only a receive noted on that socket is taken.
    pub(super) fn completed_on(&self, s: usize, ov: usize, ok: bool) -> Option<Pending> {
        let p = self.take_pending_on(s, ov)?;
        // SAFETY: `finish_pending` checks `from` writability for `cap` bytes before calling `fix_from`.
        Some(finish_pending(p, ok, |sock, from, fromlen| unsafe {
            fix_from(sock, from, fromlen);
        }))
    }

    /// A wait on `handles` returned with them signalled: receives noted with one of them as
    /// their event that have finished (OVERLAPPED.Internal no longer STATUS_PENDING) get
    /// their sender fixed, before the game reads it.
    pub(super) fn completed_by_events(&self, handles: &[usize]) {
        if handles.is_empty() || !self.handles_may_match(handles) {
            return;
        }
        let single = if handles.len() == 1 {
            handles.first().copied()
        } else {
            None
        };
        let mut stack = [0usize; 64];
        let mut stack_len = 0usize;
        let mut overflow = Vec::new();
        {
            let t = lock_ordered(&self.table, LockLevel::Net, "net.ipfwd.pending");
            for (&ov, p) in &t.map {
                let matched = p.event != 0
                    && match single {
                        Some(h0) => p.event == h0,
                        None => handles.contains(&p.event),
                    };
                if !matched {
                    continue;
                }
                if let Some(slot) = stack.get_mut(stack_len) {
                    *slot = ov;
                    stack_len += 1;
                } else {
                    overflow.push(ov);
                }
            }
        }
        let candidates = stack
            .get(..stack_len)
            .unwrap_or(&[])
            .iter()
            .copied()
            .chain(overflow);
        let mut ready: Vec<(usize, bool)> = Vec::new();
        for ov in candidates {
            if crate::sys::read::readable(ov, size_of::<usize>()) {
                // SAFETY: Verified `ov` is readable for `sizeof(usize)` bytes; volatile read observes completion status.
                let st = unsafe { std::ptr::read_volatile(ov as *const usize) };
                if st != STATUS_PENDING {
                    ready.push((ov, nt_status_ok(st)));
                }
            }
        }
        if ready.is_empty() {
            return;
        }
        let mut taken: Vec<(Pending, bool)> = Vec::with_capacity(ready.len());
        {
            let mut t = lock_ordered(&self.table, LockLevel::Net, "net.ipfwd.pending");
            let mut removed_events = false;
            for (ov, ok) in ready {
                if let Some(p) = t.remove(ov) {
                    removed_events |= p.event != 0;
                    taken.push((p, ok));
                }
            }
            if removed_events || t.map.is_empty() {
                self.publish_counts(&t);
            }
        }
        for (p, ok) in taken {
            // SAFETY: `finish_pending` checks `from` writability for `cap` bytes before calling `fix_from`.
            finish_pending(p, ok, |s, from, fromlen| unsafe {
                fix_from(s, from, fromlen);
            });
        }
    }

    /// Clears all pending receives, bloom-filter counters, and saved completion routines.
    #[cfg(test)]
    pub(super) fn reset(&self) {
        {
            let mut t = crate::sys::lock(&self.table);
            t.clear();
            self.publish_counts(&t);
        }
        crate::sys::lock(&self.routines).clear();
    }

    #[cfg(test)]
    pub(super) fn event_pending_count(&self) -> usize {
        self.event_pending.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(super) fn event_mask_bits(&self) -> u64 {
        self.event_mask.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(super) fn contains(&self, ov: usize) -> bool {
        crate::sys::lock(&self.table).map.contains_key(&ov)
    }

    #[cfg(test)]
    pub(super) fn event_bucket_count(&self, idx: usize) -> u32 {
        crate::sys::lock(&self.table).event_buckets[idx]
    }

    #[cfg(test)]
    pub(super) fn routines_len(&self) -> usize {
        crate::sys::lock(&self.routines).len()
    }
}

pub(super) static PENDING: PendingState = PendingState::new();

fn finish_pending(p: Pending, ok: bool, fix: impl FnOnce(usize, *mut u8, *mut i32)) -> Pending {
    // fix_from checks the buffer still holds one of the forwarder's loopback aliases
    // or a virtual LAN backing address, so one the game has reused since is left alone;
    // one no longer writable isn't touched.
    if ok && p.cap > 0 && crate::sys::win::writable(p.from, p.cap as usize) {
        let mut len = p.cap;
        fix(p.socket, p.from as *mut u8, &mut len);
    }
    p
}

/// GetOverlappedResult(Ex) returned `ok` (overlapped.rs detours call this): a receive
/// that finished has its sender fixed. The thread's last error is kept.
pub fn overlapped_result(ov: usize, ok: bool) {
    if ov == 0 || !PENDING.any_pending() {
        return;
    }
    let err = LastErrorGuard::new();
    // ERROR_IO_INCOMPLETE: still running; anything else that failed is done.
    if ok || err.saved() != WSA_IO_INCOMPLETE as u32 {
        PENDING.completed(ov, ok);
    }
}

/// A socket (or a pipe: GetFileType can't tell them apart). The thread's last error
/// is kept.
fn socket_like(h: usize) -> bool {
    use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_PIPE, GetFileType};
    let _err = LastErrorGuard::new();
    // SAFETY: `GetFileType` accepts any handle value after rejecting 0 and INVALID_HANDLE_VALUE.
    h != 0 && h != usize::MAX && unsafe { GetFileType(h as _) } == FILE_TYPE_PIPE
}

pub(super) fn should_wrap_io(
    callback: usize,
    active: bool,
    is_socket: impl FnOnce() -> bool,
) -> bool {
    callback != 0 && active && is_socket()
}

/// Wraps a `CreateThreadpoolIo` callback so completed receives fix their sender before the game runs.
///
/// # Safety
/// Arguments must be forwarded directly from a `CreateThreadpoolIo` call, with `callback` pointing to a valid `PTP_WIN32_IO_CALLBACK` when non-zero.
unsafe fn wrap_tp_io(
    slot: &DetourSlot<CreateTpIo>,
    file: usize,
    callback: usize,
    context: usize,
    env: usize,
) -> usize {
    let Some(real) = slot.get() else {
        return 0;
    };
    if !should_wrap_io(
        callback,
        STATE.fwd().is_some() || crate::net::vlan::active(),
        || socket_like(file),
    ) {
        // SAFETY: Forwarding original `CreateThreadpoolIo` arguments to the hooked real function.
        return unsafe { real.call(file, callback, context, env) };
    }
    // SAFETY: Caller guarantees non-zero `callback` is a valid `TpIoCallback` function pointer.
    let callback = unsafe { std::mem::transmute::<usize, TpIoCallback>(callback) };
    let wrap = Box::into_raw(Box::new(TpWrap { callback, context }));
    // SAFETY: Calling real `CreateThreadpoolIo` with `tp_io_shim` and our heap-allocated `TpWrap` context.
    let io = unsafe { real.call(file, tp_io_shim as *const () as usize, wrap as usize, env) };
    if io == 0 {
        // Not made: nothing will call it.
        // SAFETY: `real.call` failed so `wrap` was never handed to the thread pool and can be dropped.
        drop(unsafe { Box::from_raw(wrap) });
    }
    io
}

crate::sys::ffi::ffi_fn! {
    /// CreateThreadpoolIo for a socket: the callback is wrapped, so a receive that
    /// completes through it has its sender fixed first. The wrapper (two words) lives as
    /// long as the process: the pool may still call it after CloseThreadpoolIo returns.
    pub(super) unsafe extern "system" fn detour_create_tp_io(
        file: usize,
        callback: usize,
        context: usize,
        env: usize,
    ) -> usize {
        // SAFETY: Forwarding original `CreateThreadpoolIo` arguments to `wrap_tp_io`.
        unsafe { wrap_tp_io(&HOOKS.create_tp_io, file, callback, context, env) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_create_tp_io_k32(
        file: usize,
        callback: usize,
        context: usize,
        env: usize,
    ) -> usize {
        // SAFETY: Forwarding original `kernel32!CreateThreadpoolIo` arguments to `wrap_tp_io`.
        unsafe { wrap_tp_io(&HOOKS.create_tp_io_k32, file, callback, context, env) }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn tp_io_shim(
        instance: usize,
        context: usize,
        ov: *mut u8,
        result: u32,
        bytes: usize,
        io: usize,
    ) {
        // SAFETY: `context` is the leaked `Box<TpWrap>` installed by `wrap_tp_io`.
        let w = unsafe { &*(context as *const TpWrap) };
        PENDING.completed(ov as usize, result == 0);
        // SAFETY: Invoking the original game callback with its saved context and completion parameters.
        unsafe { (w.callback)(instance, w.context, ov, result, bytes, io) };
    }
}

crate::sys::ffi::ffi_fn! {
    /// BindIoCompletionCallback for a socket: its routine goes behind ours (see
    /// `HOOKS.bind_routine`).
    pub(super) unsafe extern "system" fn detour_bind_io(
        file: usize,
        routine: usize,
        flags: u32,
    ) -> i32 {
        let Some(real) = HOOKS.bind_io.get() else {
            return 0;
        };
        if !should_wrap_io(
            routine,
            STATE.fwd().is_some() || crate::net::vlan::active(),
            || socket_like(file),
        ) {
            // SAFETY: Forwarding original `BindIoCompletionCallback` arguments to the hooked real function.
            return unsafe { real.call(file, routine, flags) };
        }
        if *HOOKS.bind_routine.get_or_init(|| routine) != routine {
            if !HOOKS.bind_second_routine_said.swap(true, Ordering::Relaxed) {
                log!("ipfwd: BindIoCompletionCallback with a second routine: its receives keep a loopback sender");
            }
            // SAFETY: Forwarding original `BindIoCompletionCallback` arguments to the hooked real function.
            return unsafe { real.call(file, routine, flags) };
        }
        // SAFETY: Installing `bind_shim` in place of the single saved `bind_routine`.
        unsafe { real.call(file, bind_shim as *const () as usize, flags) }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn bind_shim(err: u32, bytes: u32, ov: *mut u8) {
        PENDING.completed(ov as usize, err == 0);
        let Some(routine) = HOOKS.bind_routine.get().copied() else {
            return;
        };
        // SAFETY: `HOOKS.bind_routine` was saved from `BindIoCompletionCallback` as `LPOVERLAPPED_COMPLETION_ROUTINE`.
        let f = unsafe {
            std::mem::transmute::<usize, unsafe extern "system" fn(u32, u32, *mut u8)>(routine)
        };
        // SAFETY: Forwarding the completion parameters to the original routine.
        unsafe { f(err, bytes, ov) };
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn completion_shim(
        err: u32,
        bytes: u32,
        ov: *mut u8,
        flags: u32,
    ) {
        // The sender, unless another way of collecting it fixed it already.
        PENDING.completed(ov as usize, err == 0);
        if let Some(f) = PENDING.take_routine(ov as usize) {
            // SAFETY: Invoking the original `LPWSAOVERLAPPED_COMPLETION_ROUTINE` saved for `ov`.
            unsafe { f(err, bytes, ov, flags) };
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_getqueued(
        port: usize,
        bytes: *mut u32,
        key: *mut usize,
        ov: *mut *mut u8,
        ms: u32,
    ) -> i32 {
        let Some(real) = HOOKS.getqueued.get() else {
            return 0;
        };
        // SAFETY: Forwarding original `GetQueuedCompletionStatus` arguments to the hooked real function.
        let r = unsafe { real.call(port, bytes, key, ov, ms) };
        if PENDING.any_pending() && !ov.is_null() {
            // SAFETY: Checked `ov` is non-null and populated by `real.call`.
            let o = unsafe { *ov };
            if !o.is_null() {
                let _err = LastErrorGuard::new();
                PENDING.completed(o as usize, r != 0);
            }
        }
        r
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_getqueued_ex(
        port: usize,
        entries: *mut OverlappedEntry,
        count: u32,
        removed: *mut u32,
        ms: u32,
        alertable: i32,
    ) -> i32 {
        let Some(real) = HOOKS.getqueued_ex.get() else {
            return 0;
        };
        // SAFETY: Forwarding original `GetQueuedCompletionStatusEx` arguments to the hooked real function.
        let r = unsafe { real.call(port, entries, count, removed, ms, alertable) };
        if r != 0 && PENDING.any_pending() && !entries.is_null() && !removed.is_null() {
            let _err = LastErrorGuard::new();
            // SAFETY: `real.call` succeeded and `removed` is non-null; clamped to `count`.
            let n = unsafe { *removed }.min(count) as usize;
            // SAFETY: `entries` holds at least `n` initialized `OverlappedEntry` items written by `real.call`.
            for e in unsafe { std::slice::from_raw_parts(entries, n) } {
                PENDING.completed(e.ov as usize, nt_status_ok(e.internal));
            }
        }
        r
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_wsagetresult(
        s: usize,
        ov: *mut u8,
        bytes: *mut u32,
        wait: i32,
        flags: *mut u32,
    ) -> i32 {
        let Some(real) = HOOKS.wsagetresult.get() else {
            return 0;
        };
        // SAFETY: Forwarding original `WSAGetOverlappedResult` arguments to the hooked real function.
        let r = unsafe { real.call(s, ov, bytes, wait, flags) };
        if PENDING.any_pending() {
            let err = LastErrorGuard::new();
            if r != 0 {
                PENDING.completed_on(s, ov as usize, true);
            } else if err.saved() != WSA_IO_INCOMPLETE as u32 {
                // Still running: keep waiting. Anything else: it failed.
                PENDING.completed_on(s, ov as usize, false);
            }
        }
        r
    }
}

/// Registers an overlapped `WSARecvFrom`/`WSARecvMsg` call in `PENDING` when sender
/// rewriting is active, returning `(tracked, routine_to_pass)`.
///
/// # Safety
/// Non-null `fromlen`, `ov`, and `done` must be valid pointers for the Winsock call.
pub(super) unsafe fn begin_overlapped_recv(
    s: usize,
    from: *mut u8,
    fromlen: *mut i32,
    ov: *mut u8,
    done: *mut u8,
) -> (bool, *mut u8) {
    let track = !ov.is_null()
        && !from.is_null()
        && !fromlen.is_null()
        && (STATE.fwd().is_some() || crate::net::vlan::active());
    let mut routine = done;
    if track {
        // SAFETY: Checked `fromlen` is non-null.
        let cap = unsafe { *fromlen };
        let orig = (!done.is_null())
            // SAFETY: Non-null `done` is the caller's `LPWSAOVERLAPPED_COMPLETION_ROUTINE`.
            .then(|| unsafe { std::mem::transmute::<*mut u8, Completion>(done) });
        PENDING.note_pending(
            ov as usize,
            Pending {
                socket: s,
                from: from as usize,
                cap,
                routine: orig,
                // SAFETY: `ov` is non-null and `ov_event` checks readability before reading.
                event: unsafe { ov_event(ov) },
            },
        );
        if let Some(f) = orig {
            PENDING.insert_routine(ov as usize, f);
            routine = completion_shim as *const () as *mut u8;
        }
    } else {
        PENDING.overlapped_reused(ov as usize);
    }
    (track, routine)
}

/// Completes or cleans up a tracked overlapped `WSARecvFrom`/`WSARecvMsg` call.
///
/// # Safety
/// `from` and `fromlen` must match the buffers passed to the completed Winsock call.
#[expect(
    clippy::too_many_arguments,
    reason = "mirrors WSARecvFrom/WSARecvMsg completion parameters without adding a wrapper struct"
)]
pub(super) unsafe fn finish_overlapped_recv(
    s: usize,
    from: *mut u8,
    fromlen: *mut i32,
    ov: *mut u8,
    done: *mut u8,
    routine: *mut u8,
    track: bool,
    rc: i32,
    last_err: u32,
) {
    if rc == 0 {
        if !from.is_null() && (!track || PENDING.take_pending(ov as usize).is_some()) {
            // SAFETY: `from` and `fromlen` hold the completed sender address.
            unsafe { fix_from(s, from, fromlen) };
        }
    } else if track && last_err != WSA_IO_PENDING as u32 {
        // Failed at once: nothing completes later and no routine runs for it.
        PENDING.take_pending(ov as usize);
        if routine != done {
            PENDING.take_routine(ov as usize);
        }
    }
}
