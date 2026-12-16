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

use std::cell::Cell;
use std::collections::{BTreeMap, VecDeque};
use std::io::Write;
use std::ops::{Deref, DerefMut};
use std::panic::Location;
use std::ptr;
use std::sync::atomic::{AtomicPtr, AtomicU32, AtomicU64, Ordering};
use std::sync::{OnceLock, PoisonError, TryLockError};
use std::time::{Duration, Instant};

use super::Condvar;

/// When a wait without a cycle is reported, and how often after that.
#[derive(Clone, Copy, Debug)]
pub struct Thresholds {
    pub report_after: Duration,
    pub repeat: Duration,
}

pub const DEFAULT_THRESHOLDS: Thresholds = Thresholds {
    report_after: Duration::from_secs(2),
    repeat: Duration::from_secs(10),
};

/// Polls without sleeping (spin, then yield) before a waiter enters the registry.
const SPIN_POLLS: u32 = 32;
const SPIN_ONLY: u32 = 8;
const FIRST_SLEEP: Duration = Duration::from_micros(50);
const MAX_SLEEP: Duration = Duration::from_millis(2);
/// Longest cycle followed; a longer one is a chain, reported as a long wait.
const MAX_CYCLE: usize = 32;
/// Threads that exited, kept for their name in a report about a lock they still hold.
const DEAD_KEPT: usize = 64;
/// High bit packed into `Mutex::owner` when at least one waiter is entering/in `sleep()`.
const HAS_SLEEPERS: u64 = 1u64 << 63;
/// Mask for the 63-bit holder thread id stored in `Mutex::owner`.
const OWNER_MASK: u64 = !HAS_SLEEPERS;
/// The id of a thread whose local storage is gone (it is exiting): never taken for a dead holder.
const UNKNOWN: u64 = OWNER_MASK;

static REPORTER: OnceLock<fn(&str)> = OnceLock::new();

/// Where reports go; the first call wins, so the host installs it once, early. Without one they are
/// written to stderr.
pub fn set_reporter(f: fn(&str)) {
    let _ = REPORTER.set(f);
}

fn emit(text: &str) {
    match REPORTER.get() {
        Some(f) => f(text),
        None => {
            let _ = writeln!(std::io::stderr(), "{text}");
        }
    }
}

// ---- threads

#[derive(Clone)]
struct ThreadInfo {
    name: String,
    tid: u32,
    alive: bool,
}

struct ThreadSnap {
    id: u64,
    info: Option<ThreadInfo>,
}

fn snap_thread(reg: &Registry, id: u64) -> ThreadSnap {
    ThreadSnap {
        id,
        info: reg.threads.get(&id).cloned(),
    }
}

#[derive(Clone, Copy)]
struct Holder {
    thread: u64,
    site: Option<&'static Location<'static>>,
}

#[derive(Clone, Copy)]
struct Wait {
    lock: &'static str,
    site: &'static Location<'static>,
    since: Instant,
    holder: Holder,
}

struct Registry {
    threads: BTreeMap<u64, ThreadInfo>,
    dead: VecDeque<u64>,
    waits: BTreeMap<u64, Wait>,
}

static REGISTRY: std::sync::Mutex<Registry> = std::sync::Mutex::new(Registry {
    threads: BTreeMap::new(),
    dead: VecDeque::new(),
    waits: BTreeMap::new(),
});

fn registry() -> std::sync::MutexGuard<'static, Registry> {
    REGISTRY.lock().unwrap_or_else(PoisonError::into_inner)
}

static NEXT_THREAD: AtomicU64 = AtomicU64::new(1);

thread_local! {
    /// The cached id, read on every lock; 0 until the thread's first lock.
    static ID: Cell<u64> = const { Cell::new(0) };
    static SLOT: Slot = Slot::register();
}

/// The thread's entry in the registry, removed (kept as dead for a while) when it exits.
struct Slot(u64);

