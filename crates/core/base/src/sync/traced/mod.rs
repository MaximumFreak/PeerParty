//! A mutex that says who holds it when somebody has to wait.
//!
//! `std::sync::Mutex` remembers no owner: a game thread frozen on a lock tells nothing about the
//! thread that keeps it. [`Mutex`] wraps it and records, with the lock taken, which thread took it,
//! where (`#[track_caller]`) and when. A thread that finds it busy waits by polling `try_lock` and
//! reports into the log what it can tell about the wait:
//!
//! - `deadlock:` a thread waits for a lock it holds itself, or the threads wait for each other in a
//!   cycle (locks, threads and the file:line of every hold and wait are named);
//! - `lock:` the thread that holds it no longer exists (a leaked guard), or the wait is long without
//!   being a cycle (after `Thresholds::report_after`, again every `Thresholds::repeat`).
//!
//! It only reports. It never panics, aborts or gives up: in the hook's detours a panic doesn't
//! propagate and would end the game, which is no better than the freeze it shows. After a report it
//! keeps waiting like a normal mutex, and takes the lock if it is released.
//!
//! A poisoned lock is taken as it is (like the rest of `sync`): `lock` returns the guard, not
//! a `Result`.
//!
//! The uncontended path is `try_lock` plus two atomic stores (no clock syscall), and an
//! atomic swap on `owner` to unlock (checking bit 63 for `HAS_SLEEPERS`): no allocation, no
//! `SeqCst` fence, no global registry and no global lock. A thread that finds the lock busy first
//! spins and yields a little (a short contention never gets further), then enters a small global
//! registry (an ordinary `std` mutex, touched only on this slow path, and once per thread to
//! remember its name when it first locks) where it publishes what it waits for and who holds it,
//! sets `HAS_SLEEPERS` in `owner`, and sleeps on the lock's own condvar. An unlock that observes
//! `HAS_SLEEPERS` wakes it at once, so a wait doesn't last until the next tick of the OS timer;
//! the sleeper also looks again on its own (up to about every 2 ms) to report.
//!
//! Reports go through the function given to [`set_reporter`]. Locks are named when they are
//! built, threads are shown by number, name and OS id, places by file:line: never an address
//! (see `redact`).

mod registry;

use std::ops::{Deref, DerefMut};
use std::panic::Location;
use std::ptr;
use std::sync::TryLockError;
use std::sync::atomic::{AtomicPtr, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

pub use registry::current_thread_id;
use registry::{
    HAS_SLEEPERS, Holder, MAX_CYCLE, OWNER_MASK, ThreadSnap, UNKNOWN, Wait, cycle, fmt_duration,
    fnv, place, registry, snap_thread, who,
};

use super::primitives::Condvar;

/// When a wait without a cycle is reported, and how often after that.
#[derive(Clone, Copy, Debug)]
pub struct Thresholds {
    /// Delay before emitting the first long-wait report.
    pub report_after: Duration,
    /// Interval between subsequent reports while the wait persists.
    pub repeat: Duration,
}

/// Default long-wait reporting thresholds (report after 2 s, repeat every 10 s).
pub const DEFAULT_THRESHOLDS: Thresholds = Thresholds {
    report_after: Duration::from_secs(2),
    repeat: Duration::from_secs(10),
};

/// Polls without sleeping (spin, then yield) before a waiter enters the registry.
const SPIN_POLLS: u32 = 32;
const SPIN_ONLY: u32 = 8;
const FIRST_SLEEP: Duration = Duration::from_micros(50);
const MAX_SLEEP: Duration = Duration::from_millis(2);

/// Where reports go; the first call wins, so the host installs it once, early. Without one they are
/// written to stderr.
pub fn set_reporter(f: fn(&str)) {
    super::primitives::set_reporter(f);
}

pub(super) fn emit(text: &str) {
    super::primitives::emit(text);
}

// ---- the mutex

/// A `std::sync::Mutex` that knows its holder. See the module's documentation.
pub struct Mutex<T> {
    name: &'static str,
    thresholds: Thresholds,
    /// Low 63 bits: holder's thread id (`0` when free or just taken and not yet marked).
    /// Bit 63 (`HAS_SLEEPERS`): set by waiters entering `sleep()` so uncontended unlocks
    /// skip `gate` and `released.notify_all()`.
    owner: AtomicU64,
    /// Where it was taken, a `&'static Location`; meaningful with a non-zero `owner`.
    site: AtomicPtr<Location<'static>>,
    /// How many times a lock found it busy (the slow path).
    contended: AtomicU64,
    /// Waiters currently asleep on `released` (slow path / diagnostics).
    sleepers: AtomicU32,
    gate: super::primitives::Mutex<()>,
    released: Condvar,
    inner: std::sync::Mutex<T>,
}

/// RAII guard for a held [`Mutex`].
pub struct MutexGuard<'a, T> {
    lock: &'a Mutex<T>,
    /// `None` only inside `wait_with`.
    inner: Option<std::sync::MutexGuard<'a, T>>,
}

