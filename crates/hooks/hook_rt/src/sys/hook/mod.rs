//! Signature-agnostic export hooks. One stub per function saves every register the
//! ABI treats as volatile (Win64, or all of them on x86), logs the call, then jumps
//! to retour's trampoline. The original function still runs unchanged.

use peerparty_core::sync::Mutex;
use std::collections::{HashMap, HashSet};
use std::ffi::CStr;
use std::panic::AssertUnwindSafe;
use std::sync::{LazyLock, OnceLock};

use retour::RawDetour;

use crate::log;
use crate::sys::lock_order::{LockLevel, OrderedGuard, lock_ordered};
use crate::sys::pe::Export;
use crate::sys::read;

/// Host-supplied hooks called on every logged export invocation.
pub struct CallObserver {
    /// Invoked with the export name on every intercepted call.
    pub on_call: fn(&str),
    /// Checks whether `this_ptr` bypassed PeerParty's stand-in wrapper, returning the method label.
    pub check_bypass: fn(&str, usize) -> Option<String>,
}

/// Consolidated process-global hooking runtime state.
///
/// Lock discipline:
/// - `hook_lock` serializes detour/IAT patching and thread freezing. Acquire `hook_lock`
///   before `arena` or `swapped`; never acquire `hook_lock` while holding either.
/// - Never call Windows loader APIs (`GetProcAddress`, `LoadLibrary*`) while holding `hook_lock`.
/// - `call_observer` is write-once (`OnceLock`) and read lock-free on every logged export call.
struct HookRuntimeState {
    call_observer: OnceLock<CallObserver>,
    hook_lock: Mutex<()>,
    arena: Mutex<Arena>,
    swapped: LazyLock<Mutex<HashMap<(usize, String), usize>>>,
}

impl HookRuntimeState {
    const fn new() -> Self {
        Self {
            call_observer: OnceLock::new(),
            hook_lock: Mutex::new(()),
            arena: Mutex::new(Arena { chunks: Vec::new() }),
            swapped: LazyLock::new(Mutex::default),
        }
    }

    #[cfg(test)]
    fn reset_swapped_for_test(&self) {
        lock_ordered(&self.swapped, LockLevel::SwappedTable, "hook.swapped").clear();
    }
}

static STATE: HookRuntimeState = HookRuntimeState::new();

/// Registers the host hook's per-call observer (SDK call tracking and bypass gap checks).
pub fn set_call_observer(observer: CallObserver) {
    let _ = STATE.call_observer.set(observer);
}

/// Returned by [`try_freeze`] / [`try_frozen`] when another thread's instruction pointer
/// remains inside a target prologue after all retry attempts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FreezeTimeout;

impl std::fmt::Display for FreezeTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("thread freeze timed out with IP still inside target prologue")
    }
}

impl std::error::Error for FreezeTimeout {}

/// Runs `f` (which must not allocate, lock or log: a paused thread may hold the heap or
/// a lock) with every other thread of the process paused, none of them with its next
/// instruction in the first bytes of the function at `at` (the bytes a hook overwrites:
/// a thread paused there would resume into the middle of the new jump). Returns
/// `Err(FreezeTimeout)` without running `f` if a thread remains in the prologue after
/// all retry attempts.
#[inline]
pub fn try_frozen<R>(at: usize, f: impl FnOnce() -> R) -> Result<R, FreezeTimeout> {
    let paused = try_freeze(&[at])?;
    let r = f();
    #[cfg(windows)]
    drop(paused);
    #[cfg(not(windows))]
    let _ = paused;
    Ok(r)
}

/// The process's other threads, paused until this is dropped (`try_freeze`).
#[cfg(windows)]
pub struct Paused(Vec<(windows_sys::Win32::Foundation::HANDLE, bool)>);

/// The process's other threads, paused until this is dropped (`try_freeze`).
#[cfg(not(windows))]
pub struct Paused(());

#[cfg(windows)]
impl Paused {
    fn suspend_all(&mut self) {
        for (h, paused) in &mut self.0 {
            if !*paused {
                // SAFETY: `*h` is an open thread handle owned by `Paused`.
                let prev = unsafe { windows_sys::Win32::System::Threading::SuspendThread(*h) };
                if prev != u32::MAX {
                    *paused = true;
                }
            }
        }
    }
    fn resume_all(&mut self) {
        for (h, paused) in &mut self.0 {
            if *paused {
                // SAFETY: `*h` is an open thread handle previously suspended by `suspend_all`.
                unsafe { windows_sys::Win32::System::Threading::ResumeThread(*h) };
                *paused = false;
            }
        }
    }
}

#[cfg(windows)]
impl Drop for Paused {
    fn drop(&mut self) {
        // Resume every thread before closing handles or freeing the Vec.
        self.resume_all();
        for (h, _) in &self.0 {
            // SAFETY: Each `*h` is an owned thread handle closed once on drop.
            unsafe { windows_sys::Win32::Foundation::CloseHandle(*h) };
        }
    }
}

