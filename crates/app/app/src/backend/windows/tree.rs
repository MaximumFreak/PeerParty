//! Waiting for the whole game, not just the program PeerParty started. A starter (a
//! launcher program in the game's folder, Unreal's bootstrap) starts the game and may end
//! at once; the hook follows the game (child.rs) and PeerParty keeps running until it
//! ends.
//!
//! The started program goes into a job object (no limits but letting a program leave it,
//! and closing it ends nothing), so every program it starts, and theirs, is known. Once
//! the first ends, the wait goes on for any still running from inside the game's folder;
//! the game is over when none is. Programs from elsewhere (a store's client the game
//! woke up) and crash reporters aren't waited for.

use peerparty_core::sync::Mutex;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use windows_sys::Win32::Foundation::{
    CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE, WAIT_FAILED, WAIT_OBJECT_0,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicProcessIdList,
    JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
    TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, GetExitCodeProcess, INFINITE, OpenProcess, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW, SetEvent,
    TerminateProcess, WaitForMultipleObjects, WaitForSingleObject,
};

/// Programs that outlive a crash or host a console on purpose: not the game.
const NOT_WAITED: [&str; 6] = [
    "crashreportclient",
    "unitycrashhandler",
    "crashpad_handler",
    "crashreporter",
    "werfault",
    "conhost.exe",
];

/// How the game ended: the last of its programs to end.
#[derive(Clone, Debug)]
pub struct Ended {
    pub pid: u32,
    pub exe: PathBuf,
    pub code: Option<u32>,
    pub ran: Option<Duration>,
    /// The program PeerParty started ended before the game did.
    pub starter: Option<(u32, PathBuf, Option<u32>)>,
}

/// Fallback attachment for x64 children spawned before early-bird APC injection could
/// run (for example, a static import's `DllMain` or TLS callback that relaunches the
/// executable and exits before `NtTestAlert`).
pub struct FallbackAttach {
    /// Manual-reset event signaled by the hook once it loads in the starter process.
    pub starter_loaded: HANDLE,
    /// Hook DLL path to load into surviving x64 children if `starter_loaded` never fired.
    pub dll: PathBuf,
}

// SAFETY: Win32 event `HANDLE`s have no thread affinity and may be waited on or closed from any thread.
unsafe impl Send for FallbackAttach {}

impl Drop for FallbackAttach {
    fn drop(&mut self) {
        if !self.starter_loaded.is_null() {
            // SAFETY: `starter_loaded` is owned by `FallbackAttach` and closed once on drop.
            unsafe { CloseHandle(self.starter_loaded) };
        }
    }
}

/// Whether `starter_loaded` has not been signaled yet (meaning the starter exited before
/// the hook loaded and its `CreateProcess` child-following hooks never ran).
fn starter_unhooked(starter_loaded: HANDLE) -> bool {
    // SAFETY: Caller keeps `starter_loaded` open for this non-blocking wait check.
    !starter_loaded.is_null() && unsafe { WaitForSingleObject(starter_loaded, 0) } != WAIT_OBJECT_0
}

pub struct Tree {
    job: HANDLE,
    root: Option<String>,
    /// When `PEERPARTY_FOLLOW=1` is set, wait for any surviving child process in the
    /// job (outside `NOT_WAITED`), even if it lives outside `root` (e.g. a launcher
    /// spawning a runtime or game binary from another folder).
    follow_all: bool,
}

// The job handle is only used by the waiting thread once it has it.
// SAFETY: Win32 job `HANDLE`s have no thread affinity and are moved exclusively to the watcher thread.
unsafe impl Send for Tree {}