impl<T> Mutex<T> {
    /// `name` is what reports call this lock: a fixed text, never built from an address.
    pub const fn new(name: &'static str, value: T) -> Self {
        Self::with_thresholds(name, value, DEFAULT_THRESHOLDS)
    }

    /// For tests, which can't wait seconds.
    pub const fn with_thresholds(name: &'static str, value: T, thresholds: Thresholds) -> Self {
        Mutex {
            name,
            thresholds,
            owner: AtomicU64::new(0),
            site: AtomicPtr::new(ptr::null_mut()),
            contended: AtomicU64::new(0),
            sleepers: AtomicU32::new(0),
            gate: super::primitives::Mutex::new(()),
            released: Condvar::new(),
            inner: std::sync::Mutex::new(value),
        }
    }

    /// Takes the lock, waiting as long as it takes and reporting what it can about the wait.
    #[track_caller]
    pub fn lock(&self) -> MutexGuard<'_, T> {
        let site = Location::caller();
        let me = current_thread_id();
        if let Some(g) = self.acquire(me, site) {
            return g;
        }
        loop {
            if let Some(g) = self.wait(me, site, None) {
                return g;
            }
        }
    }

    /// The lock if it is free now.
    #[track_caller]
    pub fn try_lock(&self) -> Option<MutexGuard<'_, T>> {
        self.acquire(current_thread_id(), Location::caller())
    }

    /// Like `lock`, but `None` when `within` has passed: for tests that must not block for good.
    /// `lock` never gives up.
    #[track_caller]
    pub fn lock_within(&self, within: Duration) -> Option<MutexGuard<'_, T>> {
        let site = Location::caller();
        let me = current_thread_id();
        self.acquire(me, site)
            .or_else(|| self.wait(me, site, Some(within)))
    }

    /// The thread (see `current_thread_id`) and place that hold it, if any.
    pub fn holder(&self) -> Option<(u64, &'static Location<'static>)> {
        let h = self.holder_now();
        h.site.filter(|_| h.thread != 0).map(|s| (h.thread, s))
    }

    /// How many times a lock found it busy and left the uncontended path.
    pub fn contended(&self) -> u64 {
        self.contended.load(Ordering::Relaxed)
    }

    /// Consumes this mutex, returning the underlying data (recovering through poison).
    pub fn into_inner(self) -> T {
        self.inner.into_inner().unwrap_or_else(|e| {
            super::primitives::record_poison_recovery(Some(self.name));
            e.into_inner()
        })
    }

    fn acquire(&self, me: u64, site: &'static Location<'static>) -> Option<MutexGuard<'_, T>> {
        let g = match self.inner.try_lock() {
            Ok(g) => g,
            Err(TryLockError::Poisoned(p)) => {
                if let Some(count) = super::primitives::record_poison_report_count() {
                    drop(p);
                    super::primitives::emit_poison_recovery(Some(self.name), count);
                    match self.inner.try_lock() {
                        Ok(g2) => g2,
                        Err(TryLockError::Poisoned(p2)) => p2.into_inner(),
                        Err(TryLockError::WouldBlock) => return None,
                    }
                } else {
                    p.into_inner()
                }
            }
            Err(TryLockError::WouldBlock) => return None,
        };
        self.mark(me, site);
        Some(MutexGuard {
            lock: self,
            inner: Some(g),
        })
    }

    fn mark(&self, me: u64, site: &'static Location<'static>) {
        debug_assert_eq!(me & HAS_SLEEPERS, 0);
        self.site
            .store(ptr::from_ref(site).cast_mut(), Ordering::Relaxed);
        self.owner.store(me, Ordering::Release);
    }

    /// Clears the holder and returns whether any waiter had set `HAS_SLEEPERS`.
    fn unmark(&self) -> bool {
        self.owner.swap(0, Ordering::AcqRel) & HAS_SLEEPERS != 0
    }

    /// After an unmark or an unlock that observed `HAS_SLEEPERS`: wakes the waiters asleep
    /// on the lock.
    #[cold]
    fn wake(&self) {
        // Under the gate: a sleeper is either not yet past its last look, or waiting.
        let _gate = self.gate.lock();
        self.released.notify_all();
    }

    /// Sleeps until an unlock wakes it or `nap` has passed; the lock if it is free first.
    fn sleep(
        &self,
        me: u64,
        site: &'static Location<'static>,
        nap: Duration,
    ) -> Option<MutexGuard<'_, T>> {
        let gate = self.gate.lock();
        // Publish our presence in `owner` before trying to acquire: pairs with `unmark`'s
        // `owner.swap(0, AcqRel)` on the same atomic so either `unmark` sees `HAS_SLEEPERS`
        // (and blocks on `gate` before notifying) or our `acquire`/`owner.load` sees the
        // unlock or a fresh `mark()` without `HAS_SLEEPERS` and yields instead of sleeping.
        self.owner.fetch_or(HAS_SLEEPERS, Ordering::AcqRel);
        let got = self.acquire(me, site);
        let cur = if got.is_none() {
            self.owner.load(Ordering::Acquire)
        } else {
            0
        };
        if got.is_some() || (cur & OWNER_MASK) == 0 || (cur & HAS_SLEEPERS) == 0 {
            drop(gate);
            if got.is_none() {
                std::thread::yield_now();
            }
        } else {
            self.sleepers.fetch_add(1, Ordering::Relaxed);
            drop(self.released.wait_timeout(gate, nap));
            self.sleepers.fetch_sub(1, Ordering::Relaxed);
        }
        got
    }

    fn holder_now(&self) -> Holder {
        let thread = self.owner.load(Ordering::Acquire) & OWNER_MASK;
        // SAFETY: only ever null or a `&'static Location` stored by `mark`.
        let site = unsafe { self.site.load(Ordering::Relaxed).as_ref() };
        Holder { thread, site }
    }

    /// The slow path: poll with a backoff, report what the registry shows. `None` after `within`.
    #[cold]
    fn wait(
        &self,
        me: u64,
        site: &'static Location<'static>,
        within: Option<Duration>,
    ) -> Option<MutexGuard<'_, T>> {
        self.contended.fetch_add(1, Ordering::Relaxed);
        let start = Instant::now();
        let deadline = within.and_then(|d| start.checked_add(d));
        for i in 0..SPIN_POLLS {
            if i < SPIN_ONLY {
                std::hint::spin_loop();
            } else {
                std::thread::yield_now();
            }
            if let Some(g) = self.acquire(me, site) {
                return Some(g);
            }
        }
        let mut turn = Turn {
            me,
            registered: false,
            pending: None,
            last: None,
        };
        let mut sleep = FIRST_SLEEP;
        loop {
            if let Some(g) = self.acquire(me, site) {
                return Some(g);
            }
            let now = Instant::now();
            let mut nap = sleep;
            if let Some(end) = deadline {
                if now >= end {
                    return None;
                }
                nap = nap.min(end - now);
            }
            let holder = self.holder_now();
            if holder.thread != 0
                && let Some(text) = self.examine(&mut turn, site, start, holder)
            {
                emit(&text);
            }
            if let Some(g) = self.sleep(me, site, nap) {
                return Some(g);
            }
            sleep = (sleep * 2).min(MAX_SLEEP);
        }
    }

    /// Publishes this wait and decides whether to report something about it now.
    fn examine(
        &self,
        turn: &mut Turn,
        site: &'static Location<'static>,
        start: Instant,
        holder: Holder,
    ) -> Option<String> {
        let now = Instant::now();
        let waited = now.duration_since(start);
        let me = turn.me;
        let mut reg = registry();
        let known = me != UNKNOWN;
        // Exiting threads would all share the UNKNOWN entry: they stay out of the cycle search.
        if known {
            reg.waits.insert(
                me,
                Wait {
                    lock: self.name,
                    site,
                    since: start,
                    holder,
                },
            );
            turn.registered = true;
        }
        let kind;
        let mut sig = [0u64; MAX_CYCLE + 1];
        // The threads of a cycle, outside `Kind` to keep it small.
        let mut path = [0u64; MAX_CYCLE];
        let mut sig_len = 1;
        if known && holder.thread == me {
            kind = Kind::SelfWait;
            if let Some(slot) = sig.first_mut() {
                *slot = 1;
            }
        } else if let Some((p, n)) = known.then(|| cycle(&reg, me)).flatten() {
            path = p;
            kind = Kind::Cycle(n);
            if let Some(slot) = sig.first_mut() {
                *slot = 2;
            }
            if let (Some(dst), Some(src)) = (sig.get_mut(1..=n), path.get(..n)) {
                dst.copy_from_slice(src);
            }
            sig_len = n + 1;
        } else if holder.thread != UNKNOWN
            && !reg.threads.get(&holder.thread).is_some_and(|t| t.alive)
        {
            kind = Kind::DeadHolder;
            if let Some(dst) = sig.get_mut(..2) {
                dst.copy_from_slice(&[3, holder.thread]);
            }
            sig_len = 2;
        } else if waited >= self.thresholds.report_after {
            kind = Kind::Long;
            if let Some(slot) = sig.first_mut() {
                *slot = 4;
            }
        } else {
            turn.pending = None;
            return None;
        }
        let sig = fnv(sig.get(..sig_len).unwrap_or_default());
        // A cycle or a dead holder read from snapshots that waiters refresh at their own pace could
        // be a moment's mix: it must show twice in a row.
        if matches!(kind, Kind::Cycle(..) | Kind::DeadHolder) {
            let seen = turn.pending == Some(sig);
            turn.pending = Some(sig);
            if !seen {
                return None;
            }
        } else {
            turn.pending = None;
        }
        let due = match turn.last {
            Some((last, at)) if last == sig => now.duration_since(at) >= self.thresholds.repeat,
            _ => true,
        };
        if !due {
            return None;
        }
        turn.last = Some((sig, now));
        // Snapshot thread metadata under REGISTRY and release the lock before
        // formatting: on Windows, `who()` resolves live thread names via Win32
        // APIs (OpenThread / GetThreadDescription / GetModuleHandleW /
        // GetProcAddress), which must never run while holding REGISTRY because
        // Slot::register / Drop can acquire REGISTRY under the Windows loader
        // lock (and an inline GetProcAddress hook can re-enter traced::Mutex).
        Some(match kind {
            Kind::SelfWait => {
                let me_snap = snap_thread(&reg, me);
                drop(reg);
                format!(
                    "deadlock: {} waits at {} for \"{}\", which it holds itself (waited {}, taken at {})",
                    who(&me_snap),
                    place(Some(site)),
                    self.name,
                    fmt_duration(waited),
                    place(holder.site)
                )
            }
            Kind::Cycle(n) => {
                let hops: Vec<(ThreadSnap, Wait, ThreadSnap)> = path
                    .get(..n)
                    .unwrap_or_default()
                    .iter()
                    .filter_map(|t| {
                        let w = *reg.waits.get(t)?;
                        Some((snap_thread(&reg, *t), w, snap_thread(&reg, w.holder.thread)))
                    })
                    .collect();
                drop(reg);
                use std::fmt::Write as _;
                let mut text = format!(
                    "deadlock: cycle of {n} thread{}: ",
                    if n == 1 { "" } else { "s" }
                );
                for (i, (waiter, w, holder_snap)) in hops.iter().enumerate() {
                    if i > 0 {
                        text.push_str("; ");
                    }
                    let _ = write!(
                        text,
                        "{} waits at {} for \"{}\" ({}), held by {} (taken at {})",
                        who(waiter),
                        place(Some(w.site)),
                        w.lock,
                        fmt_duration(now.duration_since(w.since)),
                        who(holder_snap),
                        place(w.holder.site)
                    );
                }
                text
            }
            Kind::DeadHolder => {
                let holder_snap = snap_thread(&reg, holder.thread);
                let me_snap = snap_thread(&reg, me);
                drop(reg);
                format!(
                    "lock: \"{}\" is held by a thread that no longer exists, {} (taken at {}); {} waits for it at {} since {}",
                    self.name,
                    who(&holder_snap),
                    place(holder.site),
                    who(&me_snap),
                    place(Some(site)),
                    fmt_duration(waited)
                )
            }
            Kind::Long => {
                let me_snap = snap_thread(&reg, me);
                let holder_snap = snap_thread(&reg, holder.thread);
                drop(reg);
                format!(
                    "lock: {} has waited {} at {} for \"{}\", held by {} (taken at {})",
                    who(&me_snap),
                    fmt_duration(waited),
                    place(Some(site)),
                    self.name,
                    who(&holder_snap),
                    place(holder.site)
                )
            }
        })
    }
}