impl Slot {
    fn register() -> Slot {
        let id = NEXT_THREAD.fetch_add(1, Ordering::Relaxed);
        // On Windows, a third-party DLL's DllMain(DLL_THREAD_ATTACH) can call a
        // hooked Win32 API that locks a traced::Mutex on a newly spawned Rust
        // thread *before* std's thread_start calls set_current(). Calling
        // std::thread::current() here would initialize std's CURRENT TLS slot
        // early and make thread_start abort with 0xC0000409 ("current thread
        // handle already set during thread spawn"). Resolve Windows thread
        // names lazily via GetThreadDescription instead.
        #[cfg(windows)]
        let name = String::new();
        #[cfg(not(windows))]
        let name = std::thread::current().name().unwrap_or("?").to_owned();
        registry().threads.insert(
            id,
            ThreadInfo {
                name,
                tid: os_thread_id(),
                alive: true,
            },
        );
        Slot(id)
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let _ = ID.try_with(|c| c.set(UNKNOWN));
        #[cfg(windows)]
        let exiting_name = current_os_thread_name();
        let mut reg = registry();
        if let Some(t) = reg.threads.get_mut(&self.0) {
            #[cfg(windows)]
            if t.name.is_empty() {
                t.name = exiting_name.unwrap_or_else(|| "?".to_owned());
            }
            t.alive = false;
        }
        reg.dead.push_back(self.0);
        while reg.dead.len() > DEAD_KEPT {
            if let Some(old) = reg.dead.pop_front() {
                reg.threads.remove(&old);
            }
        }
    }
}

#[cfg(windows)]
fn os_thread_id() -> u32 {
    unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }
}

#[cfg(windows)]
fn os_thread_name_of_handle(handle: windows_sys::Win32::Foundation::HANDLE) -> Option<String> {
    use std::sync::atomic::AtomicUsize;
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};

    type GetThreadDescriptionFn =
        unsafe extern "system" fn(windows_sys::Win32::Foundation::HANDLE, *mut *mut u16) -> i32;

    // Lock-free cache (0 = unresolved, 1 = unavailable, else fn pointer) so
    // DllMain(DLL_THREAD_DETACH) -> Drop for Slot can never ABBA-deadlock
    // against a OnceLock init lock while another thread holds it waiting on
    // the Windows loader lock inside GetModuleHandleW / GetProcAddress.
    const UNRESOLVED: usize = 0;
    const UNAVAILABLE: usize = 1;
    static FN: AtomicUsize = AtomicUsize::new(UNRESOLVED);

    let cached = FN.load(Ordering::Acquire);
    let addr = if cached == UNRESOLVED {
        let resolved = unsafe {
            const KERNELBASE: &[u16] = &[
                b'k' as u16,
                b'e' as u16,
                b'r' as u16,
                b'n' as u16,
                b'e' as u16,
                b'l' as u16,
                b'b' as u16,
                b'a' as u16,
                b's' as u16,
                b'e' as u16,
                0,
            ];
            const KERNEL32: &[u16] = &[
                b'k' as u16,
                b'e' as u16,
                b'r' as u16,
                b'n' as u16,
                b'e' as u16,
                b'l' as u16,
                b'3' as u16,
                b'2' as u16,
                0,
            ];
            let mut proc = None;
            for dll in [KERNELBASE, KERNEL32] {
                let h = GetModuleHandleW(dll.as_ptr());
                if !h.is_null() {
                    proc = GetProcAddress(h, c"GetThreadDescription".as_ptr().cast());
                    if proc.is_some() {
                        break;
                    }
                }
            }
            proc.map_or(UNAVAILABLE, |f| f as usize)
        };
        FN.store(resolved, Ordering::Release);
        resolved
    } else {
        cached
    };
    if addr == UNAVAILABLE {
        return None;
    }
    let get_desc: GetThreadDescriptionFn = unsafe { std::mem::transmute(addr) };

    let mut ptr: *mut u16 = std::ptr::null_mut();
    let hr = unsafe { get_desc(handle, &mut ptr) };
    if hr < 0 || ptr.is_null() {
        return None;
    }
    let mut len = 0usize;
    unsafe {
        while *ptr.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(ptr, len);
        let s = String::from_utf16_lossy(slice);
        LocalFree(ptr.cast());
        if s.is_empty() { None } else { Some(s) }
    }
}