impl Tree {
    /// A job for the game started from `root` (its folder; `None` with `follow_all =
    /// false`: wait for the first program only).
    pub fn new(root: Option<&Path>, follow_all: bool) -> Option<Tree> {
        // SAFETY: `job` is null-checked before configuring limits with a properly sized
        // zero-initialized `JOBOBJECT_EXTENDED_LIMIT_INFORMATION` struct.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return None;
            }
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_BREAKAWAY_OK;
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                &limits as *const _ as *const _,
                std::mem::size_of_val(&limits) as u32,
            );
            Some(Tree {
                job,
                root: root.map(|r| lower(&r.to_string_lossy()) + "\\"),
                follow_all,
            })
        }
    }

    /// Puts a (still suspended) process in the job.
    pub fn add(&self, process: HANDLE) -> bool {
        // SAFETY: `self.job` is a valid job handle and `process` is a valid process handle.
        unsafe { AssignProcessToJobObject(self.job, process) != 0 }
    }

    /// Waits on another thread for the game to end, starting with `first`. Returns an
    /// event set when it has, and where the result will be.
    pub fn watch(
        self,
        first: HANDLE,
        pid: u32,
        exe: PathBuf,
        fallback: Option<FallbackAttach>,
    ) -> Option<(HANDLE, Arc<Mutex<Option<Ended>>>)> {
        // SAFETY: All pointers are null, creating an unnamed manual-reset event.
        let done = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        if done.is_null() {
            return None;
        }
        // Duplicate both handles for the watcher thread so it owns independent references
        // and cannot race with the caller closing `first` or `done`.
        let first_dup = duplicate(first);
        let done_dup = duplicate(done);
        if first_dup.is_null() || done_dup.is_null() {
            // SAFETY: Each non-null handle was created or duplicated here and is closed once.
            unsafe {
                if !first_dup.is_null() {
                    CloseHandle(first_dup);
                }
                if !done_dup.is_null() {
                    CloseHandle(done_dup);
                }
                CloseHandle(done);
            }
            return None;
        }
        let result = Arc::new(Mutex::new(None));
        let (out, first_raw, ev_raw) = (result.clone(), first_dup as usize, done_dup as usize);
        if std::thread::Builder::new()
            .name("peerparty-tree-watch".into())
            .spawn(move || {
                let ended = self.wait(first_raw as HANDLE, pid, exe, fallback);
                *out.lock() = Some(ended);
                // SAFETY: `ev_raw` and `first_raw` are duplicated handles owned exclusively by this thread.
                unsafe {
                    SetEvent(ev_raw as HANDLE);
                    CloseHandle(ev_raw as HANDLE);
                    CloseHandle(first_raw as HANDLE);
                }
            })
            .is_err()
        {
            // SAFETY: Thread spawn failed, so all three handles created/duplicated here are closed once.
            unsafe {
                CloseHandle(first_dup);
                CloseHandle(done_dup);
                CloseHandle(done);
            }
            return None;
        }
        Some((done, result))
    }

    fn wait(
        self,
        first: HANDLE,
        pid: u32,
        exe: PathBuf,
        fallback: Option<FallbackAttach>,
    ) -> Ended {
        // SAFETY: `first` is a duplicated process handle owned by this watcher thread.
        let mut ended = unsafe {
            WaitForSingleObject(first, INFINITE);
            Ended {
                pid,
                code: exit_code(first),
                ran: super::launch::run_time(first),
                exe,
                starter: None,
            }
        };
        let fallback_dll = fallback
            .as_ref()
            .filter(|fb| starter_unhooked(fb.starter_loaded))
            .map(|fb| fb.dll.clone());
        drop(fallback);
        let root = self.root.clone();
        let mut first_done = false;
        let mut member_buf: Vec<usize> = Vec::new();
        let mut member_pids: Vec<u32> = Vec::new();
        let mut classified: HashMap<u32, (bool, PathBuf)> = HashMap::new();
        let mut left: Vec<(u32, PathBuf, HANDLE)> = Vec::new();
        loop {
            members_into(self.job, &mut member_buf, &mut member_pids);
            classified.retain(|pid, _| member_pids.contains(pid));
            left.clear();
            for &p in &member_pids {
                if let Some(entry) = self.waitable_cached(p, root.as_deref(), &mut classified) {
                    left.push(entry);
                }
            }
            if left.is_empty() {
                break;
            }
            if !first_done {
                first_done = true;
                crate::launch::shell_note(&format!(
                    "{} ended; the game goes on in {}",
                    ended.exe.display(),
                    left.iter()
                        .map(|(p, e, _)| format!("{} (pid {p})", e.display()))
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
                if let Some(dll) = &fallback_dll {
                    for (child_pid, child_exe, _) in &left {
                        // SAFETY: `child_pid` is a live process in the job and `dll` is a valid path.
                        match unsafe { super::launch::inject_running_x64(*child_pid, dll) } {
                            Ok(true) => crate::launch::shell_note(&format!(
                                "{} ended before peerparty loaded; attached to {} (pid {child_pid})",
                                ended.exe.display(),
                                child_exe.display()
                            )),
                            Ok(false) => {}
                            Err(why) => crate::launch::shell_note(&format!(
                                "{} ended before peerparty loaded; couldn't attach to {} (pid {child_pid}): {why}",
                                ended.exe.display(),
                                child_exe.display()
                            )),
                        }
                    }
                }
                ended.starter = Some((ended.pid, ended.exe.clone(), ended.code));
            }
            // At most 64 at once (MAXIMUM_WAIT_OBJECTS): more makes every wait fail, and
            // which one ended would never be seen. The rest are watched on later looks.
            let mut handles = [std::ptr::null_mut(); 64];
            let n_handles = left.len().min(64);
            for (dst, l) in handles.iter_mut().zip(left.iter()) {
                *dst = l.2;
            }
            // A program started meanwhile shows up on the next look.
            // SAFETY: `handles[..n_handles]` contains 1..=64 live process handles valid until closed below.
            let r = unsafe { WaitForMultipleObjects(n_handles as u32, handles.as_ptr(), 0, 2000) };
            if r != WAIT_FAILED
                && (r as usize) < WAIT_OBJECT_0 as usize + n_handles
                && let Some((p, e, h)) = left.get((r - WAIT_OBJECT_0) as usize)
            {
                ended.pid = *p;
                ended.exe = e.clone();
                // SAFETY: `*h` is a valid process handle from `left` not yet closed.
                ended.code = unsafe { exit_code(*h) };
                // SAFETY: `*h` is a valid process handle from `left` not yet closed.
                ended.ran = unsafe { super::launch::run_time(*h) };
            } else if r == WAIT_FAILED {
                std::thread::sleep(Duration::from_millis(500));
            }
            for (_, _, h) in left.drain(..) {
                // SAFETY: Each handle in `left` was opened by `waitable_cached` and is closed once.
                unsafe { CloseHandle(h) };
            }
        }
        ended
    }

    /// What closes the whole game later (the window's Close all), with handles of its own:
    /// `watch` takes the tree. `first` is the program PeerParty started.
    pub fn closer(&self, first: HANDLE) -> Closer {
        Closer {
            job: duplicate(self.job),
            first: duplicate(first),
        }
    }
}

/// Closes a game PeerParty started: its windows are asked to close, as their close
/// button would; whatever still runs after `CLOSE_WAIT` is ended, every program in the
/// job (a game stuck on a loading screen doesn't answer).
pub struct Closer {
    job: HANDLE,
    first: HANDLE,
}

// Its handles are only used by the one thread that closes.
// SAFETY: Win32 job and process `HANDLE`s have no thread affinity and are accessed only via `&self`.
unsafe impl Send for Closer {}
// SAFETY: All `&self` methods on `Closer` only invoke thread-safe Win32 queries/termination on immutable handles.
unsafe impl Sync for Closer {}

const CLOSE_WAIT: Duration = Duration::from_secs(6);

impl Closer {
    /// For a game PeerParty couldn't put in a job: only the program it started.
    pub fn process(first: HANDLE) -> Closer {
        Closer {
            job: std::ptr::null_mut(),
            first: duplicate(first),
        }
    }

    pub fn close(&self) {
        let asked = self.ask(0);
        crate::launch::shell_note(&format!(
            "closing the game (Close all in PeerParty's window): {asked} window(s) asked to close"
        ));
        let until = std::time::Instant::now() + CLOSE_WAIT;
        let mut first_done = self.first.is_null();
        while let Some(rem) = until.checked_duration_since(std::time::Instant::now()) {
            let wait_ms = rem.as_millis().min(u32::MAX as u128) as u32;
            if !first_done {
                // SAFETY: `self.first` is a non-null owned process handle alive for `&self`.
                let wait = unsafe { WaitForSingleObject(self.first, wait_ms) };
                if wait == WAIT_OBJECT_0 {
                    first_done = true;
                } else {
                    continue;
                }
            }
            let pids = if self.job.is_null() {
                Vec::new()
            } else {
                members(self.job)
            };
            if pids.is_empty() {
                return;
            }
            let mut handles = [std::ptr::null_mut(); 64];
            let mut n_handles = 0usize;
            for pid in pids {
                let Some(slot) = handles.get_mut(n_handles) else {
                    break;
                };
                // SAFETY: `OpenProcess` requests only `PROCESS_SYNCHRONIZE` and null is skipped.
                let h = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
                if !h.is_null() {
                    *slot = h;
                    n_handles += 1;
                }
            }
            if n_handles == 0 {
                std::thread::sleep(rem.min(Duration::from_millis(50)));
                continue;
            }
            let Some(rem_wait) = until.checked_duration_since(std::time::Instant::now()) else {
                for h in handles.iter().take(n_handles).copied() {
                    // SAFETY: Each handle was opened by `OpenProcess` above and is closed exactly once.
                    unsafe { CloseHandle(h) };
                }
                break;
            };
            let wait_ms = rem_wait.as_millis().min(u32::MAX as u128) as u32;
            // SAFETY: The first `n_handles` entries are live non-null `PROCESS_SYNCHRONIZE` handles
            // closed immediately below, and `n_handles <= handles.len() == 64`.
            let r =
                unsafe { WaitForMultipleObjects(n_handles as u32, handles.as_ptr(), 0, wait_ms) };
            for h in handles.iter().take(n_handles).copied() {
                // SAFETY: Each handle was opened by `OpenProcess` above and is closed exactly once.
                unsafe { CloseHandle(h) };
            }
            if r == WAIT_FAILED {
                std::thread::sleep(rem_wait.min(Duration::from_millis(50)));
            }
        }
        crate::launch::shell_note(&format!(
            "the game still ran {}s after being asked to close: ended",
            CLOSE_WAIT.as_secs()
        ));
        self.force();
    }

    /// Asks the game's windows to close, as their close buttons would: the visible ones,
    /// and `known` (a split-screen copy's window, hidden while another pane is zoomed),
    /// which would otherwise be ended without the chance to save. How many were asked.
    pub fn ask(&self, known: u64) -> usize {
        let pids: Vec<u32> = if self.job.is_null() {
            Vec::new()
        } else {
            members(self.job)
        };
        ask_windows_to_close(&pids, self.first, known)
    }

    /// Ends every program of the game now, with exit code 1 (ended, not finished).
    pub fn force(&self) {
        // SAFETY: Any non-null `self.job` / `self.first` handle is owned by `Closer`.
        unsafe {
            if !self.job.is_null() {
                TerminateJobObject(self.job, 1);
            }
            if !self.first.is_null() {
                TerminateProcess(self.first, 1);
            }
        }
    }
}

impl peerparty_host::StopCopy for Closer {
    fn ask(&self, known: u64) -> usize {
        Closer::ask(self, known)
    }

    fn force(&self) {
        Closer::force(self);
    }
}

impl Drop for Closer {
    fn drop(&mut self) {
        // SAFETY: Both non-null handles are exclusively owned by `Closer` and closed once.
        unsafe {
            for h in [self.job, self.first] {
                if !h.is_null() {
                    CloseHandle(h);
                }
            }
        }
    }
}

fn duplicate(h: HANDLE) -> HANDLE {
    let mut out = std::ptr::null_mut();
    // SAFETY: `me` is the current process pseudo-handle and `out` is a valid writable out-param.
    unsafe {
        let me = GetCurrentProcess();
        if h.is_null() || DuplicateHandle(me, h, me, &mut out, 0, 0, DUPLICATE_SAME_ACCESS) == 0 {
            return std::ptr::null_mut();
        }
    }
    out
}

/// Posts WM_CLOSE to the visible top-level windows of `pids` (and of `first`'s
/// program), and to `known` (0: none) whether it shows or not, if it is one of theirs;
/// returns how many.
fn ask_windows_to_close(pids: &[u32], first: HANDLE, known: u64) -> usize {
    use windows_sys::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, WM_CLOSE,
    };
    let mut want: Vec<u32> = pids.to_vec();
    if !first.is_null() {
        // SAFETY: `first` is a non-null process handle supplied by caller.
        let pid = unsafe { windows_sys::Win32::System::Threading::GetProcessId(first) };
        if pid != 0 && !want.contains(&pid) {
            want.push(pid);
        }
    }
    struct Ctx {
        want: Vec<u32>,
        known: u64,
        asked: usize,
    }
    unsafe extern "system" fn each(hwnd: HWND, lp: LPARAM) -> i32 {
        // SAFETY: `EnumWindows` synchronously passes `&mut ctx as *mut Ctx as LPARAM`.
        unsafe {
            let ctx = &mut *(lp as *mut Ctx);
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, &mut pid);
            let shown = IsWindowVisible(hwnd) != 0 || hwnd as u64 == ctx.known;
            if ctx.want.contains(&pid) && shown && PostMessageW(hwnd, WM_CLOSE, 0 as WPARAM, 0) != 0
            {
                ctx.asked += 1;
            }
        }
        1
    }
    let mut ctx = Ctx {
        want,
        known,
        asked: 0,
    };
    // SAFETY: `each` expects `&mut Ctx` valid for the synchronous `EnumWindows` call.
    unsafe { EnumWindows(Some(each), &mut ctx as *mut Ctx as LPARAM) };
    ctx.asked
}