/// What one waiter remembers between its polls.
struct Turn {
    me: u64,
    registered: bool,
    /// The finding seen at the last poll, waiting to be confirmed by the next.
    pending: Option<u64>,
    /// What was last reported and when.
    last: Option<(u64, Instant)>,
}

impl Drop for Turn {
    fn drop(&mut self) {
        if self.registered {
            registry().waits.remove(&self.me);
        }
    }
}

enum Kind {
    SelfWait,
    Cycle(usize),
    DeadHolder,
    Long,
}

// ---- the guard

impl<T> Deref for MutexGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        match &self.inner {
            Some(g) => g,
            #[expect(
                clippy::unreachable,
                reason = "guard inner is only None transiently inside wait_with"
            )]
            None => unreachable!("a guard is empty only inside wait_with"),
        }
    }
}

impl<T> DerefMut for MutexGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        match &mut self.inner {
            Some(g) => g,
            #[expect(
                clippy::unreachable,
                reason = "guard inner is only None transiently inside wait_with"
            )]
            None => unreachable!("a guard is empty only inside wait_with"),
        }
    }
}

impl<T> Drop for MutexGuard<'_, T> {
    fn drop(&mut self) {
        // Empty only when `wait_with` unwound: the lock isn't this guard's, and the holder
        // written down may be another thread's.
        if let Some(g) = self.inner.take() {
            // Before the std guard goes: nobody sees a stale holder on a free lock.
            let had_sleepers = self.lock.unmark();
            drop(g);
            if had_sleepers {
                self.lock.wake();
            }
        }
    }
}

