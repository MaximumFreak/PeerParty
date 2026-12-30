//! Copy, hard-link, handle-rename (`SetFileInformationByHandle`), and Windows profile
//! (`.ini`) detours for `saves::hooks`.

use crate::log;
use crate::saves::state::BUSY;
use crate::saves::vfs::{self, Intent, Route};
use crate::sys::detour::DetourSlot;
use crate::sys::pe::Export;
use crate::sys::win::LastErrorGuard;

use super::path::{arm, fail, one_path_impl, two_path_impl};

type CopyW = unsafe extern "system" fn(*const u16, *const u16, i32) -> i32;
type CopyA = unsafe extern "system" fn(*const u8, *const u8, i32) -> i32;
type CopyExW = unsafe extern "system" fn(*const u16, *const u16, usize, usize, usize, u32) -> i32;
type CopyExA = unsafe extern "system" fn(*const u8, *const u8, usize, usize, usize, u32) -> i32;
type Copy2 = unsafe extern "system" fn(*const u16, *const u16, usize) -> i32;
type HardLinkW = unsafe extern "system" fn(*const u16, *const u16, usize) -> i32;
type HardLinkA = unsafe extern "system" fn(*const u8, *const u8, usize) -> i32;
type SetInfo = unsafe extern "system" fn(isize, i32, *mut u8, u32) -> i32;
type ProfileStringW =
    unsafe extern "system" fn(*const u16, *const u16, *const u16, *mut u16, u32, *const u16) -> u32;
type ProfileStringA =
    unsafe extern "system" fn(*const u8, *const u8, *const u8, *mut u8, u32, *const u8) -> u32;
type ProfileIntW = unsafe extern "system" fn(*const u16, *const u16, i32, *const u16) -> u32;
type ProfileIntA = unsafe extern "system" fn(*const u8, *const u8, i32, *const u8) -> u32;
type WriteProfileW =
    unsafe extern "system" fn(*const u16, *const u16, *const u16, *const u16) -> i32;
type WriteProfileA = unsafe extern "system" fn(*const u8, *const u8, *const u8, *const u8) -> i32;
type ProfileSectionW = unsafe extern "system" fn(*const u16, *mut u16, u32, *const u16) -> u32;
type ProfileSectionA = unsafe extern "system" fn(*const u8, *mut u8, u32, *const u8) -> u32;

macro_rules! detours {
    ($($name:ident : $ty:ty;)*) => {
        $(static $name: DetourSlot<$ty> = DetourSlot::new();)*
    };
}

detours! {
    COPY: CopyW;
    COPY_A: CopyA;
    COPY_EX: CopyExW;
    COPY_EX_A: CopyExA;
    COPY2: Copy2;
    HARD_LINK: HardLinkW;
    HARD_LINK_A: HardLinkA;
    SET_INFO: SetInfo;
    PROFILE_STR: ProfileStringW;
    PROFILE_STR_A: ProfileStringA;
    PROFILE_INT: ProfileIntW;
    PROFILE_INT_A: ProfileIntA;
    WRITE_PROFILE: WriteProfileW;
    WRITE_PROFILE_A: WriteProfileA;
    PROFILE_SECTION: ProfileSectionW;
    PROFILE_SECTION_A: ProfileSectionA;
}

