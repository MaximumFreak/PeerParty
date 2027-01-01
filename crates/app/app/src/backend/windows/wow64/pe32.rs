use std::ffi::c_void;
use std::{mem, ptr};

use windows_sys::Win32::Foundation::{HANDLE, HMODULE};
use windows_sys::Win32::System::Diagnostics::Debug::{
    FlushInstructionCache, ReadProcessMemory, WriteProcessMemory,
};
use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtectEx};
use windows_sys::Win32::System::ProcessStatus::{
    K32EnumProcessModulesEx, K32GetModuleBaseNameW, LIST_MODULES_32BIT,
};

use super::super::os_error;
use super::error::Wow64Error;

/// Returns whether a PE32 optional header of `opt_size` bytes with `num_dirs` data
/// directories contains `DataDirectory[dir_index]` without reading past the header.
pub(super) fn pe32_has_data_dir(opt_size: u16, num_dirs: u32, dir_index: u32) -> bool {
    const PE32_DATA_DIRS_OFF: usize = 96;
    let Some(end) = (dir_index as usize)
        .checked_add(1)
        .and_then(|n| n.checked_mul(8))
        .and_then(|bytes| PE32_DATA_DIRS_OFF.checked_add(bytes))
    else {
        return false;
    };
    dir_index < num_dirs && usize::from(opt_size) >= end
}

/// Returns the RVA of `table_rva + index * elem_size` if the math does not overflow
/// and the entire element fits within `image_size`.
pub(super) fn pe32_table_entry_rva(
    table_rva: u32,
    index: u32,
    elem_size: u32,
    image_size: u32,
) -> Option<u32> {
    let offset = index.checked_mul(elem_size)?;
    let rva = table_rva.checked_add(offset)?;
    let end = rva.checked_add(elem_size)?;
    (end <= image_size).then_some(rva)
}

/// `LoadLibraryW` in the game's 32-bit kernel32, or kernelbase if kernel32 forwards it.
///
/// # Safety
/// `h` must be a valid process handle with module-enumeration and memory-read access to a WOW64 process.
pub(super) unsafe fn find_load_library(h: HANDLE) -> Result<u32, Wow64Error> {
    // SAFETY: Caller guarantees `h` is a valid WOW64 process handle with read/query access.
    unsafe {
        let mut modules = vec![ptr::null_mut::<c_void>() as HMODULE; 1024];
        let mut needed = 0u32;
        if K32EnumProcessModulesEx(
            h,
            modules.as_mut_ptr(),
            (modules.len() * mem::size_of::<HMODULE>()) as u32,
            &mut needed,
            LIST_MODULES_32BIT,
        ) == 0
        {
            return Err(Wow64Error(os_error("EnumProcessModulesEx")));
        }
        modules.truncate(needed as usize / mem::size_of::<HMODULE>());
        let base_of = |want: &str| {
            modules.iter().copied().find(|&m| {
                let mut buf = [0u16; 260];
                let n = K32GetModuleBaseNameW(h, m, buf.as_mut_ptr(), 260) as usize;
                let eq = |(&u, b): (&u16, u8)| u <= 0x7f && (u as u8).eq_ignore_ascii_case(&b);
                buf.get(..n)
                    .is_some_and(|s| n == want.len() && s.iter().zip(want.bytes()).all(eq))
            })
        };
        for dll in ["kernel32.dll", "kernelbase.dll"] {
            if let Some(m) = base_of(dll)
                && let Some(addr) = export32(h, m as usize as u32, "LoadLibraryW")?
            {
                return Ok(addr);
            }
        }
        Err(Wow64Error("no 32-bit LoadLibraryW in the game".into()))
    }
}

/// Adds `off` to `addr`, returning a PE header overflow error on `u32` wrap.
fn add_off(addr: u32, off: u32) -> Result<u32, Wow64Error> {
    addr.checked_add(off)
        .ok_or_else(|| Wow64Error("PE header overflow".into()))
}

