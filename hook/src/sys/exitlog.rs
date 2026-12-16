//! Why a game ended: a process exit with a non-zero code (`ExitProcess` and the C
//! runtime's `exit` / `abort` reach ntdll's `RtlExitUserProcess`; `TerminateProcess` on
//! itself goes through kernelbase) is logged with the code and the modules on the
//! caller's stack, so an `abort()` deep in a game (exit code 3, no crash dump) still
//! says where it came from. The exit also lets the network layer and a split-screen
//! copy's Unreal settings (saves/screen_ini.rs) finish up.

use crate::log;
use crate::sys::detour::DetourSlot;
use crate::sys::win::LastErrorGuard;

type Terminate = unsafe extern "system" fn(usize, u32) -> i32;

struct ExitLogHooks {
    exit: DetourSlot<unsafe extern "system" fn(u32)>,
    terminate: DetourSlot<Terminate>,
}

impl ExitLogHooks {
    const fn new() -> Self {
        Self {
            exit: DetourSlot::new(),
            terminate: DetourSlot::new(),
        }
    }
}

static HOOKS: ExitLogHooks = ExitLogHooks::new();

pub fn attach(kernelbase: &[crate::sys::pe::Export]) -> usize {
    let mut n = 0;
    let ntdll: Vec<u16> = "ntdll.dll".encode_utf16().chain(Some(0)).collect();
    let m = unsafe { windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(ntdll.as_ptr()) };
    if let Some(f) = unsafe {
        windows_sys::Win32::System::LibraryLoader::GetProcAddress(
            m,
            c"RtlExitUserProcess".as_ptr().cast(),
        )
    } {
        // It never returns; declared returning nothing so the detour can carry on to it.
        let target: unsafe extern "system" fn(u32) = unsafe { std::mem::transmute(f) };
        n += arm(
            &HOOKS.exit,
            target,
            exit_hook as unsafe extern "system" fn(u32),
        );
    }
    if let Some(e) = kernelbase.iter().find(|e| e.name == "TerminateProcess") {
        let target: Terminate = unsafe { std::mem::transmute(e.addr) };
        n += arm(&HOOKS.terminate, target, terminate_hook as Terminate);
    }
    n
}

fn arm<T>(cell: &DetourSlot<T>, target: T, detour: T) -> usize
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    usize::from(cell.arm(target, detour, "exitlog:", "exit"))
}

/// "module+offset" for each return address on the caller's stack.
fn stack() -> String {
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        GetModuleFileNameW, GetModuleHandleExW,
    };
    let mut frames = [std::ptr::null_mut(); 40];
    let n = unsafe {
        windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace(
            2,
            frames.len() as u32,
            frames.as_mut_ptr(),
            std::ptr::null_mut(),
        )
    } as usize;
    let mut out = Vec::new();
    for &f in &frames[..n] {
        let mut m = std::ptr::null_mut();
        let ok = unsafe {
            GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
                    | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                f as *const u16,
                &mut m,
            )
        };
        if ok == 0 {
            out.push(format!("{f:?}"));
            continue;
        }
        let mut buf = [0u16; 260];
        let len = unsafe { GetModuleFileNameW(m, buf.as_mut_ptr(), buf.len() as u32) } as usize;
        let path = String::from_utf16_lossy(&buf[..len]);
        let name = path.rsplit('\\').next().unwrap_or(&path).to_string();
        out.push(format!("{name}+{:#x}", f as usize - m as usize));
    }
    out.join(" < ")
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn exit_hook(code: u32) {
        if code != 0 {
            log!("exit: the process exits with code {code} ({code:#x}); called from {}", stack());
        }
        crate::net::on_exit();
        crate::saves::screen_ini::on_exit();
        HOOKS.exit.call_or((), |h| unsafe { h.call(code) });
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn terminate_hook(process: usize, code: u32) -> i32 {
        {
            let _err = LastErrorGuard::new();
            let me = process == usize::MAX || unsafe { windows_sys::Win32::System::Threading::GetProcessId(process as _) } == std::process::id();
            if me && code != 0 {
                log!("exit: the process terminates itself with code {code} ({code:#x}); called from {}", stack());
            }
            if me {
                crate::net::on_exit();
                crate::saves::screen_ini::on_exit();
            }
        }
        HOOKS.terminate.call_or(0, |h| unsafe { h.call(process, code) })
    }
}
