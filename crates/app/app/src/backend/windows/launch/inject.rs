//! Suspended process creation, early-bird/fallback DLL injection, close-event listener,
//! PE header inspection, and path/argument helpers for Windows launches.

use std::ffi::{OsStr, OsString, c_void};
use std::path::{Path, PathBuf};
use std::{fs, mem, ptr};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Diagnostics::Debug::WriteProcessMemory;
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAllocEx, VirtualFreeEx,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW, INFINITE,
    PROCESS_INFORMATION, QueueUserAPC, ResumeThread, STARTUPINFOW, TerminateProcess,
    WaitForSingleObject,
};

use peerparty_protocol::env as penv;

use crate::backend::windows::{cpu, invite, os_error, tree, wide, wide_bytes, wow64};
use crate::launch::{self, ChildEnv, LaunchError};

/// Error returned by remote process memory writes or DLL injection.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct InjectError(pub String);

pub(super) struct StartInjectedArgs<'a> {
    pub(super) exe: &'a Path,
    pub(super) cmdline: &'a OsStr,
    pub(super) cwd: &'a Path,
    pub(super) env: &'a ChildEnv,
    pub(super) dll: &'a Path,
    pub(super) x86: bool,
    pub(super) no_console_window: bool,
    pub(super) tree: Option<&'a tree::Tree>,
    pub(super) cpu_sets: Option<&'a [u32]>,
    pub(super) opt_out_bg_throttling: bool,
}

/// Starts `exe` suspended, injects `dll`, optionally attaches it to `tree` and applies
/// CPU sets / background-throttling opt-out, then resumes its main thread.
///
/// # Safety
/// - `exe`, `cmdline`, `cwd`, and `dll` must be valid paths/command lines for a Windows
///   process launch with `x86` matching `exe`'s PE machine type.
/// - If `tree` is `Some`, its job handle must be open and valid.
/// - On `Ok`, the caller owns the returned `PROCESS_INFORMATION` handles and any
///   returned loaded-event `HANDLE`, and must close them when done.
pub(super) unsafe fn start_injected(
    args: StartInjectedArgs<'_>,
) -> Result<(PROCESS_INFORMATION, Option<HANDLE>), LaunchError> {
    // SAFETY: Caller upholds all invariants of `start_injected_with`.
    unsafe { start_injected_with(args, None) }
}

/// Same as [`start_injected`], reusing a session-cached `hide_xlive` probe when provided.
///
/// # Safety
/// - Same invariants as [`start_injected`].
pub(super) unsafe fn start_injected_with(
    args: StartInjectedArgs<'_>,
    hide_xlive_override: Option<bool>,
) -> Result<(PROCESS_INFORMATION, Option<HANDLE>), LaunchError> {
    let StartInjectedArgs {
        exe,
        cmdline,
        cwd,
        env,
        dll,
        x86,
        no_console_window,
        tree,
        cpu_sets,
        opt_out_bg_throttling,
    } = args;
    // SAFETY: `app`, `cmd`, `dir`, and `env_block` are valid null-terminated UTF-16 buffers
    // living for the duration of `CreateProcessW`. `si`/`pi` are POD structs valid when
    // zero-initialized with `si.cb` set. Returned handles are cleaned up on failure paths.
    unsafe {
        let app = wide(exe);
        let mut cmd = wide(cmdline);
        let dir = wide(cwd);
        let env_block = env.block();
        let mut si: STARTUPINFOW = mem::zeroed();
        si.cb = mem::size_of::<STARTUPINFOW>() as u32;
        let mut pi: PROCESS_INFORMATION = mem::zeroed();
        if CreateProcessW(
            app.as_ptr(),
            cmd.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            0,
            CREATE_SUSPENDED
                | CREATE_UNICODE_ENVIRONMENT
                | if no_console_window {
                    CREATE_NO_WINDOW
                } else {
                    0
                },
            env_block.as_ptr().cast(),
            dir.as_ptr(),
            &si,
            &mut pi,
        ) == 0
        {
            let e = std::io::Error::last_os_error();
            return Err(LaunchError::os(format!("CreateProcess failed: {e}"), &e));
        }

        let fail = |err: LaunchError| {
            TerminateProcess(pi.hProcess, 1);
            CloseHandle(pi.hThread);
            CloseHandle(pi.hProcess);
            err
        };

        let injected = if x86 {
            let hide = hide_xlive_override.unwrap_or_else(|| should_hide_xlive(exe, cwd, env));
            wow64::inject(&pi, dll, hide).map_err(|e| e.to_string())
        } else {
            inject_x64(&pi, dll).map_err(|e| e.to_string())
        };
        if let Err(what) = injected {
            return Err(fail(LaunchError::Inject(what)));
        }
        // Before it runs, so every program it starts is in the job too.
        if tree.is_some_and(|t| !t.add(pi.hProcess)) {
            launch::shell_note(&format!(
                "can't watch the programs the game starts ({}); waiting for this one only",
                std::io::Error::last_os_error()
            ));
        }
        if let Some(ids) = cpu_sets {
            let _ = cpu::apply_cpu_sets(pi.hProcess, ids);
        }
        if opt_out_bg_throttling {
            let _ = peerparty_perf::disable_background_throttling(pi.hProcess);
        }
        // An x64 game's hook loads once it runs (the APC): it says so on this event, and
        // a game it never loads in is reported (a 32-bit one's load was waited for).
        let loaded = if !x86 { watch_hook_load(&pi) } else { None };
        if ResumeThread(pi.hThread) == u32::MAX {
            if let Some(ev) = loaded {
                CloseHandle(ev);
            }
            return Err(fail(LaunchError::Other(format!(
                "ResumeThread failed: {}",
                std::io::Error::last_os_error()
            ))));
        }
        Ok((pi, loaded))
    }
}

