//! Small Win32 helpers the layers share: wide strings, which module an address is in, an
//! export by name, and what memory may be read or written.

#[cfg(windows)]
use std::ffi::CStr;
use std::marker::PhantomData;

#[cfg(windows)]
use windows_sys::Win32::Foundation::HMODULE;
#[cfg(windows)]
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
    PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_READONLY, PAGE_READWRITE, PAGE_WRITECOPY,
    VirtualQuery,
};

/// `s` as a NUL-terminated UTF-16 string.
pub fn wide(s: &str) -> Vec<u16> {
    peerparty_core::wide_str(s)
}

/// RAII guard that releases a module handle pinned via `GetModuleHandleExW` on drop.
#[cfg(windows)]
pub struct PinnedModule(pub HMODULE);

#[cfg(windows)]
impl Drop for PinnedModule {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was pinned via `GetModuleHandleExW` without `UNCHANGED_REFCOUNT`.
            unsafe { windows_sys::Win32::Foundation::FreeLibrary(self.0) };
        }
    }
}

/// Pins the loaded module containing `addr` (incrementing its reference count) so another
/// thread cannot unmap it with `FreeLibrary` while the caller probes or reads module-backed
/// memory. Returns `None` when `addr` does not belong to a loaded module, or when the caller
/// is executing inside the OS loader lock (where modules cannot unload and `FreeLibrary` on
/// drop is forbidden).
#[cfg(windows)]
pub fn pin_module_at(addr: usize) -> Option<PinnedModule> {
    if addr < 0x1_0000 || crate::sys::watch_in_loader() {
        return None;
    }
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GetModuleHandleExW,
    };
    let mut m = std::ptr::null_mut();
    // SAFETY: `GetModuleHandleExW` with `FROM_ADDRESS` (without `UNCHANGED_REFCOUNT`)
    // increments the owning module's refcount on success; `PinnedModule` releases it on drop.
    let ok = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
            addr as *const u16,
            &mut m,
        )
    };
    if ok == 0 || m.is_null() {
        return None;
    }
    Some(PinnedModule(m))
}

/// The base of the module that holds `addr` (0 when none does). The module's reference
/// count is left alone.
pub fn module_of(addr: usize) -> usize {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::LibraryLoader::{
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            GetModuleHandleExW,
        };
        let mut m = std::ptr::null_mut();
        let flags =
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
        // SAFETY: `GetModuleHandleExW` with `FROM_ADDRESS | UNCHANGED_REFCOUNT` writes `m` without altering refcounts.
        let ok = unsafe { GetModuleHandleExW(flags, addr as *const u16, &mut m) };
        if ok == 0 {
            return 0;
        }
        m as usize
    }
    #[cfg(not(windows))]
    {
        let _ = addr;
        0
    }
}

/// An export of a loaded module, by name.
#[cfg(windows)]
#[expect(
    clippy::not_unsafe_ptr_arg_deref,
    reason = "HMODULE is an opaque Win32 handle, not a dereferenced pointer"
)]
pub fn proc_addr(m: HMODULE, name: &CStr) -> Option<usize> {
    use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
    if m.is_null() {
        return None;
    }
    // SAFETY: `m` is non-null and `name` is a NUL-terminated ASCII export name.
    unsafe { GetProcAddress(m, name.as_ptr().cast()) }.map(|f| f as usize)
}

/// The committed, unguarded region `p` is in (None below the first 64 KiB, which is
/// never mapped, or for memory that isn't there).
#[cfg(windows)]
pub fn query(p: usize) -> Option<MEMORY_BASIC_INFORMATION> {
    if p < 0x1_0000 {
        return None;
    }
    // SAFETY: `MEMORY_BASIC_INFORMATION` is plain-old-data initialized by `VirtualQuery`.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: `info` is valid writable storage matching the passed struct size.
    let n = unsafe {
        VirtualQuery(
            p as *const _,
            &mut info,
            size_of::<MEMORY_BASIC_INFORMATION>(),
        )
    };
    (n != 0 && info.State == MEM_COMMIT && info.Protect & PAGE_GUARD == 0).then_some(info)
}

