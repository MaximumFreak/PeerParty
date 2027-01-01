//! Single-copy Windows game launch and exit monitoring.

use std::env;
use std::path::Path;

use peerparty_host as host;
use peerparty_protocol::env as penv;
use windows_sys::Win32::Foundation::WAIT_FAILED;
use windows_sys::Win32::System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject};

use super::env_spec::{
    Target, follow_all_env, is_fake_epic_launcher_stub, resolve_player_name, resolve_player_slot,
};
use super::inject::{
    StartInjectedArgs, listen_for_close, pe_machine, quote, same_path, start_injected,
    strip_verbatim, working_dir,
};
use super::session::{OwnedHandle, run_packaged, run_time};
use crate::backend::windows::{tree, wrapper};
use crate::launch::{self, ChildEnv, Exited, LaunchError};
use crate::ui::store::Prefs;

/// Starts the game with the hook (`env` is its full environment), hosts the overlay on
/// `pipe` while it runs, and returns how it ended once it (and, with a game folder
/// `root`, every program started from it) has ended.
pub fn start(
    t: Target,
    mut env: ChildEnv,
    pipe: Option<host::pipe::Pipe>,
    prefs: Prefs,
    log_dir: &Path,
    root: Option<&Path>,
) -> Result<Exited, LaunchError> {
    let slot = resolve_player_slot(&env);
    let player_name = resolve_player_name(&env, None, slot);
    let expanded_args = wrapper::expand_player_args(&t.args, &player_name, slot);
    if let Some(pkg) = &t.pkg {
        return run_packaged(pkg, &t.exe, &expanded_args, &env, pipe, prefs, log_dir);
    }
    let exe = t.exe;
    if is_fake_epic_launcher_stub(&exe) {
        env.set_default(penv::FOLLOW, "1");
    }
    let x86 = match pe_machine(&exe)?.0 {
        0x8664 => false,
        0x014c => true,
        m => return Err(LaunchError::Machine(m)),
    };
    let dll = crate::hooks::extract(x86).map_err(|e| LaunchError::Other(e.to_string()))?;

    let mut cmdline = quote(exe.as_os_str());
    for a in &expanded_args {
        cmdline.push(" ");
        cmdline.push(quote(a));
    }
    let inherited = env::current_dir().ok().map(|p| strip_verbatim(&p));
    let (cwd, cwd_why) = working_dir(&exe, t.cwd.as_deref(), root, inherited.as_deref());
    if let Some(why) = cwd_why
        && !same_path(&cwd, exe.parent().unwrap_or(Path::new(".")))
    {
        launch::shell_note(&format!("working folder is {} ({why})", cwd.display()));
    }

    let tree = tree::Tree::new(root, follow_all_env(&env));

    // SAFETY: `exe`, `cmdline`, `cwd`, and `dll` are valid paths for the target whose
    // machine type matches `x86`; `tree` (if any) owns an open job handle. Returned
    // handles are closed before `start` returns.
    let (pi, loaded) = unsafe {
        start_injected(StartInjectedArgs {
            exe: &exe,
            cmdline: &cmdline,
            cwd: &cwd,
            env: &env,
            dll: &dll,
            x86,
            no_console_window: false,
            tree: tree.as_ref(),
            cpu_sets: None,
            opt_out_bg_throttling: false,
        })?
    };
    // SAFETY: `start_injected` returned fresh owned handles for the process and its
    // primary thread; wrapping them ensures early returns or panics cannot leak them.
    let _thread_guard = unsafe { OwnedHandle::new(pi.hThread) };
    // SAFETY: See above.
    let proc_guard = unsafe { OwnedHandle::new(pi.hProcess) };
    launch::remember(&t.listed);
    launch::shell_note(&format!(
        "started {} (pid {}, {}), logs in {}",
        exe.display(),
        pi.dwProcessId,
        if x86 { "x86" } else { "x64" },
        log_dir.display()
    ));

    let closer = tree.as_ref().map_or_else(
        || tree::Closer::process(proc_guard.raw()),
        |t| t.closer(proc_guard.raw()),
    );
    let close_listener = listen_for_close(closer);
    let fallback = loaded.map(|starter_loaded| tree::FallbackAttach {
        starter_loaded,
        dll: dll.clone(),
    });
    let watch = tree.and_then(|t| t.watch(proc_guard.raw(), pi.dwProcessId, exe.clone(), fallback));
    let (watch_handle, watch_ended) = match watch {
        Some((handle, ended)) => {
            // SAFETY: `tree.watch` returned a fresh owned wait handle.
            let handle = unsafe { OwnedHandle::new(handle) };
            (Some(handle), Some(ended))
        }
        None => (None, None),
    };
    let done = watch_handle
        .as_ref()
        .map_or(proc_guard.raw(), OwnedHandle::raw);
    if let Some(pipe) = pipe {
        host::run(
            done,
            pi.dwProcessId,
            pipe,
            &exe,
            prefs,
            false,
            crate::ui::backend(),
        );
    }
    // SAFETY: `done` is either `proc_guard` or the watcher event handle from `watch`;
    // all handles are wrapped in `OwnedHandle` and closed once on return or unwind.
    unsafe {
        let waited = WaitForSingleObject(done, INFINITE) != WAIT_FAILED;
        drop(close_listener);
        let ended = watch_ended
            .as_ref()
            .and_then(|e| e.lock().take())
            .unwrap_or_else(|| {
                let mut code = 0u32;
                let known = waited && GetExitCodeProcess(proc_guard.raw(), &mut code) != 0;
                tree::Ended {
                    pid: pi.dwProcessId,
                    exe: exe.clone(),
                    code: known.then_some(code),
                    ran: run_time(proc_guard.raw()),
                    starter: None,
                }
            });
        if let Some((pid, starter, code)) = &ended.starter {
            let code = code
                .map(|c| format!(" with exit code {c}"))
                .unwrap_or_default();
            launch::log_exit(
                log_dir,
                starter,
                *pid,
                &format!(
                    "{} ended{code}; the game went on in {} (pid {})",
                    starter.display(),
                    ended.exe.display(),
                    ended.pid
                ),
            );
        }
        Ok(launch::report_exit(
            log_dir, &ended.exe, ended.pid, ended.code, ended.ran,
        ))
    }
}
