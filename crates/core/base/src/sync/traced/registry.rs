//! Thread registry, OS thread naming, cycle detection, and report formatting helpers for
//! [`super::Mutex`].

use std::cell::Cell;
use std::collections::{BTreeMap, VecDeque};
use std::panic::Location;
use std::sync::PoisonError;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// High bit packed into `Mutex::owner` when at least one waiter is entering/in `sleep()`.
pub(super) const HAS_SLEEPERS: u64 = 1u64 << 63;
/// Mask for the 63-bit holder thread id stored in `Mutex::owner`.
pub(super) const OWNER_MASK: u64 = !HAS_SLEEPERS;

/// Longest cycle followed; a longer one is a chain, reported as a long wait.
pub(super) const MAX_CYCLE: usize = 32;
/// Threads that exited, kept for their name in a report about a lock they still hold.
const DEAD_KEPT: usize = 64;
/// The id of a thread whose local storage is gone (it is exiting): never taken for a dead holder.
pub(super) const UNKNOWN: u64 = OWNER_MASK;

#[derive(Clone)]
pub(super) struct ThreadInfo {
    pub(super) name: String,
    pub(super) tid: u32,
    pub(super) alive: bool,
}

pub(super) struct ThreadSnap {
    pub(super) id: u64,
    pub(super) info: Option<ThreadInfo>,
}

pub(super) fn snap_thread(reg: &Registry, id: u64) -> ThreadSnap {
    ThreadSnap {
        id,
        info: reg.threads.get(&id).cloned(),
    }
}

#[derive(Clone, Copy)]
pub(super) struct Holder {
    pub(super) thread: u64,
    pub(super) site: Option<&'static Location<'static>>,
}

#[derive(Clone, Copy)]
pub(super) struct Wait {
    pub(super) lock: &'static str,
    pub(super) site: &'static Location<'static>,
    pub(super) since: Instant,
    pub(super) holder: Holder,
}

pub(super) struct Registry {
    pub(super) threads: BTreeMap<u64, ThreadInfo>,
    dead: VecDeque<u64>,
    pub(super) waits: BTreeMap<u64, Wait>,
}

static REGISTRY: std::sync::Mutex<Registry> = std::sync::Mutex::new(Registry {
    threads: BTreeMap::new(),
    dead: VecDeque::new(),
    waits: BTreeMap::new(),
});

pub(super) fn registry() -> std::sync::MutexGuard<'static, Registry> {
    match REGISTRY.lock() {
        Ok(g) => g,
        Err(e) => {
            // Release the guard before invoking `emit` so a reporter that touches a
            // `traced::Mutex` cannot re-enter `REGISTRY` while it is held.
            let count = super::super::primitives::bump_poison_recovery_count();
            if count.is_power_of_two() {
                drop(e);
                super::emit(&format!(
                    "lock: recovered from poisoned lock \"traced::REGISTRY\" (total recoveries: {count})"
                ));
                return REGISTRY.lock().unwrap_or_else(PoisonError::into_inner);
            }
            e.into_inner()
        }
    }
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
    // SAFETY: `GetCurrentThreadId` has no preconditions and cannot fail.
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
        // SAFETY: `KERNELBASE` and `KERNEL32` are NUL-terminated UTF-16 module names and
        // `GetThreadDescription` is a NUL-terminated ASCII export name; `GetModuleHandleW`
        // does not alter refcounts and `GetProcAddress` returns a valid export address or null.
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
    // SAFETY: `addr` was resolved via `GetProcAddress(..., "GetThreadDescription")` from
    // kernelbase/kernel32, matching `GetThreadDescriptionFn`'s ABI.
    let get_desc: GetThreadDescriptionFn = unsafe { std::mem::transmute(addr) };

    let mut ptr: *mut u16 = std::ptr::null_mut();
    // SAFETY: `handle` is a valid queryable thread handle and `ptr` is a valid out-pointer.
    let hr = unsafe { get_desc(handle, &mut ptr) };
    if hr < 0 || ptr.is_null() {
        return None;
    }
    const MAX_THREAD_DESC_CHARS: usize = 4096;
    let mut len = 0usize;
    // SAFETY: On success (`hr >= 0` and non-null `ptr`), `GetThreadDescription` returns a
    // NUL-terminated UTF-16 string allocated via `LocalAlloc`, which we read (capped at
    // `MAX_THREAD_DESC_CHARS` UTF-16 code units) then free with `LocalFree`.
    unsafe {
        while len < MAX_THREAD_DESC_CHARS && *ptr.add(len) != 0 {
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
    // SAFETY: `GetCurrentThread` returns a valid pseudo-handle for the calling thread.
    let current = unsafe { windows_sys::Win32::System::Threading::GetCurrentThread() };
    os_thread_name_of_handle(current)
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
    // SAFETY: `OpenThread` takes scalar flags/id and returns a handle or null on failure.
    let handle = unsafe { OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, tid) };
    if handle.is_null() {
        return None;
    }
    let name = os_thread_name_of_handle(handle);
    // SAFETY: `handle` is a non-null owned thread handle returned by `OpenThread` above.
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

/// Follows holder -> what it waits for -> its holder ... from `me`; the threads on the way if it
/// comes back to `me`.
pub(super) fn cycle(reg: &Registry, me: u64) -> Option<([u64; MAX_CYCLE], usize)> {
    let mut path = [0u64; MAX_CYCLE];
    if let Some(first) = path.first_mut() {
        *first = me;
    }
    let mut n = 1;
    let mut cur = me;
    loop {
        let next = reg.waits.get(&cur)?.holder.thread;
        if next == me {
            return Some((path, n));
        }
        if next == 0
            || next == UNKNOWN
            || n == MAX_CYCLE
            || path.get(..n).is_some_and(|seen| seen.contains(&next))
        {
            return None;
        }
        if let Some(slot) = path.get_mut(n) {
            *slot = next;
        }
        n += 1;
        cur = next;
    }
}

pub(super) fn fnv(words: &[u64]) -> u64 {
    words.iter().fold(crate::hash::FNV1A64_OFFSET, |h, w| {
        (h ^ w).wrapping_mul(crate::hash::FNV1A64_PRIME)
    })
}

pub(super) fn who(snap: &ThreadSnap) -> String {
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

pub(super) fn place(site: Option<&'static Location<'static>>) -> String {
    match site {
        Some(s) => format!("{}:{}", s.file(), s.line()),
        None => "?".to_owned(),
    }
}

pub(super) fn fmt_duration(d: Duration) -> String {
    if d < Duration::from_secs(1) {
        format!("{} ms", d.as_millis())
    } else {
        format!("{:.1} s", d.as_secs_f64())
    }
}
