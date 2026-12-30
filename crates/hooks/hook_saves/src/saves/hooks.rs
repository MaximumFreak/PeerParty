//! kernelbase's file entry points (kernel32's forward there; one kernel32 has of its own
//! is hooked there): how .NET, Unity and native games open, probe, list, copy, move and
//! delete their saves. Each looks at the path for an id-keyed save to copy in first
//! (`touch`), and in a later player's copy sends it to the player's own folder
//! (vfs.rs `route`). Handle-based renames (`SetFileInformationByHandle`) get their
//! target sent the same way, so a save written to a temporary file and renamed onto the
//! real name stays the player's. In a split-screen copy, CreateFile also sends a game's
//! screen settings file (Unreal's, an engine's options.txt) to PeerParty's copy of
//! it (screen_ini.rs).
//!
//! They're only armed when needed (saves/mod.rs).

mod extra;
mod path;
#[cfg(test)]
mod tests;

use std::sync::atomic::{AtomicBool, Ordering};

use crate::sys::detour::DetourSlot;
use crate::sys::pe::Export;
use crate::sys::win::LastErrorGuard;

use super::vfs::Intent;

#[cfg(test)]
use extra::{rename_target, rename_target_with};
pub(crate) use path::encode_ansi;
pub use path::open_intent;
#[cfg(test)]
use path::{
    COPY_ALLOWED, DELAY_UNTIL_REBOOT, FILE_SHARE_READ, TEST_MULTI_INSTANCE, effective_share,
    might_be_screen_ini_w, move_flags,
};
use path::{
    COPY_ALLOWED as MOVE_COPY_ALLOWED, ERROR_NO_UNICODE_TRANSLATION, Own, PathChar, arm, done,
    fail, gone_path, harvest_path, missing_trampoline_handle, move_flags as effective_move_flags,
    moved, not_there, one_path_impl, own, read_share_mode, two_path_impl,
};

/// Arms the file hooks now, from kernelbase as it's loaded (also for a split-screen
/// copy without saves of its own to keep apart: its CreateFile keeps other players'
/// controllers from it, input/device.rs).
pub fn arm_now() {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    if armed() {
        return;
    }
    let name: Vec<u16> = "kernelbase.dll".encode_utf16().chain(Some(0)).collect();
    // SAFETY: `name` is a live NUL-terminated UTF-16 module name.
    let base = unsafe { GetModuleHandleW(name.as_ptr()) };
    if base.is_null() {
        crate::log!("saves: kernelbase not found; saves aren't copied");
        return;
    }
    // SAFETY: `base` is the non-null loaded module base of `kernelbase.dll`.
    match unsafe { crate::sys::pe::exports(base.cast()) } {
        Ok(t) => {
            let n = crate::sys::detour::batch(|| attach_kernelbase(&t.code));
            crate::log!("saves file hooks {n}");
        }
        Err(e) => crate::log!("saves: kernelbase's exports unreadable ({e}); saves aren't copied"),
    }
}

type CreateFileW = unsafe extern "system" fn(*const u16, u32, u32, usize, u32, u32, isize) -> isize;
type CreateFileA = unsafe extern "system" fn(*const u8, u32, u32, usize, u32, u32, isize) -> isize;
type CreateFile2 = unsafe extern "system" fn(*const u16, u32, u32, u32, usize) -> isize;
type GetFileAttributesW = unsafe extern "system" fn(*const u16) -> u32;
type GetFileAttributesA = unsafe extern "system" fn(*const u8) -> u32;
type GetFileAttributesExW = unsafe extern "system" fn(*const u16, i32, usize) -> i32;
type GetFileAttributesExA = unsafe extern "system" fn(*const u8, i32, usize) -> i32;
type FindFirstFileExW = unsafe extern "system" fn(*const u16, i32, usize, i32, usize, u32) -> isize;
type FindFirstFileExA = unsafe extern "system" fn(*const u8, i32, usize, i32, usize, u32) -> isize;
type FindFirstFileW = unsafe extern "system" fn(*const u16, usize) -> isize;
type FindFirstFileA = unsafe extern "system" fn(*const u8, usize) -> isize;
type CreateDirectoryW = unsafe extern "system" fn(*const u16, usize) -> i32;
type CreateDirectoryA = unsafe extern "system" fn(*const u8, usize) -> i32;
type CreateDirectoryExW = unsafe extern "system" fn(*const u16, *const u16, usize) -> i32;
type CreateDirectoryExA = unsafe extern "system" fn(*const u8, *const u8, usize) -> i32;
type OnePathW = unsafe extern "system" fn(*const u16) -> i32;
type OnePathA = unsafe extern "system" fn(*const u8) -> i32;
type SetAttrsW = unsafe extern "system" fn(*const u16, u32) -> i32;
type SetAttrsA = unsafe extern "system" fn(*const u8, u32) -> i32;
type MoveW = unsafe extern "system" fn(*const u16, *const u16) -> i32;
type MoveA = unsafe extern "system" fn(*const u8, *const u8) -> i32;
type MoveExW = unsafe extern "system" fn(*const u16, *const u16, u32) -> i32;
type MoveExA = unsafe extern "system" fn(*const u8, *const u8, u32) -> i32;
type MoveProgressW = unsafe extern "system" fn(*const u16, *const u16, usize, usize, u32) -> i32;
type MoveProgressA = unsafe extern "system" fn(*const u8, *const u8, usize, usize, u32) -> i32;
type ReplaceW =
    unsafe extern "system" fn(*const u16, *const u16, *const u16, u32, usize, usize) -> i32;
