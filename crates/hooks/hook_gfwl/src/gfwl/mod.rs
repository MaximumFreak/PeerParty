//! In-memory Games for Windows Live (`xlive.dll`) stand-in.
//!
//! When a 32-bit game statically imports `xlive.dll` and no `xlive.dll` exists on disk,
//! the launcher temporarily hides the `xlive.dll` import descriptor while Windows'
//! loader maps the remaining DLLs and restores it before loading this hook. This module
//! binds every `xlive.dll` IAT slot directly to PeerParty's handlers and intercepts
//! `GetModuleHandle*`, `LoadLibrary*`, and `GetProcAddress` for `xlive.dll` so nothing
//! needs to be placed on disk.

pub mod ordinals;
pub mod state;

use std::ffi::CStr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::sys::detour::DetourSlot;
use crate::sys::win::LastErrorGuard;
use windows_sys::Win32::Foundation::{ERROR_PROC_NOT_FOUND, SetLastError};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};

use crate::log;
use crate::net;
use crate::sys::pe;
use crate::sys::win::wide;

static SYNTHETIC_ACTIVE: AtomicBool = AtomicBool::new(false);
static SYNTHETIC_HANDLE: AtomicUsize = AtomicUsize::new(0);

type GetModuleHandleAFn = unsafe extern "system" fn(*const u8) -> usize;
type GetModuleHandleWFn = unsafe extern "system" fn(*const u16) -> usize;
type GetModuleHandleExAFn = unsafe extern "system" fn(u32, *const u8, *mut usize) -> i32;
type GetModuleHandleExWFn = unsafe extern "system" fn(u32, *const u16, *mut usize) -> i32;
type LoadLibraryAFn = unsafe extern "system" fn(*const u8) -> usize;
type LoadLibraryWFn = unsafe extern "system" fn(*const u16) -> usize;
type LoadLibraryExAFn = unsafe extern "system" fn(*const u8, usize, u32) -> usize;
type LoadLibraryExWFn = unsafe extern "system" fn(*const u16, usize, u32) -> usize;
type GetProcAddressFn = unsafe extern "system" fn(usize, *const u8) -> usize;

static DETOUR_GMHA: DetourSlot<GetModuleHandleAFn> = DetourSlot::new();
static DETOUR_GMHW: DetourSlot<GetModuleHandleWFn> = DetourSlot::new();
static DETOUR_GMHEXA: DetourSlot<GetModuleHandleExAFn> = DetourSlot::new();
static DETOUR_GMHEXW: DetourSlot<GetModuleHandleExWFn> = DetourSlot::new();
static DETOUR_LLA: DetourSlot<LoadLibraryAFn> = DetourSlot::new();
static DETOUR_LLW: DetourSlot<LoadLibraryWFn> = DetourSlot::new();
static DETOUR_LLEXA: DetourSlot<LoadLibraryExAFn> = DetourSlot::new();
static DETOUR_LLEXW: DetourSlot<LoadLibraryExWFn> = DetourSlot::new();
static DETOUR_GPA: DetourSlot<GetProcAddressFn> = DetourSlot::new();

pub(crate) fn lock_sdk<'a, L: crate::sys::Lockable + ?Sized>(
    m: &'a L,
    name: &'static str,
) -> crate::sys::lock_order::OrderedGuard<L::Guard<'a>> {
    crate::sys::lock_order::lock_ordered(m, crate::sys::lock_order::LockLevel::SdkState, name)
}

/// Returns whether the synthetic GFWL (`xlive.dll`) shim is enabled.
pub fn wanted() -> bool {
    net::enabled() && !net::skip("gfwl")
}

/// Returns whether the synthetic `xlive.dll` module is currently active.
pub fn active() -> bool {
    SYNTHETIC_ACTIVE.load(Ordering::Acquire)
}