/// The ids of a job's running programs.
fn members(job: HANDLE) -> Vec<u32> {
    let mut buf = Vec::new();
    let mut out = Vec::new();
    members_into(job, &mut buf, &mut out);
    out
}

/// Fills `out` with the ids of a job's running programs, reusing `buf` across calls.
fn members_into(job: HANDLE, buf: &mut Vec<usize>, out: &mut Vec<u32>) {
    use windows_sys::Win32::Foundation::{ERROR_MORE_DATA, GetLastError};
    // JOBOBJECT_BASIC_PROCESS_ID_LIST: two u32 counts, then the ids (ULONG_PTRs).
    const INITIAL: usize = 1024;
    const MAX_CAP: usize = 65_536;
    let w = std::mem::size_of::<usize>();
    let header_words = 8 / w;
    out.clear();
    let mut cap = buf.len().saturating_sub(header_words).max(INITIAL);
    loop {
        let needed = header_words + cap;
        if buf.len() < needed {
            buf.resize(needed, 0);
        }
        // SAFETY: `buf` is writable for `needed * w` bytes, matching `JobObjectBasicProcessIdList`.
        let ok = unsafe {
            QueryInformationJobObject(
                job,
                JobObjectBasicProcessIdList,
                buf.as_mut_ptr().cast(),
                (needed * w) as u32,
                std::ptr::null_mut(),
            )
        };
        if ok != 0 {
            break;
        }
        // SAFETY: `GetLastError` reads the calling thread's last-error value.
        if unsafe { GetLastError() } == ERROR_MORE_DATA && cap < MAX_CAP {
            cap = (cap * 2).min(MAX_CAP);
            continue;
        }
        return;
    }
    let slice_len = header_words + cap;
    // SAFETY: `buf` is initialized memory of at least `slice_len * w` bytes.
    let bytes: &[u8] = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast(), slice_len * w) };
    let listed = bytes
        .get(4..)
        .and_then(|s| s.first_chunk::<4>())
        .map_or(0, |&b| u32::from_le_bytes(b) as usize);
    let end = header_words.saturating_add(listed.min(cap));
    out.extend(
        buf.get(header_words..end)
            .unwrap_or(&[])
            .iter()
            .map(|&p| p as u32),
    );
}