pub(super) fn attach_extra(kb: &[Export], k: &[Export]) -> usize {
    arm(kb, k, "CopyFileW", &COPY, detour_copy as CopyW)
        + arm(kb, k, "CopyFileA", &COPY_A, detour_copy_a as CopyA)
        + arm(kb, k, "CopyFileExW", &COPY_EX, detour_copy_ex as CopyExW)
        + arm(
            kb,
            k,
            "CopyFileExA",
            &COPY_EX_A,
            detour_copy_ex_a as CopyExA,
        )
        + arm(kb, k, "CopyFile2", &COPY2, detour_copy2 as Copy2)
        + arm(
            kb,
            k,
            "CreateHardLinkW",
            &HARD_LINK,
            detour_hard_link as HardLinkW,
        )
        + arm(
            kb,
            k,
            "CreateHardLinkA",
            &HARD_LINK_A,
            detour_hard_link_a as HardLinkA,
        )
        + arm(
            kb,
            k,
            "SetFileInformationByHandle",
            &SET_INFO,
            detour_set_info as SetInfo,
        )
        + arm(
            kb,
            k,
            "GetPrivateProfileStringW",
            &PROFILE_STR,
            detour_profile_str as ProfileStringW,
        )
        + arm(
            kb,
            k,
            "GetPrivateProfileStringA",
            &PROFILE_STR_A,
            detour_profile_str_a as ProfileStringA,
        )
        + arm(
            kb,
            k,
            "GetPrivateProfileIntW",
            &PROFILE_INT,
            detour_profile_int as ProfileIntW,
        )
        + arm(
            kb,
            k,
            "GetPrivateProfileIntA",
            &PROFILE_INT_A,
            detour_profile_int_a as ProfileIntA,
        )
        + arm(
            kb,
            k,
            "WritePrivateProfileStringW",
            &WRITE_PROFILE,
            detour_write_profile as WriteProfileW,
        )
        + arm(
            kb,
            k,
            "WritePrivateProfileStringA",
            &WRITE_PROFILE_A,
            detour_write_profile_a as WriteProfileA,
        )
        + arm(
            kb,
            k,
            "GetPrivateProfileSectionW",
            &PROFILE_SECTION,
            detour_profile_section as ProfileSectionW,
        )
        + arm(
            kb,
            k,
            "GetPrivateProfileSectionA",
            &PROFILE_SECTION_A,
            detour_profile_section_a as ProfileSectionA,
        )
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_copy(from: *const u16, to: *const u16, fail_if_exists: i32) -> i32 {
        let Some(real) = COPY.get() else {
            return fail(windows_sys::Win32::Foundation::ERROR_PROC_NOT_FOUND, 0);
        };
        two_path_impl(from, to, Some(from), (Intent::Read, Intent::Create), || fail(windows_sys::Win32::Foundation::ERROR_GEN_FAILURE, 0), 0, |f, t| {
            // SAFETY: Forwards caller arguments (with live routed paths `f`, `t`) to the real `CopyFileW` trampoline.
            unsafe { real.call(f, t, fail_if_exists) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_copy_a(from: *const u8, to: *const u8, fail_if_exists: i32) -> i32 {
        let Some(real) = COPY_A.get() else {
            return fail(windows_sys::Win32::Foundation::ERROR_PROC_NOT_FOUND, 0);
        };
        two_path_impl(from, to, Some(from), (Intent::Read, Intent::Create), || fail(windows_sys::Win32::Foundation::ERROR_GEN_FAILURE, 0), 0, |f, t| {
            // SAFETY: Forwards caller arguments (with live routed paths `f`, `t`) to the real `CopyFileA` trampoline.
            unsafe { real.call(f, t, fail_if_exists) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_copy_ex(from: *const u16, to: *const u16, progress: usize, data: usize, cancel: usize, flags: u32) -> i32 {
        let Some(real) = COPY_EX.get() else {
            return fail(windows_sys::Win32::Foundation::ERROR_PROC_NOT_FOUND, 0);
        };
        two_path_impl(from, to, Some(from), (Intent::Read, Intent::Create), || fail(windows_sys::Win32::Foundation::ERROR_GEN_FAILURE, 0), 0, |f, t| {
            // SAFETY: Forwards caller arguments (with live routed paths `f`, `t`) to the real `CopyFileExW` trampoline.
            unsafe { real.call(f, t, progress, data, cancel, flags) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_copy_ex_a(from: *const u8, to: *const u8, progress: usize, data: usize, cancel: usize, flags: u32) -> i32 {
        let Some(real) = COPY_EX_A.get() else {
            return fail(windows_sys::Win32::Foundation::ERROR_PROC_NOT_FOUND, 0);
        };
        two_path_impl(from, to, Some(from), (Intent::Read, Intent::Create), || fail(windows_sys::Win32::Foundation::ERROR_GEN_FAILURE, 0), 0, |f, t| {
            // SAFETY: Forwards caller arguments (with live routed paths `f`, `t`) to the real `CopyFileExA` trampoline.
            unsafe { real.call(f, t, progress, data, cancel, flags) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    /// `CopyFile2`: how .NET's `File.Copy` copies (an HRESULT back).
    unsafe extern "system" fn detour_copy2(from: *const u16, to: *const u16, params: usize) -> i32 {
        const E_FAIL: i32 = 0x8000_4005_u32 as i32;
        let Some(real) = COPY2.get() else {
            return fail(windows_sys::Win32::Foundation::ERROR_PROC_NOT_FOUND, E_FAIL);
        };
        two_path_impl(from, to, Some(from), (Intent::Read, Intent::Create), || fail(windows_sys::Win32::Foundation::ERROR_GEN_FAILURE, E_FAIL), E_FAIL, |f, t| {
            // SAFETY: Forwards caller arguments (with live routed paths `f`, `t`) to the real `CopyFile2` trampoline.
            unsafe { real.call(f, t, params) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_hard_link(new: *const u16, existing: *const u16, sa: usize) -> i32 {
        let Some(real) = HARD_LINK.get() else {
            return fail(windows_sys::Win32::Foundation::ERROR_PROC_NOT_FOUND, 0);
        };
        two_path_impl(new, existing, None, (Intent::Create, Intent::Read), || fail(windows_sys::Win32::Foundation::ERROR_GEN_FAILURE, 0), 0, |n, e| {
            // SAFETY: Forwards caller arguments (with live routed paths `n`, `e`) to the real `CreateHardLinkW` trampoline.
            unsafe { real.call(n, e, sa) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_hard_link_a(new: *const u8, existing: *const u8, sa: usize) -> i32 {
        let Some(real) = HARD_LINK_A.get() else {
            return fail(windows_sys::Win32::Foundation::ERROR_PROC_NOT_FOUND, 0);
        };
        two_path_impl(new, existing, None, (Intent::Create, Intent::Read), || fail(windows_sys::Win32::Foundation::ERROR_GEN_FAILURE, 0), 0, |n, e| {
            // SAFETY: Forwards caller arguments (with live routed paths `n`, `e`) to the real `CreateHardLinkA` trampoline.
            unsafe { real.call(n, e, sa) }
        })
    }
}

/// Strips NT (`\??\`) and Win32 extended-length (`\\?\`) prefixes from a path.
fn strip_extended_prefix(name: &str) -> String {
    name.strip_prefix(r"\??\")
        .or_else(|| name.strip_prefix(r"\\?\"))
        .unwrap_or(name)
        .to_string()
}

/// Resolves an open file or directory handle to its normalized DOS path.
fn handle_path(handle: isize) -> Option<String> {
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::Storage::FileSystem::GetFinalPathNameByHandleW;
    if handle == 0 || handle == -1 {
        return None;
    }
    let _err = LastErrorGuard::new();
    let mut buf = [0u16; 260];
    // SAFETY: `handle` is an open handle passed by the caller and `buf` is a live writable buffer.
    let n = unsafe {
        GetFinalPathNameByHandleW(handle as HANDLE, buf.as_mut_ptr(), buf.len() as u32, 0)
    } as usize;
    if n == 0 {
        return None;
    }
    if n < buf.len() {
        let wide = buf.get(..n)?;
        return Some(strip_extended_prefix(&String::from_utf16_lossy(wide)));
    }
    let mut big = vec![0u16; n + 1];
    // SAFETY: `handle` is an open handle and `big` is sized for the required length plus NUL.
    let n2 = unsafe {
        GetFinalPathNameByHandleW(handle as HANDLE, big.as_mut_ptr(), big.len() as u32, 0)
    } as usize;
    if n2 == 0 || n2 >= big.len() {
        return None;
    }
    big.truncate(n2);
    Some(strip_extended_prefix(&String::from_utf16_lossy(&big)))
}

/// `FILE_RENAME_INFO` / `FILE_LINK_INFORMATION`'s target, when it is a full path or
/// relative to a `RootDirectory` handle resolved by `resolve_root`: where its name starts,
/// its length in bytes, and the resolved full path.
pub(super) fn rename_target_with(
    info: *const u8,
    size: u32,
    resolve_root: impl FnOnce(isize) -> Option<String>,
) -> Option<(usize, usize, String)> {
    let ptr = std::mem::size_of::<usize>();
    // Flags (4 bytes, padded to a pointer), RootDirectory, FileNameLength, FileName.
    let root_at = ptr.max(4);
    let len_at = root_at + ptr;
    let name_at = len_at + 4;
    if info.is_null()
        || (size as usize) < name_at
        || !crate::sys::win::readable(info as usize, name_at)
    {
        return None;
    }
    // SAFETY: `readable(info, name_at)` verified the header bytes through `name_at` are mapped and readable.
    let root = unsafe { std::ptr::read_unaligned(info.add(root_at) as *const usize) };
    // SAFETY: `len_at + 4 == name_at` lies within the verified readable header range.
    let len = unsafe { std::ptr::read_unaligned(info.add(len_at) as *const u32) } as usize;
    let end = name_at.checked_add(len)?;
    if len == 0 || !len.is_multiple_of(2) || len > 0x10000 || end > size as usize {
        return None;
    }
    if !crate::sys::win::readable(info as usize, end) {
        return None;
    }
    // SAFETY: `readable(info, end)` verified `info[name_at..name_at + len]` is mapped and readable.
    let raw = unsafe { std::slice::from_raw_parts(info.add(name_at), len) };
    let w: Vec<u16> = raw
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&c| u16::from_le_bytes(c))
        .collect();
    let name = String::from_utf16_lossy(&w);
    // `\??\C:\...` (NT) and `\\?\C:\...` (Win32 extended-length) both spell a full path.
    let plain = strip_extended_prefix(&name);
    let bytes = plain.as_bytes();
    let full = matches!(bytes, [d, b':', b'\\' | b'/', ..] if d.is_ascii_alphabetic());
    if root != 0 {
        if full {
            return None;
        }
        let base = resolve_root(root as isize)?;
        let base = base.trim_end_matches(['\\', '/']);
        let rel = plain.trim_start_matches(['\\', '/']);
        if rel.is_empty() {
            return None;
        }
        return Some((name_at, len, format!("{base}\\{rel}")));
    }
    full.then_some((name_at, len, plain))
}

#[cfg(test)]
pub(super) fn rename_target(info: *const u8, size: u32) -> Option<(usize, usize, String)> {
    rename_target_with(info, size, |_| None)
}

crate::sys::ffi::ffi_fn! {
    /// A handle's rename or hard link onto a path: the player's own path for the target, so
    /// a save written to a temporary file and renamed in stays in its folder.
    unsafe extern "system" fn detour_set_info(handle: isize, class: i32, info: *mut u8, size: u32) -> i32 {
        const RENAME: i32 = 3;
        const LINK: i32 = 11;
        const RENAME_EX: i32 = 22;
        const LINK_EX: i32 = 23;
        let Some(set_info) = SET_INFO.get() else {
            return 0;
        };
        let real = || {
            // SAFETY: Forwards the caller's original arguments to the real `SetFileInformationByHandle` trampoline.
            unsafe { set_info.call(handle, class, info, size) }
        };
        let harvest = crate::demonware::storage::harvest_wanted();
        let active = vfs::active();
        if !matches!(class, RENAME | LINK | RENAME_EX | LINK_EX) || (!active && !harvest) || BUSY.with(|b| b.get()) {
            return real();
        }
        let source_path = if matches!(class, RENAME | RENAME_EX) && active {
            BUSY.with(|b| b.set(true));
            let p = std::panic::catch_unwind(|| handle_path(handle)).ok().flatten();
            BUSY.with(|b| b.set(false));
            p
        } else {
            None
        };
        let Some((name_at, _len, target)) = rename_target_with(info, size, |root| {
            BUSY.with(|b| b.set(true));
            let p = std::panic::catch_unwind(|| handle_path(root)).ok().flatten();
            BUSY.with(|b| b.set(false));
            p
        }) else { return real() };
        let r = if active {
            BUSY.with(|b| b.set(true));
            let r = std::panic::catch_unwind(|| vfs::route(&target, Intent::Create)).unwrap_or(Route::Same);
            BUSY.with(|b| b.set(false));
            r
        } else {
            Route::Same
        };
        let ok = match r {
            Route::To(new) => {
                let w: Vec<u16> = new.encode_utf16().collect();
                let mut buf = vec![0u8; name_at + w.len() * 2 + 2];
                // SAFETY: `rename_target_with` verified `info` is readable for at least `name_at` bytes, and `buf` is freshly allocated and disjoint.
                unsafe { std::ptr::copy_nonoverlapping(info, buf.as_mut_ptr(), name_at) };
                // The rewritten path is always absolute; clear any original `RootDirectory`.
                let ptr = std::mem::size_of::<usize>();
                let root_at = ptr.max(4);
                if let Some(root_dst) = buf.get_mut(root_at..root_at + ptr) {
                    root_dst.fill(0);
                }
                let len_at = name_at - 4;
                if let Some(dst) = buf.get_mut(len_at..name_at) {
                    dst.copy_from_slice(&((w.len() * 2) as u32).to_le_bytes());
                }
                for (i, c) in w.iter().enumerate() {
                    if let Some(dst) = buf.get_mut(name_at + i * 2..name_at + i * 2 + 2) {
                        dst.copy_from_slice(&c.to_le_bytes());
                    }
                }
                crate::log_throttled!(8, |_| log!("saves: a handle's rename onto {target} goes to {new}"));
                // SAFETY: `buf` holds a valid header copied from `info` followed by the routed UTF-16 path of length `buf.len()`.
                unsafe { set_info.call(handle, class, buf.as_mut_ptr(), buf.len() as u32) }
            }
            _ => real(),
        };
        if ok != 0 {
            let _err = LastErrorGuard::new();
            if let Some(src) = source_path {
                BUSY.with(|b| b.set(true));
                let _ = std::panic::catch_unwind(|| vfs::gone(&src));
                BUSY.with(|b| b.set(false));
            }
            if harvest {
                BUSY.with(|b| b.set(true));
                let _ = std::panic::catch_unwind(|| crate::demonware::storage::note_lpc_write(&target, true));
                BUSY.with(|b| b.set(false));
            }
        }
        ok
    }
}

// `.ini` files read and written through Windows' profile calls.

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_profile_str(app: *const u16, key: *const u16, default: *const u16, out: *mut u16, size: u32, file: *const u16) -> u32 {
        let Some(real) = PROFILE_STR.get() else {
            return 0;
        };
        one_path_impl(file, false, Intent::Read, || 0, 0, |f| {
            // SAFETY: Forwards caller arguments (with live routed path `f`) to the real `GetPrivateProfileStringW` trampoline.
            unsafe { real.call(app, key, default, out, size, f) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_profile_str_a(app: *const u8, key: *const u8, default: *const u8, out: *mut u8, size: u32, file: *const u8) -> u32 {
        let Some(real) = PROFILE_STR_A.get() else {
            return 0;
        };
        one_path_impl(file, false, Intent::Read, || 0, 0, |f| {
            // SAFETY: Forwards caller arguments (with live routed path `f`) to the real `GetPrivateProfileStringA` trampoline.
            unsafe { real.call(app, key, default, out, size, f) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_profile_int(app: *const u16, key: *const u16, default: i32, file: *const u16) -> u32 {
        let Some(real) = PROFILE_INT.get() else {
            return default as u32;
        };
        one_path_impl(file, false, Intent::Read, || default as u32, default as u32, |f| {
            // SAFETY: Forwards caller arguments (with live routed path `f`) to the real `GetPrivateProfileIntW` trampoline.
            unsafe { real.call(app, key, default, f) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_profile_int_a(app: *const u8, key: *const u8, default: i32, file: *const u8) -> u32 {
        let Some(real) = PROFILE_INT_A.get() else {
            return default as u32;
        };
        one_path_impl(file, false, Intent::Read, || default as u32, default as u32, |f| {
            // SAFETY: Forwards caller arguments (with live routed path `f`) to the real `GetPrivateProfileIntA` trampoline.
            unsafe { real.call(app, key, default, f) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_write_profile(app: *const u16, key: *const u16, value: *const u16, file: *const u16) -> i32 {
        let Some(real) = WRITE_PROFILE.get() else {
            return 0;
        };
        one_path_impl(file, false, Intent::Write, || 0, 0, |f| {
            // SAFETY: Forwards caller arguments (with live routed path `f`) to the real `WritePrivateProfileStringW` trampoline.
            unsafe { real.call(app, key, value, f) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_write_profile_a(app: *const u8, key: *const u8, value: *const u8, file: *const u8) -> i32 {
        let Some(real) = WRITE_PROFILE_A.get() else {
            return 0;
        };
        one_path_impl(file, false, Intent::Write, || 0, 0, |f| {
            // SAFETY: Forwards caller arguments (with live routed path `f`) to the real `WritePrivateProfileStringA` trampoline.
            unsafe { real.call(app, key, value, f) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_profile_section(app: *const u16, out: *mut u16, size: u32, file: *const u16) -> u32 {
        let Some(real) = PROFILE_SECTION.get() else {
            return 0;
        };
        one_path_impl(file, false, Intent::Read, || 0, 0, |f| {
            // SAFETY: Forwards caller arguments (with live routed path `f`) to the real `GetPrivateProfileSectionW` trampoline.
            unsafe { real.call(app, out, size, f) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_profile_section_a(app: *const u8, out: *mut u8, size: u32, file: *const u8) -> u32 {
        let Some(real) = PROFILE_SECTION_A.get() else {
            return 0;
        };
        one_path_impl(file, false, Intent::Read, || 0, 0, |f| {
            // SAFETY: Forwards caller arguments (with live routed path `f`) to the real `GetPrivateProfileSectionA` trampoline.
            unsafe { real.call(app, out, size, f) }
        })
    }
}