/// Whether `freeze()` should suspend other threads before patching prologues.
///
/// Returns `false`:
/// - during the hook's own start-up (`watch_starting`, under the loader lock before the
///   game's threads exist), and
/// - under Wine/Proton, where `NtSuspendThread` blocks synchronously waiting for each
///   target thread to leave any active Unix call and enter `wait_suspend()`. Suspending
///   threads sequentially AB-BA deadlocks whenever a later thread is inside a Unix call
///   waiting on a futex or lock held by an already-suspended thread.
#[cfg(any(windows, test))]
fn should_freeze(watch_starting: bool, is_wine: bool) -> bool {
    !watch_starting && !is_wine
}

/// Pauses every other thread of the process, none of them with its next instruction in
/// the first bytes of any function in `at` (see `frozen`), until the result is dropped;
/// `Ok(None)` (nothing paused) in the hook's own start or under Wine/Proton (see
/// `should_freeze`). Returns `Err(FreezeTimeout)` with all threads resumed if any thread
/// remains inside a target prologue after all retry attempts.
///
/// Residual race under Wine/Proton: because `should_freeze` skips thread suspension to
/// avoid `NtSuspendThread` AB-BA deadlocks, patching a live function's prologue after
/// startup leaves a brief window where another thread concurrently entering the first
/// bytes can observe a partially written jump instruction.
#[inline(never)]
pub fn try_freeze(at: &[usize]) -> Result<Option<Paused>, FreezeTimeout> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::CloseHandle;
        if !should_freeze(crate::sys::watch_starting(), crate::sys::wine::is_wine()) {
            return Ok(None);
        }
        use windows_sys::Win32::System::Diagnostics::ToolHelp::*;
        use windows_sys::Win32::System::Threading::*;
        // SAFETY: `GetCurrentThreadId` has no preconditions.
        let me = unsafe { GetCurrentThreadId() };
        // SAFETY: `GetCurrentProcessId` has no preconditions.
        let pid = unsafe { GetCurrentProcessId() };
        // Collected and freed before pausing anything (this allocates, and so does the free): a
        // paused thread may hold the process heap lock, and with every other thread paused
        // nothing would ever release it.
        let mut ids: Vec<u32> = Vec::with_capacity(256);
        // SAFETY: `CreateToolhelp32Snapshot` takes scalar flags and returns a handle or `INVALID_HANDLE_VALUE`.
        let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
        if snap as isize != -1 {
            // SAFETY: `THREADENTRY32` is plain-old-data with `dwSize` initialized below.
            let mut e: THREADENTRY32 = unsafe { std::mem::zeroed() };
            e.dwSize = size_of::<THREADENTRY32>() as u32;
            // SAFETY: `snap` is a valid snapshot handle and `e.dwSize` is set.
            let mut ok = unsafe { Thread32First(snap, &mut e) } != 0;
            while ok {
                if e.th32OwnerProcessID == pid && e.th32ThreadID != me {
                    ids.push(e.th32ThreadID);
                }
                // SAFETY: `snap` is a valid snapshot handle and `e.dwSize` is set.
                ok = unsafe { Thread32Next(snap, &mut e) } != 0;
            }
            // SAFETY: `snap` is a valid owned snapshot handle.
            unsafe { CloseHandle(snap) };
        }
        let mut threads = Paused(Vec::with_capacity(ids.len()));
        for id in &ids {
            // SAFETY: `OpenThread` takes scalar flags/id and returns a handle or null.
            let h = unsafe { OpenThread(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT, 0, *id) };
            if !h.is_null() {
                threads.0.push((h, false));
            }
        }
        drop(ids);
        #[cfg(test)]
        tests::before_pause(me);
        // A thread caught in those bytes runs on for a moment, then all are paused again.
        let mut clear = false;
        for attempt in 0..100 {
            threads.suspend_all();
            if !threads
                .0
                .iter()
                .any(|(h, paused)| *paused && at.iter().any(|&a| inside(*h, a)))
            {
                clear = true;
                break;
            }
            threads.resume_all();
            if attempt + 1 < 100 {
                // SAFETY: `Sleep(1)` has no preconditions.
                unsafe { Sleep(1) };
            }
        }
        if !clear {
            // All threads were resumed above; dropping `threads` closes their handles.
            return Err(FreezeTimeout);
        }
        Ok(Some(threads))
    }
    #[cfg(not(windows))]
    {
        let _ = at;
        Ok(None)
    }
}