/// Java runtimes (`javaw.exe`, `java.exe`) spawned by third-party launchers often live
/// outside `root`; keep waiting on them automatically so the session doesn't end when
/// the launcher exits.
fn is_java_runtime_file(file: &str) -> bool {
    file == "javaw.exe" || file == "java.exe"
}

/// Thin starter/bridge launcher that relaunches the real game process outside `root`;
/// keep waiting on it so the job watcher doesn't exit during the handover.
fn is_bridge_launcher_file(file: &str) -> bool {
    file == "ubisoftgamelauncher.exe"
}

/// Whether a surviving process image in the job should keep the session open:
/// never crash reporters or console hosts, and either inside `root`, a Java runtime,
/// a bridge launcher, or anywhere when `follow_all` (`PEERPARTY_FOLLOW=1`) is enabled.
fn is_waitable_exe(exe: &Path, root: Option<&str>, follow_all: bool) -> bool {
    let l = lower(&exe.to_string_lossy());
    let file = l.rsplit('\\').next().unwrap_or(&l);
    if NOT_WAITED.iter().any(|n| file.starts_with(n)) {
        return false;
    }
    follow_all
        || is_java_runtime_file(file)
        || is_bridge_launcher_file(file)
        || root.is_some_and(|r| l.starts_with(r))
}