#[cfg(windows)]
fn current_os_thread_name() -> Option<String> {
    os_thread_name_of_handle(unsafe { windows_sys::Win32::System::Threading::GetCurrentThread() })
}

#[cfg(windows)]
fn os_thread_name_by_tid(tid: u32) -> Option<String> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenThread, THREAD_QUERY_LIMITED_INFORMATION};

    if tid == 0 {
        return None;
    }
    if tid == os_thread_id() {
        return current_os_thread_name();
    }
    let handle = unsafe { OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, tid) };
    if handle.is_null() {
        return None;
    }
    let name = os_thread_name_of_handle(handle);
    unsafe { CloseHandle(handle) };
    name
}

#[cfg(not(windows))]
fn os_thread_id() -> u32 {
    0
}

/// This thread's id in reports (a number of ours, not the OS's).
pub fn current_thread_id() -> u64 {
    match ID.try_with(Cell::get) {
        Ok(0) => register_thread(),
        Ok(id) => id,
        Err(_) => UNKNOWN,
    }
}

#[cold]
fn register_thread() -> u64 {
    match SLOT.try_with(|s| s.0) {
        Ok(id) => {
            let _ = ID.try_with(|c| c.set(id));
            id
        }
        Err(_) => UNKNOWN,
    }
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
    gate: super::Mutex<()>,
    released: Condvar,
    inner: std::sync::Mutex<T>,
}