/// Guard for the background `Close all` listener thread. Dropping it signals the thread
/// to stop, joins it, and closes its handles so in-process sessions do not leak threads
/// or leave `Local\peerparty-close-<pid>` open/signaled across consecutive sessions.
pub(super) struct CloseListener {
    stop: HANDLE,
    join: Option<std::thread::JoinHandle<()>>,
}

impl Drop for CloseListener {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Threading::SetEvent;
        // SAFETY: `self.stop` is a valid owned event handle created in `listen_for_close_named`.
        unsafe { SetEvent(self.stop) };
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
        // SAFETY: The listener thread has been joined and owns its own duplicate handle;
        // this is the sole remaining reference to `self.stop`.
        unsafe { CloseHandle(self.stop) };
    }
}

/// Waits on a thread of its own for the window's Close all, then closes the game. The
/// wait for the game to end goes on as usual and reports how it ended.
pub(super) fn listen_for_close(closer: tree::Closer) -> Option<CloseListener> {
    listen_for_close_with(move || closer.close())
}

/// Waits on a thread of its own for the window's Close all, then runs `close`.
pub(super) fn listen_for_close_with(
    close: impl FnOnce() + Send + 'static,
) -> Option<CloseListener> {
    listen_for_close_named(invite::close_event(std::process::id()), close)
}

pub(super) fn listen_for_close_named(
    name: Vec<u16>,
    close: impl FnOnce() + Send + 'static,
) -> Option<CloseListener> {
    use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{
        CreateEventW, GetCurrentProcess, ResetEvent, WaitForMultipleObjects,
    };
    // SAFETY: `name` is a null-terminated UTF-16 event name; default security attributes.
    let event = unsafe { CreateEventW(ptr::null(), 1, 0, name.as_ptr()) };
    if event.is_null() {
        return None;
    }
    // Clear any stale signal left by a previous session or external signaller.
    // SAFETY: `event` was just confirmed non-null.
    unsafe { ResetEvent(event) };

    // SAFETY: Anonymous manual-reset event with default security attributes.
    let stop = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };
    if stop.is_null() {
        // SAFETY: `event` is a valid owned handle being cleaned up on error.
        unsafe { CloseHandle(event) };
        return None;
    }
    // SAFETY: `GetCurrentProcess` returns a pseudo-handle that requires no closing.
    let me = unsafe { GetCurrentProcess() };
    let mut stop_dup = ptr::null_mut();
    // SAFETY: `me` and `stop` are valid handles and `stop_dup` points to initialized stack storage.
    if unsafe { DuplicateHandle(me, stop, me, &mut stop_dup, 0, 0, DUPLICATE_SAME_ACCESS) } == 0 {
        // SAFETY: Both `stop` and `event` are valid owned handles being cleaned up on error.
        unsafe {
            CloseHandle(stop);
            CloseHandle(event);
        }
        return None;
    }

    let (event_addr, stop_dup_addr) = (event as usize, stop_dup as usize);
    let spawned = std::thread::Builder::new()
        .name("peerparty-close-listen".into())
        .spawn(move || {
            // SAFETY: Ownership of `event_addr` and `stop_dup_addr` was moved into this
            // thread; both are valid event handles and are closed before returning.
            unsafe {
                let handles = [stop_dup_addr as HANDLE, event_addr as HANDLE];
                let r = WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE);
                // Index 0 (`stop`) wins if both are signaled simultaneously; only invoke
                // `close` when the close event itself fired while the session is still active.
                if r == WAIT_OBJECT_0 + 1 {
                    ResetEvent(event_addr as HANDLE);
                    close();
                }
                CloseHandle(event_addr as HANDLE);
                CloseHandle(stop_dup_addr as HANDLE);
            }
        });
    match spawned {
        Ok(join) => Some(CloseListener {
            stop,
            join: Some(join),
        }),
        Err(_) => {
            // SAFETY: Thread spawn failed, so all three owned handles are closed here.
            unsafe {
                CloseHandle(stop_dup);
                CloseHandle(stop);
                CloseHandle(event);
            }
            None
        }
    }
}

