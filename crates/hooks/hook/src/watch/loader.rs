//! PEB/LDR loader walking, `LdrRegisterDllNotification`, and packed-DLL handling.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::Ordering;
use std::{mem, ptr};

use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};

use crate::log;
use crate::sys::pe;
use crate::sys::win::wide;

use super::{Mod, STATE, in_loader, on_module_unloaded, watch_module};

pub(super) type LdrLockFn = unsafe extern "system" fn(u32, *mut u32, *mut usize) -> i32;
pub(super) type LdrUnlockFn = unsafe extern "system" fn(u32, usize) -> i32;

pub(super) fn init_loader_lock_fns() -> Option<(LdrLockFn, LdrUnlockFn)> {
    // SAFETY: `wide("ntdll.dll")` is a NUL-terminated UTF-16 module name.
    let ntdll = unsafe { GetModuleHandleW(wide("ntdll.dll").as_ptr()) };
    if ntdll.is_null() {
        return None;
    }
    // SAFETY: `ntdll` is a non-null loaded module handle and export names are NUL-terminated ASCII.
    let lock = unsafe { GetProcAddress(ntdll, c"LdrLockLoaderLock".as_ptr().cast()) }?;
    // SAFETY: `ntdll` is a non-null loaded module handle and export names are NUL-terminated ASCII.
    let unlock = unsafe { GetProcAddress(ntdll, c"LdrUnlockLoaderLock".as_ptr().cast()) }?;
    // SAFETY: `LdrLockLoaderLock` and `LdrUnlockLoaderLock` in `ntdll.dll` match `LdrLockFn` and `LdrUnlockFn`.
    Some(unsafe {
        (
            mem::transmute::<unsafe extern "system" fn() -> isize, LdrLockFn>(lock),
            mem::transmute::<unsafe extern "system" fn() -> isize, LdrUnlockFn>(unlock),
        )
    })
}

/// Asks the loader to say when a module loads. False when it can't (a Wine without
/// `LdrRegisterDllNotification`, or one that refuses it): `poll_modules` stands in.
pub(super) fn register_notification() -> bool {
    let wide: Vec<u16> = OsStr::new("ntdll.dll")
        .encode_wide()
        .chain(Some(0))
        .collect();
    // SAFETY: `wide` is a NUL-terminated UTF-16 module name.
    let ntdll = unsafe { GetModuleHandleW(wide.as_ptr()) };
    if ntdll.is_null() {
        log!(
            "LdrRegisterDllNotification: ntdll not loaded{}",
            crate::sys::wine::tag()
        );
        return false;
    }
    // SAFETY: `ntdll` is a non-null loaded module handle and `"LdrRegisterDllNotification"` is NUL-terminated ASCII.
    let Some(proc) =
        (unsafe { GetProcAddress(ntdll, c"LdrRegisterDllNotification".as_ptr().cast()) })
    else {
        log!(
            "LdrRegisterDllNotification missing{}",
            crate::sys::wine::tag()
        );
        return false;
    };
    type Reg = unsafe extern "system" fn(
        u32,
        *const core::ffi::c_void,
        *mut core::ffi::c_void,
        *mut *mut core::ffi::c_void,
    ) -> i32;
    // SAFETY: `LdrRegisterDllNotification` in `ntdll.dll` matches the `Reg` signature.
    let reg: Reg = unsafe { mem::transmute(proc) };
    let mut cookie = ptr::null_mut();
    // SAFETY: `on_dll` matches the loader notification callback signature, and `&mut cookie` is a valid out-pointer.
    let status = unsafe {
        reg(
            0,
            on_dll as *const core::ffi::c_void,
            ptr::null_mut(),
            &mut cookie,
        )
    };
    if status < 0 {
        log!(
            "LdrRegisterDllNotification failed {status:#x}{}",
            crate::sys::wine::tag()
        );
        return false;
    }
    STATE.cookie.store(cookie, Ordering::Relaxed);
    true
}

/// Whether a module's code hasn't been unpacked yet: the first bytes of several of its
/// exports are all zero (real code never starts with `add [rax], al` everywhere).
pub(super) fn still_packed(exports: &[pe::Export]) -> bool {
    let sample: Vec<&pe::Export> = exports
        .iter()
        .step_by((exports.len() / 8).max(1))
        .take(8)
        .collect();
    !sample.is_empty()
        && sample.iter().all(|e| {
            let addr = e.addr as usize;
            if !crate::sys::read::readable(addr, 8) {
                return true;
            }
            // SAFETY: `readable(addr, 8)` confirmed 8 readable bytes at `e.addr`.
            let bytes = unsafe { std::slice::from_raw_parts(e.addr as *const u8, 8) };
            bytes.iter().all(|b| *b == 0)
        })
}

