//! Split-screen session copy wait/exit accounting, packaged-app runner, process run time,
//! and GFWL `xlive.dll` detection for Windows launches.

use std::env;
use std::ffi::OsString;
use std::path::Path;
use std::time::{Duration, Instant};

use peerparty_host as host;
use windows_sys::Win32::Foundation::{
    CloseHandle, HANDLE, INVALID_HANDLE_VALUE, WAIT_FAILED, WAIT_TIMEOUT,
};
use windows_sys::Win32::System::Threading::{
    GetExitCodeProcess, INFINITE, PROCESS_INFORMATION, TerminateProcess, WaitForSingleObject,
};

use super::inject::{listen_for_close, quote};
use crate::backend::windows::{packaged, tree};
use crate::launch::{self, ChildEnv, Exited, LaunchError};
use crate::ui::store::Prefs;

/// RAII guard for an owned Win32 `HANDLE`. Closes valid handles on drop so early
/// returns or panics cannot leak kernel objects.
pub(super) struct OwnedHandle(HANDLE);

impl OwnedHandle {
    /// Wraps a raw owned Win32 `HANDLE`.
    ///
    /// # Safety
    /// - `handle` must be either null, `INVALID_HANDLE_VALUE`, or a valid uniquely owned
    ///   handle that has not been closed elsewhere.
    pub(super) unsafe fn new(handle: HANDLE) -> Self {
        Self(handle)
    }