/// The event the hook sets once it has loaded in process `pid` (hook/src/lib.rs).
pub fn loaded_event(pid: u32) -> Vec<u16> {
    wide(format!("Local\\peerparty-loaded-{pid}"))
}

/// Made before the game runs: a thread waits for the hook's word that it loaded, and
/// says so in PeerParty's output when it hasn't within LOAD_WAIT while the game still
/// runs (security software can stop a DLL from loading without a word to us).
/// Returns a duplicate of the manual-reset loaded event so `tree::Tree` can tell if the
/// starter exited before the hook ever ran (e.g. a static import's `DllMain` or TLS
/// callback relaunched the game before `NtTestAlert` delivered the early-bird APC).
///
/// # Safety
/// - `pi.hProcess` must be a valid open process handle for `pi.dwProcessId`.
/// - If `Some(handle)` is returned, the caller owns it and must close it.
unsafe fn watch_hook_load(pi: &PROCESS_INFORMATION) -> Option<HANDLE> {
    use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{
        CreateEventW, GetCurrentProcess, ResetEvent, WaitForMultipleObjects,
    };
    const LOAD_WAIT: u32 = 20_000;
    // SAFETY: `loaded_event` returns a null-terminated UTF-16 name; `DuplicateHandle`
    // transfers independent owned handles into the spawned watcher thread and caller.
    unsafe {
        let event = CreateEventW(ptr::null(), 1, 0, loaded_event(pi.dwProcessId).as_ptr());
        if event.is_null() {
            return None;
        }
        ResetEvent(event);
        let me = GetCurrentProcess();
        let mut process = ptr::null_mut();
        if DuplicateHandle(
            me,
            pi.hProcess,
            me,
            &mut process,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        ) == 0
        {
            CloseHandle(event);
            return None;
        }
        let mut caller_event = ptr::null_mut();
        let _ = DuplicateHandle(
            me,
            event,
            me,
            &mut caller_event,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        );
        let (event, process, pid) = (event as usize, process as usize, pi.dwProcessId);
        if std::thread::Builder::new()
            .name("peerparty-hook-watch".into())
            .spawn(move || {
                let handles = [event as _, process as _];
                let r = WaitForMultipleObjects(2, handles.as_ptr(), 0, LOAD_WAIT);
                // Loaded (WAIT_OBJECT_0), or the game ended first: nothing to say.
                if r == WAIT_TIMEOUT {
                    launch::shell_note(&format!(
                        "the game (pid {pid}) runs without peerparty: its hook hasn't loaded after {} s (security software may have stopped it)",
                        LOAD_WAIT / 1000
                    ));
                }
                CloseHandle(event as _);
                CloseHandle(process as _);
            })
            .is_err()
        {
            CloseHandle(event as _);
            CloseHandle(process as _);
        }
        (!caller_event.is_null()).then_some(caller_event)
    }
}

/// Copies `bytes` into a new read-write region of `process`.
///
/// # Safety
/// - `process` must be a valid open process handle with `PROCESS_VM_OPERATION` and
///   `PROCESS_VM_WRITE` access.
unsafe fn write_remote_process(process: HANDLE, bytes: &[u8]) -> Result<usize, InjectError> {
    // SAFETY: Caller guarantees `process` grants VM allocation and write access; `bytes`
    // is a valid slice for `bytes.len()` bytes and `remote` is freed on write failure.
    unsafe {
        let remote = VirtualAllocEx(
            process,
            ptr::null(),
            bytes.len(),
            MEM_COMMIT | MEM_RESERVE,
            PAGE_READWRITE,
        );
        if remote.is_null() {
            return Err(InjectError(os_error("VirtualAllocEx")));
        }
        if WriteProcessMemory(
            process,
            remote,
            bytes.as_ptr() as *const c_void,
            bytes.len(),
            ptr::null_mut(),
        ) == 0
        {
            let err = InjectError(os_error("WriteProcessMemory"));
            VirtualFreeEx(process, remote, 0, MEM_RELEASE);
            return Err(err);
        }
        Ok(remote as usize)
    }
}