type ReplaceA =
    unsafe extern "system" fn(*const u8, *const u8, *const u8, u32, usize, usize) -> i32;

macro_rules! detours {
    ($($name:ident : $ty:ty;)*) => {
        $(static $name: DetourSlot<$ty> = DetourSlot::new();)*
    };
}

detours! {
    CREATE_FILE: CreateFileW;
    CREATE_FILE_A: CreateFileA;
    CREATE_FILE2: CreateFile2;
    ATTRS: GetFileAttributesW;
    ATTRS_A: GetFileAttributesA;
    ATTRS_EX: GetFileAttributesExW;
    ATTRS_EX_A: GetFileAttributesExA;
    FIND: FindFirstFileExW;
    FIND_A: FindFirstFileExA;
    FIND_PLAIN: FindFirstFileW;
    FIND_PLAIN_A: FindFirstFileA;
    MKDIR: CreateDirectoryW;
    MKDIR_A: CreateDirectoryA;
    MKDIR_EX: CreateDirectoryExW;
    MKDIR_EX_A: CreateDirectoryExA;
    DELETE: OnePathW;
    DELETE_A: OnePathA;
    RMDIR: OnePathW;
    RMDIR_A: OnePathA;
    SET_ATTRS: SetAttrsW;
    SET_ATTRS_A: SetAttrsA;
    MOVE: MoveW;
    MOVE_A: MoveA;
    MOVE_EX: MoveExW;
    MOVE_EX_A: MoveExA;
    MOVE_PROGRESS: MoveProgressW;
    MOVE_PROGRESS_A: MoveProgressA;
    REPLACE: ReplaceW;
    REPLACE_A: ReplaceA;
}

static ARMED: AtomicBool = AtomicBool::new(false);

/// kernel32's exports (its own code, forwarders left out by `pe::exports`).
fn kernel32_exports() -> Vec<Export> {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    let name: Vec<u16> = "kernel32.dll".encode_utf16().chain(Some(0)).collect();
    // SAFETY: `name` is a live NUL-terminated UTF-16 module name.
    let base = unsafe { GetModuleHandleW(name.as_ptr()) };
    if base.is_null() {
        return Vec::new();
    }
    // SAFETY: `base` is the non-null loaded module base of `kernel32.dll`.
    unsafe { crate::sys::pe::exports(base.cast()) }
        .map(|t| t.code)
        .unwrap_or_default()
}