#[cfg(windows)]
fn can_read(protect: u32) -> bool {
    matches!(
        protect & 0xff,
        PAGE_READONLY
            | PAGE_READWRITE
            | PAGE_WRITECOPY
            | PAGE_EXECUTE_READ
            | PAGE_EXECUTE_READWRITE
            | PAGE_EXECUTE_WRITECOPY
    )
}

#[cfg(windows)]
fn can_write(protect: u32) -> bool {
    matches!(
        protect & 0xff,
        PAGE_READWRITE | PAGE_WRITECOPY | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY
    )
}

#[cfg(windows)]
fn can_exec(protect: u32) -> bool {
    matches!(
        protect & 0xff,
        PAGE_EXECUTE | PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY
    )
}

/// Whether `p` points into executable memory.
///
/// Point-in-time probe: callers reading or patching module-backed memory outside the loader
/// lock or a thread-freeze should hold a `PinnedModule` from `pin_module_at` first to
/// prevent concurrent `FreeLibrary` unmaps between query and access.
pub fn executable(p: usize) -> bool {
    #[cfg(windows)]
    {
        query(p).is_some_and(|i| can_exec(i.Protect))
    }
    #[cfg(target_os = "linux")]
    {
        super::linux_mem::region(p).is_some_and(|(_, _, perms)| perms[2] == b'x')
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = p;
        false
    }
}

/// Where the readable region `p` is in ends.
///
/// Point-in-time probe: callers reading module-backed memory outside the loader lock or a
/// thread-freeze should hold a `PinnedModule` from `pin_module_at` first.
pub fn readable_end(p: usize) -> Option<usize> {
    #[cfg(windows)]
    {
        let info = query(p).filter(|i| can_read(i.Protect))?;
        Some((info.BaseAddress as usize).saturating_add(info.RegionSize))
    }
    #[cfg(target_os = "linux")]
    {
        let (base, size, perms) = super::linux_mem::region(p)?;
        (perms[0] == b'r').then_some(base.saturating_add(size))
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = p;
        None
    }
}

/// Core region-stepping check for `[p, p + len)`, separated from `VirtualQuery` so edge
/// cases (address-space top overflow, zero-size regions) can be tested directly.
#[cfg(any(windows, target_os = "linux", test))]
fn span_allows_with(
    p: usize,
    len: usize,
    mut query_region: impl FnMut(usize) -> Option<(usize, usize)>,
) -> bool {
    let Some(end) = p.checked_add(len) else {
        return false;
    };
    let mut at = p;
    loop {
        let Some((base, size)) = query_region(at) else {
            return false;
        };
        if len == 0 {
            return true;
        }
        let Some(next) = base.checked_add(size) else {
            return true;
        };
        if next >= end {
            return true;
        }
        if next <= at {
            return false;
        }
        at = next;
    }
}

/// Whether every region of `[p, p + len)` allows `ok`.
#[cfg(windows)]
fn span_allows(p: usize, len: usize, ok: fn(u32) -> bool) -> bool {
    span_allows_with(p, len, |addr| {
        query(addr)
            .filter(|i| ok(i.Protect))
            .map(|i| (i.BaseAddress as usize, i.RegionSize))
    })
}

/// Whether `len` bytes from `p` can be read (across regions).
///
/// Point-in-time probe: callers reading module-backed memory outside the loader lock or a
/// thread-freeze should hold a `PinnedModule` from `pin_module_at` first.
pub fn readable(p: usize, len: usize) -> bool {
    #[cfg(windows)]
    {
        span_allows(p, len, can_read)
    }
    #[cfg(target_os = "linux")]
    {
        span_allows_with(p, len, |addr| {
            super::linux_mem::region(addr)
                .filter(|(_, _, perms)| perms[0] == b'r')
                .map(|(base, size, _)| (base, size))
        })
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = (p, len);
        false
    }
}

