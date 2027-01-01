//! Why a game ended: a process exit with a non-zero code (`ExitProcess` and the C
//! runtime's `exit` / `abort` reach ntdll's `RtlExitUserProcess`; `TerminateProcess` on
//! itself goes through kernelbase) is logged with the code and the modules on the
//! caller's stack, so an `abort()` deep in a game (exit code 3, no crash dump) still
//! says where it came from. The exit also lets the network layer and a split-screen
//! copy's Unreal settings (saves/screen_ini.rs) finish up.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::log;
use crate::sys::detour::DetourSlot;
use crate::sys::win::LastErrorGuard;

type Terminate = unsafe extern "system" fn(usize, u32) -> i32;
type SetUnhandledFilter = unsafe extern "system" fn(usize) -> usize;
type UnhandledFilter = unsafe extern "system" fn(
    *const windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_POINTERS,
) -> i32;

const EXCEPTION_ACCESS_VIOLATION: u32 = 0xC000_0005;
const EXCEPTION_IN_PAGE_ERROR: u32 = 0xC000_0006;

struct ExitLogHooks {
    exit: DetourSlot<unsafe extern "system" fn(u32)>,
    terminate: DetourSlot<Terminate>,
    set_filter: DetourSlot<SetUnhandledFilter>,
}

impl ExitLogHooks {
    const fn new() -> Self {
        Self {
            exit: DetourSlot::new(),
            terminate: DetourSlot::new(),
            set_filter: DetourSlot::new(),
        }
    }
}

static HOOKS: ExitLogHooks = ExitLogHooks::new();
static FILTER_INSTALLED: AtomicBool = AtomicBool::new(false);
static LOGGING_CRASH: AtomicBool = AtomicBool::new(false);
static PREV_FILTER: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn attach(kernelbase: &[crate::sys::pe::Export]) -> usize {
    let mut n = 0;
    let ntdll = crate::sys::win::wide("ntdll.dll");
    // SAFETY: `ntdll` is a NUL-terminated UTF-16 module name live for the call.
    let m = unsafe { windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(ntdll.as_ptr()) };
    // SAFETY: `m` is the loaded `ntdll.dll` handle (or null, which `GetProcAddress` rejects), and
    // the symbol name is a static NUL-terminated C string.
    if let Some(f) = unsafe {
        windows_sys::Win32::System::LibraryLoader::GetProcAddress(
            m,
            c"RtlExitUserProcess".as_ptr().cast(),
        )
    } {
        // It never returns; declared returning nothing so the detour can carry on to it.
        // SAFETY: `RtlExitUserProcess` has the `extern "system" fn(u32)` ABI.
        let target: unsafe extern "system" fn(u32) = unsafe { std::mem::transmute(f) };
        n += arm(
            &HOOKS.exit,
            target,
            exit_hook as unsafe extern "system" fn(u32),
        );
    }
    if let Some(e) = kernelbase.iter().find(|e| e.name == "TerminateProcess") {
        // SAFETY: `TerminateProcess` matches the `Terminate` signature.
        let target: Terminate = unsafe { std::mem::transmute(e.addr) };
        n += arm(&HOOKS.terminate, target, terminate_hook as Terminate);
    }
    if !FILTER_INSTALLED.swap(true, Ordering::AcqRel) {
        let armed = if let Some(e) = kernelbase
            .iter()
            .find(|e| e.name == "SetUnhandledExceptionFilter")
        {
            // SAFETY: `SetUnhandledExceptionFilter` matches the `SetUnhandledFilter` signature.
            let target: SetUnhandledFilter = unsafe { std::mem::transmute(e.addr) };
            arm(
                &HOOKS.set_filter,
                target,
                set_unhandled_exception_filter_hook as SetUnhandledFilter,
            )
        } else {
            0
        };
        n += armed;

        let self_addr = unhandled_exception_filter as UnhandledFilter as usize;
        let prev_addr = if armed > 0 {
            HOOKS
                .set_filter
                // SAFETY: Calling the saved original `SetUnhandledExceptionFilter` with our valid
                // `extern "system"` filter function pointer.
                .call_or(0, |h| unsafe { h.call(self_addr) })
        } else {
            // SAFETY: Installing our valid `extern "system"` unhandled exception filter.
            unsafe {
                windows_sys::Win32::System::Diagnostics::Debug::SetUnhandledExceptionFilter(Some(
                    unhandled_exception_filter,
                ))
            }
            .map_or(0, |p| p as usize)
        };
        if prev_addr != 0 && prev_addr != self_addr {
            let _ = PREV_FILTER.compare_exchange(0, prev_addr, Ordering::AcqRel, Ordering::Acquire);
        }
    }
    n
}