/// Address of a code export of a PE32 image mapped in the game, or `None` for a
/// forwarder or a missing name.
///
/// # Safety
/// `h` must be a valid process handle with read access, and `base` must point to a mapped PE32 image.
unsafe fn export32(h: HANDLE, base: u32, name: &str) -> Result<Option<u32>, Wow64Error> {
    // SAFETY: Caller guarantees `h` is valid and `base` is a mapped PE32 image in that process.
    unsafe {
        let lfanew = read_u32(h, add_off(base, 0x3c)?)?;
        let coff = add_off(add_off(base, lfanew)?, 4)?;
        let opt_size = read_u16(h, add_off(coff, 16)?)?;
        let opt = add_off(coff, 20)?;
        if opt_size < 96 || read_u16(h, opt)? != 0x10b {
            return Err(Wow64Error("32-bit kernel32 isn't PE32".into()));
        }
        let num_dirs = read_u32(h, add_off(opt, 92)?)?;
        if !pe32_has_data_dir(opt_size, num_dirs, 0) {
            return Ok(None);
        }
        let image_size = read_u32(h, add_off(opt, 56)?)?;
        // PE32 data directories start at +96; the export directory is the first.
        let export_rva = read_u32(h, add_off(opt, 96)?)?;
        let export_size = read_u32(h, add_off(opt, 100)?)?;
        if export_rva == 0 || export_size < 40 {
            return Ok(None);
        }
        let dir_end = export_rva
            .checked_add(export_size)
            .ok_or_else(|| Wow64Error("export directory overflow".into()))?;
        if dir_end > image_size {
            return Ok(None);
        }
        let dir = base
            .checked_add(export_rva)
            .ok_or_else(|| Wow64Error("export directory overflow".into()))?;
        let n_funcs = read_u32(h, add_off(dir, 20)?)?;
        let n_names = read_u32(h, add_off(dir, 24)?)?;
        let funcs_rva = read_u32(h, add_off(dir, 28)?)?;
        let names_rva = read_u32(h, add_off(dir, 32)?)?;
        let ords_rva = read_u32(h, add_off(dir, 36)?)?;
        // Export names are sorted, so binary search.
        let (mut lo, mut hi) = (0u32, n_names);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let name_ptr_rva = pe32_table_entry_rva(names_rva, mid, 4, image_size)
                .ok_or_else(|| Wow64Error("export name table out of bounds".into()))?;
            let name_ptr_addr = base
                .checked_add(name_ptr_rva)
                .ok_or_else(|| Wow64Error("export name table overflow".into()))?;
            let name_rva = read_u32(h, name_ptr_addr)?;
            if name_rva >= image_size {
                return Ok(None);
            }
            let name_addr = base
                .checked_add(name_rva)
                .ok_or_else(|| Wow64Error("export name RVA overflow".into()))?;
            let here = read_cstr(h, name_addr)?;
            match here.as_str().cmp(name) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => {
                    let ord_rva = pe32_table_entry_rva(ords_rva, mid, 2, image_size)
                        .ok_or_else(|| Wow64Error("export ordinal table out of bounds".into()))?;
                    let ord_addr = base
                        .checked_add(ord_rva)
                        .ok_or_else(|| Wow64Error("export ordinal table overflow".into()))?;
                    let ord = read_u16(h, ord_addr)? as u32;
                    if ord >= n_funcs {
                        return Ok(None);
                    }
                    let func_ptr_rva = pe32_table_entry_rva(funcs_rva, ord, 4, image_size)
                        .ok_or_else(|| Wow64Error("export function table out of bounds".into()))?;
                    let func_ptr_addr = base
                        .checked_add(func_ptr_rva)
                        .ok_or_else(|| Wow64Error("export function table overflow".into()))?;
                    let rva = read_u32(h, func_ptr_addr)?;
                    if rva >= image_size {
                        return Ok(None);
                    }
                    let forwarder = rva >= export_rva && rva < dir_end;
                    return Ok((!forwarder).then(|| base.checked_add(rva)).flatten());
                }
            }
        }
        Ok(None)
    }
}

