//! Safe one-shot `xinput1_4.dll` priming for early XInput hooks.

use super::xinput::hook_xinput;
use super::*;

static PRIMED_XINPUT14: AtomicBool = AtomicBool::new(false);

/// Whether `prime_xinput14()` should proactively load and hook `xinput1_4.dll`.
///
/// Skipping when an overlay DLL (`gameoverlayrenderer64.dll` / `gameoverlayrenderer.dll`)
/// is already loaded avoids a load-order race where our `LdrRegisterDllNotification`
/// handler detours `xinput1_4.dll` first and the overlay's dynamic-load hooker fails to
/// capture the original function pointer (leaving it null and crashing on the next call).
pub(super) fn should_prime_xinput14(xinput14_loaded: bool, overlay_loaded: bool) -> bool {
    !xinput14_loaded && !overlay_loaded
}

/// Ensures `xinput1_4.dll` is loaded and hooked before third-party overlay DLLs load.
///
/// Legacy XInput wrapper DLLs (`xinput1_3.dll`, `xinput9_1_0.dll`) normally load
/// `xinput1_4.dll` lazily on their first real call. When our hook answers early (in
/// `Route::Standby`, `Route::Absent`, or `Route::Virtual`) without calling into the
/// wrapper, `xinput1_4.dll` stays unloaded; a third-party overlay DLL that hooks the
/// highest-version loaded XInput DLL then patches `xinput1_3.dll` on top of our detour
/// and can swallow subsequent `XInputGetState` / `XInputGetStateEx` calls. Loading and
/// hooking `xinput1_4.dll` once outside the loader lock keeps the legacy wrapper's
/// detours intact, unless `gameoverlayrenderer64.dll` / `gameoverlayrenderer.dll` is
/// already loaded (in which case priming would trigger an overlay hook failure).
pub(super) fn prime_xinput14() {
    if PRIMED_XINPUT14.load(Ordering::Relaxed) || crate::watch::in_loader() {
        return;
    }
    if PRIMED_XINPUT14.swap(true, Ordering::Relaxed) {
        return;
    }
    use windows_sys::Win32::Foundation::{GetLastError, SetLastError};
    use windows_sys::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
    // SAFETY: `GetLastError` has no preconditions and reads thread-local state.
    let saved_err = unsafe { GetLastError() };
    let xinput14_loaded = module("xinput1_4.dll").is_some();
    let overlay_loaded = module("gameoverlayrenderer64.dll").is_some()
        || module("gameoverlayrenderer.dll").is_some();
    if should_prime_xinput14(xinput14_loaded, overlay_loaded) {
        let wide: Vec<u16> = "xinput1_4.dll".encode_utf16().chain(Some(0)).collect();
        // SAFETY: `wide` is NUL-terminated UTF-16 and lives for the call; caller guarantees we are outside the loader lock.
        let m = unsafe {
            LoadLibraryExW(
                wide.as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if !m.is_null() {
            let n = hook_xinput("xinput1_4.dll");
            log!("input: primed xinput1_4.dll (extra_hooked={n}) while serving early XInput calls");
        }
    } else if !xinput14_loaded && overlay_loaded {
        log!("input: skipping xinput1_4.dll priming because an overlay DLL is already loaded");
    }
    // SAFETY: `SetLastError` restores the thread-local error code saved above.
    unsafe { SetLastError(saved_err) };
}

#[cfg(test)]
mod tests {
    use super::should_prime_xinput14;

    #[test]
    fn should_prime_xinput14_skips_when_loaded_or_overlay_present() {
        assert!(should_prime_xinput14(false, false));
        assert!(!should_prime_xinput14(true, false));
        assert!(!should_prime_xinput14(false, true));
        assert!(!should_prime_xinput14(true, true));
    }
}