/// Activates the synthetic `xlive.dll` shim and patches imports in `loaded_mods`.
pub fn init(loaded_mods: &[(usize, String)]) {
    if !wanted() {
        return;
    }
    let has_real_xlive = loaded_mods.iter().any(|(_, p)| {
        p.rsplit(['\\', '/'])
            .next()
            .unwrap_or(p)
            .eq_ignore_ascii_case("xlive.dll")
    });
    if has_real_xlive {
        return;
    }
    let imports_xlive = loaded_mods.iter().any(|(base, _)| {
        // SAFETY: `base` comes from the caller's list of currently loaded PE module base addresses.
        !unsafe { pe::ordinal_imports(*base as *const u8, "xlive.dll") }.is_empty()
    });
    if !imports_xlive {
        return;
    }

    // SAFETY: `VirtualAlloc` with a null base reserves and commits one fresh RW page owned by this process.
    let page = unsafe {
        VirtualAlloc(
            std::ptr::null(),
            4096,
            MEM_COMMIT | MEM_RESERVE,
            PAGE_READWRITE,
        )
    };
    if page.is_null() {
        log!("gfwl: failed to allocate synthetic module page");
        return;
    }
    // SAFETY: `page` is a non-null, writable 4096-byte page just returned by `VirtualAlloc`.
    unsafe { page.cast::<u16>().write(0x5A4D) };
    SYNTHETIC_HANDLE.store(page as usize, Ordering::Release);
    SYNTHETIC_ACTIVE.store(true, Ordering::Release);
    if crate::saves::adopt_on() && !crate::saves::own_saves() {
        crate::saves::arm_now();
    }
    crate::child::sdk_loaded("xlive.dll");
    log!(
        "gfwl: synthetic xlive.dll active (handle={:#x})",
        page as usize
    );

    for (base, full) in loaded_mods {
        let bound = patch_module_imports(*base);
        if bound > 0 {
            log!("gfwl: bound {bound} xlive.dll IAT slots in {full}");
        }
    }
    install_loader_hooks();
}

/// Patches `xlive.dll` IAT imports in a newly loaded module when the shim is active.
pub fn on_module_loaded(base: usize, full: &str) {
    if !SYNTHETIC_ACTIVE.load(Ordering::Acquire) {
        return;
    }
    let bound = patch_module_imports(base);
    if bound > 0 {
        log!("gfwl: bound {bound} xlive.dll IAT slots in {full}");
    }
}

fn patch_module_imports(base: usize) -> usize {
    // SAFETY: `base` is a loaded PE module base reported by the loader.
    let imps = unsafe { pe::ordinal_imports(base as *const u8, "xlive.dll") };
    let mut bound = 0usize;
    for imp in imps {
        if imp.ordinal != 0 {
            if let Some(addr) = ordinals::resolve_ordinal(imp.ordinal) {
                // SAFETY: `imp.slot` is a valid IAT entry inside the loaded module's import table.
                if unsafe { pe::write_slot(imp.slot, addr) } {
                    bound += 1;
                }
            } else {
                ordinals::log_missing_ordinal(imp.ordinal);
            }
        }
    }
    bound
}

fn is_xlive_ansi(ptr: *const u8) -> bool {
    let _err = LastErrorGuard::new();
    // SAFETY: `bounded_cstr` checks null and reads at most 4096 bytes until NUL.
    let Some(cstr) = (unsafe { crate::sys::ffi::bounded_cstr(ptr.cast(), 4096) }) else {
        return false;
    };
    let Ok(s) = cstr.to_str() else {
        return false;
    };
    let file = s.rsplit(['\\', '/']).next().unwrap_or(s);
    file.eq_ignore_ascii_case("xlive.dll") || file.eq_ignore_ascii_case("xlive")
}