/// Whether a paused thread's next instruction is in the 32 bytes from `at`.
#[cfg(windows)]
fn inside(thread: windows_sys::Win32::Foundation::HANDLE, at: usize) -> bool {
    use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, GetThreadContext};
    if at == 0 {
        return false;
    }
    // GetThreadContext requires 16-byte alignment on x86_64; windows-sys's CONTEXT is 8-aligned.
    #[repr(C, align(16))]
    struct Aligned(CONTEXT);
    // SAFETY: `CONTEXT` is plain-old-data, aligned to 16 bytes for `GetThreadContext`.
    let mut ctx: Aligned = unsafe { std::mem::zeroed() };
    #[cfg(target_arch = "x86_64")]
    {
        ctx.0.ContextFlags = 0x0010_0001; // CONTEXT_CONTROL (AMD64)
    }
    #[cfg(target_arch = "x86")]
    {
        ctx.0.ContextFlags = 0x0001_0001; // CONTEXT_CONTROL (x86)
    }
    // SAFETY: `thread` is a suspended handle opened with `THREAD_GET_CONTEXT` and `ctx` is aligned.
    let ok = unsafe { GetThreadContext(thread, &mut ctx.0) };
    if ok == 0 {
        return false;
    }
    #[cfg(target_arch = "x86_64")]
    let ip = ctx.0.Rip as usize;
    #[cfg(target_arch = "x86")]
    let ip = ctx.0.Eip as usize;
    (at..at.saturating_add(32)).contains(&ip)
}

#[cfg(test)]
thread_local! {
    static LAST_ARGS: std::cell::Cell<[usize; 7]> = const { std::cell::Cell::new([0; 7]) };
}

struct Arena {
    /// (where it's written, where it runs, capacity, used) for each slab (`wx_block`).
    /// Old slabs stay mapped: stubs in them keep running.
    chunks: Vec<(usize, usize, usize, usize)>,
}

/// Memory for code made at run time, mapped twice: written through a read-write view,
/// run from a read-execute one (the same pages), so no page is ever writable and
/// executable at once. (write, run) addresses; the code must not depend on where it
/// is, which every stub and thunk here doesn't (absolute targets, `[rip+0]`).
pub fn wx_block(size: usize) -> Option<(usize, usize)> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_EXECUTE, FILE_MAP_READ, FILE_MAP_WRITE, MapViewOfFile,
            PAGE_EXECUTE_READWRITE, UnmapViewOfFile,
        };
        if size == 0 {
            return None;
        }
        // SAFETY: Creates an anonymous pagefile-backed mapping of `size > 0` bytes and maps separate
        // RW and RX views; `section` is closed immediately and failed views are unmapped before return.
        unsafe {
            let section = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_EXECUTE_READWRITE,
                (size as u64 >> 32) as u32,
                size as u32,
                std::ptr::null(),
            );
            if section.is_null() {
                return None;
            }
            let write = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, size);
            let run = MapViewOfFile(section, FILE_MAP_READ | FILE_MAP_EXECUTE, 0, 0, size);
            // The views keep the section.
            CloseHandle(section);
            if write.Value.is_null() || run.Value.is_null() {
                if !write.Value.is_null() {
                    UnmapViewOfFile(write);
                }
                if !run.Value.is_null() {
                    UnmapViewOfFile(run);
                }
                return None;
            }
            Some((write.Value as usize, run.Value as usize))
        }
    }
    #[cfg(not(windows))]
    {
        let _ = size;
        None
    }
}

/// Result counts and sample errors returned by [`install`].
pub struct Summary {
    /// Number of exports hooked successfully.
    pub hooked: usize,
    /// Number of exports that failed to hook.
    pub failed: usize,
    /// Sample failure diagnostics (capped).
    pub samples: Vec<String>,
}

/// Runs `f` while holding the process-wide [`hook_lock`].
#[inline]
pub fn with_lock<R>(f: impl FnOnce() -> R) -> R {
    let _g = hook_lock();
    f()
}

/// Guard returned by [`hook_lock`], tracked at [`LockLevel::DetourRegistry`].
pub type HookLockGuard = OrderedGuard<std::sync::MutexGuard<'static, ()>>;

/// The process-wide hook lock itself, held until the guard drops (`with_lock`).
///
/// Lock order: module-load callbacks (`watch`) acquire `HOOK_LOCK` while holding the
/// OS/Wine loader lock, so callers must never invoke loader APIs (`GetModuleHandle*`,
/// `GetProcAddress`, `LoadLibrary*`) while holding `HOOK_LOCK`.
#[track_caller]
pub fn hook_lock() -> HookLockGuard {
    lock_ordered(
        &STATE.hook_lock,
        LockLevel::DetourRegistry,
        "hook.hook_lock",
    )
}

/// Hooks every code export except `skip` (already typed-hooked) and anti-cheat
/// entry points, which are never detoured. For an SDK whose names the swap answers
/// (`swap::registered`), `swapped` is its base: its code isn't patched at all, the game
/// is handed each export's stub by name instead (`stub_for`) and the stub goes on to
/// the export as it is. Some games check their SDK's code for changes now and then.
pub fn install(exports: &[Export], skip: &HashSet<usize>, swapped: Option<usize>) -> Summary {
    with_lock(|| install_locked(exports, skip, swapped))
}

