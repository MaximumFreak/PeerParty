//! Injecting a 32-bit (WOW64) game from this x64 launcher.
//!
//! 1. Point the suspended main thread's start address (eax of its first 32-bit context,
//!    which `RtlUserThreadStart` calls) at a `jmp $` (EB FE) on a page of our own, and
//!    resume the process.
//! 2. Wait until the main thread spins there. By then the loader has mapped every static
//!    import, the 32-bit kernel32 included, and run their start-ups, and the game hasn't
//!    run any code of its own.
//! 3. Find `LoadLibraryW` in the game's 32-bit kernel32 (its address differs from ours)
//!    and run it on the parked main thread via a W^X trampoline stub (preserving all
//!    registers and flags). Running `LoadLibraryW` on the main thread rather than a
//!    short-lived `CreateRemoteThread` avoids a Wine/Proton WOW64 `fls_section` /
//!    `loader_section` AB-BA deadlock when the remote thread exits while hook background
//!    threads enter `THREAD_ATTACH`.
//! 4. Patch the stub's completion spin into `popfd; popad; jmp` to the entry point. The
//!    caller resumes the main thread.
//!
//! The game's own image is never written: a DLL's start-up may read the exe's entry
//! point and act on what it finds there, and with `jmp $` written there a game quit at
//! once (code 53). Only if the start address isn't the entry point (not seen) is the
//! entry point patched instead.
//!
//! A .NET exe (one with a CLR header) is parked by its instruction pointer instead: the
//! loader starts such an exe at mscoree's `_CorExeMain`, not at the start address it
//! was given, so a stub put there was never reached: the main thread ran on without the
//! hook and was found ending (`SuspendThread` refused). The first eip, the 32-bit
//! `RtlUserThreadStart`, is where the thread goes once the loader is done: the stub goes
//! there and then jumps on to it, with the start address the loader chose still in eax.

use std::ffi::c_void;
use std::path::Path;
use std::{mem, ptr, thread, time::Duration, time::Instant};

use windows_sys::Win32::Foundation::{HANDLE, HMODULE, STILL_ACTIVE};
use windows_sys::Win32::System::Diagnostics::Debug::{
    FlushInstructionCache, ReadProcessMemory, WOW64_CONTEXT, WOW64_CONTEXT_CONTROL,
    WOW64_CONTEXT_INTEGER, Wow64GetThreadContext, Wow64SetThreadContext, WriteProcessMemory,
};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_READWRITE, VirtualAllocEx,
    VirtualFreeEx, VirtualProtectEx,
};
use windows_sys::Win32::System::ProcessStatus::{
    K32EnumProcessModulesEx, K32GetModuleBaseNameW, LIST_MODULES_32BIT,
};
use windows_sys::Win32::System::Threading::{
    GetExitCodeProcess, PROCESS_INFORMATION, ResumeThread, SuspendThread,
};

use super::launch::write_remote;
use super::{os_error, wide_bytes};

/// Error returned while parking or injecting a 32-bit (WOW64) process.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct Wow64Error(pub String);

/// How long the loader may take to reach the entry point (antivirus scans included).
const LOADER_TIMEOUT: Duration = Duration::from_secs(60);