/// Whether `len` bytes from `p` can be written (across regions).
pub fn writable(p: usize, len: usize) -> bool {
    #[cfg(windows)]
    {
        span_allows(p, len, can_write)
    }
    #[cfg(target_os = "linux")]
    {
        span_allows_with(p, len, |addr| {
            super::linux_mem::region(addr)
                .filter(|(_, _, perms)| perms[1] == b'w')
                .map(|(base, size, _)| (base, size))
        })
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = (p, len);
        false
    }
}

/// Win32 `OVERLAPPED` layout shared between `hook::overlapped` and `hook_input::hid`.
#[repr(C)]
pub struct Overlapped {
    /// OS-internal status code (`Internal`).
    pub internal: usize,
    /// OS-internal byte count transferred (`InternalHigh`).
    pub internal_high: usize,
    /// File offset for overlapped I/O (`Offset` / `OffsetHigh`).
    pub offset: u64,
    /// Event handle signaled when the operation completes (`hEvent`).
    pub event: usize,
}

/// RAII guard that captures the current thread's Win32 last-error code (`GetLastError`)
/// on construction and restores it (`SetLastError`) on drop, unless explicitly disarmed
/// or overridden (`!Send`, `!Sync`). Prevents internal hook work (logging, file/registry
/// probes, COM or crypt32 helpers) from clobbering the game's error state.
#[must_use = "LastErrorGuard restores GetLastError immediately if dropped"]
pub struct LastErrorGuard {
    #[cfg(windows)]
    saved: u32,
    #[cfg(windows)]
    active: bool,
    _not_send: PhantomData<*const ()>,
}

impl LastErrorGuard {
    /// Captures the current thread's `GetLastError()` value.
    #[inline]
    pub fn new() -> Self {
        #[cfg(windows)]
        {
            Self {
                // SAFETY: `GetLastError` has no preconditions and cannot fail.
                saved: unsafe { windows_sys::Win32::Foundation::GetLastError() },
                active: true,
                _not_send: PhantomData,
            }
        }
        #[cfg(not(windows))]
        {
            Self {
                _not_send: PhantomData,
            }
        }
    }

    /// Returns the captured error code (`0` on non-Windows).
    #[inline]
    pub fn saved(&self) -> u32 {
        #[cfg(windows)]
        {
            self.saved
        }
        #[cfg(not(windows))]
        {
            0
        }
    }

    /// Updates the error code that will be restored when this guard drops.
    #[inline]
    pub fn set(&mut self, err: u32) {
        #[cfg(windows)]
        {
            self.saved = err;
        }
        #[cfg(not(windows))]
        {
            let _ = err;
        }
    }

    /// Disarms restoration so the current thread's last-error code is left untouched.
    #[inline]
    pub fn disarm(self) {
        #[cfg(windows)]
        {
            let mut this = self;
            this.active = false;
        }
    }
}