/// (SDK base, export name) -> its call-logging stub, for SDKs logged through the swap.
/// The call-logging stub of export `name` of the SDK at `base`, when its calls are
/// logged through the swap.
pub fn stub_for(base: usize, name: &str) -> Option<usize> {
    lock_ordered(&STATE.swapped, LockLevel::SwappedTable, "hook.swapped")
        .get(&(base, name.to_string()))
        .copied()
}

/// Drops cached swap-logged export stubs for a module that just unloaded, so a later
/// DLL mapped at the same base address never resolves a stale stub into the old image.
///
/// Lifetime invariant: only the `(base, name) -> stub` lookup entry is removed here.
/// The underlying RX stub bytes in `STATE.arena` and leaked export-name `CString` are
/// intentionally retained (bounded by the number of distinct modules/exports loaded in
/// the process) so any caller that already resolved a stub address before unload cannot
/// hit a use-after-free while executing it.
pub fn evict_swapped(base: usize) {
    if base == 0 {
        return;
    }
    lock_ordered(&STATE.swapped, LockLevel::SwappedTable, "hook.swapped")
        .retain(|(b, _), _| *b != base);
}

/// Whether `name` is left without call logging by `PEERPARTY_CALLS_SKIP` (name prefixes,
/// comma-separated; `*` for every export): for finding which hooked export a game
/// objects to, a few at a time.
#[cfg(test)]
fn calls_skipped(name: &str, prefixes: &str) -> bool {
    let (skip_all, list) = parse_calls_skip(prefixes);
    calls_skipped_by(name, skip_all, &list)
}

fn parse_calls_skip(prefixes: &str) -> (bool, Vec<&str>) {
    let mut skip_all = false;
    let mut list = Vec::new();
    for p in prefixes.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        if p == "*" {
            skip_all = true;
        } else {
            list.push(p);
        }
    }
    (skip_all, list)
}

fn calls_skipped_by(name: &str, skip_all: bool, prefixes: &[&str]) -> bool {
    skip_all || prefixes.iter().any(|p| name.starts_with(p))
}

#[cfg(windows)]
struct FlushRanges(Vec<(usize, usize)>);

#[cfg(windows)]
impl FlushRanges {
    fn new() -> Self {
        Self(Vec::new())
    }

    fn record(&mut self, start: usize, len: usize) {
        if len == 0 {
            return;
        }
        let end = start.saturating_add(len);
        if let Some((_, last_end)) = self.0.last_mut()
            && start == *last_end
        {
            *last_end = end;
            return;
        }
        self.0.push((start, end));
    }

    fn flush_all(&mut self) {
        if self.0.is_empty() {
            return;
        }
        // SAFETY: `GetCurrentProcess` returns the pseudo-handle for the current process.
        let proc_handle = unsafe { windows_sys::Win32::System::Threading::GetCurrentProcess() };
        for (start, end) in self.0.drain(..) {
            let len = end.saturating_sub(start);
            if len > 0 {
                // SAFETY: Each recorded `[start, end)` range consists of committed RX bytes
                // returned by `place_stub` in `STATE.arena` (retained for the process lifetime).
                unsafe {
                    let _ = windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache(
                        proc_handle,
                        start as *const std::ffi::c_void,
                        len,
                    );
                }
            }
        }
    }
}