impl<'a, T> MutexGuard<'a, T> {
    #[expect(
        clippy::unreachable,
        reason = "guard inner is only None transiently inside condvar wait"
    )]
    fn wait_with<R>(
        mut self,
        site: &'static Location<'static>,
        f: impl FnOnce(std::sync::MutexGuard<'a, T>) -> (std::sync::MutexGuard<'a, T>, R),
    ) -> (Self, R) {
        let had_sleepers = self.lock.unmark();
        // The condvar unlocks it without `wake`; a sleeper woken now sees no holder and yields
        // until it is free.
        if had_sleepers {
            self.lock.wake();
        }
        let Some(g) = self.inner.take() else {
            unreachable!("a guard is empty only inside condvar wait");
        };
        let (guard, res) = f(g);
        self.inner = Some(guard);
        self.lock.mark(current_thread_id(), site);
        (self, res)
    }

    /// `Condvar::wait_timeout` on this lock, for the guard's owner. The lock is free during the
    /// wait (no holder), and the holder is this place again after it. Not a deadlock check: the
    /// reacquisition is the condvar's.
    #[track_caller]
    pub fn wait_timeout(self, cv: &Condvar, dur: Duration) -> Self {
        self.wait_with(Location::caller(), |g| (cv.wait_timeout(g, dur).0, ()))
            .0
    }

    /// `Condvar::wait` on this lock, for the guard's owner. The lock is free during the
    /// wait (no holder), and the holder is this place again after it.
    #[track_caller]
    pub fn wait(self, cv: &Condvar) -> Self {
        self.wait_with(Location::caller(), |g| (cv.wait(g), ())).0
    }

    /// `Condvar::wait_timeout_while` on this lock, for the guard's owner. The lock is free
    /// during the wait (no holder), and the holder is this place again after it.
    #[track_caller]
    pub fn wait_timeout_while<F>(
        self,
        cv: &Condvar,
        dur: Duration,
        condition: F,
    ) -> (Self, std::sync::WaitTimeoutResult)
    where
        F: FnMut(&mut T) -> bool,
    {
        self.wait_with(Location::caller(), |g| {
            cv.wait_timeout_while(g, dur, condition)
        })
    }
}

#[cfg(test)]
mod tests;