/// Arms the file hooks (once).
pub fn attach_kernelbase(kb: &[Export]) -> usize {
    if ARMED.swap(true, Ordering::SeqCst) {
        return 0;
    }
    let k32 = kernel32_exports();
    let k = &k32[..];
    arm(
        kb,
        k,
        "CreateFileW",
        &CREATE_FILE,
        detour_create_file as CreateFileW,
    ) + arm(
        kb,
        k,
        "CreateFileA",
        &CREATE_FILE_A,
        detour_create_file_a as CreateFileA,
    ) + arm(
        kb,
        k,
        "CreateFile2",
        &CREATE_FILE2,
        detour_create_file2 as CreateFile2,
    ) + arm(
        kb,
        k,
        "GetFileAttributesW",
        &ATTRS,
        detour_attrs as GetFileAttributesW,
    ) + arm(
        kb,
        k,
        "GetFileAttributesA",
        &ATTRS_A,
        detour_attrs_a as GetFileAttributesA,
    ) + arm(
        kb,
        k,
        "GetFileAttributesExW",
        &ATTRS_EX,
        detour_attrs_ex as GetFileAttributesExW,
    ) + arm(
        kb,
        k,
        "GetFileAttributesExA",
        &ATTRS_EX_A,
        detour_attrs_ex_a as GetFileAttributesExA,
    ) + arm(
        kb,
        k,
        "FindFirstFileExW",
        &FIND,
        detour_find as FindFirstFileExW,
    ) + arm(
        kb,
        k,
        "FindFirstFileExA",
        &FIND_A,
        detour_find_a as FindFirstFileExA,
    )
        // kernelbase's FindFirstFileW doesn't go through its FindFirstFileExW.
        + arm(kb, k, "FindFirstFileW", &FIND_PLAIN, detour_find_plain as FindFirstFileW)
        + arm(kb, k, "FindFirstFileA", &FIND_PLAIN_A, detour_find_plain_a as FindFirstFileA)
        + arm(kb, k, "CreateDirectoryW", &MKDIR, detour_mkdir as CreateDirectoryW)
        + arm(kb, k, "CreateDirectoryA", &MKDIR_A, detour_mkdir_a as CreateDirectoryA)
        + arm(kb, k, "CreateDirectoryExW", &MKDIR_EX, detour_mkdir_ex as CreateDirectoryExW)
        + arm(kb, k, "CreateDirectoryExA", &MKDIR_EX_A, detour_mkdir_ex_a as CreateDirectoryExA)
        + arm(kb, k, "DeleteFileW", &DELETE, detour_delete as OnePathW)
        + arm(kb, k, "DeleteFileA", &DELETE_A, detour_delete_a as OnePathA)
        + arm(kb, k, "RemoveDirectoryW", &RMDIR, detour_rmdir as OnePathW)
        + arm(kb, k, "RemoveDirectoryA", &RMDIR_A, detour_rmdir_a as OnePathA)
        + arm(kb, k, "SetFileAttributesW", &SET_ATTRS, detour_set_attrs as SetAttrsW)
        + arm(kb, k, "SetFileAttributesA", &SET_ATTRS_A, detour_set_attrs_a as SetAttrsA)
        + arm(kb, k, "MoveFileW", &MOVE, detour_move as MoveW)
        + arm(kb, k, "MoveFileA", &MOVE_A, detour_move_a as MoveA)
        + arm(kb, k, "MoveFileExW", &MOVE_EX, detour_move_ex as MoveExW)
        + arm(kb, k, "MoveFileExA", &MOVE_EX_A, detour_move_ex_a as MoveExA)
        + arm(kb, k, "MoveFileWithProgressW", &MOVE_PROGRESS, detour_move_progress as MoveProgressW)
        + arm(kb, k, "MoveFileWithProgressA", &MOVE_PROGRESS_A, detour_move_progress_a as MoveProgressA)
        + arm(kb, k, "ReplaceFileW", &REPLACE, detour_replace as ReplaceW)
        + arm(kb, k, "ReplaceFileA", &REPLACE_A, detour_replace_a as ReplaceA)
        + extra::attach_extra(kb, k)
}

/// Whether the hooks are in.
pub fn armed() -> bool {
    ARMED.load(Ordering::SeqCst)
}

fn create_file_impl<C: PathChar>(
    name: *const C,
    intent: Intent,
    call: impl FnOnce(*const C) -> isize,
) -> isize {
    if C::refuse_open(name) {
        return not_there();
    }
    C::touch(name);
    let asked = name;
    own!(
        C::own,
        name,
        intent,
        keep,
        not_there(),
        fail(ERROR_NO_UNICODE_TRANSLATION, -1)
    );
    own!(
        C::ini,
        name,
        intent,
        keep_ini,
        not_there(),
        fail(ERROR_NO_UNICODE_TRANSLATION, -1)
    );
    let h = call(name);
    {
        let _err = LastErrorGuard::new();
        if h != -1 && intent != Intent::Read {
            harvest_path(asked, false);
        }
        C::opened(asked, h);
    }
    h
}