fn install_locked(exports: &[Export], skip: &HashSet<usize>, swapped: Option<usize>) -> Summary {
    let mut groups: HashMap<usize, Vec<&str>> = HashMap::new();
    let mut order = Vec::new();
    let skip_names = std::env::var(peerparty_protocol::env::CALLS_SKIP).unwrap_or_default();
    let (skip_all_calls, skip_prefixes) = parse_calls_skip(&skip_names);
    let mut left = 0usize;
    for export in exports {
        let addr = export.addr as usize;
        if addr == 0 || skip.contains(&addr) {
            continue;
        }
        if calls_skipped_by(&export.name, skip_all_calls, &skip_prefixes) {
            left += 1;
            continue;
        }
        if export.name.contains("AntiCheat") || export.name.contains("EasyAntiCheat") {
            continue;
        }
        if !groups.contains_key(&addr) {
            order.push(addr);
        }
        groups.entry(addr).or_default().push(&export.name);
    }

    let mut summary = Summary {
        hooked: 0,
        failed: 0,
        samples: Vec::new(),
    };
    #[cfg(windows)]
    let mut flush = FlushRanges::new();
    let mut pending_swapped: Vec<((usize, String), usize)> = Vec::new();
    let mut pending_detours: Vec<(&str, *const u8, *mut u8, usize, RawDetour)> = Vec::new();
    for addr in order {
        let Some(names) = groups.get(&addr) else {
            continue;
        };
        let label = primary(names);
        let name_ptr = alloc_cstr(label);
        let Some((stub, stub_w, tramp_off, stub_len)) = place_stub(name_ptr) else {
            reclaim_cstr(name_ptr);
            note_fail(&mut summary, format!("{label}: stub alloc failed"));
            continue;
        };
        if let Some(base) = swapped {
            // SAFETY: `stub_w + tramp_off` holds a pointer-sized slot reserved by `stub_bytes`.
            unsafe { stub_w.add(tramp_off).cast::<usize>().write_unaligned(addr) };
            #[cfg(windows)]
            flush.record(stub as usize, stub_len);
            #[cfg(not(windows))]
            let _ = stub_len;
            for &n in names {
                pending_swapped.push(((base, n.to_string()), stub as usize));
            }
            summary.hooked += 1;
            continue;
        }
        let built = std::panic::catch_unwind(AssertUnwindSafe(|| {
            // SAFETY: `addr` is an exported code address and `stub` is a valid RX thunk; `hook_lock` is held.
            unsafe { RawDetour::new(addr as *const (), stub as *const ()) }
        }));
        let detour = match built {
            Ok(Ok(d)) => d,
            Ok(Err(e)) => {
                unplace_stub(stub_w, stub_len);
                reclaim_cstr(name_ptr);
                note_fail(&mut summary, format!("{label}: {e}"));
                continue;
            }
            Err(_) => {
                unplace_stub(stub_w, stub_len);
                reclaim_cstr(name_ptr);
                note_fail(&mut summary, format!("{label}: disassembler panicked"));
                continue;
            }
        };
        let tramp = detour.trampoline() as *const () as usize;
        if tramp == 0 {
            unplace_stub(stub_w, stub_len);
            reclaim_cstr(name_ptr);
            note_fail(&mut summary, format!("{label}: no trampoline"));
            continue;
        }
        // SAFETY: `stub_w + tramp_off` holds a pointer-sized slot reserved by `stub_bytes`.
        unsafe { stub_w.add(tramp_off).cast::<usize>().write_unaligned(tramp) };
        #[cfg(windows)]
        flush.record(stub as usize, stub_len);
        pending_detours.push((label, name_ptr, stub_w, stub_len, detour));
    }
    #[cfg(windows)]
    flush.flush_all();
    if !pending_swapped.is_empty() {
        let mut map = lock_ordered(&STATE.swapped, LockLevel::SwappedTable, "hook.swapped");
        map.extend(pending_swapped);
    }
    for (label, name_ptr, stub_w, stub_len, detour) in pending_detours {
        // SAFETY: `detour` was built for `addr`, its stub was flushed above, and `hook_lock` is held.
        let enabled = unsafe { detour.enable() };
        if let Err(e) = enabled {
            unplace_stub(stub_w, stub_len);
            reclaim_cstr(name_ptr);
            note_fail(&mut summary, format!("{label}: enable {e}"));
            continue;
        }
        // Intentional bounded leak: do not drop or unhook `detour` because live threads
        // may still be executing inside (or about to enter) its stub or trampoline. The
        // retained allocations (detour, trampoline, optional relay, arena stub, and name
        // `CString`) are bounded by the number of distinct hooked exports loaded in the
        // process lifetime and are reclaimed by the OS on process exit.
        Box::leak(Box::new(detour));
        summary.hooked += 1;
    }
    if left > 0 {
        log!(
            "calls: {left} export(s) left without call logging (PEERPARTY_CALLS_SKIP={skip_names})"
        );
    }
    summary
}

fn note_fail(summary: &mut Summary, msg: String) {
    summary.failed += 1;
    if summary.samples.len() < 8 {
        summary.samples.push(msg);
    }
}

fn primary<'a>(names: &[&'a str]) -> &'a str {
    names
        .iter()
        .copied()
        .find(|n| wants_detail(n))
        .or_else(|| names.first().copied())
        .unwrap_or_default()
}

fn alloc_cstr(name: &str) -> *const u8 {
    let cstr = if !name.as_bytes().contains(&0) {
        std::ffi::CString::new(name)
    } else {
        let mut bytes = name.as_bytes().to_vec();
        bytes.retain(|&b| b != 0);
        std::ffi::CString::new(bytes)
    };
    cstr.map(|s| s.into_raw().cast::<u8>().cast_const())
        .unwrap_or(c"".as_ptr().cast::<u8>())
}

fn reclaim_cstr(ptr: *const u8) {
    if !ptr.is_null() && ptr != c"".as_ptr().cast::<u8>() {
        // SAFETY: `ptr` was returned by `CString::into_raw` in `alloc_cstr` and is not referenced by any live stub.
        unsafe { drop(std::ffi::CString::from_raw(ptr as *mut std::ffi::c_char)) };
    }
}