/// Copies `bytes` into a new read-write region of the game process.
///
/// # Safety
/// - `pi.hProcess` must be a valid open process handle with `PROCESS_VM_OPERATION` and
///   `PROCESS_VM_WRITE` access.
pub unsafe fn write_remote(pi: &PROCESS_INFORMATION, bytes: &[u8]) -> Result<usize, InjectError> {
    // SAFETY: Caller guarantees `pi.hProcess` satisfies `write_remote_process`.
    unsafe { write_remote_process(pi.hProcess, bytes) }
}

fn load_library_w_addr() -> Result<usize, InjectError> {
    static LOAD_LIBRARY_W: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    if let Some(addr) = LOAD_LIBRARY_W.get().copied() {
        return Ok(addr);
    }
    // SAFETY: `kernel32.dll` sits at the same address in every x64 process for this boot,
    // and its `LoadLibraryW` address is invariant for the process lifetime.
    let addr = unsafe {
        let k32 = GetModuleHandleW(wide("kernel32.dll").as_ptr());
        if k32.is_null() {
            return Err(InjectError(os_error("GetModuleHandleW(kernel32.dll)")));
        }
        let proc = GetProcAddress(k32, c"LoadLibraryW".as_ptr() as *const u8)
            .ok_or_else(|| InjectError(os_error("GetProcAddress(LoadLibraryW)")))?;
        proc as usize
    };
    let _ = LOAD_LIBRARY_W.set(addr);
    Ok(addr)
}

/// Early bird: the APC runs on the main thread after the loader maps static imports.
/// kernel32 sits at the same address in every x64 process for this boot, so our own
/// `LoadLibraryW` is valid in the game.
///
/// # Safety
/// - `pi.hProcess` and `pi.hThread` must be valid handles to a suspended x64 process
///   and its main thread with VM write and APC-queueing access.
/// - `dll` must be a path to a valid x64 DLL loadable by `LoadLibraryW`.
pub unsafe fn inject_x64(pi: &PROCESS_INFORMATION, dll: &Path) -> Result<(), InjectError> {
    // SAFETY: `kernel32.dll` is mapped at the same address in every x64 process for this
    // boot, so `LoadLibraryW` has the matching `extern "system" fn(usize)` ABI for
    // `QueueUserAPC` with the remote UTF-16 DLL path as argument.
    unsafe {
        let load_library = load_library_w_addr()?;
        let remote = write_remote(pi, &wide_bytes(dll.as_os_str()))?;
        let apc: unsafe extern "system" fn(usize) = mem::transmute(load_library);
        if QueueUserAPC(Some(apc), pi.hThread, remote) == 0 {
            let err = InjectError(os_error("QueueUserAPC"));
            VirtualFreeEx(pi.hProcess, remote as *mut c_void, 0, MEM_RELEASE);
            return Err(err);
        }
        Ok(())
    }
}