fn is_xlive_wide(ptr: *const u16) -> bool {
    let _err = LastErrorGuard::new();
    // SAFETY: `read_unaligned_utf16` checks null and reads at most 4096 code units until NUL.
    let Some(s) = (unsafe { crate::sys::ffi::read_unaligned_utf16(ptr, 4096) }) else {
        return false;
    };
    let file = s.rsplit(['\\', '/']).next().unwrap_or(&s);
    file.eq_ignore_ascii_case("xlive.dll") || file.eq_ignore_ascii_case("xlive")
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_gmha(name: *const u8) -> usize {
        if is_xlive_ansi(name) {
            return SYNTHETIC_HANDLE.load(Ordering::Acquire);
        }
        // SAFETY: Forwards the caller's unchanged arguments to the hooked `GetModuleHandleA`.
        DETOUR_GMHA.call_or(0, |orig| unsafe { orig.call(name) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_gmhw(name: *const u16) -> usize {
        if is_xlive_wide(name) {
            return SYNTHETIC_HANDLE.load(Ordering::Acquire);
        }
        // SAFETY: Forwards the caller's unchanged arguments to the hooked `GetModuleHandleW`.
        DETOUR_GMHW.call_or(0, |orig| unsafe { orig.call(name) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_gmhexa(flags: u32, name: *const u8, out: *mut usize) -> i32 {
        if flags & 0x4 == 0 && is_xlive_ansi(name) {
            if !out.is_null() {
                // SAFETY: Caller passed a non-null `phModule` out-pointer per the `GetModuleHandleExA` contract.
                unsafe { out.write_unaligned(SYNTHETIC_HANDLE.load(Ordering::Acquire)) };
            }
            return 1;
        }
        // SAFETY: Forwards the caller's unchanged arguments to the hooked `GetModuleHandleExA`.
        DETOUR_GMHEXA.call_or(0, |orig| unsafe { orig.call(flags, name, out) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_gmhexw(flags: u32, name: *const u16, out: *mut usize) -> i32 {
        if flags & 0x4 == 0 && is_xlive_wide(name) {
            if !out.is_null() {
                // SAFETY: Caller passed a non-null `phModule` out-pointer per the `GetModuleHandleExW` contract.
                unsafe { out.write_unaligned(SYNTHETIC_HANDLE.load(Ordering::Acquire)) };
            }
            return 1;
        }
        // SAFETY: Forwards the caller's unchanged arguments to the hooked `GetModuleHandleExW`.
        DETOUR_GMHEXW.call_or(0, |orig| unsafe { orig.call(flags, name, out) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_lla(name: *const u8) -> usize {
        if is_xlive_ansi(name) {
            return SYNTHETIC_HANDLE.load(Ordering::Acquire);
        }
        // SAFETY: Forwards the caller's unchanged arguments to the hooked `LoadLibraryA`.
        DETOUR_LLA.call_or(0, |orig| unsafe { orig.call(name) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_llw(name: *const u16) -> usize {
        if is_xlive_wide(name) {
            return SYNTHETIC_HANDLE.load(Ordering::Acquire);
        }
        // SAFETY: Forwards the caller's unchanged arguments to the hooked `LoadLibraryW`.
        DETOUR_LLW.call_or(0, |orig| unsafe { orig.call(name) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_llexa(name: *const u8, file: usize, flags: u32) -> usize {
        if is_xlive_ansi(name) {
            return SYNTHETIC_HANDLE.load(Ordering::Acquire);
        }
        // SAFETY: Forwards the caller's unchanged arguments to the hooked `LoadLibraryExA`.
        DETOUR_LLEXA.call_or(0, |orig| unsafe { orig.call(name, file, flags) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_llexw(name: *const u16, file: usize, flags: u32) -> usize {
        if is_xlive_wide(name) {
            return SYNTHETIC_HANDLE.load(Ordering::Acquire);
        }
        // SAFETY: Forwards the caller's unchanged arguments to the hooked `LoadLibraryExW`.
        DETOUR_LLEXW.call_or(0, |orig| unsafe { orig.call(name, file, flags) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_gpa(module: usize, name: *const u8) -> usize {
        let synth = SYNTHETIC_HANDLE.load(Ordering::Acquire);
        if synth != 0 && module == synth {
            let err = LastErrorGuard::new();
            let addr = name as usize;
            if addr == 0 {
                err.disarm();
                // SAFETY: `SetLastError` is thread-local and always safe to call.
                unsafe { SetLastError(ERROR_PROC_NOT_FOUND) };
                return 0;
            }
            if addr <= 0xFFFF {
                let ord = addr as u16;
                if let Some(f) = ordinals::resolve_ordinal(ord) {
                    return f;
                }
                ordinals::log_missing_ordinal(ord);
                err.disarm();
                // SAFETY: `SetLastError` is thread-local and always safe to call.
                unsafe { SetLastError(ERROR_PROC_NOT_FOUND) };
                return 0;
            }
            // SAFETY: `bounded_cstr` checks null and reads at most 4096 bytes until NUL.
            if let Some(cstr) = unsafe { crate::sys::ffi::bounded_cstr(name.cast(), 4096) }
                && let Ok(s) = cstr.to_str()
            {
                if let Some(f) = ordinals::resolve_name(s) {
                    return f;
                }
                ordinals::log_missing_name(s);
            }
            err.disarm();
            // SAFETY: `SetLastError` is thread-local and always safe to call.
            unsafe { SetLastError(ERROR_PROC_NOT_FOUND) };
            return 0;
        }
        // SAFETY: Forwards the caller's unchanged arguments to the hooked `GetProcAddress`.
        DETOUR_GPA.call_or(0, |orig| unsafe { orig.call(module, name) })
    }
}

fn install_loader_hooks() {
    // SAFETY: `wide("kernelbase.dll")` / `wide("kernel32.dll")` produce NUL-terminated UTF-16 slices.
    let kb = unsafe { GetModuleHandleW(wide("kernelbase.dll").as_ptr()) };
    // SAFETY: Same as above for `kernel32.dll`.
    let k32 = unsafe { GetModuleHandleW(wide("kernel32.dll").as_ptr()) };
    let find = |sym: &CStr| -> Option<*const ()> {
        for dll in [kb, k32] {
            if !dll.is_null()
                // SAFETY: `dll` is a valid loaded module handle and `sym` is a NUL-terminated ASCII name.
                && let Some(p) = unsafe { GetProcAddress(dll, sym.as_ptr().cast()) }
            {
                return Some(p as *const ());
            }
        }
        None
    };
    if let Some(p) = find(c"GetModuleHandleA") {
        // SAFETY: `p` is the Win32 `GetModuleHandleA` export matching `GetModuleHandleAFn`.
        let t: GetModuleHandleAFn = unsafe { std::mem::transmute(p) };
        DETOUR_GMHA.arm(t, detour_gmha, "gfwl", "GetModuleHandleA");
    }
    if let Some(p) = find(c"GetModuleHandleW") {
        // SAFETY: `p` is the Win32 `GetModuleHandleW` export matching `GetModuleHandleWFn`.
        let t: GetModuleHandleWFn = unsafe { std::mem::transmute(p) };
        DETOUR_GMHW.arm(t, detour_gmhw, "gfwl", "GetModuleHandleW");
    }
    if let Some(p) = find(c"GetModuleHandleExA") {
        // SAFETY: `p` is the Win32 `GetModuleHandleExA` export matching `GetModuleHandleExAFn`.
        let t: GetModuleHandleExAFn = unsafe { std::mem::transmute(p) };
        DETOUR_GMHEXA.arm(t, detour_gmhexa, "gfwl", "GetModuleHandleExA");
    }
    if let Some(p) = find(c"GetModuleHandleExW") {
        // SAFETY: `p` is the Win32 `GetModuleHandleExW` export matching `GetModuleHandleExWFn`.
        let t: GetModuleHandleExWFn = unsafe { std::mem::transmute(p) };
        DETOUR_GMHEXW.arm(t, detour_gmhexw, "gfwl", "GetModuleHandleExW");
    }
    if let Some(p) = find(c"LoadLibraryA") {
        // SAFETY: `p` is the Win32 `LoadLibraryA` export matching `LoadLibraryAFn`.
        let t: LoadLibraryAFn = unsafe { std::mem::transmute(p) };
        DETOUR_LLA.arm(t, detour_lla, "gfwl", "LoadLibraryA");
    }
    if let Some(p) = find(c"LoadLibraryW") {
        // SAFETY: `p` is the Win32 `LoadLibraryW` export matching `LoadLibraryWFn`.
        let t: LoadLibraryWFn = unsafe { std::mem::transmute(p) };
        DETOUR_LLW.arm(t, detour_llw, "gfwl", "LoadLibraryW");
    }
    if let Some(p) = find(c"LoadLibraryExA") {
        // SAFETY: `p` is the Win32 `LoadLibraryExA` export matching `LoadLibraryExAFn`.
        let t: LoadLibraryExAFn = unsafe { std::mem::transmute(p) };
        DETOUR_LLEXA.arm(t, detour_llexa, "gfwl", "LoadLibraryExA");
    }
    if let Some(p) = find(c"LoadLibraryExW") {
        // SAFETY: `p` is the Win32 `LoadLibraryExW` export matching `LoadLibraryExWFn`.
        let t: LoadLibraryExWFn = unsafe { std::mem::transmute(p) };
        DETOUR_LLEXW.arm(t, detour_llexw, "gfwl", "LoadLibraryExW");
    }
    if let Some(p) = find(c"GetProcAddress") {
        // SAFETY: `p` is the Win32 `GetProcAddress` export matching `GetProcAddressFn`.
        let t: GetProcAddressFn = unsafe { std::mem::transmute(p) };
        DETOUR_GPA.arm(t, detour_gpa, "gfwl", "GetProcAddress");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[test]
    fn overlapped_layout_and_completion() {
        // 32-bit XOVERLAPPED is 7 u32s (28 bytes) with hEvent at [3] and dwExtendedError at [6].
        let mut ov = [0xDEAD_BEEFu32; 8];
        ov[3] = 0; // null hEvent
        ov[4] = 0; // null pCompletionRoutine
        // SAFETY: `ov` holds a valid 28-byte writable `XOVERLAPPED` buffer with null event and APC routine.
        let rc =
            unsafe { state::complete_overlapped(ov.as_mut_ptr().cast(), state::ERROR_SUCCESS, 42) };
        assert_eq!(rc, state::ERROR_IO_PENDING);
        assert_eq!(ov[0], state::ERROR_SUCCESS);
        assert_eq!(ov[1], 42);
        assert_eq!(ov[3], 0);
        assert_eq!(ov[6], state::ERROR_SUCCESS);
        // Guard word past the 28-byte struct must never be touched.
        assert_eq!(ov[7], 0xDEAD_BEEF);
        let mut count = 0u32;
        assert_eq!(
            // SAFETY: `ov` and `count` are valid writable stack locals matching `XOVERLAPPED` / `u32`.
            unsafe { state::overlapped_result(ov.as_mut_ptr().cast(), &mut count) },
            state::ERROR_SUCCESS
        );
        assert_eq!(count, 42);
        assert_eq!(
            // SAFETY: `ov` is a valid readable 28-byte `XOVERLAPPED` buffer.
            unsafe { state::overlapped_extended_error(ov.as_mut_ptr().cast()) },
            state::ERROR_SUCCESS
        );
    }

    #[test]
    fn xnet_xnaddr_round_trips() {
        let mut xnaddr = [0u8; 36];
        state::fill_xnaddr(
            xnaddr.as_mut_ptr(),
            Ipv4Addr::new(10, 245, 1, 2),
            0x0009_0000_0000_1234,
        );
        let xnkid_in = [1u8, 2, 3, 4, 5, 6, 7, 8];
        let mut ina = 0u32;
        assert_eq!(
            // SAFETY: All pointers reference live, properly sized stack arrays/locals.
            unsafe { state::register_xnaddr(xnaddr.as_ptr(), xnkid_in.as_ptr(), &mut ina) },
            0
        );
        assert_eq!(ina, u32::from_ne_bytes([10, 245, 1, 2]));
        let mut back = [0u8; 36];
        let mut xnkid_out = [0u8; 8];
        assert_eq!(
            // SAFETY: `back` (36 bytes) and `xnkid_out` (8 bytes) are valid writable stack buffers.
            unsafe { state::lookup_xnaddr(ina, back.as_mut_ptr(), xnkid_out.as_mut_ptr()) },
            0
        );
        assert_eq!(back, xnaddr);
        assert_eq!(xnkid_out, xnkid_in);
        assert_eq!(state::unregister_inaddr(ina), 0);
        assert_eq!(
            // SAFETY: `back` (36 bytes) and `xnkid_out` (8 bytes) are valid writable stack buffers.
            unsafe { state::lookup_xnaddr(ina, back.as_mut_ptr(), xnkid_out.as_mut_ptr()) },
            state::WSAEINVAL
        );

        // Falls back to inaOnline when ina is zero.
        let mut online_only = [0u8; 36];
        online_only[4..8].copy_from_slice(&[10, 245, 9, 9]);
        let mut ina2 = 0u32;
        assert_eq!(
            // SAFETY: `online_only` is 36 bytes, `pxnkid` is null (allowed), and `ina2` is a valid `u32`.
            unsafe { state::register_xnaddr(online_only.as_ptr(), std::ptr::null(), &mut ina2) },
            0
        );
        assert_eq!(ina2, u32::from_ne_bytes([10, 245, 9, 9]));
        assert_eq!(state::unregister_inaddr(ina2), 0);
    }

    #[test]
    fn session_search_probe_returns_buffer_size() {
        let mut cb = 0u32;
        // SAFETY: Null `results` performs a size-only probe writing into live local `cb`.
        let rc = unsafe {
            state::session_search(4, &mut cb, std::ptr::null_mut(), std::ptr::null_mut())
        };
        assert_eq!(rc, state::ERROR_INSUFFICIENT_BUFFER);
        assert_eq!(cb, 8 + 4 * 92);
    }

    #[test]
    fn protect_data_handles_probe_and_in_place_copy() {
        let mut data = *b"save-payload-123";
        let mut out_len = 0u32;
        // SAFETY: Null `out_buf` performs a size-only probe into live local `out_len`.
        let hr = unsafe {
            ordinals::xlive_protect_data(
                data.as_ptr(),
                data.len() as u32,
                std::ptr::null_mut(),
                &mut out_len,
                std::ptr::null_mut(),
            )
        };
        assert_eq!(hr, state::HRESULT_INSUFFICIENT_BUFFER as i32);
        assert_eq!(out_len, data.len() as u32);
        // SAFETY: In-place copy uses `ptr::copy` with valid `data` length and live `out_len`.
        let hr2 = unsafe {
            ordinals::xlive_protect_data(
                data.as_ptr(),
                data.len() as u32,
                data.as_mut_ptr(),
                &mut out_len,
                std::ptr::null_mut(),
            )
        };
        assert_eq!(hr2, 0);
        assert_eq!(&data, b"save-payload-123");
    }

    #[test]
    fn pbuffer_round_trips_and_rejects_overflow() {
        let mut ptr: *mut u8 = std::ptr::null_mut();
        // SAFETY: `ptr` is a valid out-pointer for the newly allocated protected buffer.
        assert_eq!(unsafe { state::pbuffer_alloc(16, &mut ptr) }, 0);
        assert!(!ptr.is_null());
        let mut out = [0u8; 4];
        assert_eq!(
            // SAFETY: `ptr` was allocated by `pbuffer_alloc` and `out` has 4 writable bytes.
            unsafe { state::pbuffer_get_bytes(ptr, 0, out.as_mut_ptr(), 4) },
            0
        );
        assert_eq!(
            // SAFETY: Overflowing offset is rejected by checked arithmetic before copying.
            unsafe { state::pbuffer_get_bytes(ptr, u32::MAX, out.as_mut_ptr(), 4) },
            state::E_INVALIDARG
        );
        assert_eq!(state::pbuffer_free(ptr), 0);
    }

    #[test]
    fn resolve_ordinal_and_name_cover_core_surface() {
        for ord in [
            1, 2, 3, 5, 7, 12, 18, 20, 22, 24, 37, 40, 51, 54, 57, 60, 62, 70, 72, 73, 75, 83, 84,
            651, 1082, 1083, 5000, 5018, 5021, 5032, 5215, 5251, 5261, 5262, 5263, 5267, 5270,
            5288, 5289, 5295, 5296, 5297, 5300, 5310, 5312, 5315, 5316, 5320, 5321, 5326, 5327,
            5340, 5360, 5376,
        ] {
            assert!(
                ordinals::resolve_ordinal(ord).is_some(),
                "missing ordinal #{ord}"
            );
        }
        assert_eq!(
            ordinals::resolve_name("XLiveInitialize"),
            ordinals::resolve_ordinal(5000)
        );
        assert_eq!(
            ordinals::resolve_name("XNetQosLookup"),
            ordinals::resolve_ordinal(70)
        );
        assert_eq!(
            ordinals::resolve_name("XInviteSend"),
            ordinals::resolve_ordinal(5316)
        );
        assert_eq!(ordinals::resolve_name("NotAGfwlExport"), None);
    }

    #[test]
    fn qos_lookup_and_user_contexts_and_pbuffer_rw() {
        let mut qos: *mut core::ffi::c_void = std::ptr::null_mut();
        assert_eq!(
            // SAFETY: `event` is null and `qos` is a valid writable out-pointer.
            unsafe { state::qos_lookup(2, std::ptr::null_mut(), &mut qos) },
            0
        );
        assert!(!qos.is_null());
        let words = qos.cast::<u32>();
        // SAFETY: `qos_lookup` allocated at least `8 + 2 * 24` bytes so both header words are readable.
        assert_eq!(unsafe { words.read_unaligned() }, 2);
        // SAFETY: Offset 1 word (`cxnqosPending`) lies within the allocated header.
        assert_eq!(unsafe { words.add(1).read_unaligned() }, 0);
        assert_eq!(state::qos_release(qos), 0);

        state::set_user_context(42, 99);
        assert_eq!(state::get_user_context(42), Some(99));
        state::set_user_property(7, b"hello");
        assert_eq!(state::get_user_property(7).as_deref(), Some(&b"hello"[..]));

        let mut pb: *mut u8 = std::ptr::null_mut();
        // SAFETY: `pb` is a valid out-pointer for the newly allocated protected buffer.
        assert_eq!(unsafe { state::pbuffer_alloc(8, &mut pb) }, 0);
        assert_eq!(
            // SAFETY: `pb` holds an 8-byte buffer; offset 0 fits a 4-byte `u32`.
            unsafe { ordinals::xlive_pbuffer_set_dword(pb, 0, 0x1122_3344) },
            0
        );
        let mut val = 0u32;
        assert_eq!(
            // SAFETY: `pb` holds an 8-byte buffer and `val` is a valid writable `u32`.
            unsafe { ordinals::xlive_pbuffer_get_dword(pb, 0, &mut val) },
            0
        );
        assert_eq!(val, 0x1122_3344);
        assert_eq!(state::pbuffer_free(pb), 0);
    }

    #[test]
    fn presence_enum_and_arcade_license_stays_denied() {
        let xuids = [0x0009_0000_0000_00AAu64, 0x0009_0000_0000_00BBu64];
        let mut cb = 0u32;
        let mut h = 0usize;
        assert_eq!(
            state::create_presence_enum(&xuids, &mut cb, &mut h),
            state::ERROR_SUCCESS
        );
        assert_eq!(cb, (2 * 160) as u32);
        let mut buf = vec![0u8; cb as usize];
        let mut got = 0u32;
        assert_eq!(
            // SAFETY: `buf` has `cb` writable bytes and `got` is a valid writable `u32`.
            unsafe { state::enumerate(h, buf.as_mut_ptr(), cb, &mut got, std::ptr::null_mut()) },
            state::ERROR_SUCCESS
        );
        assert_eq!(got, 2);
        assert_eq!(u64::from_le_bytes(buf[0..8].try_into().unwrap()), xuids[0]);
        assert_eq!(
            u64::from_le_bytes(buf[160..168].try_into().unwrap()),
            xuids[1]
        );
        assert_eq!(state::close_handle(h), 1);

        // Licence checks must never grant ownership locally.
        assert_ne!(
            // SAFETY: `xlive_verify_arcade_license` does not dereference its pointer parameter.
            unsafe { ordinals::xlive_verify_arcade_license(std::ptr::null_mut(), 0) },
            0
        );
    }

    #[test]
    fn client_session_create_preserves_host_info_and_host_initializes_key() {
        // Non-host XSessionCreate must preserve the host's XSESSION_INFO (sessionID + XNADDR + key).
        let mut client_info = [0u8; 60];
        let host_sid = 0x1122_3344_5566_7788u64;
        client_info[0..8].copy_from_slice(&host_sid.to_le_bytes());
        state::fill_xnaddr(
            client_info[8..].as_mut_ptr(),
            Ipv4Addr::new(10, 245, 4, 5),
            0x0009_0000_0000_0042,
        );
        client_info[44..60].copy_from_slice(&[0xAB; 16]);
        let expected = client_info;
        let mut nonce = 0u64;
        let mut h = 0usize;
        assert_eq!(
            // SAFETY: `nonce`, `client_info` (60-byte `XSESSION_INFO`), and `h` are valid stack locals.
            unsafe {
                state::session_create(
                    0,
                    4,
                    0,
                    &mut nonce,
                    client_info.as_mut_ptr().cast(),
                    std::ptr::null_mut(),
                    &mut h,
                )
            },
            state::ERROR_SUCCESS
        );
        assert_eq!(client_info, expected);
        assert_eq!(nonce, host_sid);
        assert_eq!(state::close_handle(h), 1);

        // Host XSessionCreate populates sessionID, XNADDR, and keyExchangeKey.
        let mut host_info = [0u8; 60];
        let mut host_h = 0usize;
        assert_eq!(
            // SAFETY: `nonce`, `host_info` (60-byte `XSESSION_INFO`), and `host_h` are valid stack locals.
            unsafe {
                state::session_create(
                    0x01,
                    4,
                    0,
                    &mut nonce,
                    host_info.as_mut_ptr().cast(),
                    std::ptr::null_mut(),
                    &mut host_h,
                )
            },
            state::ERROR_SUCCESS
        );
        assert_ne!(&host_info[0..8], &[0u8; 8]);
        assert_eq!(
            host_info[0] & state::XNET_XNKID_MASK,
            state::XNET_XNKID_ONLINE_PEER
        );
        assert_ne!(&host_info[8..12], &[0u8; 4]);
        assert_ne!(&host_info[44..60], &[0u8; 16]);
        assert_eq!(
            // SAFETY: Null `overlapped` executes synchronously without dereferencing a pointer.
            unsafe { state::session_delete(host_h, std::ptr::null_mut()) },
            state::ERROR_SUCCESS
        );
        assert_eq!(state::close_handle(host_h), 1);
    }

    #[test]
    fn notifications_respect_listener_areas_and_enum_checks_buffer_size() {
        let _guard = state::NOTIFY_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let sys_h = state::create_listener(0x01); // XNOTIFY_SYSTEM
        let live_h = state::create_listener(0x02); // XNOTIFY_LIVE
        // Drain any initial startup notifications from both areas.
        while state::pop_notification(sys_h, 0).is_some() {}
        while state::pop_notification(live_h, 0).is_some() {}

        state::push_notification(state::XNOTIFY_LIVE_INVITE_ACCEPTED, 77);
        // System listener must not steal a LIVE notification.
        assert_eq!(state::pop_notification(sys_h, 0), None);
        assert_eq!(
            state::pop_notification(live_h, 0),
            Some((state::XNOTIFY_LIVE_INVITE_ACCEPTED, 77))
        );
        assert_eq!(state::close_handle(sys_h), 1);
        assert_eq!(state::close_handle(live_h), 1);

        // Too-small buffer on non-empty Presence enumerator must return ERROR_INSUFFICIENT_BUFFER.
        let xuids = [0x0009_0000_0000_00CCu64];
        let mut cb = 0u32;
        let mut eh = 0usize;
        assert_eq!(
            state::create_presence_enum(&xuids, &mut cb, &mut eh),
            state::ERROR_SUCCESS
        );
        let mut small = [0u8; 16];
        let mut got = 99u32;
        assert_eq!(
            // SAFETY: `small` has 16 writable bytes and `got` is a valid writable `u32`.
            unsafe {
                state::enumerate(
                    eh,
                    small.as_mut_ptr(),
                    small.len() as u32,
                    &mut got,
                    std::ptr::null_mut(),
                )
            },
            state::ERROR_INSUFFICIENT_BUFFER
        );
        assert_eq!(got, 0);
        assert_eq!(state::close_handle(eh), 1);

        // Oversized pbuffer allocation is rejected without OOM.
        let mut pb: *mut u8 = std::ptr::null_mut();
        assert_eq!(
            // SAFETY: `pb` is a valid out-pointer; oversized requests fail before allocation.
            unsafe { state::pbuffer_alloc(128 * 1024 * 1024, &mut pb) },
            state::E_INVALIDARG
        );
        assert!(pb.is_null());
    }
}