/// A stub for export `name`: (where it runs, where it's written, the trampoline
/// address's offset in it, aligned bytes reserved in the arena).
fn place_stub(name: *const u8) -> Option<(*mut u8, *mut u8, usize, usize)> {
    let stub = stub_bytes(name as usize, on_enter as *const () as usize);
    let bytes = stub.buf.get(..stub.len)?;
    let mut arena = lock_ordered(&STATE.arena, LockLevel::HookArena, "hook.arena");
    let need = (bytes.len() + 15) & !15;
    let last_ok = arena
        .chunks
        .last()
        .is_some_and(|(_, _, cap, used)| cap - used >= need);
    if !last_ok {
        let cap = need.max(0x1_0000);
        let (write, run) = wx_block(cap)?;
        arena.chunks.push((write, run, cap, 0));
    }
    let (write, run, _, used) = arena.chunks.last_mut()?;
    let (w, r) = ((*write + *used) as *mut u8, (*run + *used) as *mut u8);
    // SAFETY: `arena` reserved `need >= bytes.len()` writable bytes at `w`, non-overlapping with `bytes`.
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), w, bytes.len()) };
    *used += need;
    Some((r, w, stub.tramp_off, need))
}

/// Rewinds the active arena chunk when `stub_w` is still at its exact tail, filling the
/// reclaimed slot with `0xCC` (`int3`) and flushing the instruction cache.
///
/// Intentional bounded leak for non-tail slots: when a batch install places multiple stubs
/// before an earlier detour fails `RawDetour::new` or `detour.enable()`, the earlier slot
/// cannot be rewound safely because later stubs follow it in the same RX slab. Those
/// abandoned slots stay mapped as inert memory (bounded by the number of failed export
/// hooks over the process lifetime) and are reclaimed by the OS on process exit, matching
/// the `Box::leak` retention invariant in `install_locked`.
fn unplace_stub(stub_w: *mut u8, need: usize) {
    let mut arena = lock_ordered(&STATE.arena, LockLevel::HookArena, "hook.arena");
    if let Some((write, run, _, used)) = arena.chunks.last_mut()
        && *used >= need
        && *write + (*used - need) == stub_w as usize
    {
        if need > 0 {
            // SAFETY: `stub_w` points to `need` writable bytes reserved at the tail of the
            // active RW arena view before rewinding `*used`.
            unsafe { std::ptr::write_bytes(stub_w, 0xCC, need) };
            #[cfg(windows)]
            {
                let stub_r = (*run + (*used - need)) as *const std::ffi::c_void;
                // SAFETY: `stub_r` is the RX alias of the `need` bytes just filled with `0xCC`.
                unsafe {
                    let _ = windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache(
                        windows_sys::Win32::System::Threading::GetCurrentProcess(),
                        stub_r,
                        need,
                    );
                }
            }
            #[cfg(not(windows))]
            let _ = run;
        }
        *used -= need;
    }
}

struct StubBuf {
    buf: [u8; 256],
    len: usize,
    tramp_off: usize,
}

impl StubBuf {
    const fn new() -> Self {
        Self {
            buf: [0u8; 256],
            len: 0,
            tramp_off: 0,
        }
    }

    #[inline]
    fn push(&mut self, b: u8) {
        if let Some(dst) = self.buf.get_mut(self.len) {
            *dst = b;
            self.len += 1;
        }
    }

    #[inline]
    fn extend_from_slice(&mut self, bytes: &[u8]) {
        let end = self.len.saturating_add(bytes.len());
        if let Some(dst) = self.buf.get_mut(self.len..end) {
            dst.copy_from_slice(bytes);
            self.len = end;
        }
    }
}

/// Builds the stub. `tramp_off` is the offset of the pointer-sized absolute trampoline
/// address, patched after `RawDetour::new` (the address doesn't exist before that).
#[cfg(target_arch = "x86")]
fn stub_bytes(name: usize, logger: usize) -> StubBuf {
    let mut c = StubBuf::new();
    // Every x86 convention the SDKs use (cdecl, stdcall) passes arguments on the
    // stack, so the logger reads copies and the original stack is left as it was.
    // After pushfd + pushad (36 bytes) the return address is at [esp+0x24] and
    // argument k at [esp+0x24+4k]. Each push moves esp by 4, so pushing arguments
    // 7 down to 1 reads [esp+0x40] every time.
    c.extend_from_slice(&[0x9C, 0x60]); // pushfd ; pushad
    for _ in 0..7 {
        c.extend_from_slice(&[0xFF, 0x74, 0x24, 0x40]); // push dword [esp+0x40]
    }
    c.push(0x68); // push name
    c.extend_from_slice(&(name as u32).to_le_bytes());
    c.push(0xB8); // mov eax, logger
    c.extend_from_slice(&(logger as u32).to_le_bytes());
    c.extend_from_slice(&[0xFF, 0xD0]); // call eax (cdecl)
    c.extend_from_slice(&[0x83, 0xC4, 0x20]); // add esp, 32
    c.extend_from_slice(&[0x61, 0x9D]); // popad ; popfd
    // There is no RIP-relative jmp on x86, so jump with push imm32 + ret.
    c.push(0x68);
    c.tramp_off = c.len;
    c.extend_from_slice(&[0u8; 4]);
    c.push(0xC3);
    c
}