/// Returns whether a PE32 optional header of `opt_size` bytes with `num_dirs` data
/// directories contains `DataDirectory[dir_index]` without reading past the header.
fn pe32_has_data_dir(opt_size: u16, num_dirs: u32, dir_index: u32) -> bool {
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
fn pe32_table_entry_rva(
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

/// Injects `dll` into a newly created, suspended 32-bit (WOW64) process described by `pi`.
///
/// # Safety
/// `pi.hProcess` and `pi.hThread` must be valid, open handles to a suspended WOW64 process
/// and its main thread with full memory, thread-context, and process-query access rights.
pub unsafe fn inject(
    pi: &PROCESS_INFORMATION,
    dll: &Path,
    hide_xlive: bool,
) -> Result<(), Wow64Error> {
    // SAFETY: Caller guarantees `pi` holds valid suspended WOW64 process/thread handles.
    unsafe {
        let h = pi.hProcess;
        // A new thread's ebx holds the PEB; PEB32.ImageBaseAddress is at +8.
        let mut ctx: WOW64_CONTEXT = mem::zeroed();
        ctx.ContextFlags = WOW64_CONTEXT_INTEGER | WOW64_CONTEXT_CONTROL;
        if Wow64GetThreadContext(pi.hThread, &mut ctx) == 0 {
            return Err(Wow64Error(os_error("Wow64GetThreadContext")));
        }
        let base = read_u32(h, ctx.Ebx + 8)?;
        let lfanew = read_u32(h, base + 0x3c)?;
        let coff = base
            .checked_add(lfanew)
            .and_then(|a| a.checked_add(4))
            .ok_or_else(|| Wow64Error("PE header overflow".into()))?;
        let opt_size = read_u16(h, coff + 16)?;
        if opt_size < 20 {
            return Err(Wow64Error("PE optional header too short".into()));
        }
        let opt = coff
            .checked_add(20)
            .ok_or_else(|| Wow64Error("PE header overflow".into()))?;
        // AddressOfEntryPoint: signature (4) + file header (20) + 16.
        let entry = base
            .checked_add(read_u32(
                h,
                opt.checked_add(16)
                    .ok_or_else(|| Wow64Error("PE header overflow".into()))?,
            )?)
            .ok_or_else(|| Wow64Error("PE entry point overflow".into()))?;
        // PE32 data directories start 96 bytes into the optional header (24 bytes in);
        // the CLR header is the 15th (index 14). Check SizeOfOptionalHeader and
        // NumberOfRvaAndSizes so minimal PE32 binaries don't read section headers as CLR.
        let managed = if opt_size >= 96 && read_u16(h, opt)? == 0x10b {
            let num_dirs = read_u32(h, opt + 92)?;
            pe32_has_data_dir(opt_size, num_dirs, 14) && read_u32(h, opt + 96 + 14 * 8)? != 0
        } else {
            false
        };

        // When xlive.dll is absent from disk, hide its static import descriptor while
        // the loader maps the remaining imports so it doesn't abort with 0xC0000135,
        // then restore the descriptor before loading the hook DLL.
        let hidden = if hide_xlive {
            hide_import(h, base, lfanew, "xlive.dll")?
        } else {
            None
        };

        let parked = if managed {
            crate::launch::shell_note(
                "the game is a 32-bit .NET program: PeerParty attaches before its runtime starts",
            );
            park_on_stub(pi, &mut ctx, Start::Eip)
        } else if ctx.Eax == entry {
            park_on_stub(pi, &mut ctx, Start::Eax)
        } else {
            crate::launch::shell_note(&format!(
                "the game's start address ({:#x}) isn't its entry point ({entry:#x}): attaching at the entry point",
                ctx.Eax
            ));
            park_on_entry(pi, entry)
        };
        if let Some(h_imp) = hidden {
            let restored = restore_import(h, &h_imp);
            parked?;
            restored?;
        } else {
            parked?;
        }

        let load_library = find_load_library(h)?;
        let path = write_remote(pi, &wide_bytes(dll.as_os_str())).map_err(|e| Wow64Error(e.0))?;
        let module = call_load_library_on_main_thread(pi, load_library, path as u32)?;
        if module == 0 {
            return Err(Wow64Error(format!(
                "the game could not load {}",
                dll.display()
            )));
        }
        Ok(())
    }
}

/// Byte offset of the completion `jmp $` spin instruction inside [`build_load_library_stub`].
const LOAD_STUB_SPIN_OFFSET: u32 = 26;

/// Builds a 32-bit x86 trampoline that preserves all GPRs and EFLAGS, invokes
/// `LoadLibraryW(path)` (`stdcall`), stores the returned `HMODULE` at `result_addr`,
/// sets `done_addr` to `1`, and spins at offset [`LOAD_STUB_SPIN_OFFSET`].
fn build_load_library_stub(
    load_library: u32,
    path: u32,
    result_addr: u32,
    done_addr: u32,
) -> [u8; 28] {
    let mut code = [0u8; 28];
    code[0] = 0x60; // pushad
    code[1] = 0x9C; // pushfd
    code[2] = 0x68; // push imm32 (path)
    code[3..7].copy_from_slice(&path.to_le_bytes());
    code[7] = 0xB8; // mov eax, imm32 (LoadLibraryW)
    code[8..12].copy_from_slice(&load_library.to_le_bytes());
    code[12] = 0xFF; // call eax
    code[13] = 0xD0;
    code[14] = 0xA3; // mov dword ptr [result_addr], eax
    code[15..19].copy_from_slice(&result_addr.to_le_bytes());
    code[19] = 0xC6; // mov byte ptr [done_addr], 1
    code[20] = 0x05;
    code[21..25].copy_from_slice(&done_addr.to_le_bytes());
    code[25] = 0x01;
    code[26] = 0xEB; // spin: jmp spin
    code[27] = 0xFE;
    code
}

/// Builds the 7-byte tail (`popfd; popad; jmp resume_eip`) patched over the spin at
/// `stub_addr + LOAD_STUB_SPIN_OFFSET` once `LoadLibraryW` completes.
fn build_resume_tail(stub_addr: u32, resume_eip: u32) -> [u8; 7] {
    let jmp_next = stub_addr.wrapping_add(LOAD_STUB_SPIN_OFFSET + 7);
    let rel = resume_eip.wrapping_sub(jmp_next);
    let mut tail = [0u8; 7];
    tail[0] = 0x9D; // popfd
    tail[1] = 0x61; // popad
    tail[2] = 0xE9; // jmp rel32
    tail[3..7].copy_from_slice(&rel.to_le_bytes());
    tail
}

/// Runs `LoadLibraryW(path)` on the parked 32-bit main thread, leaving it suspended and
/// poised to restore registers/flags and jump back to its previous `Eip`.
///
/// # Safety
/// `pi` must hold valid handles to a WOW64 process whose main thread is currently suspended
/// after static-import initialization; `load_library` and `path` must be valid 32-bit
/// addresses in `pi.hProcess`.
unsafe fn call_load_library_on_main_thread(
    pi: &PROCESS_INFORMATION,
    load_library: u32,
    path: u32,
) -> Result<u32, Wow64Error> {
    // SAFETY: Caller guarantees `pi` is a valid suspended WOW64 process/thread and
    // `load_library`/`path` are valid 32-bit addresses in `pi.hProcess`.
    unsafe {
        let h = pi.hProcess;
        let mut ctx: WOW64_CONTEXT = mem::zeroed();
        ctx.ContextFlags = WOW64_CONTEXT_CONTROL;
        if Wow64GetThreadContext(pi.hThread, &mut ctx) == 0 {
            return Err(Wow64Error(os_error("Wow64GetThreadContext(load stub)")));
        }
        let resume_eip = ctx.Eip;

        let data_ptr = VirtualAllocEx(h, ptr::null(), 8, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
        let stub_ptr = VirtualAllocEx(h, ptr::null(), 64, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
        let free_allocs = |data_p: *mut c_void, stub_p: *mut c_void| {
            if !data_p.is_null() {
                VirtualFreeEx(h, data_p, 0, MEM_RELEASE);
            }
            if !stub_p.is_null() {
                VirtualFreeEx(h, stub_p, 0, MEM_RELEASE);
            }
        };
        if data_ptr.is_null() || stub_ptr.is_null() {
            let err = Wow64Error(os_error("VirtualAllocEx(load stub)"));
            free_allocs(data_ptr, stub_ptr);
            return Err(err);
        }
        let (data_addr, stub_addr) = (data_ptr as usize as u32, stub_ptr as usize as u32);
        let result_addr = data_addr;
        let done_addr = data_addr + 4;
        let spin_addr = stub_addr + LOAD_STUB_SPIN_OFFSET;

        let code = build_load_library_stub(load_library, path, result_addr, done_addr);
        if let Err(e) = write_code(h, stub_addr, &code) {
            free_allocs(data_ptr, stub_ptr);
            return Err(e);
        }
        let mut old = 0u32;
        if VirtualProtectEx(h, stub_ptr, 64, PAGE_EXECUTE_READ, &mut old) == 0 {
            let err = Wow64Error(os_error("VirtualProtectEx(load stub exec)"));
            free_allocs(data_ptr, stub_ptr);
            return Err(err);
        }

        ctx.Eip = stub_addr;
        if Wow64SetThreadContext(pi.hThread, &ctx) == 0 {
            let err = Wow64Error(os_error("Wow64SetThreadContext(load stub)"));
            free_allocs(data_ptr, stub_ptr);
            return Err(err);
        }

        let parked = park(pi, spin_addr, Some(done_addr), false);
        let tail = build_resume_tail(stub_addr, resume_eip);
        let released = if VirtualProtectEx(h, stub_ptr, 64, PAGE_READWRITE, &mut old) == 0 {
            Err(Wow64Error(os_error("VirtualProtectEx(load stub write)")))
        } else {
            let w = write_code(h, spin_addr, &tail);
            if VirtualProtectEx(h, stub_ptr, 64, PAGE_EXECUTE_READ, &mut old) == 0 && w.is_ok() {
                Err(Wow64Error(os_error("VirtualProtectEx(load stub exec)")))
            } else {
                w
            }
        };
        if let Err(e) = parked {
            // Keep `data_ptr` mapped like `stub_ptr`: if `park` timed out while `LoadLibraryW`
            // was still running, the stub will still write `result_addr` and `done_addr` when
            // it returns (e.g. if the caller honors `--keep-suspended`).
            return Err(Wow64Error(format!(
                "LoadLibraryW in the game did not finish: {e}"
            )));
        }
        released?;
        let module = read_u32(h, result_addr);
        VirtualFreeEx(h, data_ptr, 0, MEM_RELEASE);
        module
    }
}

/// Which register of the main thread's first context the stub takes the place of.
#[derive(Clone, Copy)]
enum Start {
    /// The start address `RtlUserThreadStart` calls (a native exe's entry point).
    Eax,
    /// `RtlUserThreadStart` itself (a .NET exe, whose start address the loader replaces).
    Eip,
}

/// Starts the main thread on a `jmp $` of our own and parks it there; then makes that a
/// `jmp` to what the register held, so it carries on exactly as it would have. Keeps the
/// stub strictly W^X (`PAGE_READWRITE` while writing, `PAGE_EXECUTE_READ` while
/// executing).
///
/// The stub sets a flag before it spins: a thread that hasn't run yet reads back the
/// eip it was given, so with the stub at eip, eip alone said "parked" before the loader
/// had run.
/// # Safety
/// `pi` must hold valid suspended WOW64 process/thread handles and `ctx` must be the thread's
/// current WOW64 context.
unsafe fn park_on_stub(
    pi: &PROCESS_INFORMATION,
    ctx: &mut WOW64_CONTEXT,
    start: Start,
) -> Result<(), Wow64Error> {
    // SAFETY: Caller guarantees `pi` and `ctx` are valid for a suspended WOW64 process/thread.
    unsafe {
        let h = pi.hProcess;
        let flag_ptr = VirtualAllocEx(h, ptr::null(), 4, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
        let stub_ptr = VirtualAllocEx(h, ptr::null(), 12, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
        let free_allocs = |flag_p: *mut c_void, stub_p: *mut c_void| {
            if !flag_p.is_null() {
                VirtualFreeEx(h, flag_p, 0, MEM_RELEASE);
            }
            if !stub_p.is_null() {
                VirtualFreeEx(h, stub_p, 0, MEM_RELEASE);
            }
        };
        if flag_ptr.is_null() || stub_ptr.is_null() {
            let err = Wow64Error(os_error("VirtualAllocEx(start stub)"));
            free_allocs(flag_ptr, stub_ptr);
            return Err(err);
        }
        // A WOW64 process's memory is all below 4 GB.
        let (flag, stub) = (flag_ptr as usize as u32, stub_ptr as usize as u32);
        // mov byte ptr [flag], 1; spin: jmp spin
        let mut code = [0xC6, 0x05, 0, 0, 0, 0, 0x01, 0xEB, 0xFE];
        code[2..6].copy_from_slice(&flag.to_le_bytes());
        let spin = stub + 7;
        if let Err(e) = write_code(h, stub, &code) {
            free_allocs(flag_ptr, stub_ptr);
            return Err(e);
        }
        let mut old = 0u32;
        if VirtualProtectEx(h, stub as *const c_void, 12, PAGE_EXECUTE_READ, &mut old) == 0 {
            let err = Wow64Error(os_error("VirtualProtectEx(start stub exec)"));
            free_allocs(flag_ptr, stub_ptr);
            return Err(err);
        }
        let target = match start {
            Start::Eax => mem::replace(&mut ctx.Eax, stub),
            Start::Eip => mem::replace(&mut ctx.Eip, stub),
        };
        if Wow64SetThreadContext(pi.hThread, ctx) == 0 {
            let err = Wow64Error(os_error("Wow64SetThreadContext"));
            free_allocs(flag_ptr, stub_ptr);
            return Err(err);
        }
        let parked = park(pi, spin, Some(flag), true);
        // Whatever happened, the game must not keep spinning on our stub.
        let mut jump = [0xE9, 0, 0, 0, 0];
        jump[1..].copy_from_slice(&target.wrapping_sub(spin + 5).to_le_bytes());
        let released =
            if VirtualProtectEx(h, stub as *const c_void, 12, PAGE_READWRITE, &mut old) == 0 {
                Err(Wow64Error(os_error("VirtualProtectEx(start stub write)")))
            } else {
                let w = write_code(h, spin, &jump);
                VirtualProtectEx(h, stub as *const c_void, 12, PAGE_EXECUTE_READ, &mut old);
                w
            };
        parked?;
        released
    }
}

/// Patches the entry point with `jmp $`, parks the main thread there, and puts the
/// entry bytes back (strict W^X: never writable and executable at the same time).
///
/// # Safety
/// `pi` must hold valid suspended WOW64 process/thread handles and `entry` must be the mapped
/// image's executable entry point address.
unsafe fn park_on_entry(pi: &PROCESS_INFORMATION, entry: u32) -> Result<(), Wow64Error> {
    // SAFETY: Caller guarantees `pi` is valid and `entry` points into the target's executable image.
    unsafe {
        let h = pi.hProcess;
        let saved = read_bytes::<2>(h, entry)?;
        let mut old = 0u32;
        if VirtualProtectEx(h, entry as *const c_void, 2, PAGE_READWRITE, &mut old) == 0 {
            return Err(Wow64Error(os_error("VirtualProtectEx(entry point)")));
        }
        write_code(h, entry, &[0xEB, 0xFE])?;
        if VirtualProtectEx(h, entry as *const c_void, 2, old, &mut old) == 0 {
            return Err(Wow64Error(os_error("VirtualProtectEx(entry point exec)")));
        }
        let parked = park(pi, entry, None, true);
        // Whatever happened, the game must not keep spinning on our patch.
        let mut cur = 0u32;
        let restored =
            if VirtualProtectEx(h, entry as *const c_void, 2, PAGE_READWRITE, &mut cur) == 0 {
                Err(Wow64Error(os_error(
                    "VirtualProtectEx(entry point restore)",
                )))
            } else {
                let w = write_code(h, entry, &saved);
                VirtualProtectEx(h, entry as *const c_void, 2, old, &mut cur);
                w
            };
        parked?;
        restored
    }
}

/// Resumes the main thread and suspends it again once it spins on the `jmp $` at `at`
/// (and has set `flag`, when given).
///
/// # Safety
/// `pi` must hold valid WOW64 process/thread handles and `at` must be a reachable `jmp $` stub.
unsafe fn park(
    pi: &PROCESS_INFORMATION,
    at: u32,
    flag: Option<u32>,
    log_park: bool,
) -> Result<(), Wow64Error> {
    // SAFETY: Caller guarantees `pi` holds valid handles and `at` (and optional `flag`) are valid.
    unsafe {
        let started = Instant::now();
        if ResumeThread(pi.hThread) == u32::MAX {
            return Err(Wow64Error(os_error("ResumeThread")));
        }
        let mut last = 0u32;
        loop {
            thread::sleep(Duration::from_millis(2));
            if SuspendThread(pi.hThread) == u32::MAX {
                // An ending thread can't be suspended (access denied): the thread ran
                // past the stub, so the game started without the hook, and has quit.
                let why = os_error("SuspendThread");
                let mut code = 0u32;
                let ended =
                    GetExitCodeProcess(pi.hProcess, &mut code) != 0 && code != STILL_ACTIVE as u32;
                let state = if ended {
                    format!("the game had already ended with exit code {code} ({code:#010X})")
                } else {
                    "the game's main thread was ending".into()
                };
                return Err(Wow64Error(format!(
                    "{why}: {state} {:.1} s after it started, without stopping where PeerParty waits for it (at {at:#x}; last seen at {last:#x})",
                    started.elapsed().as_secs_f64()
                )));
            }
            let mut ctx: WOW64_CONTEXT = mem::zeroed();
            ctx.ContextFlags = WOW64_CONTEXT_CONTROL;
            if Wow64GetThreadContext(pi.hThread, &mut ctx) != 0 {
                if ctx.Eip == at
                    && flag.is_none_or(|f| read_bytes::<1>(pi.hProcess, f).is_ok_and(|b| b[0] == 1))
                {
                    if log_park {
                        crate::launch::shell_note(&format!(
                            "the game's main thread stopped for the hook after {:.2} s",
                            started.elapsed().as_secs_f64()
                        ));
                    }
                    return Ok(());
                }
                last = ctx.Eip;
            }
            if started.elapsed() > LOADER_TIMEOUT {
                // Keep pi.hThread suspended: callers restore patched code before terminating
                // or honoring --keep-suspended.
                return Err(Wow64Error(format!(
                    "the game never reached its entry point within {} s (waited at {at:#x}; last seen at {last:#x})",
                    LOADER_TIMEOUT.as_secs()
                )));
            }
            if ResumeThread(pi.hThread) == u32::MAX {
                return Err(Wow64Error(os_error("ResumeThread")));
            }
        }
    }
}

/// `LoadLibraryW` in the game's 32-bit kernel32, or kernelbase if kernel32 forwards it.
///
/// # Safety
/// `h` must be a valid process handle with module-enumeration and memory-read access to a WOW64 process.
unsafe fn find_load_library(h: HANDLE) -> Result<u32, Wow64Error> {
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
                n == want.len() && buf[..n].iter().zip(want.bytes()).all(eq)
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

/// Address of a code export of a PE32 image mapped in the game, or `None` for a
/// forwarder or a missing name.
///
/// # Safety
/// `h` must be a valid process handle with read access, and `base` must point to a mapped PE32 image.
unsafe fn export32(h: HANDLE, base: u32, name: &str) -> Result<Option<u32>, Wow64Error> {
    // SAFETY: Caller guarantees `h` is valid and `base` is a mapped PE32 image in that process.
    unsafe {
        let lfanew = read_u32(h, base + 0x3c)?;
        let coff = base
            .checked_add(lfanew)
            .and_then(|a| a.checked_add(4))
            .ok_or_else(|| Wow64Error("PE header overflow".into()))?;
        let opt_size = read_u16(h, coff + 16)?;
        let opt = coff
            .checked_add(20)
            .ok_or_else(|| Wow64Error("PE header overflow".into()))?;
        if opt_size < 96 || read_u16(h, opt)? != 0x10b {
            return Err(Wow64Error("32-bit kernel32 isn't PE32".into()));
        }
        let num_dirs = read_u32(h, opt + 92)?;
        if !pe32_has_data_dir(opt_size, num_dirs, 0) {
            return Ok(None);
        }
        let image_size = read_u32(h, opt + 56)?;
        // PE32 data directories start at +96; the export directory is the first.
        let export_rva = read_u32(h, opt + 96)?;
        let export_size = read_u32(h, opt + 100)?;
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
        let n_funcs = read_u32(h, dir + 20)?;
        let n_names = read_u32(h, dir + 24)?;
        let funcs_rva = read_u32(h, dir + 28)?;
        let names_rva = read_u32(h, dir + 32)?;
        let ords_rva = read_u32(h, dir + 36)?;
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
unsafe fn read_bytes<const N: usize>(h: HANDLE, addr: u32) -> Result<[u8; N], Wow64Error> {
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
unsafe fn read_u32(h: HANDLE, addr: u32) -> Result<u32, Wow64Error> {
    // SAFETY: Caller guarantees `h` is valid for `PROCESS_VM_READ`.
    unsafe { read_bytes::<4>(h, addr).map(u32::from_le_bytes) }
}

/// # Safety
/// `h` must be a valid process handle with `PROCESS_VM_READ` access.
unsafe fn read_u16(h: HANDLE, addr: u32) -> Result<u16, Wow64Error> {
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

struct HiddenImport {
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
unsafe fn hide_import(
    h: HANDLE,
    base: u32,
    lfanew: u32,
    dll_name: &str,
) -> Result<Option<HiddenImport>, Wow64Error> {
    // SAFETY: Caller guarantees `h` is a valid suspended process handle with VM read/write/op
    // access and `base`/`lfanew` point to its PE32 headers; `saved` is sized to `len` and
    // page protections are restored after each write.
    unsafe {
        let coff = base
            .checked_add(lfanew)
            .and_then(|a| a.checked_add(4))
            .ok_or_else(|| Wow64Error("PE header overflow".into()))?;
        let opt_size = read_u16(h, coff + 16)?;
        let opt = coff
            .checked_add(20)
            .ok_or_else(|| Wow64Error("PE header overflow".into()))?;
        if opt_size < 96 || read_u16(h, opt)? != 0x10b {
            return Ok(None);
        }
        let num_dirs = read_u32(h, opt + 92)?;
        if !pe32_has_data_dir(opt_size, num_dirs, 1) {
            return Ok(None);
        }
        let imp_rva = read_u32(h, opt + 96 + 8)?;
        if imp_rva == 0 {
            return Ok(None);
        }
        let imp_base = base
            .checked_add(imp_rva)
            .ok_or_else(|| Wow64Error("import table overflow".into()))?;
        let mut matches = Vec::new();
        let mut end = None;
        for i in 0..256u32 {
            let Some(desc) = imp_base.checked_add(i * 20) else {
                break;
            };
            let name_rva = read_u32(h, desc + 12)?;
            if name_rva == 0 {
                end = Some(i);
                break;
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
        let addr = imp_base + first * 20;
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
            if !matches.contains(&idx) {
                let off = (idx - first) as usize * 20;
                patched.extend_from_slice(&saved[off..off + 20]);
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
            let b_addr = opt + 96 + 11 * 8;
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
unsafe fn restore_import(h: HANDLE, hidden: &HiddenImport) -> Result<(), Wow64Error> {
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
unsafe fn write_code(h: HANDLE, addr: u32, bytes: &[u8]) -> Result<(), Wow64Error> {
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

#[cfg(test)]
mod tests {
    use super::{
        LOAD_STUB_SPIN_OFFSET, build_load_library_stub, build_resume_tail, pe32_has_data_dir,
        pe32_table_entry_rva,
    };

    #[test]
    fn load_library_stub_and_resume_tail_encode_valid_x86_sequence() {
        let stub = build_load_library_stub(0x7654_3210, 0x0040_1000, 0x0050_0000, 0x0050_0004);
        assert_eq!(stub[0], 0x60); // pushad
        assert_eq!(stub[1], 0x9C); // pushfd
        assert_eq!(stub[2], 0x68); // push path
        assert_eq!(&stub[3..7], &0x0040_1000u32.to_le_bytes());
        assert_eq!(stub[7], 0xB8); // mov eax, LoadLibraryW
        assert_eq!(&stub[8..12], &0x7654_3210u32.to_le_bytes());
        assert_eq!(&stub[12..14], &[0xFF, 0xD0]); // call eax
        assert_eq!(stub[14], 0xA3); // mov [result], eax
        assert_eq!(&stub[15..19], &0x0050_0000u32.to_le_bytes());
        assert_eq!(&stub[19..21], &[0xC6, 0x05]); // mov byte ptr [done], 1
        assert_eq!(&stub[21..25], &0x0050_0004u32.to_le_bytes());
        assert_eq!(stub[25], 0x01);
        assert_eq!(
            &stub[LOAD_STUB_SPIN_OFFSET as usize..LOAD_STUB_SPIN_OFFSET as usize + 2],
            &[0xEB, 0xFE]
        );

        let stub_addr = 0x0100_0000u32;
        let resume_eip = 0x0100_0100u32;
        let tail = build_resume_tail(stub_addr, resume_eip);
        assert_eq!(tail[0], 0x9D); // popfd
        assert_eq!(tail[1], 0x61); // popad
        assert_eq!(tail[2], 0xE9); // jmp rel32
        let rel = u32::from_le_bytes([tail[3], tail[4], tail[5], tail[6]]);
        let jmp_next = stub_addr.wrapping_add(LOAD_STUB_SPIN_OFFSET + 7);
        assert_eq!(jmp_next.wrapping_add(rel), resume_eip);
    }

    #[test]
    fn pe32_data_dir_bounds_reject_short_or_truncated_headers() {
        // Standard PE32 optional header (224 bytes = 96 + 16 * 8) with 16 data directories.
        assert!(pe32_has_data_dir(224, 16, 0));
        assert!(pe32_has_data_dir(224, 16, 1));
        assert!(pe32_has_data_dir(224, 16, 11));
        assert!(pe32_has_data_dir(224, 16, 14));
        assert!(!pe32_has_data_dir(224, 16, 16));

        // Minimal native PE32 with only Export + Import directories (NumberOfRvaAndSizes = 2)
        // must not read directory 14 (CLR header) past the end of the optional header.
        assert!(pe32_has_data_dir(112, 2, 0));
        assert!(pe32_has_data_dir(112, 2, 1));
        assert!(!pe32_has_data_dir(112, 2, 11));
        assert!(!pe32_has_data_dir(112, 2, 14));

        // Inflated NumberOfRvaAndSizes with a smaller SizeOfOptionalHeader must still be rejected.
        assert!(!pe32_has_data_dir(96, 16, 0));
        assert!(!pe32_has_data_dir(112, 16, 14));
        assert!(!pe32_has_data_dir(215, 16, 14));
        assert!(pe32_has_data_dir(216, 16, 14));

        // Overflow safety on extreme directory indices.
        assert!(!pe32_has_data_dir(u16::MAX, u32::MAX, u32::MAX));
    }

    #[test]
    fn pe32_table_entry_bounds_reject_overflow_and_oob() {
        assert_eq!(pe32_table_entry_rva(0x1000, 0, 4, 0x1004), Some(0x1000));
        assert_eq!(pe32_table_entry_rva(0x1000, 1, 4, 0x1004), None);
        assert_eq!(pe32_table_entry_rva(0x1000, 3, 2, 0x1008), Some(0x1006));
        assert_eq!(pe32_table_entry_rva(0x1000, 3, 2, 0x1007), None);
        assert_eq!(
            pe32_table_entry_rva(0x1000, u32::MAX / 2, 4, u32::MAX),
            None
        );
        assert_eq!(pe32_table_entry_rva(u32::MAX - 2, 0, 4, u32::MAX), None);
    }
}
