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

use windows_sys::Win32::Foundation::STILL_ACTIVE;
use windows_sys::Win32::System::Diagnostics::Debug::{
    WOW64_CONTEXT, WOW64_CONTEXT_CONTROL, WOW64_CONTEXT_INTEGER, Wow64GetThreadContext,
    Wow64SetThreadContext,
};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_READWRITE, VirtualAllocEx,
    VirtualFreeEx, VirtualProtectEx,
};
use windows_sys::Win32::System::Threading::{
    GetExitCodeProcess, PROCESS_INFORMATION, ResumeThread, SuspendThread,
};

use super::launch::write_remote;
use super::{os_error, wide_bytes};

mod error;
mod pe32;

pub use error::Wow64Error;
#[cfg(test)]
use pe32::pe32_table_entry_rva;
use pe32::{
    find_load_library, hide_import, pe32_has_data_dir, read_bytes, read_u16, read_u32,
    restore_import, write_code,
};

/// How long the loader may take to reach the entry point (antivirus scans included).
const LOADER_TIMEOUT: Duration = Duration::from_secs(60);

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
        let peb_image_base_addr = ctx
            .Ebx
            .checked_add(8)
            .ok_or_else(|| Wow64Error("PE header overflow".into()))?;
        let base = read_u32(h, peb_image_base_addr)?;
        let lfanew_addr = base
            .checked_add(0x3c)
            .ok_or_else(|| Wow64Error("PE header overflow".into()))?;
        let lfanew = read_u32(h, lfanew_addr)?;
        let coff = base
            .checked_add(lfanew)
            .and_then(|a| a.checked_add(4))
            .ok_or_else(|| Wow64Error("PE header overflow".into()))?;
        let opt_size = read_u16(
            h,
            coff.checked_add(16)
                .ok_or_else(|| Wow64Error("PE header overflow".into()))?,
        )?;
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
            let num_dirs_addr = opt
                .checked_add(92)
                .ok_or_else(|| Wow64Error("PE header overflow".into()))?;
            let num_dirs = read_u32(h, num_dirs_addr)?;
            let clr_addr = opt
                .checked_add(96 + 14 * 8)
                .ok_or_else(|| Wow64Error("PE header overflow".into()))?;
            pe32_has_data_dir(opt_size, num_dirs, 14) && read_u32(h, clr_addr)? != 0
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
        VirtualFreeEx(h, path as *mut c_void, 0, MEM_RELEASE);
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
                if VirtualProtectEx(h, stub as *const c_void, 12, PAGE_EXECUTE_READ, &mut old) == 0
                    && w.is_ok()
                {
                    Err(Wow64Error(os_error("VirtualProtectEx(start stub exec)")))
                } else {
                    w
                }
            };
        parked?;
        VirtualFreeEx(h, flag_ptr, 0, MEM_RELEASE);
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
        let mut cur = 0u32;
        if VirtualProtectEx(h, entry as *const c_void, 2, old, &mut cur) == 0 {
            return Err(Wow64Error(os_error("VirtualProtectEx(entry point exec)")));
        }
        let parked = park(pi, entry, None, true);
        // Whatever happened, the game must not keep spinning on our patch.
        let restored =
            if VirtualProtectEx(h, entry as *const c_void, 2, PAGE_READWRITE, &mut cur) == 0 {
                Err(Wow64Error(os_error(
                    "VirtualProtectEx(entry point restore)",
                )))
            } else {
                let w = write_code(h, entry, &saved);
                if VirtualProtectEx(h, entry as *const c_void, 2, old, &mut cur) == 0 && w.is_ok() {
                    Err(Wow64Error(os_error(
                        "VirtualProtectEx(entry point restore exec)",
                    )))
                } else {
                    w
                }
            };
        parked?;
        restored
    }
}

/// Brief spin-yield window before falling back to sleeping in [`park`], avoiding
/// Windows' default ~15.6 ms timer quantum during fast WOW64 loader/DLL transitions
/// without burning CPU on slow antivirus scans.
const PARK_SPIN_YIELD_WINDOW: Duration = Duration::from_micros(250);
const PARK_POLL_INTERVAL: Duration = Duration::from_millis(1);

/// Returns `None` during the initial spin-yield window (caller should `yield_now`) or
/// `Some(interval)` with stepped backoff as `elapsed` grows (`1 -> 2 -> 4 -> 8 -> 16 ms`).
fn park_poll_step(elapsed: Duration) -> Option<Duration> {
    if elapsed < PARK_SPIN_YIELD_WINDOW {
        None
    } else if elapsed < Duration::from_millis(20) {
        Some(PARK_POLL_INTERVAL)
    } else if elapsed < Duration::from_millis(60) {
        Some(Duration::from_millis(2))
    } else if elapsed < Duration::from_millis(140) {
        Some(Duration::from_millis(4))
    } else if elapsed < Duration::from_millis(300) {
        Some(Duration::from_millis(8))
    } else {
        Some(Duration::from_millis(16))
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
            match park_poll_step(started.elapsed()) {
                None => thread::yield_now(),
                Some(d) => thread::sleep(d),
            }
            // When the stub sets `flag` before spinning, check it remotely before calling
            // `SuspendThread` so the game's main thread runs uninterrupted until parked.
            if let Some(f) = flag
                && !read_bytes::<1>(pi.hProcess, f).is_ok_and(|b| b.first() == Some(&1))
            {
                let mut code = 0u32;
                if GetExitCodeProcess(pi.hProcess, &mut code) != 0 && code != STILL_ACTIVE as u32 {
                    return Err(Wow64Error(format!(
                        "the game had already ended with exit code {code} ({code:#010X}) {:.1} s after it started, without stopping where PeerParty waits for it (at {at:#x}; last seen at {last:#x})",
                        started.elapsed().as_secs_f64()
                    )));
                }
                if started.elapsed() > LOADER_TIMEOUT {
                    let _ = SuspendThread(pi.hThread);
                    return Err(Wow64Error(format!(
                        "the game never reached its entry point within {} s (waited at {at:#x}; last seen at {last:#x})",
                        LOADER_TIMEOUT.as_secs()
                    )));
                }
                continue;
            }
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

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{
        LOAD_STUB_SPIN_OFFSET, PARK_POLL_INTERVAL, PARK_SPIN_YIELD_WINDOW, build_load_library_stub,
        build_resume_tail, park_poll_step, pe32_has_data_dir, pe32_table_entry_rva,
    };

    #[test]
    fn park_poll_step_yields_briefly_then_backs_off() {
        assert_eq!(park_poll_step(Duration::ZERO), None);
        assert_eq!(park_poll_step(Duration::from_micros(249)), None);
        assert_eq!(
            park_poll_step(PARK_SPIN_YIELD_WINDOW),
            Some(PARK_POLL_INTERVAL)
        );
        assert_eq!(
            park_poll_step(Duration::from_millis(19)),
            Some(PARK_POLL_INTERVAL)
        );
        assert_eq!(
            park_poll_step(Duration::from_millis(20)),
            Some(Duration::from_millis(2))
        );
        assert_eq!(
            park_poll_step(Duration::from_millis(60)),
            Some(Duration::from_millis(4))
        );
        assert_eq!(
            park_poll_step(Duration::from_millis(140)),
            Some(Duration::from_millis(8))
        );
        assert_eq!(
            park_poll_step(Duration::from_millis(300)),
            Some(Duration::from_millis(16))
        );
    }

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