impl Default for LastErrorGuard {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for LastErrorGuard {
    #[inline]
    fn drop(&mut self) {
        #[cfg(windows)]
        if self.active {
            // SAFETY: Restores this thread's previously captured `GetLastError` value.
            unsafe { windows_sys::Win32::Foundation::SetLastError(self.saved) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn memory_queries_tell_good_from_bad() {
        let v = vec![0u8; 3 * 4096];
        let p = v.as_ptr() as usize;
        assert!(readable(p, v.len()) && writable(p, v.len()));
        assert!(readable(p, 0));
        assert!(!readable(0, 1) && !readable(0x1000, 1));
        assert!(
            !readable(usize::MAX - 4, 8),
            "a span past the end of memory"
        );
        let code = wide as fn(&str) -> Vec<u16> as usize;
        assert!(
            readable(code, 16) && !writable(code, 16),
            "code reads, doesn't write"
        );
        assert!(executable(code) && !executable(p) && !executable(0));
        assert!(readable_end(p).is_some_and(|e| e >= p + v.len()));
    }

    #[cfg(windows)]
    #[test]
    fn modules_and_exports_are_found() {
        let code = wide as fn(&str) -> Vec<u16> as usize;
        assert_ne!(module_of(code), 0);
        assert_eq!(module_of(0x1000), 0);
        assert!(pin_module_at(code).is_some());
        assert!(pin_module_at(0x1000).is_none());
        // SAFETY: `wide("kernel32.dll")` is a NUL-terminated UTF-16 module name.
        let k32 = unsafe {
            windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(
                wide("kernel32.dll").as_ptr(),
            )
        };
        assert!(proc_addr(k32, c"GetCurrentProcessId").is_some());
        assert!(proc_addr(k32, c"NoSuchExport").is_none());
        assert!(proc_addr(std::ptr::null_mut(), c"GetCurrentProcessId").is_none());
        assert_eq!(wide("ab"), [97, 98, 0]);
    }

    #[cfg(windows)]
    #[test]
    fn last_error_guard_restores_on_drop_and_panic() {
        use windows_sys::Win32::Foundation::{GetLastError, SetLastError};

        const ORIG: u32 = 0x1234_0001;
        const CLOBBERED: u32 = 0x5678_0002;
        const OVERRIDE: u32 = 0x9abc_0003;

        // SAFETY: Test-local `SetLastError` / `GetLastError` calls only mutate this thread's slot.
        unsafe {
            SetLastError(ORIG);
            {
                let guard = LastErrorGuard::new();
                assert_eq!(guard.saved(), ORIG);
                SetLastError(CLOBBERED);
                assert_eq!(GetLastError(), CLOBBERED);
            }
            assert_eq!(GetLastError(), ORIG);

            // Restores even if inner code unwinds.
            let res = std::panic::catch_unwind(|| {
                let _guard = LastErrorGuard::new();
                SetLastError(CLOBBERED);
                panic!("simulated inner panic");
            });
            assert!(res.is_err());
            assert_eq!(GetLastError(), ORIG);

            // `set` changes the restored code.
            {
                let mut guard = LastErrorGuard::new();
                guard.set(OVERRIDE);
                SetLastError(CLOBBERED);
            }
            assert_eq!(GetLastError(), OVERRIDE);

            // `disarm` leaves the new error code intact.
            {
                let guard = LastErrorGuard::new();
                SetLastError(CLOBBERED);
                guard.disarm();
            }
            assert_eq!(GetLastError(), CLOBBERED);
        }
    }

    #[test]
    fn span_allows_handles_top_of_address_space_and_zero_size_regions() {
        // Region reaching the top of the address space overflows base + size without wrapping.
        assert!(span_allows_with(usize::MAX - 0x100, 0x100, |_| {
            Some((usize::MAX - 0xfff, 0x1000))
        }));
        // A zero-size or non-advancing region must terminate cleanly instead of looping forever.
        assert!(!span_allows_with(0x1000, 0x2000, |addr| Some((addr, 0))));
        assert!(!span_allows_with(0x2000, 0x2000, |_| Some((
            0x1000, 0x1000
        ))));
        // Multi-region walk succeeds across contiguous regions and fails on a gap.
        assert!(span_allows_with(0x1000, 0x2000, |addr| match addr {
            0x1000 => Some((0x1000, 0x1000)),
            0x2000 => Some((0x2000, 0x1000)),
            _ => None,
        }));
        assert!(!span_allows_with(0x1000, 0x3000, |addr| match addr {
            0x1000 => Some((0x1000, 0x1000)),
            0x2000 => Some((0x2000, 0x1000)),
            _ => None,
        }));
        // Zero-length span succeeds when the probed address is allowed.
        assert!(span_allows_with(0x1000, 0, |_| Some((0x1000, 0))));
    }
}