/// Fallback injection into an already-running x64 child process when its starter exited
/// before early-bird APC injection could run (so `hook`'s `CreateProcess` child-following
/// hooks never installed in the starter). Returns `Ok(true)` if a remote `LoadLibraryW`
/// thread was started, `Ok(false)` if the hook had already signaled its loaded event.
///
/// # Safety
/// - `pid` must refer to a target process that is safe to inject into.
/// - `dll` must be a path to a valid x64 DLL loadable by `LoadLibraryW`.
pub unsafe fn inject_running_x64(pid: u32, dll: &Path) -> Result<bool, InjectError> {
    use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
    use windows_sys::Win32::System::Threading::{
        CreateRemoteThread, IsWow64Process2, OpenEventW, OpenProcess, PROCESS_CREATE_THREAD,
        PROCESS_QUERY_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_VM_OPERATION, PROCESS_VM_READ,
        PROCESS_VM_WRITE,
    };
    // SAFETY: Checks the loaded event, verifies the target is native x64 via
    // `IsWow64Process2`, allocates the UTF-16 DLL path inside `h`, and starts
    // `LoadLibraryW` on a remote thread. All opened handles are closed before return.
    unsafe {
        let ev = OpenEventW(PROCESS_SYNCHRONIZE, 0, loaded_event(pid).as_ptr());
        if !ev.is_null() {
            let already = WaitForSingleObject(ev, 0) == WAIT_OBJECT_0;
            CloseHandle(ev);
            if already {
                return Ok(false);
            }
        }
        let h = OpenProcess(
            PROCESS_CREATE_THREAD
                | PROCESS_QUERY_INFORMATION
                | PROCESS_VM_OPERATION
                | PROCESS_VM_WRITE
                | PROCESS_VM_READ,
            0,
            pid,
        );
        if h.is_null() {
            return Err(InjectError(os_error("OpenProcess")));
        }
        let res = (|| -> Result<bool, InjectError> {
            let (mut machine, mut native) = (0u16, 0u16);
            if IsWow64Process2(h, &mut machine, &mut native) == 0 {
                return Err(InjectError(os_error("IsWow64Process2")));
            }
            if machine != 0 {
                return Err(InjectError(format!(
                    "child process is 32-bit (machine {machine:#x})"
                )));
            }
            let load_library = load_library_w_addr()?;
            let remote = write_remote_process(h, &wide_bytes(dll.as_os_str()))?;
            let start: unsafe extern "system" fn(*mut c_void) -> u32 = mem::transmute(load_library);
            let thread = CreateRemoteThread(
                h,
                ptr::null(),
                0,
                Some(start),
                remote as *const c_void,
                0,
                ptr::null_mut(),
            );
            if thread.is_null() {
                let err = InjectError(os_error("CreateRemoteThread"));
                VirtualFreeEx(h, remote as *mut c_void, 0, MEM_RELEASE);
                return Err(err);
            }
            CloseHandle(thread);
            Ok(true)
        })();
        CloseHandle(h);
        res
    }
}

/// IMAGE_FILE_HEADER.Machine of a PE file, and whether it's a console program (its
/// optional header's Subsystem is IMAGE_SUBSYSTEM_WINDOWS_CUI).
pub(super) fn pe_machine(exe: &Path) -> Result<(u16, bool), LaunchError> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = fs::File::open(exe).map_err(|e| LaunchError::missing(exe, &e))?;
    let mut dos = [0u8; 64];
    let not_pe = || LaunchError::NotProgram(exe.to_path_buf());
    if f.read_exact(&mut dos).is_err() || u16::from_le_bytes([dos[0], dos[1]]) != 0x5a4d {
        return Err(not_pe());
    }
    let nt = u32::from_le_bytes([dos[0x3c], dos[0x3d], dos[0x3e], dos[0x3f]]) as u64;
    if f.seek(SeekFrom::Start(nt)).is_err() {
        return Err(not_pe());
    }
    let mut hdr = [0u8; 94];
    let mut read = 0usize;
    while let Some(dst) = hdr.get_mut(read..) {
        if dst.is_empty() {
            break;
        }
        match f.read(dst) {
            Ok(0) => break,
            Ok(n) => read += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(LaunchError::missing(exe, &e)),
        }
    }
    let rd16 = |o: usize| {
        hdr.get(..read)
            .and_then(|b| b.get(o..))
            .and_then(|b| b.first_chunk::<2>())
            .map(|&b| u16::from_le_bytes(b))
    };
    let rd32 = |o: usize| {
        hdr.get(..read)
            .and_then(|b| b.get(o..))
            .and_then(|b| b.first_chunk::<4>())
            .map(|&b| u32::from_le_bytes(b))
    };
    if rd32(0) != Some(0x4550) {
        return Err(not_pe());
    }
    let machine = rd16(4).ok_or_else(|| LaunchError::Other("truncated PE header".into()))?;
    // Subsystem sits at the same offset in PE32 (0x10b) and PE32+ (0x20b) optional headers.
    let opt_size = rd16(20).unwrap_or(0);
    let magic = rd16(24).unwrap_or(0);
    let console = opt_size >= 70 && matches!(magic, 0x10b | 0x20b) && rd16(24 + 68) == Some(3);
    Ok((machine, console))
}

/// `fs::canonicalize` returns `\\?\C:\…`; games don't expect that in `argv[0]`.
pub(super) fn strip_verbatim(p: &Path) -> PathBuf {
    let s = p.as_os_str().to_string_lossy();
    match s.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC\\") => PathBuf::from(rest),
        _ => p.to_path_buf(),
    }
}