fn arm<T>(cell: &DetourSlot<T>, target: T, detour: T) -> usize
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    usize::from(cell.arm(target, detour, "exitlog:", "exit"))
}

/// "module+offset" for an address, or the raw hex address if no module owns it.
fn format_addr(addr: usize) -> String {
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        GetModuleFileNameW, GetModuleHandleExW,
    };
    let mut m = std::ptr::null_mut();
    // SAFETY: With `FROM_ADDRESS | UNCHANGED_REFCOUNT`, `addr` is treated as an opaque address
    // and `m` is a valid out-parameter.
    let ok = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            addr as *const u16,
            &mut m,
        )
    };
    if ok == 0 {
        return format!("{addr:#x}");
    }
    let mut buf = [0u16; 260];
    // SAFETY: `m` is a valid module handle from `GetModuleHandleExW`, and `buf` has length
    // `buf.len()`.
    let len = unsafe { GetModuleFileNameW(m, buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if len == 0 {
        return format!("{addr:#x}");
    }
    let path = String::from_utf16_lossy(buf.get(..len.min(buf.len())).unwrap_or(&buf));
    let name = path.rsplit('\\').next().unwrap_or(&path);
    format!("{name}+{:#x}", addr.saturating_sub(m as usize))
}

/// "module+offset" for each return address on the caller's stack.
fn stack() -> String {
    let mut frames = [std::ptr::null_mut(); 40];
    // SAFETY: `frames` is a writable slice of `frames.len()` pointers; hash output is null.
    let n = unsafe {
        windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace(
            2,
            frames.len() as u32,
            frames.as_mut_ptr(),
            std::ptr::null_mut(),
        )
    } as usize;
    let mut out = Vec::with_capacity(n);
    for &f in frames.iter().take(n) {
        out.push(format_addr(f as usize));
    }
    out.join(" < ")
}

fn format_access(code: u32, params: &[usize]) -> String {
    if code != EXCEPTION_ACCESS_VIOLATION && code != EXCEPTION_IN_PAGE_ERROR {
        return String::new();
    }
    let &[p0, p1, ..] = params else {
        return String::new();
    };
    let op = match p0 {
        0 => "read",
        1 => "write",
        8 => "exec",
        other => return format!(" (op={other} addr={:#x})", p1),
    };
    format!(" ({op} at {:#x})", p1)
}

fn format_hex_bytes(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 3);
    for (i, b) in bytes.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        use std::fmt::Write;
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Reads up to 16 bytes at `addr` only when `VirtualQuery` confirms the memory is committed
/// and readable, and copies via `ReadProcessMemory` so a race or in-page I/O error never
/// triggers a secondary fault inside the crash handler.
fn read_code_bytes(addr: usize) -> String {
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
        PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_NOACCESS, PAGE_READONLY, PAGE_READWRITE,
        PAGE_WRITECOPY, VirtualQuery,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    if addr == 0 {
        return String::new();
    }
    // SAFETY: `MEMORY_BASIC_INFORMATION` is a plain Win32 struct valid when zero-initialized.
    let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: `addr` is non-zero and `mbi` is a writable output buffer of its exact size.
    let queried = unsafe {
        VirtualQuery(
            addr as *const core::ffi::c_void,
            &mut mbi,
            std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
        )
    };
    if queried == 0 || mbi.State != MEM_COMMIT {
        return String::new();
    }
    let readable = PAGE_READONLY
        | PAGE_READWRITE
        | PAGE_WRITECOPY
        | PAGE_EXECUTE_READ
        | PAGE_EXECUTE_READWRITE
        | PAGE_EXECUTE_WRITECOPY;
    if (mbi.Protect & (PAGE_NOACCESS | PAGE_GUARD)) != 0 || (mbi.Protect & readable) == 0 {
        return String::new();
    }
    let region_start = mbi.BaseAddress as usize;
    let region_end = region_start.saturating_add(mbi.RegionSize);
    if addr < region_start || addr >= region_end {
        return String::new();
    }
    let avail = (region_end - addr).min(16);
    if avail == 0 {
        return String::new();
    }
    let mut buf = [0u8; 16];
    let mut read = 0usize;
    // SAFETY: `GetCurrentProcess` returns the current process pseudo-handle, `addr` lies in a
    // committed readable region of at least `avail` bytes, and `buf` has length >= `avail`.
    let ok = unsafe {
        ReadProcessMemory(
            GetCurrentProcess(),
            addr as *const core::ffi::c_void,
            buf.as_mut_ptr() as *mut core::ffi::c_void,
            avail,
            &mut read,
        )
    };
    if ok == 0 || read == 0 {
        return String::new();
    }
    format!(
        " bytes=[{}]",
        format_hex_bytes(buf.get(..read.min(buf.len())).unwrap_or(&buf))
    )
}

#[cfg(target_arch = "x86_64")]
fn format_regs(ctx: *const windows_sys::Win32::System::Diagnostics::Debug::CONTEXT) -> String {
    if ctx.is_null() {
        return String::new();
    }
    // SAFETY: `ctx` is non-null and points to the valid exception `CONTEXT` provided by Windows.
    let c = unsafe { &*ctx };
    format!(
        " rip={:#x} rsp={:#x} rbp={:#x} rax={:#x} rbx={:#x} rcx={:#x} rdx={:#x} rsi={:#x} rdi={:#x} r8={:#x} r9={:#x} r10={:#x} r11={:#x} r12={:#x} r13={:#x} r14={:#x} r15={:#x}",
        c.Rip,
        c.Rsp,
        c.Rbp,
        c.Rax,
        c.Rbx,
        c.Rcx,
        c.Rdx,
        c.Rsi,
        c.Rdi,
        c.R8,
        c.R9,
        c.R10,
        c.R11,
        c.R12,
        c.R13,
        c.R14,
        c.R15,
    )
}

#[cfg(target_arch = "x86")]
fn format_regs(ctx: *const windows_sys::Win32::System::Diagnostics::Debug::CONTEXT) -> String {
    if ctx.is_null() {
        return String::new();
    }
    // SAFETY: `ctx` is non-null and points to the valid exception `CONTEXT` provided by Windows.
    let c = unsafe { &*ctx };
    format!(
        " eip={:#x} esp={:#x} ebp={:#x} eax={:#x} ebx={:#x} ecx={:#x} edx={:#x} esi={:#x} edi={:#x}",
        c.Eip, c.Esp, c.Ebp, c.Eax, c.Ebx, c.Ecx, c.Edx, c.Esi, c.Edi,
    )
}

#[cfg(not(any(target_arch = "x86_64", target_arch = "x86")))]
fn format_regs(_ctx: *const windows_sys::Win32::System::Diagnostics::Debug::CONTEXT) -> String {
    String::new()
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn unhandled_exception_filter(
        info: *const windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_POINTERS,
    ) -> i32 {
        if !LOGGING_CRASH.swap(true, Ordering::AcqRel) && !info.is_null() {
            // SAFETY: `info` was just checked to be non-null and is supplied by the OS dispatcher.
            let rec = unsafe { (*info).ExceptionRecord };
            // SAFETY: `info` was just checked to be non-null and is supplied by the OS dispatcher.
            let ctx = unsafe { (*info).ContextRecord };
            if !rec.is_null() {
                // SAFETY: `rec` was just checked to be non-null and is valid for the filter call.
                let code = unsafe { (*rec).ExceptionCode } as u32;
                // SAFETY: `rec` was just checked to be non-null and is valid for the filter call.
                let addr = unsafe { (*rec).ExceptionAddress } as usize;
                // SAFETY: `rec` was just checked to be non-null and is valid for the filter call.
                let num_params = unsafe { (*rec).NumberParameters } as usize;
                // SAFETY: `rec` was just checked to be non-null and is valid for the filter call.
                let info_arr = unsafe { &(*rec).ExceptionInformation };
                let params = info_arr
                    .get(..num_params.min(info_arr.len()))
                    .unwrap_or(info_arr);
                let access = format_access(code, params);
                let loc = format_addr(addr);
                let code_bytes = read_code_bytes(addr);
                let regs = format_regs(ctx);
                log!(
                    "crash: unhandled exception {code:#010x} at {loc}{access}{code_bytes}{regs}; stack: {}",
                    stack()
                );
            }
        }
        let prev = PREV_FILTER.load(Ordering::Acquire);
        let self_addr = unhandled_exception_filter as UnhandledFilter as usize;
        if prev != 0 && prev != self_addr {
            // SAFETY: `prev` was captured from the previous unhandled exception filter.
            let f: UnhandledFilter = unsafe { std::mem::transmute(prev) };
            // SAFETY: Forwarding the OS-provided `info` pointer to the chained filter.
            unsafe { f(info) }
        } else {
            windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_CONTINUE_SEARCH
        }
    }
}

fn swap_chained_filter(slot: &AtomicUsize, filter: usize, self_addr: usize) -> usize {
    if filter == self_addr {
        return slot.load(Ordering::Acquire);
    }
    slot.swap(filter, Ordering::AcqRel)
}

crate::sys::ffi::ffi_fn! {
    /// Keeps PeerParty's crash logger at the front of the unhandled-exception chain when a
    /// game or CRT later calls `SetUnhandledExceptionFilter`, while preserving the caller's
    /// filter in `PREV_FILTER` so it still runs right after we log.
    unsafe extern "system" fn set_unhandled_exception_filter_hook(filter: usize) -> usize {
        let self_addr = unhandled_exception_filter as UnhandledFilter as usize;
        swap_chained_filter(&PREV_FILTER, filter, self_addr)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_access_describes_av_operations() {
        assert_eq!(
            format_access(EXCEPTION_ACCESS_VIOLATION, &[0, 0x10]),
            " (read at 0x10)"
        );
        assert_eq!(
            format_access(EXCEPTION_ACCESS_VIOLATION, &[1, 0x20]),
            " (write at 0x20)"
        );
        assert_eq!(
            format_access(EXCEPTION_IN_PAGE_ERROR, &[8, 0x30]),
            " (exec at 0x30)"
        );
        assert_eq!(format_access(EXCEPTION_ACCESS_VIOLATION, &[0]), "");
        assert_eq!(format_access(0x8000_0003, &[0, 0x10]), "");
    }

    #[test]
    fn format_hex_bytes_formats_compact_lowercase() {
        assert_eq!(format_hex_bytes(&[]), "");
        assert_eq!(format_hex_bytes(&[0x48, 0x8b, 0x05, 0x00]), "48 8b 05 00");
    }

    #[test]
    fn swap_chained_filter_preserves_chain_and_ignores_self() {
        let slot = AtomicUsize::new(0x1000);
        let self_addr = 0x9999;
        assert_eq!(swap_chained_filter(&slot, 0x2000, self_addr), 0x1000);
        assert_eq!(slot.load(Ordering::Acquire), 0x2000);
        assert_eq!(swap_chained_filter(&slot, self_addr, self_addr), 0x2000);
        assert_eq!(slot.load(Ordering::Acquire), 0x2000);
        assert_eq!(swap_chained_filter(&slot, 0, self_addr), 0x2000);
        assert_eq!(slot.load(Ordering::Acquire), 0);
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn exit_hook(code: u32) {
        if code != 0 {
            log!("exit: the process exits with code {code} ({code:#x}); called from {}", stack());
        }
        crate::net::on_exit();
        crate::saves::screen_ini::on_exit();
        // SAFETY: Forwarding to the original `RtlExitUserProcess` detour target.
        HOOKS.exit.call_or((), |h| unsafe { h.call(code) });
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn terminate_hook(process: usize, code: u32) -> i32 {
        {
            let _err = LastErrorGuard::new();
            // SAFETY: `process` is the handle passed to `TerminateProcess`; `GetProcessId` safely
            // returns 0 for invalid handles.
            let me = process == usize::MAX || unsafe { windows_sys::Win32::System::Threading::GetProcessId(process as _) } == std::process::id();
            if me && code != 0 {
                log!("exit: the process terminates itself with code {code} ({code:#x}); called from {}", stack());
            }
            if me {
                crate::net::on_exit();
                crate::saves::screen_ini::on_exit();
            }
        }
        // SAFETY: Forwarding the original arguments to `TerminateProcess`.
        HOOKS.terminate.call_or(0, |h| unsafe { h.call(process, code) })
    }
}