    pub(super) fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            // SAFETY: `OwnedHandle` uniquely owns a valid Win32 handle not yet closed.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

/// What a split-screen session ends with: the first player's exit, unless another
/// player's game ended with an error.
pub(super) fn session_exit(exits: Vec<Exited>) -> Exited {
    let first = exits.first().map_or(Exited(Some(0)), |e| Exited(e.0));
    if first.0 != Some(0) {
        return first;
    }
    exits.into_iter().find(|e| e.0 != Some(0)).unwrap_or(first)
}

/// Shared budget for waiting on game process handles after `host::run_session` returns
/// (or after a mid-launch abort/cancel). Prevents a wedged process from hanging the
/// unified-shell session thread permanently once `SessionHost` has already detached it.
pub(super) const SESSION_EXIT_WAIT_TIMEOUT: Duration = Duration::from_secs(3);

pub(super) fn remaining_wait_ms(deadline: Instant, now: Instant) -> u32 {
    let rem = deadline.saturating_duration_since(now);
    rem.as_millis().min(u128::from(u32::MAX - 1)) as u32
}

pub(super) fn is_unified_launch_canceled() -> bool {
    peerparty_rt::shell_state::is_unified_shell_mode()
        && peerparty_rt::shell_state::take_close_asked()
}

/// One copy of a split-screen session: the program started, and the wait for all of its
/// programs (tree.rs; none if it couldn't be put in a job).
pub(super) struct SessionCopy {
    pub(super) pi: PROCESS_INFORMATION,
    pub(super) watch: Option<(
        HANDLE,
        std::sync::Arc<peerparty_core::sync::Mutex<Option<tree::Ended>>>,
    )>,
    pub(super) job_closer: Option<std::sync::Arc<tree::Closer>>,
}

impl SessionCopy {
    /// Waits up to `deadline` for every program of this copy to end, says how it ended in
    /// its log, and releases its handles. If the process is still alive past `deadline`,
    /// terminates the job (if available) or process and detaches so the session thread cannot hang.
    ///
    /// # Safety
    /// - `self.pi.hProcess`, `self.pi.hThread`, and (if `Some`) `self.watch.0` must be
    ///   valid owned handles that have not yet been closed.
    pub(super) unsafe fn wait_until(
        mut self,
        log_dir: &Path,
        exe: &Path,
        deadline: Instant,
    ) -> Exited {
        let pi = self.pi;
        let done = self.watch.as_ref().map_or(pi.hProcess, |w| w.0);
        // SAFETY: `done` is a valid wait handle and all owned handles (`pi.hThread`,
        // `pi.hProcess`, and `watch.0` if present) are closed once after waiting.
        unsafe {
            let wait_ms = remaining_wait_ms(deadline, Instant::now());
            let wait_res = WaitForSingleObject(done, wait_ms);
            let timed_out = wait_res == WAIT_TIMEOUT;
            if timed_out {
                if let Some(closer) = &self.job_closer {
                    closer.force();
                } else {
                    let _ = TerminateProcess(pi.hProcess, 1);
                }
                launch::shell_note(&format!(
                    "peerparty: player process {} (pid {}) did not exit within {}s after session close; detaching",
                    exe.display(),
                    pi.dwProcessId,
                    SESSION_EXIT_WAIT_TIMEOUT.as_secs(),
                ));
            }
            let waited = !timed_out && wait_res != WAIT_FAILED;
            let ended = self
                .watch
                .as_ref()
                .and_then(|w| w.1.lock().take())
                .unwrap_or_else(|| {
                    let mut code = 0u32;
                    let known = waited && GetExitCodeProcess(pi.hProcess, &mut code) != 0;
                    tree::Ended {
                        pid: pi.dwProcessId,
                        exe: exe.to_path_buf(),
                        code: known.then_some(code),
                        ran: run_time(pi.hProcess),
                        starter: None,
                    }
                });
            if let Some((pid, starter, code)) = &ended.starter {
                let code = code
                    .map(|c| format!(" with exit code {c}"))
                    .unwrap_or_default();
                let line = format!(
                    "{} ended{code}; the game went on in {} (pid {})",
                    starter.display(),
                    ended.exe.display(),
                    ended.pid
                );
                launch::log_exit(log_dir, starter, *pid, &line);
            }
            CloseHandle(self.pi.hThread);
            self.pi.hThread = std::ptr::null_mut();
            CloseHandle(self.pi.hProcess);
            self.pi.hProcess = std::ptr::null_mut();
            if let Some(w) = self.watch.take() {
                CloseHandle(w.0);
            }
            launch::report_exit(log_dir, &ended.exe, ended.pid, ended.code, ended.ran)
        }
    }
}

impl Drop for SessionCopy {
    fn drop(&mut self) {
        // SAFETY: Any non-null handle remaining on `self` is still owned by this
        // `SessionCopy` and has not yet been closed by `wait_until`.
        unsafe {
            if !self.pi.hThread.is_null() {
                CloseHandle(self.pi.hThread);
                self.pi.hThread = std::ptr::null_mut();
            }
            if !self.pi.hProcess.is_null() {
                CloseHandle(self.pi.hProcess);
                self.pi.hProcess = std::ptr::null_mut();
            }
            if let Some(w) = self.watch.take().filter(|w| !w.0.is_null()) {
                CloseHandle(w.0);
            }
        }
    }
}

/// A Microsoft Store (GDK) game: started through Windows' packaged-app activation with
/// PeerParty attached (packaged.rs), then hosted and waited for like any other.
pub(super) fn run_packaged(
    pkg: &packaged::Package,
    exe: &Path,
    game_args: &[OsString],
    env: &ChildEnv,
    pipe: Option<host::pipe::Pipe>,
    prefs: Prefs,
    log_dir: &Path,
) -> Result<Exited, LaunchError> {
    let peerparty = env::current_exe().map_err(|e| LaunchError::Other(e.to_string()))?;
    let vars = env.peerparty_vars();
    let args: Vec<String> = game_args
        .iter()
        .map(|a| quote(a).to_string_lossy().into_owned())
        .collect();
    let helper = packaged::start(pkg, &peerparty, &args.join(" "), &vars)
        .map_err(|e| LaunchError::Other(e.to_string()))?;
    launch::remember(exe);
    launch::shell_note(&format!(
        "started {} (package {}, helper pid {helper}), logs in {}",
        pkg.aumid,
        pkg.full_name,
        log_dir.display()
    ));
    let (process, pid) = packaged::wait_for_game(pkg, helper)
        .ok_or_else(|| LaunchError::Other("the game's process never appeared".into()))?;
    // SAFETY: `packaged::wait_for_game` returned a fresh owned process handle; wrapping
    // it ensures it is closed even if `host::run` or a later step panics or returns early.
    let process = unsafe { OwnedHandle::new(process) };
    let close_listener = listen_for_close(tree::Closer::process(process.raw()));
    if let Some(pipe) = pipe {
        host::run(
            process.raw(),
            pid,
            pipe,
            &pkg.game,
            prefs,
            true,
            crate::ui::backend(),
        );
    }
    // SAFETY: `process` is a valid owned process handle wrapped in `OwnedHandle`, which
    // closes it once after waiting completes (or on unwind).
    unsafe {
        let mut code = 0u32;
        let known = WaitForSingleObject(process.raw(), INFINITE) != WAIT_FAILED
            && GetExitCodeProcess(process.raw(), &mut code) != 0;
        drop(close_listener);
        let ran = run_time(process.raw());
        Ok(launch::report_exit(
            log_dir,
            &pkg.game,
            pid,
            known.then_some(code),
            ran,
        ))
    }
}

/// How long the game process ran, from its creation and exit times.
///
/// # Safety
/// - `process` must be a valid open process handle with `PROCESS_QUERY_INFORMATION` or
///   `PROCESS_QUERY_LIMITED_INFORMATION` access.
pub unsafe fn run_time(process: HANDLE) -> Option<std::time::Duration> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::GetProcessTimes;
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: Caller guarantees `process` is valid for `GetProcessTimes`; all four
    // `FILETIME` out-parameters point to initialized stack storage.
    if unsafe { GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user) } == 0 {
        return None;
    }
    let t = |f: FILETIME| (u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime);
    let ticks = t(exited).checked_sub(t(created))?;
    Some(std::time::Duration::from_nanos(ticks.saturating_mul(100)))
}
