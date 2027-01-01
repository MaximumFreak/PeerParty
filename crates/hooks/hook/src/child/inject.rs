use super::types::{CREATE_NO_WINDOW, ProcessInformation};

/// This DLL's own path (the child loads the same file).
fn own_path() -> Option<Vec<u16>> {
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        GetModuleFileNameW, GetModuleHandleExW,
    };
    let mut m = std::ptr::null_mut();
    // SAFETY: `own_path` is a valid code address inside this module and `m` is a valid local out-pointer.
    let ok = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            own_path as *const u16,
            &mut m,
        )
    };
    if ok == 0 {
        return None;
    }
    let mut cap = 1024usize;
    loop {
        let mut buf = vec![0u16; cap];
        // SAFETY: `m` is a valid module handle from `GetModuleHandleExW` and `buf` holds `buf.len()` writable UTF-16 units.
        let n = unsafe { GetModuleFileNameW(m, buf.as_mut_ptr(), buf.len() as u32) } as usize;
        if n == 0 {
            return None;
        }
        if n < buf.len() {
            buf.truncate(n);
            buf.push(0);
            return Some(buf);
        }
        if cap >= 32768 {
            return None;
        }
        cap *= 2;
    }
}

/// Whether a process is 32-bit (under WOW64); None if Windows won't say.
fn is_x86(process: usize) -> Option<bool> {
    use windows_sys::Win32::System::Threading::IsWow64Process2;
    let (mut proc_machine, mut native) = (0u16, 0u16);
    // SAFETY: `process` is a valid process handle and both machine out-pointers are valid locals.
    if unsafe { IsWow64Process2(process as _, &mut proc_machine, &mut native) } == 0 {
        return None;
    }
    Some(proc_machine == 0x014c)
}

#[derive(Debug, thiserror::Error)]
pub(super) enum InjectError {
    #[error("no PEERPARTY_EXE to attach to child")]
    MissingExe,
    #[error("running peerparty --attach: {0}")]
    SpawnAttach(std::io::Error),
    #[error("peerparty --attach failed ({0})")]
    AttachFailed(std::process::ExitStatus),
    #[error("its bitness is unknown")]
    UnknownBitness,
    #[error("own path unknown")]
    OwnPathUnknown,
    #[error("writing the path failed: {0}")]
    WritePath(std::io::Error),
    #[error("no LoadLibraryW")]
    NoLoadLibraryW,
    #[error("QueueUserAPC failed: {0}")]
    QueueApc(std::io::Error),
}

/// Has `peerparty.exe --attach` inject the hook into the suspended child (used for
/// cross-bitness children and 32-bit children needing an `xlive.dll` import bypass).
/// Always passes `--keep-suspended` so `create_hook` can set up hand-over before the
/// sole `ResumeThread`.
fn attach_from_outside(pi: &ProcessInformation) -> Result<(), InjectError> {
    use std::os::windows::process::CommandExt;
    let exe = crate::config::HookConfig::global()
        .process
        .exe
        .clone()
        .ok_or(InjectError::MissingExe)?;
    let mut cmd = std::process::Command::new(exe);
    cmd.args([
        "--attach",
        "-p",
        &pi.pid.to_string(),
        "-tid",
        &pi.tid.to_string(),
        "--keep-suspended",
    ]);
    let status = cmd
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map_err(InjectError::SpawnAttach)?;
    if status.success() {
        Ok(())
    } else {
        Err(InjectError::AttachFailed(status))
    }
}