#[cfg(target_arch = "x86_64")]
fn stub_bytes(name: usize, logger: usize) -> StubBuf {
    let (name, logger) = (name as u64, logger as u64);
    let mut c = StubBuf::new();
    // Entry RSP ≡ 8 (mod 16): the game `call`ed the export, and retour jumps here
    // without touching RSP. Eight pushes keep that alignment. `sub rsp, 0xA8`
    // (8 mod 16) then leaves RSP ≡ 0, which the next `call` requires.
    // `sub rsp, imm8` would sign-extend, and 0xA8 does not fit in a positive imm8,
    // so this is the imm32 form.
    //
    // After the subtract, saved GPRs sit at:
    //   rbx +0xA8, r11 +0xB0, r10 +0xB8, r9 +0xC0, r8 +0xC8, rdx +0xD0, rcx +0xD8, rax +0xE0
    // and the caller's stack args are shifted by 0xE8:
    //   arg5 +0x110, arg6 +0x118, arg7 +0x120.
    c.extend_from_slice(&[
        0x50, // push rax
        0x51, // push rcx
        0x52, // push rdx
        0x41, 0x50, // push r8
        0x41, 0x51, // push r9
        0x41, 0x52, // push r10
        0x41, 0x53, // push r11
        0x53, // push rbx
        0x48, 0x81, 0xEC, 0xA8, 0x00, 0x00, 0x00, // sub rsp, 0xA8
    ]);
    // xmm0-5 are volatile. Steam's ABI doesn't pass vectors, but a float argument
    // travels in xmm, and the callee is allowed to trust what the caller passed.
    for i in 0..6u8 {
        movups(&mut c, true, i, 0x40 + i as u32 * 0x10);
    }
    c.extend_from_slice(&[0x48, 0xB9]); // mov rcx, name
    c.extend_from_slice(&name.to_le_bytes());
    mov_gpr(&mut c, 0x8B, 2, 0xD8); // mov rdx, [rsp+0xD8]  orig rcx
    mov_gpr(&mut c, 0x8B, 8, 0xD0); // mov r8,  [rsp+0xD0]  orig rdx
    mov_gpr(&mut c, 0x8B, 9, 0xC8); // mov r9,  [rsp+0xC8]  orig r8
    mov_gpr(&mut c, 0x8B, 0, 0xC0); // mov rax, [rsp+0xC0]  orig r9
    c.extend_from_slice(&[0x48, 0x89, 0x44, 0x24, 0x20]); // mov [rsp+0x20], rax
    mov_gpr(&mut c, 0x8B, 0, 0x110); // mov rax, [rsp+0x110] arg5
    c.extend_from_slice(&[0x48, 0x89, 0x44, 0x24, 0x28]);
    mov_gpr(&mut c, 0x8B, 0, 0x118);
    c.extend_from_slice(&[0x48, 0x89, 0x44, 0x24, 0x30]);
    mov_gpr(&mut c, 0x8B, 0, 0x120);
    c.extend_from_slice(&[0x48, 0x89, 0x44, 0x24, 0x38]);
    c.extend_from_slice(&[0x48, 0xB8]); // mov rax, logger
    c.extend_from_slice(&logger.to_le_bytes());
    c.extend_from_slice(&[0xFF, 0xD0]); // call rax
    for i in 0..6u8 {
        movups(&mut c, false, i, 0x40 + i as u32 * 0x10);
    }
    c.extend_from_slice(&[
        0x48, 0x81, 0xC4, 0xA8, 0x00, 0x00, 0x00, // add rsp, 0xA8
        0x5B, // pop rbx
        0x41, 0x5B, // pop r11
        0x41, 0x5A, // pop r10
        0x41, 0x59, // pop r9
        0x41, 0x58, // pop r8
        0x5A, // pop rdx
        0x59, // pop rcx
        0x58, // pop rax
        0xFF, 0x25, 0x00, 0x00, 0x00, 0x00, // jmp qword ptr [rip+0]
    ]);
    c.tramp_off = c.len;
    c.extend_from_slice(&[0u8; 8]);
    c
}

/// `store`: `movups [rsp+disp], xmm`. Otherwise `movups xmm, [rsp+disp]`.
#[cfg(target_arch = "x86_64")]
fn movups(c: &mut StubBuf, store: bool, xmm: u8, disp: u32) {
    let modrm = 0x84 | (xmm << 3);
    c.push(0x0F);
    c.push(if store { 0x11 } else { 0x10 });
    c.push(modrm);
    c.push(0x24);
    c.extend_from_slice(&disp.to_le_bytes());
}