pub struct MutexGuard<'a, T> {
    lock: &'a Mutex<T>,
    /// `None` only inside `wait_timeout`.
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
            gate: super::Mutex::new(()),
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
        self.inner
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn acquire(&self, me: u64, site: &'static Location<'static>) -> Option<MutexGuard<'_, T>> {
        let g = match self.inner.try_lock() {
            Ok(g) => g,
            Err(TryLockError::Poisoned(p)) => p.into_inner(),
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
            sig[0] = 1;
        } else if let Some((p, n)) = known.then(|| cycle(&reg, me)).flatten() {
            path = p;
            kind = Kind::Cycle(n);
            sig[0] = 2;
            sig[1..=n].copy_from_slice(&path[..n]);
            sig_len = n + 1;
        } else if holder.thread != UNKNOWN
            && !reg.threads.get(&holder.thread).is_some_and(|t| t.alive)
        {
            kind = Kind::DeadHolder;
            sig[0] = 3;
            sig[1] = holder.thread;
            sig_len = 2;
        } else if waited >= self.thresholds.report_after {
            kind = Kind::Long;
            sig[0] = 4;
        } else {
            turn.pending = None;
            return None;
        }
        let sig = fnv(&sig[..sig_len]);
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
                let hops: Vec<(ThreadSnap, Wait, ThreadSnap)> = path[..n]
                    .iter()
                    .filter_map(|t| {
                        let w = *reg.waits.get(t)?;
                        Some((snap_thread(&reg, *t), w, snap_thread(&reg, w.holder.thread)))
                    })
                    .collect();
                drop(reg);
                let mut text = format!(
                    "deadlock: cycle of {n} thread{}: ",
                    if n == 1 { "" } else { "s" }
                );
                for (i, (waiter, w, holder_snap)) in hops.iter().enumerate() {
                    if i > 0 {
                        text.push_str("; ");
                    }
                    text.push_str(&format!(
                        "{} waits at {} for \"{}\" ({}), held by {} (taken at {})",
                        who(waiter),
                        place(Some(w.site)),
                        w.lock,
                        fmt_duration(now.duration_since(w.since)),
                        who(holder_snap),
                        place(w.holder.site)
                    ));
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

/// Follows holder -> what it waits for -> its holder ... from `me`; the threads on the way if it
/// comes back to `me`.
fn cycle(reg: &Registry, me: u64) -> Option<([u64; MAX_CYCLE], usize)> {
    let mut path = [0u64; MAX_CYCLE];
    path[0] = me;
    let mut n = 1;
    let mut cur = me;
    loop {
        let next = reg.waits.get(&cur)?.holder.thread;
        if next == me {
            return Some((path, n));
        }
        if next == 0 || next == UNKNOWN || n == MAX_CYCLE || path[..n].contains(&next) {
            return None;
        }
        path[n] = next;
        n += 1;
        cur = next;
    }
}

fn fnv(words: &[u64]) -> u64 {
    words.iter().fold(0xcbf29ce484222325, |h, w| {
        (h ^ w).wrapping_mul(0x100000001b3)
    })
}

fn who(snap: &ThreadSnap) -> String {
    let id = snap.id;
    match &snap.info {
        Some(t) => {
            #[cfg(windows)]
            let resolved;
            #[cfg(windows)]
            let name = if !t.name.is_empty() {
                t.name.as_str()
            } else {
                resolved = if t.alive {
                    os_thread_name_by_tid(t.tid)
                } else {
                    None
                };
                resolved.as_deref().unwrap_or("?")
            };
            #[cfg(not(windows))]
            let name = if t.name.is_empty() {
                "?"
            } else {
                t.name.as_str()
            };
            if t.tid != 0 {
                format!("thread #{id} \"{name}\" (tid {})", t.tid)
            } else {
                format!("thread #{id} \"{name}\"")
            }
        }
        None if id == UNKNOWN => "an exiting thread".to_owned(),
        None => format!("thread #{id}"),
    }
}

fn place(site: Option<&'static Location<'static>>) -> String {
    match site {
        Some(s) => format!("{}:{}", s.file(), s.line()),
        None => "?".to_owned(),
    }
}

fn fmt_duration(d: Duration) -> String {
    if d < Duration::from_secs(1) {
        format!("{} ms", d.as_millis())
    } else {
        format!("{:.1} s", d.as_secs_f64())
    }
}

// ---- the guard

impl<T> Deref for MutexGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        match &self.inner {
            Some(g) => g,
            None => unreachable!("a guard is empty only inside wait_timeout"),
        }
    }
}

impl<T> DerefMut for MutexGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        match &mut self.inner {
            Some(g) => g,
            None => unreachable!("a guard is empty only inside wait_timeout"),
        }
    }
}