/// Whether the PE32 image at `path` statically imports `target` (ASCII case-insensitive).
pub(super) fn pe_imports_dll(path: &std::path::Path, target: &str) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(path) else {
        return false;
    };
    let mut dos = [0u8; 64];
    if f.read_exact(&mut dos).is_err() || u16::from_le_bytes([dos[0], dos[1]]) != 0x5A4D {
        return false;
    }
    let lfanew = u32::from_le_bytes([dos[0x3C], dos[0x3D], dos[0x3E], dos[0x3F]]) as u64;
    if lfanew > 0x10_0000 || f.seek(SeekFrom::Start(lfanew)).is_err() {
        return false;
    }
    // Signature (4) + COFF FileHeader (20) + PE32 OptionalHeader through DataDirectory[1] (112).
    let mut hdr = [0u8; 136];
    if f.read_exact(&mut hdr).is_err() || &hdr[0..4] != b"PE\0\0" {
        return false;
    }
    let num_sections = u16::from_le_bytes([hdr[6], hdr[7]]) as usize;
    let opt_size = u16::from_le_bytes([hdr[20], hdr[21]]) as usize;
    let magic = u16::from_le_bytes([hdr[24], hdr[25]]);
    if magic != 0x010B || opt_size < 112 || num_sections == 0 || num_sections > 96 {
        return false;
    }
    let num_rva = u32::from_le_bytes([hdr[116], hdr[117], hdr[118], hdr[119]]);
    if num_rva < 2 {
        return false;
    }
    let import_rva = u32::from_le_bytes([hdr[128], hdr[129], hdr[130], hdr[131]]);
    if import_rva == 0 {
        return false;
    }
    let Some(sec_off) = lfanew.checked_add(24 + opt_size as u64) else {
        return false;
    };
    if f.seek(SeekFrom::Start(sec_off)).is_err() {
        return false;
    }
    let mut sec_buf = vec![0u8; num_sections * 40];
    if f.read_exact(&mut sec_buf).is_err() {
        return false;
    }
    let sections: Vec<(u32, u32, u32, u32)> = sec_buf
        .as_chunks::<40>()
        .0
        .iter()
        .map(|s| {
            let vs = u32::from_le_bytes([s[8], s[9], s[10], s[11]]);
            let va = u32::from_le_bytes([s[12], s[13], s[14], s[15]]);
            let raw_size = u32::from_le_bytes([s[16], s[17], s[18], s[19]]);
            let raw_ptr = u32::from_le_bytes([s[20], s[21], s[22], s[23]]);
            (va, vs, raw_ptr, raw_size)
        })
        .collect();
    let rva_to_off = |rva: u32| -> Option<u64> {
        for &(va, vs, raw_ptr, raw_size) in &sections {
            let span = vs.max(raw_size);
            if rva >= va && rva < va.saturating_add(span) {
                let delta = rva - va;
                if delta < raw_size {
                    return Some(raw_ptr as u64 + delta as u64);
                }
            }
        }
        None
    };
    let Some(imp_off) = rva_to_off(import_rva) else {
        return false;
    };
    if f.seek(SeekFrom::Start(imp_off)).is_err() {
        return false;
    }
    let mut imp_buf = vec![0u8; 256 * 20];
    let n = f.read(&mut imp_buf).unwrap_or(0);
    let mut name_buf = [0u8; 64];
    for desc in imp_buf.get(..n).unwrap_or(&imp_buf).as_chunks::<20>().0 {
        if desc.iter().all(|&b| b == 0) {
            break;
        }
        let name_rva = u32::from_le_bytes([desc[12], desc[13], desc[14], desc[15]]);
        if name_rva == 0 {
            break;
        }
        let Some(name_off) = rva_to_off(name_rva) else {
            continue;
        };
        if f.seek(SeekFrom::Start(name_off)).is_err() {
            continue;
        }
        let got = f.read(&mut name_buf).unwrap_or(0);
        let filled = name_buf.get(..got).unwrap_or(&name_buf);
        let end = filled.iter().position(|&b| b == 0).unwrap_or(filled.len());
        if let Ok(dll) = std::str::from_utf8(filled.get(..end).unwrap_or(filled))
            && dll.eq_ignore_ascii_case(target)
        {
            return true;
        }
    }
    false
}