/// `mov reg, [rsp+disp32]`. `reg` is 0..7 for rax..rdi, or 8/9 for r8/r9.
#[cfg(target_arch = "x86_64")]
fn mov_gpr(c: &mut StubBuf, opcode: u8, reg: u8, disp: u32) {
    let rex = if reg >= 8 { 0x4C } else { 0x48 };
    let modrm = 0x84 | ((reg & 7) << 3);
    c.extend_from_slice(&[rex, opcode, modrm, 0x24]);
    c.extend_from_slice(&disp.to_le_bytes());
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn on_enter(
        name: *const u8,
        a1: usize,
        a2: usize,
        a3: usize,
        a4: usize,
        a5: usize,
        a6: usize,
        a7: usize,
    ) {
        let args = [a1, a2, a3, a4, a5, a6, a7];
        if name.is_null() {
            return;
        }
        let _err = crate::sys::win::LastErrorGuard::new();
        // SAFETY: Stubs always pass a leaked NUL-terminated ASCII name from `alloc_cstr`.
        let text = unsafe { CStr::from_ptr(name.cast()) }.to_string_lossy();
        if let Some(obs) = STATE.call_observer.get() {
            (obs.on_call)(&text);
        }
        #[cfg(test)]
        LAST_ARGS.set(args);
        let extra = if wants_detail(&text) {
            detail(&text, args)
        } else {
            String::new()
        };
        let key = throttle_key_detail(&text, args, &extra);
        log::throttled_key(("sys call", &*text, key), 4, |n| {
            if extra.is_empty() {
                log!("call {text} n={n}");
            } else {
                log!("call {text} n={n} {extra}");
            }
        });
        if let Some(method) = STATE
            .call_observer
            .get()
            .and_then(|obs| (obs.check_bypass)(&text, a1))
        {
            log::gap(
                "steam",
                &format!(
                    "{method} ran on steam_api's own object, not PeerParty's stand-in: the game got that object some way PeerParty doesn't wrap, so this never reaches the LAN"
                ),
            );
        }
    }
}

/// Throttle key fragment excluding raw object/call-result pointer addresses so unique
/// pointers do not churn or reset active throttle shards.
fn throttle_key_detail(name: &str, a: [usize; 7], extra: &str) -> String {
    match name {
        "SteamAPI_RegisterCallback" => format!("id={}", a[1] as u32),
        "SteamAPI_UnregisterCallback"
        | "SteamAPI_RegisterCallResult"
        | "SteamAPI_UnregisterCallResult" => String::new(),
        _ => extra.to_string(),
    }
}

fn wants_detail(name: &str) -> bool {
    matches!(
        name,
        "CreateInterface"
            | "SteamInternal_CreateInterface"
            | "SteamInternal_FindOrCreateUserInterface"
            | "SteamInternal_FindOrCreateGameServerInterface"
            | "SteamAPI_RegisterCallback"
            | "SteamAPI_UnregisterCallback"
            | "SteamAPI_RegisterCallResult"
            | "SteamAPI_UnregisterCallResult"
            | "SteamInternal_SteamAPI_Init"
            | "SteamInternal_GameServer_Init_V2"
    )
}

/// Formats extra call-argument details for known Steamworks entry points.
pub fn detail(name: &str, a: [usize; 7]) -> String {
    match name {
        "CreateInterface" | "SteamInternal_CreateInterface" => format!("ver={}", show(a[0])),
        "SteamInternal_FindOrCreateUserInterface"
        | "SteamInternal_FindOrCreateGameServerInterface" => {
            format!("user={} ver={}", a[0], show(a[1]))
        }
        "SteamAPI_RegisterCallback" => format!("id={} obj={:#x}", a[1] as u32, a[0]),
        "SteamAPI_UnregisterCallback" => format!("obj={:#x}", a[0]),
        "SteamAPI_RegisterCallResult" | "SteamAPI_UnregisterCallResult" => {
            format!("call={:#x} obj={:#x}", a[1], a[0])
        }
        "SteamInternal_SteamAPI_Init" => {
            format!(
                "interfaces={}",
                read::steam_version_blob(a[0]).unwrap_or_else(|| "-".into())
            )
        }
        // uint32 ip, uint16 game, uint16 query, int mode, const char* version,
        // version blob, SteamErrMsg*. The error buffer is an output.
        "SteamInternal_GameServer_Init_V2" => {
            let version = read::cstr(a[4]).unwrap_or_else(|| "-".into());
            let interfaces = read::steam_version_blob(a[5]).unwrap_or_else(|| "-".into());
            format!(
                "ip={:#x} port={} query={} mode={} version={version} interfaces={interfaces}",
                a[0] as u32, a[1] as u16, a[2] as u16, a[3] as u32
            )
        }
        _ => String::new(),
    }
}

fn show(p: usize) -> String {
    read::cstr(p).unwrap_or_else(|| "-".into())
}

#[cfg(test)]
mod tests;