impl Tree {
    /// A running program of the job worth waiting for: inside the game's folder (or
    /// anywhere when `PEERPARTY_FOLLOW=1`), and not a crash reporter or console host.
    /// Caches per-PID classification in `classified` so `QueryFullProcessImageNameW` and
    /// path normalization run only once per newly spawned PID.
    fn waitable_cached(
        &self,
        pid: u32,
        root: Option<&str>,
        classified: &mut HashMap<u32, (bool, PathBuf)>,
    ) -> Option<(u32, PathBuf, HANDLE)> {
        if let Some((keep, exe)) = classified.get(&pid) {
            if !*keep {
                return None;
            }
            // SAFETY: `OpenProcess` requests `PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION`
            // (needed by `exit_code`/`run_time`) and null is checked before `WaitForSingleObject`.
            unsafe {
                let h = OpenProcess(
                    PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                    0,
                    pid,
                );
                if h.is_null() {
                    return None;
                }
                if WaitForSingleObject(h, 0) == WAIT_OBJECT_0 {
                    CloseHandle(h);
                    return None;
                }
                return Some((pid, exe.clone(), h));
            }
        }
        // SAFETY: `h` is null-checked before calling `image`/`WaitForSingleObject`, and closed
        // if not returned to the caller.
        unsafe {
            let h = OpenProcess(
                PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                0,
                pid,
            );
            if h.is_null() {
                return None;
            }
            let Some(exe) = image(h) else {
                CloseHandle(h);
                return None;
            };
            let keep = is_waitable_exe(&exe, root, self.follow_all);
            classified.insert(pid, (keep, exe.clone()));
            if !keep || WaitForSingleObject(h, 0) == WAIT_OBJECT_0 {
                CloseHandle(h);
                return None;
            }
            Some((pid, exe, h))
        }
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        // SAFETY: `self.job` is a valid job handle owned exclusively by `Tree`.
        unsafe { CloseHandle(self.job) };
    }
}