/// Whether every sampled export has code now.
fn unpacked(base: usize) -> bool {
    use windows_sys::Win32::Foundation::FreeLibrary;
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GetModuleHandleExW,
    };
    struct Pinned(windows_sys::Win32::Foundation::HMODULE);
    impl Drop for Pinned {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was pinned via `GetModuleHandleExW` without `UNCHANGED_REFCOUNT`.
                unsafe { FreeLibrary(self.0) };
            }
        }
    }
    let _pinned = if in_loader() {
        if !crate::sys::read::readable(base, 64) {
            return false;
        }
        None
    } else {
        let mut h = ptr::null_mut();
        // SAFETY: `&mut h` is a valid out-pointer and `FROM_ADDRESS` pins the module containing `base` if mapped.
        if unsafe {
            GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
                base as *const u16,
                &mut h,
            )
        } == 0
        {
            return false;
        }
        let guard = Pinned(h);
        if h as usize != base {
            return false;
        }
        Some(guard)
    };
    // SAFETY: `base` is either readable under the loader lock or pinned via `GetModuleHandleExW`.
    let Ok(t) = (unsafe { pe::exports(base as *const u8) }) else {
        return false;
    };
    let sample: Vec<&pe::Export> = t
        .code
        .iter()
        .step_by((t.code.len() / 8).max(1))
        .take(8)
        .collect();
    !sample.is_empty()
        && sample.iter().all(|e| {
            let addr = e.addr as usize;
            if !crate::sys::read::readable(addr, 8) {
                return false;
            }
            // SAFETY: `readable(addr, 8)` confirmed 8 readable bytes at `e.addr`.
            let bytes = unsafe { std::slice::from_raw_parts(e.addr as *const u8, 8) };
            bytes.iter().any(|b| *b != 0)
        })
}

type DllMain = unsafe extern "system" fn(usize, u32, usize) -> i32;

/// Points the loader's record of a packed module at `packed_entry`, so its start-up
/// (where it unpacks) runs with GetProcAddress unhooked, and the module is hooked as soon as it returns, before
/// `LoadLibrary` returns to the game. The module's own code isn't touched.
pub(super) fn wrap_entry(base: usize) -> bool {
    under_loader_lock(|| {
        let Some(ptr) = ldr_entry(base) else {
            return false;
        };
        // SAFETY: Holding the loader lock guarantees the `LdrEntry` pointer remains valid and exclusively accessed here.
        let entry = unsafe { &mut *ptr };
        let original = entry.entry_point as usize;
        if original == 0 || original == packed_entry as *const () as usize {
            return false;
        }
        crate::sys::lock(&STATE.wrapped).insert(base, original);
        entry.entry_point = packed_entry as *mut core::ffi::c_void;
        true
    })
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn packed_entry(module: usize, reason: u32, reserved: usize) -> i32 {
        let Some(original) = crate::sys::lock(&STATE.wrapped).get(&module).copied() else {
            return 1;
        };
        // SAFETY: `original` was saved from `LdrEntry::entry_point` for this module and matches `DllMain`.
        let original: DllMain = unsafe { std::mem::transmute(original) };
        // DLL_PROCESS_ATTACH
        if reason != 1 {
            // SAFETY: Forwards the loader's `DllMain` invocation arguments verbatim to the module's original entry point.
            return unsafe { original(module, reason, reserved) };
        }
        let ok = {
            let _paused = crate::sys::swap::pause_guard();
            // SAFETY: Forwards `DLL_PROCESS_ATTACH` to the module's original entry point with swap hooks paused.
            unsafe { original(module, reason, reserved) }
        };
        if ok != 0 {
            recheck(Some(module));
        }
        ok
    }
}

/// Hooks waiting packed modules that are ready: `module` if given (it's loaded),
/// else (the poller) those whose code was already there on the previous poll.
pub(super) fn recheck(module: Option<usize>) {
    // Checked with PACKED let go: `unpacked` pins the module, and its last FreeLibrary can
    // unload it on this thread, whose unload notice (`on_dll`) takes PACKED.
    let bases: Vec<usize> = crate::sys::lock(&STATE.packed)
        .iter()
        .map(|(b, _, _, _)| *b)
        .filter(|b| module.is_none_or(|m| m == *b))
        .collect();
    let now: HashMap<usize, bool> = bases.into_iter().map(|b| (b, unpacked(b))).collect();
    let ready: Vec<(usize, String, String)> = {
        let mut list = crate::sys::lock(&STATE.packed);
        let mut ready = Vec::new();
        list.retain_mut(|(base, full, name, seen)| {
            let Some(&now) = now.get(base) else {
                return true;
            };
            let done = match module {
                Some(_) => now,
                None => {
                    let stable = now && *seen;
                    *seen = now;
                    stable
                }
            };
            if done {
                ready.push((*base, full.clone(), name.clone()));
            }
            !done
        });
        ready
    };
    for (base, full, name) in ready {
        log!("module {full} has unpacked");
        watch_module(Mod {
            base: base as *mut core::ffi::c_void,
            full,
            name,
        });
    }
}