impl<T> Drop for MutexGuard<'_, T> {
    fn drop(&mut self) {
        // Empty only when `wait_timeout` unwound: the lock isn't this guard's, and the holder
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
    /// `Condvar::wait_timeout` on this lock, for the guard's owner. The lock is free during the
    /// wait (no holder), and the holder is this place again after it. Not a deadlock check: the
    /// reacquisition is the condvar's.
    #[track_caller]
    pub fn wait_timeout(mut self, cv: &Condvar, dur: Duration) -> Self {
        let site = Location::caller();
        let had_sleepers = self.lock.unmark();
        // The condvar unlocks it without `wake`; a sleeper woken now sees no holder and yields
        // until it is free.
        if had_sleepers {
            self.lock.wake();
        }
        if let Some(g) = self.inner.take() {
            self.inner = Some(cv.wait_timeout(g, dur).0);
        }
        self.lock.mark(current_thread_id(), site);
        self
    }

    /// `Condvar::wait` on this lock, for the guard's owner. The lock is free during the
    /// wait (no holder), and the holder is this place again after it.
    #[track_caller]
    pub fn wait(mut self, cv: &Condvar) -> Self {
        let site = Location::caller();
        let had_sleepers = self.lock.unmark();
        if had_sleepers {
            self.lock.wake();
        }
        if let Some(g) = self.inner.take() {
            self.inner = Some(cv.wait(g));
        }
        self.lock.mark(current_thread_id(), site);
        self
    }

    /// `Condvar::wait_timeout_while` on this lock, for the guard's owner. The lock is free
    /// during the wait (no holder), and the holder is this place again after it.
    #[track_caller]
    pub fn wait_timeout_while<F>(
        mut self,
        cv: &Condvar,
        dur: Duration,
        condition: F,
    ) -> (Self, std::sync::WaitTimeoutResult)
    where
        F: FnMut(&mut T) -> bool,
    {
        let site = Location::caller();
        let had_sleepers = self.lock.unmark();
        if had_sleepers {
            self.lock.wake();
        }
        let Some(g) = self.inner.take() else {
            unreachable!("a guard is empty only inside condvar wait");
        };
        let (guard, res) = cv.wait_timeout_while(g, dur, condition);
        self.inner = Some(guard);
        self.lock.mark(current_thread_id(), site);
        (self, res)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Barrier};
    use std::time::Duration;

    static CAPTURED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

    fn capture(line: &str) {
        CAPTURED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(line.to_owned());
    }

    /// Every test installs the same capturing reporter and reads back only the lines naming its own
    /// locks, so tests running side by side don't see each other's reports.
    fn install() {
        set_reporter(capture);
    }

    fn reports_of(lock: &str) -> Vec<String> {
        let quoted = format!("\"{lock}\"");
        let all = CAPTURED.lock().unwrap_or_else(|e| e.into_inner());
        let lines: Vec<String> = all
            .iter()
            .filter(|l| l.contains(&quoted))
            .cloned()
            .collect();
        for l in &lines {
            assert!(!l.contains("0x"), "an address in a report: {l}");
            assert!(!l.contains('\n'), "a report is one line: {l}");
        }
        lines
    }

    const FAST: Thresholds = Thresholds {
        report_after: Duration::from_millis(50),
        repeat: Duration::from_millis(150),
    };

    #[test]
    fn two_threads_in_a_cycle_are_described() {
        install();
        let one = Arc::new(Mutex::with_thresholds("cyc.one", 0u32, FAST));
        let two = Arc::new(Mutex::with_thresholds("cyc.two", 0u32, FAST));
        let both_hold = Arc::new(Barrier::new(2));
        let spawn = |name: &str, first: Arc<Mutex<u32>>, second: Arc<Mutex<u32>>| {
            let both_hold = both_hold.clone();
            std::thread::Builder::new()
                .name(name.into())
                .spawn(move || {
                    let _a = first.lock();
                    both_hold.wait();
                    // Until the deadline: whoever gives up first frees its lock for the other, so either
                    // may or may not get through, and the test ends.
                    let _ = second.lock_within(Duration::from_millis(800));
                })
                .unwrap()
        };
        let a = spawn("cyc-a", one.clone(), two.clone());
        let b = spawn("cyc-b", two.clone(), one.clone());
        a.join().unwrap();
        b.join().unwrap();
        let lines = reports_of("cyc.one");
        let cycle: Vec<_> = lines
            .iter()
            .filter(|l| l.starts_with("deadlock:"))
            .collect();
        assert!(!cycle.is_empty(), "no cycle reported: {lines:?}");
        let l = cycle[0];
        for want in ["\"cyc.one\"", "\"cyc.two\"", "\"cyc-a\"", "\"cyc-b\""] {
            assert!(l.contains(want), "{want} missing from {l}");
        }
        // Each of the two threads: where it holds, where it waits.
        assert!(
            l.matches("traced.rs:").count() >= 4,
            "places missing from {l}"
        );
        // The locks are free again.
        assert!(one.lock_within(Duration::from_millis(200)).is_some());
        assert!(two.lock_within(Duration::from_millis(200)).is_some());
    }

    #[test]
    fn locking_twice_on_one_thread_is_reported() {
        install();
        let m = Arc::new(Mutex::with_thresholds("self.dl", 0u32, FAST));
        let m2 = m.clone();
        std::thread::Builder::new()
            .name("self-deadlocker".into())
            .spawn(move || {
                let _g = m2.lock();
                assert!(m2.lock_within(Duration::from_millis(100)).is_none());
            })
            .unwrap()
            .join()
            .unwrap();
        let lines = reports_of("self.dl");
        let l = lines
            .iter()
            .find(|l| l.starts_with("deadlock:"))
            .unwrap_or_else(|| panic!("not reported: {lines:?}"));
        assert!(l.contains("\"self-deadlocker\""), "{l}");
        assert!(
            l.matches("traced.rs:").count() >= 2,
            "places missing from {l}"
        );
        // Reported once, not at each turn of the wait.
        assert_eq!(lines.len(), 1, "{lines:?}");
    }

    #[test]
    fn a_holder_that_exited_is_detected() {
        install();
        let m = Arc::new(Mutex::with_thresholds("dead.holder", 0u32, FAST));
        let m2 = m.clone();
        std::thread::Builder::new()
            .name("leaker".into())
            .spawn(move || std::mem::forget(m2.lock()))
            .unwrap()
            .join()
            .unwrap();
        assert!(m.lock_within(Duration::from_millis(400)).is_none());
        let lines = reports_of("dead.holder");
        let l = lines
            .iter()
            .find(|l| l.starts_with("lock:"))
            .unwrap_or_else(|| panic!("not reported: {lines:?}"));
        assert!(l.contains("no longer exists"), "{l}");
        assert!(l.contains("\"leaker\""), "{l}");
        // Confirmed at the second poll, then again at each interval: never one per poll.
        assert!(
            (1..=3).contains(
                &lines
                    .iter()
                    .filter(|l| l.contains("no longer exists"))
                    .count()
            ),
            "{lines:?}"
        );
    }

    #[test]
    fn a_long_wait_is_reported_once_per_interval() {
        install();
        let m = Arc::new(Mutex::with_thresholds("long.wait", 0u32, FAST));
        let held = Arc::new(Barrier::new(2));
        let holder = {
            let (m, held) = (m.clone(), held.clone());
            std::thread::Builder::new()
                .name("long-holder".into())
                .spawn(move || {
                    let _g = m.lock();
                    held.wait();
                    std::thread::sleep(Duration::from_millis(900));
                })
                .unwrap()
        };
        held.wait();
        assert!(m.lock_within(Duration::from_millis(600)).is_none());
        let lines = reports_of("long.wait");
        // After 50 ms, then every 150 ms: about four in 600 ms, never one per turn of the wait loop.
        assert!((2..=5).contains(&lines.len()), "{lines:?}");
        for l in &lines {
            assert!(l.starts_with("lock:"), "{l}");
            assert!(l.contains("\"long-holder\""), "{l}");
            assert!(l.contains("traced.rs:"), "{l}");
        }
        holder.join().unwrap();
        // Once released it is taken as a normal mutex.
        assert!(m.lock_within(Duration::from_millis(200)).is_some());
    }

    #[test]
    fn the_uncontended_path_leaves_no_trace() {
        install();
        let m = Mutex::with_thresholds("quiet", 0u32, FAST);
        assert!(m.holder().is_none());
        for _ in 0..1000 {
            let mut g = m.lock();
            *g += 1;
            let (thread, site) = m.holder().expect("holder recorded");
            assert_eq!(thread, current_thread_id());
            assert!(site.file().ends_with("traced.rs"), "{}", site.file());
        }
        assert!(m.holder().is_none(), "cleared by the guard's drop");
        assert_eq!(m.contended(), 0, "the registry was never entered");
        assert!(reports_of("quiet").is_empty());
        assert!(m.try_lock().is_some());
    }

    #[test]
    fn it_is_taken_after_release_and_the_holder_follows() {
        install();
        let m = Arc::new(Mutex::with_thresholds("handover", 0u32, FAST));
        let mine = current_thread_id();
        let g = m.lock();
        assert_eq!(m.holder().map(|h| h.0), Some(mine));
        let other = {
            let m = m.clone();
            std::thread::spawn(move || {
                let g = m.lock();
                let who = m.holder().map(|h| h.0);
                drop(g);
                who
            })
        };
        std::thread::sleep(Duration::from_millis(60));
        assert!(!other.is_finished());
        drop(g);
        let who = other.join().unwrap().expect("taken by the waiter");
        assert_ne!(who, mine);
        assert!(m.holder().is_none());
        assert!(m.contended() >= 1);
    }

    #[test]
    fn reports_name_things_without_addresses() {
        install();
        let m = Arc::new(Mutex::with_thresholds("no.address", 0u32, FAST));
        let m2 = m.clone();
        std::thread::spawn(move || {
            let _g = m2.lock();
            let _ = m2.lock_within(Duration::from_millis(150));
        })
        .join()
        .unwrap();
        // `reports_of` fails on a `0x` or a line break.
        assert!(!reports_of("no.address").is_empty());
    }

    #[test]
    fn threads_incrementing_a_counter_lose_nothing() {
        let m = Arc::new(Mutex::new("counter", 0u64));
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let m = m.clone();
                std::thread::spawn(move || {
                    for _ in 0..20_000 {
                        *m.lock() += 1;
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(*m.lock(), 160_000);
    }

    #[test]
    fn waiting_on_a_condvar_releases_the_lock() {
        install();
        let pair = Arc::new((
            Mutex::with_thresholds("cv.state", false, FAST),
            crate::sync::Condvar::new(),
        ));
        let waiter = {
            let pair = pair.clone();
            std::thread::spawn(move || {
                let mut g = pair.0.lock();
                let mut turns = 0;
                while !*g && turns < 100 {
                    g = g.wait_timeout(&pair.1, Duration::from_millis(500));
                    turns += 1;
                }
                (
                    *g,
                    pair.0.holder().map(|h| h.0) == Some(current_thread_id()),
                )
            })
        };
        std::thread::sleep(Duration::from_millis(80));
        assert!(
            pair.0.holder().is_none(),
            "no holder while the waiter sleeps in the condvar"
        );
        *pair.0.lock() = true;
        pair.1.notify_all();
        let (seen, holder_back) = waiter.join().unwrap();
        assert!(seen);
        assert!(holder_back, "the holder is set again after the wait");
        assert!(reports_of("cv.state").is_empty());
    }

    #[test]
    fn a_poisoned_lock_is_taken_as_it_is() {
        let m = Arc::new(Mutex::new("poisoned", 7u32));
        let m2 = m.clone();
        let died = AtomicBool::new(false);
        let _ = std::thread::spawn(move || {
            let _g = m2.lock();
            panic!("poisons it");
        })
        .join()
        .map_err(|_| died.store(true, Ordering::Relaxed));
        assert!(died.load(Ordering::Relaxed));
        assert_eq!(*m.lock(), 7);
        assert!(m.lock_within(Duration::from_millis(100)).is_some());
    }

    #[test]
    fn a_condvar_wait_on_a_poisoned_lock_goes_on() {
        let m = Arc::new(Mutex::new("poisoned.cv", 7u32));
        let m2 = m.clone();
        assert!(
            std::thread::spawn(move || {
                let _g = m2.lock();
                panic!("poisons it");
            })
            .join()
            .is_err()
        );
        let cv = crate::sync::Condvar::new();
        let g = m.lock().wait_timeout(&cv, Duration::from_millis(10));
        assert_eq!(*g, 7);
        assert_eq!(m.holder().map(|h| h.0), Some(current_thread_id()));
        drop(g);
        assert!(m.holder().is_none());
    }

    #[test]
    fn a_sleeping_waiter_is_woken_by_the_unlock() {
        let m = Arc::new(Mutex::new("wake", 0u32));
        let once = || {
            let g = m.lock();
            let waiter = {
                let m = m.clone();
                std::thread::spawn(move || {
                    drop(m.lock());
                    Instant::now()
                })
            };
            // Past the spinning, asleep on the lock's condvar.
            let asleep = Instant::now();
            while m.sleepers.load(Ordering::Relaxed) == 0 {
                assert!(
                    asleep.elapsed() < Duration::from_secs(5),
                    "the waiter never went to sleep"
                );
                std::thread::yield_now();
            }
            let released = Instant::now();
            drop(g);
            waiter.join().unwrap().duration_since(released)
        };
        // Its own look comes every MAX_SLEEP, which a sleep rounds up to the OS timer tick (up
        // to 15.6 ms on Windows); woken by the unlock, it waits for neither. The best of three,
        // so a busy machine that is slow to schedule it once doesn't fail the test.
        let best = (0..3).map(|_| once()).min().unwrap();
        assert!(best < MAX_SLEEP, "taken {best:?} after the unlock");
    }

    #[test]
    fn holder_masks_out_has_sleepers_bit_while_waiter_sleeps() {
        let m = Arc::new(Mutex::new("mask.sleepers", 0u32));
        let mine = current_thread_id();
        let g = m.lock();
        let waiter = {
            let m = m.clone();
            std::thread::spawn(move || {
                let mut g = m.lock();
                *g += 1;
            })
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while m.sleepers.load(Ordering::Relaxed) == 0 {
            assert!(Instant::now() < deadline, "waiter never entered sleep");
            std::thread::yield_now();
        }
        // Raw owner carries HAS_SLEEPERS, but holder() must report only the clean thread id.
        assert_ne!(m.owner.load(Ordering::Acquire) & HAS_SLEEPERS, 0);
        assert_eq!(m.holder().map(|h| h.0), Some(mine));
        drop(g);
        waiter.join().unwrap();
        assert_eq!(*m.lock(), 1);
        assert_eq!(m.owner.load(Ordering::Acquire), 0);
    }

    #[test]
    fn contended_sleep_and_barge_wakeups_complete_without_lost_wakes() {
        let m = Arc::new(Mutex::new("stress.wake", 0u64));
        let threads: Vec<_> = (0..6)
            .map(|id| {
                let m = m.clone();
                std::thread::spawn(move || {
                    for i in 0..200 {
                        let mut g = m.lock();
                        *g += 1;
                        // Hold briefly on some iterations so other threads enter `sleep()`
                        // while barging threads concurrently race on `mark`/`unmark`.
                        if (id + i) % 17 == 0 {
                            std::thread::sleep(Duration::from_micros(150));
                        }
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(*m.lock(), 1200);
        assert_eq!(m.sleepers.load(Ordering::Relaxed), 0);
        assert_eq!(m.owner.load(Ordering::Acquire), 0);
    }

    /// A rough cost of a lock/unlock pair against `std::sync::Mutex`, no threshold:
    /// `cargo test -p peerparty_base --release sync::traced::tests::cost -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn cost_of_the_uncontended_path() {
        const N: u32 = 5_000_000;
        let std_m = std::sync::Mutex::new(0u64);
        let ours = Mutex::new("cost", 0u64);
        for round in 0..3 {
            let t = std::time::Instant::now();
            for _ in 0..N {
                *std::hint::black_box(&std_m).lock().unwrap() += 1;
            }
            let a = t.elapsed();
            let t = std::time::Instant::now();
            for _ in 0..N {
                *std::hint::black_box(&ours).lock() += 1;
            }
            let b = t.elapsed();
            println!(
                "round {round}: std {:.1} ns, checked {:.1} ns per lock+unlock",
                a.as_nanos() as f64 / N as f64,
                b.as_nanos() as f64 / N as f64
            );
        }
    }
}
