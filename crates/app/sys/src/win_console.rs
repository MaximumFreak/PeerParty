//! The first things peerparty.exe does: where DLLs may come from, and the console it
//! was started from.

use std::ptr;

/// Windows looks for a DLL beside the exe before it looks in System32, and peerparty.exe
/// is run from wherever it was downloaded to: a file named like a system DLL, dropped
/// into Downloads by any web page, would be loaded into it, and into the copy of it
/// that "Fix firewall" starts as administrator. Nothing peerparty.exe needs is beside
/// it (it is one file), so the folder is taken out of the search, first thing.
///
/// That covers what is loaded from here on. What Windows loads before `main` is the
/// linker's part (build.rs): the DLLs the exe names that Windows doesn't always take
/// from System32 are loaded on first use instead, which is after this, and so are the
/// DLLs those bring along. tools/dll-search-check.ps1 shows whether it holds.
pub fn only_system_dlls() {
    use windows_sys::Win32::System::LibraryLoader::{
        LOAD_LIBRARY_SEARCH_SYSTEM32, LOAD_LIBRARY_SEARCH_USER_DIRS, SetDefaultDllDirectories,
    };
    // SAFETY: `SetDefaultDllDirectories` only restricts future DLL search paths for the
    // current process using documented bit flags and has no pointer preconditions.
    unsafe {
        SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32 | LOAD_LIBRARY_SEARCH_USER_DIRS)
    };
}

/// Messages go to the console PeerParty was started from, when it has no output of its
/// own (a GUI-subsystem program gets none); redirected output is left alone. Redirected
/// or not, PeerParty joins that console, so a console program it starts shares it
/// instead of opening a window of its own.
pub fn attach_console() {
    use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_SHARE_WRITE, OPEN_EXISTING};
    use windows_sys::Win32::System::Console::{
        ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE,
        SetStdHandle,
    };
    const CONOUT: [u16; 8] = [
        b'C' as u16,
        b'O' as u16,
        b'N' as u16,
        b'O' as u16,
        b'U' as u16,
        b'T' as u16,
        b'$' as u16,
        0,
    ];
    // SAFETY: All Win32 console/file calls receive valid constants or a live NUL-terminated
    // UTF-16 string literal (`CONOUT`), and `out` is only passed to `SetStdHandle`
    // after verifying it is not `INVALID_HANDLE_VALUE`.
    unsafe {
        let has = |which| {
            let h = GetStdHandle(which);
            !h.is_null() && h != INVALID_HANDLE_VALUE
        };
        let redirected = has(STD_ERROR_HANDLE);
        if AttachConsole(ATTACH_PARENT_PROCESS) == 0 || redirected {
            return;
        }
        let out = CreateFileW(
            CONOUT.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_WRITE,
            ptr::null(),
            OPEN_EXISTING,
            0,
            ptr::null_mut(),
        );
        if out != INVALID_HANDLE_VALUE {
            SetStdHandle(STD_ERROR_HANDLE, out);
            if !has(STD_OUTPUT_HANDLE) {
                SetStdHandle(STD_OUTPUT_HANDLE, out);
            }
        }
    }
}