/// A fallback for a packed module nothing else rechecks: polls for a minute.
pub(super) fn start_packed_poller() {
    let spawned = std::thread::Builder::new()
        .name("peerparty-unpack".into())
        .spawn(|| {
            for _ in 0..1200 {
                std::thread::sleep(std::time::Duration::from_millis(50));
                {
                    let packed = crate::sys::lock(&STATE.packed);
                    if packed.is_empty() {
                        STATE.any_packed.store(false, Ordering::Release);
                        return;
                    }
                }
                recheck(None);
            }
            if crate::sys::lock(&STATE.packed).is_empty() {
                STATE.any_packed.store(false, Ordering::Release);
            }
        });
    if spawned.is_err() {
        STATE.any_packed.store(false, Ordering::Release);
    }
}

#[repr(C)]
struct ListEntry {
    flink: *mut ListEntry,
    blink: *mut ListEntry,
}

#[repr(C)]
struct UnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *const u16,
}

#[repr(C)]
struct PebLdr {
    length: u32,
    initialized: u8,
    _pad: [u8; 3],
    ss_handle: *mut core::ffi::c_void,
    in_load_order: ListEntry,
}

#[repr(C)]
struct LdrEntry {
    in_load_order: ListEntry,
    in_memory_order: ListEntry,
    in_init_order: ListEntry,
    dll_base: *mut core::ffi::c_void,
    entry_point: *mut core::ffi::c_void,
    // repr(C) adds the 4 bytes of padding x64 has here; x86 has none.
    size_of_image: u32,
    full_dll_name: UnicodeString,
    base_dll_name: UnicodeString,
}

#[repr(C)]
struct LdrNote {
    flags: u32,
    full_dll_name: *const UnicodeString,
    base_dll_name: *const UnicodeString,
    dll_base: *mut core::ffi::c_void,
    size_of_image: u32,
}

pub(super) fn loaded_modules() -> Vec<Mod> {
    under_loader_lock(|| {
        ldr_entries()
            .into_iter()
            .map(|e| {
                // SAFETY: `ldr_entries` runs under the loader lock so each `LdrEntry` stays valid for the closure.
                let e = unsafe { &*e };
                let full = utf16(&e.full_dll_name);
                let name = file_name(utf16(&e.base_dll_name), &full);
                Mod {
                    base: e.dll_base,
                    full,
                    name,
                }
            })
            .collect()
    })
}

/// Runs `f` holding the loader lock, so no other thread loads or unloads a module (and
/// frees its record) while `f` walks the loader's list. The lock is only tried for, for
/// up to about 200 ms: a thread holding it (a module's DllMain, or `on_dll`) may be
/// waiting for a lock the caller holds, and waiting on it outright could deadlock the
/// game. Not got by then, `f` runs without it, as it always did before. On a thread that
/// already holds it (`on_dll` runs under it) it's taken again at once.
fn under_loader_lock<R>(f: impl FnOnce() -> R) -> R {
    const TRY_ONLY: u32 = 2;
    const ACQUIRED: u32 = 1;
    let Some((lock, unlock)) = *STATE.loader_lock_fns else {
        return f();
    };
    let mut cookie = 0usize;
    let mut held = false;
    for attempt in 0..200 {
        let mut disposition = 0u32;
        // SAFETY: `lock` is `ntdll!LdrLockLoaderLock` and both out-pointers are valid stack variables.
        let status = unsafe { lock(TRY_ONLY, &mut disposition, &mut cookie) };
        if status < 0 {
            break;
        }
        if disposition == ACQUIRED {
            held = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(if attempt < 20 {
            0
        } else {
            1
        }));
    }
    struct Guard(LdrUnlockFn, usize);
    impl Drop for Guard {
        fn drop(&mut self) {
            // SAFETY: `self.0` is `ntdll!LdrUnlockLoaderLock` called with the cookie returned by `LdrLockLoaderLock`.
            unsafe { (self.0)(0, self.1) };
        }
    }
    let _guard = held.then_some(Guard(unlock, cookie));
    f()
}