fn lower(s: &str) -> String {
    s.replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase()
}

/// Queries the exit code of process handle `h`.
///
/// # Safety
/// `h` must be a valid process handle with query-information rights.
unsafe fn exit_code(h: HANDLE) -> Option<u32> {
    let mut code = 0u32;
    // SAFETY: Caller guarantees `h` is valid; `code` is a valid writable `u32`.
    (unsafe { GetExitCodeProcess(h, &mut code) } != 0).then_some(code)
}

/// Queries the full Win32 executable path of process handle `h`.
///
/// # Safety
/// `h` must be a valid process handle with `PROCESS_QUERY_LIMITED_INFORMATION`.
unsafe fn image(h: HANDLE) -> Option<PathBuf> {
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: Caller guarantees `h` is valid; `buf` has capacity `len` UTF-16 code units.
    if unsafe { QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len) } == 0
    {
        return None;
    }
    Some(PathBuf::from(String::from_utf16_lossy(
        buf.get(..len as usize).unwrap_or(&buf),
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::io::AsRawHandle;

    /// Close all ends a game that has no window to ask (one stuck loading, or a console
    /// program here), every program in its job, once the wait is over.
    #[test]
    fn waitable_exe_respects_follow_all_and_exclusions() {
        let root = Some(r"c:\games\launcher\");
        let inside = Path::new(r"C:\Games\Launcher\game.exe");
        let outside = Path::new(r"C:\Tools\helper.exe");
        let javaw = Path::new(r"C:\Program Files\Java\bin\javaw.exe");
        let crash = Path::new(r"C:\Games\Launcher\CrashReportClient.exe");
        let conhost = Path::new(r"C:\Windows\System32\conhost.exe");
        let werfault = Path::new(r"C:\Windows\System32\WerFault.exe");

        assert!(is_waitable_exe(inside, root, false));
        assert!(!is_waitable_exe(outside, root, false));
        assert!(!is_waitable_exe(crash, root, false));

        // Java runtimes spawned outside `root` keep the session alive automatically.
        assert!(is_waitable_exe(javaw, root, false));
        assert!(is_waitable_exe(javaw, None, false));

        // Bridge launchers spawned outside `root` keep the session alive during handover.
        let bridge = Path::new(
            r"C:\Program Files (x86)\Ubisoft\Ubisoft Game Launcher\UbisoftGameLauncher.exe",
        );
        assert!(is_waitable_exe(bridge, root, false));
        assert!(is_waitable_exe(bridge, None, false));

        // With PEERPARTY_FOLLOW=1, any surviving child outside `root` (or with no root)
        // keeps the session alive, while crash reporters and conhost are still skipped.
        assert!(is_waitable_exe(outside, root, true));
        assert!(is_waitable_exe(outside, None, true));
        assert!(!is_waitable_exe(crash, root, true));
        assert!(!is_waitable_exe(conhost, root, true));
        assert!(!is_waitable_exe(werfault, root, true));
    }

    #[test]
    fn close_ends_what_doesnt_answer() {
        let tree = Tree::new(None, false).expect("a job");
        let mut cmd = std::process::Command::new("ping");
        cmd.args(["-n", "60", "127.0.0.1"])
            .stdout(std::process::Stdio::null());
        let mut child = crate::platform::quiet(&mut cmd)
            .spawn()
            .expect("ping starts");
        let h = child.as_raw_handle() as HANDLE;
        assert!(tree.add(h));
        let closer = tree.closer(h);
        let started = std::time::Instant::now();
        closer.close();
        let status = child.wait().expect("ended");
        assert!(!status.success(), "ended, not finished");
        assert!(started.elapsed() < Duration::from_secs(20));
        assert!(members(closer.job).is_empty());
    }

    #[test]
    fn starter_loaded_event_gates_fallback() {
        // SAFETY: All pointers are null, creating an unnamed manual-reset event.
        let ev = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        assert!(!ev.is_null());
        assert!(starter_unhooked(ev));
        // SAFETY: `ev` is a valid event handle created above.
        unsafe { SetEvent(ev) };
        assert!(!starter_unhooked(ev));
        // SAFETY: `ev` is owned by this test and closed once.
        unsafe { CloseHandle(ev) };
    }

    #[test]
    fn inject_running_x64_skips_already_loaded() {
        let pid = std::process::id();
        let name = super::super::launch::loaded_event(pid);
        // SAFETY: `name` is a live NUL-terminated UTF-16 buffer; security attributes pointer is null.
        let ev = unsafe { CreateEventW(std::ptr::null(), 1, 1, name.as_ptr()) };
        assert!(!ev.is_null());
        // SAFETY: Because the loaded event is already signaled, `inject_running_x64` returns early without injecting.
        let res = unsafe {
            super::super::launch::inject_running_x64(pid, Path::new("nonexistent-hook.dll"))
        };
        // SAFETY: `ev` is owned by this test and closed once.
        unsafe { CloseHandle(ev) };
        assert_eq!(res, Ok(false));
    }
}