/// # Safety
/// `h` must be a valid process handle with `PROCESS_VM_READ` access.
pub(super) unsafe fn read_bytes<const N: usize>(
    h: HANDLE,
    addr: u32,
) -> Result<[u8; N], Wow64Error> {
    let mut buf = [0u8; N];
    // SAFETY: `buf` is valid for writes of `N` bytes, and `h` is a valid process handle
    // per the caller's contract.
    let ok = unsafe {
        ReadProcessMemory(
            h,
            addr as usize as *const c_void,
            buf.as_mut_ptr() as *mut c_void,
            N,
            ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(Wow64Error(os_error(&format!(
            "ReadProcessMemory({addr:#x})"
        ))));
    }
    Ok(buf)
}

/// # Safety
/// `h` must be a valid process handle with `PROCESS_VM_READ` access.
pub(super) unsafe fn read_u32(h: HANDLE, addr: u32) -> Result<u32, Wow64Error> {
    // SAFETY: Caller guarantees `h` is valid for `PROCESS_VM_READ`.
    unsafe { read_bytes::<4>(h, addr).map(u32::from_le_bytes) }
}

/// # Safety
/// `h` must be a valid process handle with `PROCESS_VM_READ` access.
pub(super) unsafe fn read_u16(h: HANDLE, addr: u32) -> Result<u16, Wow64Error> {
    // SAFETY: Caller guarantees `h` is valid for `PROCESS_VM_READ`.
    unsafe { read_bytes::<2>(h, addr).map(u16::from_le_bytes) }
}

/// # Safety
/// `h` must be a valid process handle with `PROCESS_VM_READ` access.
unsafe fn read_cstr(h: HANDLE, addr: u32) -> Result<String, Wow64Error> {
    let mut out = Vec::with_capacity(32);
    for i in 0..260u32 {
        let Some(p) = addr.checked_add(i) else { break };
        // SAFETY: Caller guarantees `h` is valid for `PROCESS_VM_READ`.
        let b = unsafe { read_bytes::<1>(h, p)? }[0];
        if b == 0 {
            break;
        }
        out.push(b);
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}

pub(super) struct HiddenImport {
    addr: u32,
    saved: Vec<u8>,
    bound_dir: Option<(u32, [u8; 8])>,
}

/// Temporarily splices `dll_name` out of the suspended PE32 image's import descriptor
/// array (shifting later descriptors down) so Windows' loader skips it.
///
/// # Safety
/// `h` must be a valid handle to a suspended process with `PROCESS_VM_READ`,
/// `PROCESS_VM_WRITE`, and `PROCESS_VM_OPERATION` access. `base` and `lfanew` must
/// describe the mapped PE32 image header in `h`.
pub(super) unsafe fn hide_import(
    h: HANDLE,
    base: u32,
    lfanew: u32,
    dll_name: &str,
) -> Result<Option<HiddenImport>, Wow64Error> {
    // SAFETY: Caller guarantees `h` is a valid suspended process handle with VM read/write/op
    // access and `base`/`lfanew` point to its PE32 headers; `saved` is sized to `len` and
    // page protections are restored after each write.
    unsafe {
        let coff = add_off(add_off(base, lfanew)?, 4)?;
        let opt_size = read_u16(h, add_off(coff, 16)?)?;
        let opt = add_off(coff, 20)?;
        if opt_size < 96 || read_u16(h, opt)? != 0x10b {
            return Ok(None);
        }
        let num_dirs = read_u32(h, add_off(opt, 92)?)?;
        if !pe32_has_data_dir(opt_size, num_dirs, 1) {
            return Ok(None);
        }
        let image_size = read_u32(h, add_off(opt, 56)?)?;
        let imp_rva = read_u32(h, add_off(opt, 96 + 8)?)?;
        if imp_rva == 0 {
            return Ok(None);
        }
        let imp_base = base
            .checked_add(imp_rva)
            .ok_or_else(|| Wow64Error("import table overflow".into()))?;
        let mut matches = Vec::new();
        let mut end = None;
        for i in 0..256u32 {
            let Some(desc_rva) = pe32_table_entry_rva(imp_rva, i, 20, image_size) else {
                return Ok(None);
            };
            let Some(desc) = base.checked_add(desc_rva) else {
                return Ok(None);
            };
            let Some(name_rva_addr) = desc.checked_add(12) else {
                return Ok(None);
            };
            let name_rva = read_u32(h, name_rva_addr)?;
            if name_rva == 0 {
                end = Some(i);
                break;
            }
            if name_rva >= image_size {
                return Ok(None);
            }
            if let Some(name_addr) = base.checked_add(name_rva)
                && read_cstr(h, name_addr)?.eq_ignore_ascii_case(dll_name)
            {
                matches.push(i);
            }
        }
        let (Some(&first), Some(end)) = (matches.first(), end) else {
            return Ok(None);
        };
        let addr = add_off(imp_base, first * 20)?;
        let len = (end - first + 1) as usize * 20;
        let mut saved = vec![0u8; len];
        if ReadProcessMemory(
            h,
            addr as usize as *const c_void,
            saved.as_mut_ptr().cast(),
            len,
            ptr::null_mut(),
        ) == 0
        {
            return Err(Wow64Error(os_error("ReadProcessMemory(import descriptor)")));
        }
        let mut patched = Vec::with_capacity(len);
        for idx in first..=end {
            if !matches.contains(&idx)
                && let Some(desc) = saved
                    .get((idx - first) as usize * 20..)
                    .and_then(|s| s.get(..20))
            {
                patched.extend_from_slice(desc);
            }
        }
        patched.resize(len, 0);
        let mut old = 0u32;
        if VirtualProtectEx(
            h,
            addr as usize as *const c_void,
            len,
            PAGE_READWRITE,
            &mut old,
        ) == 0
        {
            return Err(Wow64Error(os_error("VirtualProtectEx(import descriptor)")));
        }
        let w = write_raw(h, addr, &patched);
        let mut cur = 0u32;
        VirtualProtectEx(h, addr as usize as *const c_void, len, old, &mut cur);
        w?;

        // Temporarily clear BOUND_IMPORT (directory 11) if present so stale bound timestamps
        // don't interfere while the import array is shifted.
        let mut bound_dir = None;
        if pe32_has_data_dir(opt_size, num_dirs, 11) {
            let b_addr = add_off(opt, 96 + 11 * 8)?;
            let b_bytes = read_bytes::<8>(h, b_addr)?;
            if b_bytes != [0u8; 8] {
                let mut b_old = 0u32;
                if VirtualProtectEx(
                    h,
                    b_addr as usize as *const c_void,
                    8,
                    PAGE_READWRITE,
                    &mut b_old,
                ) != 0
                {
                    let _ = write_raw(h, b_addr, &[0u8; 8]);
                    let mut b_cur = 0u32;
                    VirtualProtectEx(h, b_addr as usize as *const c_void, 8, b_old, &mut b_cur);
                    bound_dir = Some((b_addr, b_bytes));
                }
            }
        }
        Ok(Some(HiddenImport {
            addr,
            saved,
            bound_dir,
        }))
    }
}

/// Restores the import descriptor array (and bound import directory) saved by `hide_import`.
///
/// # Safety
/// `h` must be a valid handle to the same suspended process passed to `hide_import` with
/// `PROCESS_VM_WRITE` and `PROCESS_VM_OPERATION` access.
pub(super) unsafe fn restore_import(h: HANDLE, hidden: &HiddenImport) -> Result<(), Wow64Error> {
    // SAFETY: Caller guarantees `h` is the same process handle with VM write/op access and
    // `hidden` contains the original addresses and byte slices from `hide_import`.
    unsafe {
        if let Some((b_addr, b_bytes)) = hidden.bound_dir {
            let mut b_old = 0u32;
            if VirtualProtectEx(
                h,
                b_addr as usize as *const c_void,
                8,
                PAGE_READWRITE,
                &mut b_old,
            ) != 0
            {
                let _ = write_raw(h, b_addr, &b_bytes);
                let mut b_cur = 0u32;
                VirtualProtectEx(h, b_addr as usize as *const c_void, 8, b_old, &mut b_cur);
            }
        }
        let mut old = 0u32;
        if VirtualProtectEx(
            h,
            hidden.addr as usize as *const c_void,
            hidden.saved.len(),
            PAGE_READWRITE,
            &mut old,
        ) == 0
        {
            return Err(Wow64Error(os_error(
                "VirtualProtectEx(import descriptor restore)",
            )));
        }
        let w = write_raw(h, hidden.addr, &hidden.saved);
        let mut cur = 0u32;
        VirtualProtectEx(
            h,
            hidden.addr as usize as *const c_void,
            hidden.saved.len(),
            old,
            &mut cur,
        );
        w
    }
}

/// # Safety
/// `h` must be a valid process handle with `PROCESS_VM_WRITE` access, and `addr` must be
/// writable in the target process for `bytes.len()` bytes.
unsafe fn write_raw(h: HANDLE, addr: u32, bytes: &[u8]) -> Result<(), Wow64Error> {
    // SAFETY: `bytes` is valid for reads of `bytes.len()` bytes and caller guarantees `h`
    // and `addr` are valid for remote writes.
    unsafe {
        if WriteProcessMemory(
            h,
            addr as usize as *const c_void,
            bytes.as_ptr().cast(),
            bytes.len(),
            ptr::null_mut(),
        ) == 0
        {
            return Err(Wow64Error(os_error(
                "WriteProcessMemory(import descriptor)",
            )));
        }
        Ok(())
    }
}

/// # Safety
/// `h` must be a valid process handle with `PROCESS_VM_WRITE` and `PROCESS_VM_OPERATION`
/// access, and `addr` must be writable/executable in the target process for `bytes.len()` bytes.
pub(super) unsafe fn write_code(h: HANDLE, addr: u32, bytes: &[u8]) -> Result<(), Wow64Error> {
    // SAFETY: `bytes` is valid for reads of `bytes.len()` bytes and caller guarantees `h`
    // and `addr` are valid for remote writes and instruction cache flushing.
    unsafe {
        let p = addr as usize as *const c_void;
        if WriteProcessMemory(
            h,
            p,
            bytes.as_ptr() as *const c_void,
            bytes.len(),
            ptr::null_mut(),
        ) == 0
        {
            return Err(Wow64Error(os_error("WriteProcessMemory(start code)")));
        }
        FlushInstructionCache(h, p, bytes.len());
        Ok(())
    }
}