/// The loader's record of the module at `base`. Call under `under_loader_lock`.
fn ldr_entry(base: usize) -> Option<*mut LdrEntry> {
    ldr_entries().into_iter().find(|e| {
        // SAFETY: Caller holds the loader lock so each entry returned by `ldr_entries` is valid.
        unsafe { (**e).dll_base as usize == base }
    })
}

/// The loader's list of modules. Call under `under_loader_lock`: a module unloaded
/// mid-walk frees its record.
fn ldr_entries() -> Vec<*mut LdrEntry> {
    let mut peb: *const u8;
    #[cfg(target_arch = "x86_64")]
    // SAFETY: Reading `gs:[0x60]` retrieves the current thread's PEB pointer on x86-64 Windows.
    unsafe {
        core::arch::asm!(
            "mov {}, gs:[0x60]",
            out(reg) peb,
            options(nostack, preserves_flags),
        );
    }
    #[cfg(target_arch = "x86")]
    // SAFETY: Reading `fs:[0x30]` retrieves the current thread's PEB pointer on x86 Windows.
    unsafe {
        core::arch::asm!(
            "mov {}, fs:[0x30]",
            out(reg) peb,
            options(nostack, preserves_flags),
        );
    }
    if peb.is_null() {
        return Vec::new();
    }
    // PEB.Ldr follows two pointer-sized fields after 4 bytes of flags.
    let ldr_offset = if cfg!(target_pointer_width = "64") {
        0x18
    } else {
        0x0c
    };
    // SAFETY: `peb` is non-null and `ldr_offset` is the documented `PEB.Ldr` offset for this pointer width.
    let ldr = unsafe { peb.add(ldr_offset).cast::<*const PebLdr>().read() };
    if ldr.is_null() {
        return Vec::new();
    }
    // SAFETY: `ldr` is non-null and caller holds the loader lock.
    let head = unsafe { &(*ldr).in_load_order as *const ListEntry };
    // SAFETY: `head` points to the live `PebLdr.in_load_order` list head.
    let mut cur = unsafe { (*head).flink };
    let mut out = Vec::new();
    for _ in 0..512 {
        if cur.is_null() || std::ptr::eq(cur, head) {
            break;
        }
        let ptr = cur.cast::<LdrEntry>();
        // SAFETY: `cur` is a non-null list node inside the loader-locked `InLoadOrderModuleList`.
        let entry = unsafe { &*ptr };
        if !entry.dll_base.is_null() {
            out.push(ptr);
        }
        cur = entry.in_load_order.flink;
    }
    out
}

/// A module's file name: the loader's, or else the last part of its path, which may be
/// split by `/` as well as `\` (a Unix path Wine hands over as it is).
pub(super) fn file_name(name: String, full: &str) -> String {
    if !name.is_empty() {
        return name;
    }
    full.rsplit(['\\', '/'])
        .next()
        .unwrap_or_default()
        .to_string()
}

fn utf16(u: &UnicodeString) -> String {
    if u.buffer.is_null() || u.length < 2 {
        return String::new();
    }
    let n = u.length as usize / 2;
    // SAFETY: `u.buffer` is non-null and `u.length` gives the byte length of the UTF-16 buffer.
    let slice = unsafe { std::slice::from_raw_parts(u.buffer, n) };
    String::from_utf16_lossy(slice)
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn on_dll(reason: u32, data: *const LdrNote, _0: *mut core::ffi::c_void) {
        if data.is_null() {
            return;
        }
        if reason == 2 {
            // SAFETY: `data` was checked non-null and represents a valid `LdrNote` for the duration of the callback.
            let base = unsafe { (*data).dll_base as usize };
            on_module_unloaded(base);
            return;
        }
        if reason != 1 {
            return;
        }
        // SAFETY: `data` was checked non-null and represents a valid `LdrNote` for the duration of the callback.
        let data = unsafe { &*data };
        // SAFETY: The loader provides either null or a valid `UnicodeString` pointer for `full_dll_name`.
        let full = unsafe { data.full_dll_name.as_ref() }
            .map(utf16)
            .unwrap_or_default();
        // SAFETY: The loader provides either null or a valid `UnicodeString` pointer for `base_dll_name`.
        let name = file_name(
            unsafe { data.base_dll_name.as_ref() }
                .map(utf16)
                .unwrap_or_default(),
            &full,
        );
        watch_module(Mod {
            base: data.dll_base,
            full,
            name,
        });
    }
}