fn find_impl<C: PathChar>(name: *const C, call: impl FnOnce(*const C) -> isize) -> isize {
    C::touch(name);
    let asked = name;
    own!(
        C::own,
        name,
        Intent::Read,
        keep,
        not_there(),
        fail(ERROR_NO_UNICODE_TRANSLATION, -1)
    );
    if matches!(keep, Own::Same) {
        C::check_listing(asked);
    }
    call(name)
}

fn move_impl<C: PathChar>(
    from: *const C,
    to: *const C,
    call: impl FnOnce(*const C, *const C, bool) -> i32,
) -> i32 {
    let asked = from;
    let to_asked = to;
    own!(
        C::own,
        from,
        Intent::MoveFrom,
        keep_f,
        done(),
        fail(ERROR_NO_UNICODE_TRANSLATION, 0)
    );
    own!(
        C::own,
        to,
        Intent::Create,
        keep_t,
        done(),
        fail(ERROR_NO_UNICODE_TRANSLATION, 0)
    );
    let ok = call(from, to, moved(&keep_f, &keep_t));
    if ok != 0 {
        let _err = LastErrorGuard::new();
        gone_path(asked);
        harvest_path(to_asked, true);
    }
    ok
}

fn replace_impl<C: PathChar>(
    replaced: *const C,
    replacement: *const C,
    backup: *const C,
    call: impl FnOnce(*const C, *const C, *const C) -> i32,
) -> i32 {
    let asked = replacement;
    let to_asked = replaced;
    let denied = || fail(windows_sys::Win32::Foundation::ERROR_GEN_FAILURE, 0);
    let unencodable = || fail(ERROR_NO_UNICODE_TRANSLATION, 0);
    own!(
        C::own,
        replaced,
        Intent::WriteExisting,
        keep_r,
        denied(),
        unencodable()
    );
    own!(
        C::own,
        replacement,
        Intent::MoveFrom,
        keep_n,
        denied(),
        unencodable()
    );
    own!(
        C::own,
        backup,
        Intent::Create,
        keep_b,
        denied(),
        unencodable()
    );
    let ok = call(replaced, replacement, backup);
    if ok != 0 {
        let _err = LastErrorGuard::new();
        gone_path(asked);
        harvest_path(to_asked, true);
    }
    ok
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_create_file(name: *const u16, access: u32, share: u32, sa: usize, disposition: u32, flags: u32, template: isize) -> isize = -1; {
        let Some(real) = CREATE_FILE.get() else {
            return missing_trampoline_handle();
        };
        let intent = open_intent(access, disposition, flags);
        let share = read_share_mode(share, intent);
        create_file_impl(name, intent, |n| {
            // SAFETY: Forwards caller arguments (with live routed path `n`) to the real `CreateFileW` trampoline.
            unsafe { real.call(n, access, share, sa, disposition, flags, template) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_create_file_a(name: *const u8, access: u32, share: u32, sa: usize, disposition: u32, flags: u32, template: isize) -> isize = -1; {
        let Some(real) = CREATE_FILE_A.get() else {
            return missing_trampoline_handle();
        };
        let intent = open_intent(access, disposition, flags);
        let share = read_share_mode(share, intent);
        create_file_impl(name, intent, |n| {
            // SAFETY: Forwards caller arguments (with live routed path `n`) to the real `CreateFileA` trampoline.
            unsafe { real.call(n, access, share, sa, disposition, flags, template) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_create_file2(name: *const u16, access: u32, share: u32, disposition: u32, params: usize) -> isize = -1; {
        let Some(real) = CREATE_FILE2.get() else {
            return missing_trampoline_handle();
        };
        // CREATEFILE2_EXTENDED_PARAMETERS: dwSize, dwFileAttributes, dwFileFlags.
        let flags = if params != 0 && crate::sys::win::readable(params, 12) {
            // SAFETY: `readable(params, 12)` verified bytes `params..params + 12` are mapped and readable.
            let dw_size = unsafe { (params as *const u32).read_unaligned() };
            if dw_size >= 12 {
                // SAFETY: `dw_size >= 12` and `readable(params, 12)` verified offset 8..12 is readable.
                unsafe { ((params + 8) as *const u32).read_unaligned() }
            } else {
                0
            }
        } else {
            0
        };
        let intent = open_intent(access, disposition, flags);
        let share = read_share_mode(share, intent);
        create_file_impl(name, intent, |n| {
            // SAFETY: Forwards caller arguments (with live routed path `n`) to the real `CreateFile2` trampoline.
            unsafe { real.call(n, access, share, disposition, params) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_attrs(name: *const u16) -> u32 {
        let Some(real) = ATTRS.get() else {
            return fail(windows_sys::Win32::Foundation::ERROR_PROC_NOT_FOUND, u32::MAX);
        };
        one_path_impl(name, true, Intent::Read, || fail(windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND, u32::MAX), u32::MAX, |n| {
            // SAFETY: Forwards live routed path `n` to the real `GetFileAttributesW` trampoline.
            unsafe { real.call(n) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_attrs_a(name: *const u8) -> u32 {
        let Some(real) = ATTRS_A.get() else {
            return fail(windows_sys::Win32::Foundation::ERROR_PROC_NOT_FOUND, u32::MAX);
        };
        one_path_impl(name, true, Intent::Read, || fail(windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND, u32::MAX), u32::MAX, |n| {
            // SAFETY: Forwards live routed path `n` to the real `GetFileAttributesA` trampoline.
            unsafe { real.call(n) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_attrs_ex(name: *const u16, level: i32, info: usize) -> i32 {
        let Some(real) = ATTRS_EX.get() else {
            return fail(windows_sys::Win32::Foundation::ERROR_PROC_NOT_FOUND, 0);
        };
        one_path_impl(name, true, Intent::Read, || fail(windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND, 0), 0, |n| {
            // SAFETY: Forwards caller arguments (with live routed path `n`) to the real `GetFileAttributesExW` trampoline.
            unsafe { real.call(n, level, info) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_attrs_ex_a(name: *const u8, level: i32, info: usize) -> i32 {
        let Some(real) = ATTRS_EX_A.get() else {
            return fail(windows_sys::Win32::Foundation::ERROR_PROC_NOT_FOUND, 0);
        };
        one_path_impl(name, true, Intent::Read, || fail(windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND, 0), 0, |n| {
            // SAFETY: Forwards caller arguments (with live routed path `n`) to the real `GetFileAttributesExA` trampoline.
            unsafe { real.call(n, level, info) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_find(name: *const u16, level: i32, data: usize, op: i32, filter: usize, flags: u32) -> isize = -1; {
        let Some(real) = FIND.get() else {
            return missing_trampoline_handle();
        };
        find_impl(name, |n| {
            // SAFETY: Forwards caller arguments (with live routed path `n`) to the real `FindFirstFileExW` trampoline.
            unsafe { real.call(n, level, data, op, filter, flags) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_find_a(name: *const u8, level: i32, data: usize, op: i32, filter: usize, flags: u32) -> isize = -1; {
        let Some(real) = FIND_A.get() else {
            return missing_trampoline_handle();
        };
        find_impl(name, |n| {
            // SAFETY: Forwards caller arguments (with live routed path `n`) to the real `FindFirstFileExA` trampoline.
            unsafe { real.call(n, level, data, op, filter, flags) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_find_plain(name: *const u16, data: usize) -> isize = -1; {
        let Some(real) = FIND_PLAIN.get() else {
            return missing_trampoline_handle();
        };
        find_impl(name, |n| {
            // SAFETY: Forwards caller arguments (with live routed path `n`) to the real `FindFirstFileW` trampoline.
            unsafe { real.call(n, data) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_find_plain_a(name: *const u8, data: usize) -> isize = -1; {
        let Some(real) = FIND_PLAIN_A.get() else {
            return missing_trampoline_handle();
        };
        find_impl(name, |n| {
            // SAFETY: Forwards caller arguments (with live routed path `n`) to the real `FindFirstFileA` trampoline.
            unsafe { real.call(n, data) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_mkdir(name: *const u16, sa: usize) -> i32 {
        let Some(real) = MKDIR.get() else {
            return fail(windows_sys::Win32::Foundation::ERROR_PROC_NOT_FOUND, 0);
        };
        one_path_impl(name, true, Intent::Mkdir, || fail(windows_sys::Win32::Foundation::ERROR_GEN_FAILURE, 0), 0, |n| {
            // SAFETY: Forwards caller arguments (with live routed path `n`) to the real `CreateDirectoryW` trampoline.
            unsafe { real.call(n, sa) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_mkdir_a(name: *const u8, sa: usize) -> i32 {
        let Some(real) = MKDIR_A.get() else {
            return fail(windows_sys::Win32::Foundation::ERROR_PROC_NOT_FOUND, 0);
        };
        one_path_impl(name, true, Intent::Mkdir, || fail(windows_sys::Win32::Foundation::ERROR_GEN_FAILURE, 0), 0, |n| {
            // SAFETY: Forwards caller arguments (with live routed path `n`) to the real `CreateDirectoryA` trampoline.
            unsafe { real.call(n, sa) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_mkdir_ex(template: *const u16, name: *const u16, sa: usize) -> i32 {
        let Some(real) = MKDIR_EX.get() else {
            return fail(windows_sys::Win32::Foundation::ERROR_PROC_NOT_FOUND, 0);
        };
        two_path_impl(template, name, Some(name), (Intent::Read, Intent::Mkdir), || fail(windows_sys::Win32::Foundation::ERROR_GEN_FAILURE, 0), 0, |t, n| {
            // SAFETY: Forwards caller arguments (with live routed paths `t`, `n`) to the real `CreateDirectoryExW` trampoline.
            unsafe { real.call(t, n, sa) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_mkdir_ex_a(template: *const u8, name: *const u8, sa: usize) -> i32 {
        let Some(real) = MKDIR_EX_A.get() else {
            return fail(windows_sys::Win32::Foundation::ERROR_PROC_NOT_FOUND, 0);
        };
        two_path_impl(template, name, Some(name), (Intent::Read, Intent::Mkdir), || fail(windows_sys::Win32::Foundation::ERROR_GEN_FAILURE, 0), 0, |t, n| {
            // SAFETY: Forwards caller arguments (with live routed paths `t`, `n`) to the real `CreateDirectoryExA` trampoline.
            unsafe { real.call(t, n, sa) }
        })
    }
}

// Calls that only change files: the player's own path (no `touch`: that copies an
// id-keyed save in before the game reads it).

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_delete(name: *const u16) -> i32 {
        let Some(real) = DELETE.get() else {
            return 0;
        };
        one_path_impl(name, false, Intent::Delete, done, 0, |n| {
            // SAFETY: Forwards live routed path `n` to the real `DeleteFileW` trampoline.
            unsafe { real.call(n) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_delete_a(name: *const u8) -> i32 {
        let Some(real) = DELETE_A.get() else {
            return 0;
        };
        one_path_impl(name, false, Intent::Delete, done, 0, |n| {
            // SAFETY: Forwards live routed path `n` to the real `DeleteFileA` trampoline.
            unsafe { real.call(n) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_rmdir(name: *const u16) -> i32 {
        let Some(real) = RMDIR.get() else {
            return 0;
        };
        one_path_impl(name, false, Intent::RemoveDir, done, 0, |n| {
            // SAFETY: Forwards live routed path `n` to the real `RemoveDirectoryW` trampoline.
            unsafe { real.call(n) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_rmdir_a(name: *const u8) -> i32 {
        let Some(real) = RMDIR_A.get() else {
            return 0;
        };
        one_path_impl(name, false, Intent::RemoveDir, done, 0, |n| {
            // SAFETY: Forwards live routed path `n` to the real `RemoveDirectoryA` trampoline.
            unsafe { real.call(n) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_set_attrs(name: *const u16, attrs: u32) -> i32 {
        let Some(real) = SET_ATTRS.get() else {
            return 0;
        };
        one_path_impl(name, false, Intent::WriteExisting, done, 0, |n| {
            // SAFETY: Forwards caller arguments (with live routed path `n`) to the real `SetFileAttributesW` trampoline.
            unsafe { real.call(n, attrs) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_set_attrs_a(name: *const u8, attrs: u32) -> i32 {
        let Some(real) = SET_ATTRS_A.get() else {
            return 0;
        };
        one_path_impl(name, false, Intent::WriteExisting, done, 0, |n| {
            // SAFETY: Forwards caller arguments (with live routed path `n`) to the real `SetFileAttributesA` trampoline.
            unsafe { real.call(n, attrs) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_move(from: *const u16, to: *const u16) -> i32 {
        let Some(real) = MOVE.get() else {
            return 0;
        };
        move_impl(from, to, |f, t, m| {
            if m {
                // MoveFileW is MoveFileExW with COPY_ALLOWED already.
                // SAFETY: Forwards live routed paths `f`, `t` to the real `MoveFileExW` or `MoveFileW` trampoline.
                unsafe { MOVE_EX.get().map_or_else(|| real.call(f, t), |x| x.call(f, t, MOVE_COPY_ALLOWED)) }
            } else {
                // SAFETY: Forwards live routed paths `f`, `t` to the real `MoveFileW` trampoline.
                unsafe { real.call(f, t) }
            }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_move_a(from: *const u8, to: *const u8) -> i32 {
        let Some(real) = MOVE_A.get() else {
            return 0;
        };
        move_impl(from, to, |f, t, m| {
            if m {
                // SAFETY: Forwards live routed paths `f`, `t` to the real `MoveFileExA` or `MoveFileA` trampoline.
                unsafe { MOVE_EX_A.get().map_or_else(|| real.call(f, t), |x| x.call(f, t, MOVE_COPY_ALLOWED)) }
            } else {
                // SAFETY: Forwards live routed paths `f`, `t` to the real `MoveFileA` trampoline.
                unsafe { real.call(f, t) }
            }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_move_ex(from: *const u16, to: *const u16, flags: u32) -> i32 {
        let Some(real) = MOVE_EX.get() else {
            return 0;
        };
        move_impl(from, to, |f, t, m| {
            // SAFETY: Forwards caller arguments (with live routed paths `f`, `t`) to the real `MoveFileExW` trampoline.
            unsafe { real.call(f, t, effective_move_flags(flags, m)) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_move_ex_a(from: *const u8, to: *const u8, flags: u32) -> i32 {
        let Some(real) = MOVE_EX_A.get() else {
            return 0;
        };
        move_impl(from, to, |f, t, m| {
            // SAFETY: Forwards caller arguments (with live routed paths `f`, `t`) to the real `MoveFileExA` trampoline.
            unsafe { real.call(f, t, effective_move_flags(flags, m)) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_move_progress(from: *const u16, to: *const u16, progress: usize, data: usize, flags: u32) -> i32 {
        let Some(real) = MOVE_PROGRESS.get() else {
            return 0;
        };
        move_impl(from, to, |f, t, m| {
            // SAFETY: Forwards caller arguments (with live routed paths `f`, `t`) to the real `MoveFileWithProgressW` trampoline.
            unsafe { real.call(f, t, progress, data, effective_move_flags(flags, m)) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_move_progress_a(from: *const u8, to: *const u8, progress: usize, data: usize, flags: u32) -> i32 {
        let Some(real) = MOVE_PROGRESS_A.get() else {
            return 0;
        };
        move_impl(from, to, |f, t, m| {
            // SAFETY: Forwards caller arguments (with live routed paths `f`, `t`) to the real `MoveFileWithProgressA` trampoline.
            unsafe { real.call(f, t, progress, data, effective_move_flags(flags, m)) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_replace(replaced: *const u16, replacement: *const u16, backup: *const u16, flags: u32, a: usize, b: usize) -> i32 {
        let Some(real) = REPLACE.get() else {
            return 0;
        };
        replace_impl(replaced, replacement, backup, |r, n, bk| {
            // SAFETY: Forwards caller arguments (with live routed paths `r`, `n`, `bk`) to the real `ReplaceFileW` trampoline.
            unsafe { real.call(r, n, bk, flags, a, b) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_replace_a(replaced: *const u8, replacement: *const u8, backup: *const u8, flags: u32, a: usize, b: usize) -> i32 {
        let Some(real) = REPLACE_A.get() else {
            return 0;
        };
        replace_impl(replaced, replacement, backup, |r, n, bk| {
            // SAFETY: Forwards caller arguments (with live routed paths `r`, `n`, `bk`) to the real `ReplaceFileA` trampoline.
            unsafe { real.call(r, n, bk, flags, a, b) }
        })
    }
}