/// Whether a 32-bit child needs `peerparty --attach` to temporarily hide its static
/// `xlive.dll` import descriptor because no `xlive.dll` exists on disk.
fn needs_xlive_bypass(image: &str) -> bool {
    if !crate::gfwl::wanted() {
        return false;
    }
    let path = std::path::Path::new(image.trim_matches('"'));
    if path.parent().is_some_and(|d| d.join("xlive.dll").is_file()) {
        return false;
    }
    let sys_root =
        std::env::var_os("SystemRoot").unwrap_or_else(|| std::ffi::OsString::from(r"C:\Windows"));
    if std::path::Path::new(&sys_root)
        .join(r"SysWOW64\xlive.dll")
        .is_file()
    {
        return false;
    }
    if std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join("xlive.dll").is_file()))
    {
        return false;
    }
    pe_imports_dll(path, "xlive.dll")
}

/// Queues `LoadLibraryW(<this DLL>)` on the suspended child's main thread (a child of
/// our own bitness), or has the launcher inject the hook (`attach_from_outside`).
pub(super) fn inject(pi: &ProcessInformation, image: &str) -> Result<(), InjectError> {
    use windows_sys::Win32::System::Diagnostics::Debug::WriteProcessMemory;
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAllocEx, VirtualFreeEx,
    };
    use windows_sys::Win32::System::Threading::QueueUserAPC;
    let child_x86 = is_x86(pi.process).ok_or(InjectError::UnknownBitness)?;
    if child_x86 != cfg!(target_arch = "x86") || (child_x86 && needs_xlive_bypass(image)) {
        return attach_from_outside(pi);
    }
    let path = own_path().ok_or(InjectError::OwnPathUnknown)?;
    let bytes: Vec<u8> = path.iter().flat_map(|u| u.to_le_bytes()).collect();
    // SAFETY: `pi.process` is a valid suspended child process handle with `PROCESS_VM_OPERATION` access.
    let remote = unsafe {
        VirtualAllocEx(
            pi.process as _,
            std::ptr::null(),
            bytes.len(),
            MEM_COMMIT | MEM_RESERVE,
            PAGE_READWRITE,
        )
    };
    if remote.is_null() {
        return Err(InjectError::WritePath(std::io::Error::last_os_error()));
    }
    let free_remote = || {
        // SAFETY: `remote` was allocated by `VirtualAllocEx` in `pi.process` and is freed only on failure paths before APC execution.
        unsafe {
            VirtualFreeEx(pi.process as _, remote, 0, MEM_RELEASE);
        }
    };
    // SAFETY: `remote` holds at least `bytes.len()` writable bytes in `pi.process` and `bytes` is readable for `bytes.len()` bytes.
    if unsafe {
        WriteProcessMemory(
            pi.process as _,
            remote,
            bytes.as_ptr().cast(),
            bytes.len(),
            std::ptr::null_mut(),
        )
    } == 0
    {
        let err = std::io::Error::last_os_error();
        free_remote();
        return Err(InjectError::WritePath(err));
    }
    let k32 = crate::sys::win::wide("kernel32.dll");
    // SAFETY: `k32` and the procedure name are NUL-terminated; `GetModuleHandleW` returns a valid module or null.
    let Some(load) = (unsafe {
        GetProcAddress(
            GetModuleHandleW(k32.as_ptr()),
            c"LoadLibraryW".as_ptr().cast(),
        )
    }) else {
        free_remote();
        return Err(InjectError::NoLoadLibraryW);
    };
    // SAFETY: `LoadLibraryW` accepts a single pointer-sized argument (`*const u16`) matching `PAPCFUNC`'s ABI.
    let apc: unsafe extern "system" fn(usize) = unsafe { std::mem::transmute(load) };
    // SAFETY: `pi.thread` is the suspended child's main thread handle and `remote` holds a NUL-terminated UTF-16 DLL path.
    if unsafe { QueueUserAPC(Some(apc), pi.thread as _, remote as usize) } == 0 {
        let err = std::io::Error::last_os_error();
        free_remote();
        return Err(InjectError::QueueApc(err));
    }
    Ok(())
}