fn norm_path(p: &Path) -> String {
    let s = strip_verbatim(p).to_string_lossy().replace('/', "\\");
    let trimmed = s.trim_end_matches('\\');
    if trimmed.len() == 2 && trimmed.ends_with(':') {
        format!("{trimmed}\\").to_ascii_lowercase()
    } else {
        trimmed.to_ascii_lowercase()
    }
}

pub(super) fn same_path(a: &Path, b: &Path) -> bool {
    norm_path(a) == norm_path(b)
}

fn under_or_eq(dir: &Path, root: &Path) -> bool {
    let (d, r) = (norm_path(dir), norm_path(root));
    d == r
        || d.starts_with(&if r.ends_with('\\') {
            r
        } else {
            format!("{r}\\")
        })
}

/// The working folder the game starts in, and why when it isn't the program's own folder:
/// 1. A wrapper script's explicit `cd` / `start /d`.
/// 2. The caller's working folder when it is already inside the game's install folder
///    (Steam launch options and store launchers set it to the game's root or configured
///    working directory), unless it is just the program's own folder.
/// 3. An ancestor folder (up to `root`) that holds an executable with the same filename:
///    games that ship an x64 or compatibility build in a subfolder beside a root binary
///    resolve their relative data folders from that ancestor.
/// 4. Otherwise, the program's own folder.
pub(super) fn working_dir(
    exe: &Path,
    explicit: Option<&Path>,
    root: Option<&Path>,
    inherited: Option<&Path>,
) -> (PathBuf, Option<&'static str>) {
    if let Some(d) = explicit {
        return (d.to_path_buf(), Some("from the wrapper script"));
    }
    let exe_dir = exe.parent().unwrap_or(Path::new("."));
    if let Some(root) = root {
        if let Some(cur) = inherited
            && under_or_eq(cur, root)
            && !same_path(cur, exe_dir)
            && cur.is_dir()
        {
            return (
                cur.to_path_buf(),
                Some("kept from the caller, inside the game's folder"),
            );
        }
        if let Some(name) = exe.file_name()
            && under_or_eq(exe_dir, root)
            && !same_path(exe_dir, root)
        {
            let mut cur = exe_dir.parent();
            while let Some(anc) = cur {
                if !under_or_eq(anc, root) {
                    break;
                }
                if anc.join(name).is_file() {
                    return (
                        anc.to_path_buf(),
                        Some("same-named program sits in that folder; this build shares its data"),
                    );
                }
                if same_path(anc, root) {
                    break;
                }
                cur = anc.parent();
            }
        }
    }
    (exe_dir.to_path_buf(), None)
}

/// Quotes one argument by the MSVC CRT rules (CommandLineToArgvW).
pub(super) fn quote(arg: &OsStr) -> OsString {
    let s = arg.to_string_lossy();
    if !s.is_empty() && !s.contains([' ', '\t', '"']) {
        return arg.to_os_string();
    }
    launch::crt_quote(&s).into()
}

/// Seeds `pane.compositor_hwnd` from the persistent shell window when not already
/// populated, so Copy 0 knows the compositor HWND from process start before
/// `host::run_session` publishes session profiles.
pub(super) fn seed_compositor_hwnd(
    snap: &mut peerparty_protocol::input_shm::InputSnapshot,
    shell_hwnd: usize,
) {
    if snap.pane.compositor_hwnd == 0 && shell_hwnd != 0 {
        snap.pane.compositor_hwnd = shell_hwnd as u64;
    }
}

pub(super) fn should_hide_xlive(exe: &Path, cwd: &Path, env: &ChildEnv) -> bool {
    let network = env
        .get(penv::NETWORK)
        .map(|v| v.to_string_lossy().into_owned());
    let skip = env
        .get(penv::SKIP)
        .map(|v| v.to_string_lossy().into_owned());
    if !crate::backend::windows::should_hide_xlive_env(
        env.is_set(penv::ACTIVE),
        network.as_deref(),
        skip.as_deref(),
    ) {
        return false;
    }
    let sys_root = env
        .get("SystemRoot")
        .unwrap_or_else(|| OsString::from(r"C:\Windows"));
    let path = env.get("PATH");
    !crate::backend::windows::xlive_on_disk_at(
        exe,
        Some(cwd),
        Path::new(&sys_root),
        true,
        path.as_deref(),
    )
}
