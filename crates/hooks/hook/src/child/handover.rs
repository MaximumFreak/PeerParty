use crate::log;
use crate::sys::win::wide;

use super::state::{STATE, sdk_seen};

/// The event a parent makes for a child it followed; the child signals it when it turns
/// out to be the game.
fn follow_event(pid: u32) -> Vec<u16> {
    wide(&format!("Local\\peerparty-follow-{pid}"))
}

/// The event a parent sets for a child whose claim it granted: the child connects to the
/// launcher only then (or once the parent is gone), so of two children that both look
/// like the game, only the first gets the overlay.
fn grant_event(pid: u32) -> Vec<u16> {
    wide(&format!("Local\\peerparty-follow-{pid}-go"))
}

/// The marker event a parent creates when following a child in `Follow::Share` mode so
/// the child knows not to call `take_slot_from(parent_pid)` (the parent retains its LAN
/// slot and bridge).
fn share_event(pid: u32) -> Vec<u16> {
    wide(&format!("Local\\peerparty-follow-{pid}-share"))
}

/// Whether `pid` was spawned by a parent in `Follow::Share` mode.
pub(super) fn is_shared_follow(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::OpenEventW;
    const SYNCHRONIZE: u32 = 0x0010_0000;
    // SAFETY: `share_event(pid)` is a NUL-terminated UTF-16 string live for the call.
    let h = unsafe { OpenEventW(SYNCHRONIZE, 0, share_event(pid).as_ptr()) };
    if h.is_null() {
        return false;
    }
    // SAFETY: `h` is a valid open handle returned by `OpenEventW` and closed once.
    unsafe { CloseHandle(h) };
    true
}

/// Whether a process launching a child should proactively signal its own parent's
/// `follow_event` so a `Follow::Share` wrapper transitions to `IpcPhase::Shared` before
/// any grandchild can connect to the host IPC pipe.
pub(super) fn should_signal_parent_on_child_handover(
    child_share: bool,
    this_is_shared_follow: bool,
    share_overlay_env: bool,
) -> bool {
    !child_share && (this_is_shared_follow || share_overlay_env)
}

/// In the parent, before the child `pid` runs: the event it signals once it is the game
/// (and its grant, `grant_event`, made with it), plus an optional `share_event` handle
/// when `share` is true so the child skips `take_slot_from`.
pub(super) fn make_follow_event(pid: u32, share: bool) -> Option<(usize, usize)> {
    // SAFETY: `grant_event(pid)` is a NUL-terminated UTF-16 string live for the call.
    let grant = unsafe {
        windows_sys::Win32::System::Threading::CreateEventW(
            std::ptr::null(),
            1,
            0,
            grant_event(pid).as_ptr(),
        )
    };
    if grant.is_null() {
        log!(
            "child: no grant event for pid {pid}: {}",
            std::io::Error::last_os_error()
        );
        return None;
    }
    STATE.push_grant(pid, grant as usize, share);
    // SAFETY: `follow_event(pid)` is a NUL-terminated UTF-16 string live for the call.
    let event = unsafe {
        windows_sys::Win32::System::Threading::CreateEventW(
            std::ptr::null(),
            1,
            0,
            follow_event(pid).as_ptr(),
        )
    };
    if event.is_null() {
        log!(
            "child: no hand-over event for pid {pid}: {}",
            std::io::Error::last_os_error()
        );
        // Nothing will hand over to this child, so nothing would ever take its grant
        // back: left listed, a starter would look pending for the whole run.
        STATE.retain_grants_without(pid);
        // SAFETY: `grant` was just created and is non-null; we do not use it again.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(grant) };
        return None;
    }
    let share_ev = if share {
        // SAFETY: `share_event(pid)` is a NUL-terminated UTF-16 string live for the call.
        let h = unsafe {
            windows_sys::Win32::System::Threading::CreateEventW(
                std::ptr::null(),
                1,
                1,
                share_event(pid).as_ptr(),
            )
        };
        if h.is_null() {
            log!(
                "child: no share marker event for pid {pid}: {}",
                std::io::Error::last_os_error()
            );
            0
        } else {
            h as usize
        }
    } else {
        0
    };
    Some((event as usize, share_ev))
}

/// In the parent: once the child `pid` signals `event` (it is the game), let the
/// launcher's pipe go to it (or share the overlay while keeping LAN alive when `share`
/// is true). A child that ends without becoming the game ends the wait.
pub(super) fn hand_over_when_claimed(
    event: usize,
    share_ev: usize,
    process: usize,
    pid: u32,
    image: &str,
    share: bool,
) {
    use windows_sys::Win32::Foundation::{
        CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, INFINITE, OpenProcess, PROCESS_SYNCHRONIZE, WaitForMultipleObjects,
    };
    // Our own handle to the child: the caller may close the one CreateProcess gave it.
    let mut child: HANDLE = std::ptr::null_mut();
    // SAFETY: `GetCurrentProcess` returns the pseudo-handle for the current process.
    let me = unsafe { GetCurrentProcess() };
    // SAFETY: `me` and `process` are handles from the current process / `CreateProcess`, and
    // `child` is a valid out-parameter.
    let dup = unsafe {
        DuplicateHandle(
            me,
            process as _,
            me,
            &mut child,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        )
    } != 0;
    let child = if dup {
        child as usize
    } else if pid != 0 {
        // SAFETY: `pid` is the child process id from `CreateProcess`.
        let opened = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
        if opened.is_null() { 0 } else { opened as usize }
    } else {
        0
    };
    if child == 0 {
        log!(
            "child: could not duplicate or open process handle for pid {pid}: {}; aborting hand-over waiter",
            std::io::Error::last_os_error()
        );
        let grant = STATE.remove_grant(pid);
        for h in [event, share_ev]
            .into_iter()
            .filter(|&h| h != 0)
            .chain(grant)
            .map(|h| h as HANDLE)
        {
            // SAFETY: Waiter thread was not spawned, so this function owns `event`, optional `share_ev`, and `grant`.
            unsafe { CloseHandle(h) };
        }
        return;
    }
    let image = image.to_string();
    if let Err(e) = std::thread::Builder::new()
        .name("peerparty-follow".into())
        .spawn(move || {
            let mut handles: [HANDLE; 2] = [std::ptr::null_mut(); 2];
            let mut n = 0usize;
            for h in [event, child] {
                if h != 0
                    && let Some(slot) = handles.get_mut(n)
                {
                    *slot = h as HANDLE;
                    n += 1;
                }
            }
            // SAFETY: `handles[..n]` contains only valid open event/process handles live for the wait.
            let claimed =
                unsafe { WaitForMultipleObjects(n as u32, handles.as_ptr(), 0, INFINITE) } == 0;
            let grant = STATE.remove_grant(pid);
            if claimed {
                // Once: a second program that looks like the game too doesn't take the
                // overlay from the first.
                if STATE.claim_grant() || crate::ipc::handed_over() {
                    log!(
                        "child: {image} (pid {pid}) looks like the game too, but the overlay went to another program already"
                    );
                } else {
                    if share {
                        log!(
                            "child: {image} (pid {pid}) is the game: sharing the overlay while keeping this process's LAN bridge"
                        );
                    } else {
                        log!("child: {image} (pid {pid}) is the game: the launcher goes to it");
                        give_up_lan();
                    }
                    // Its frames aren't the game's: the game's copy of the hook shares its own
                    // into the same ring once it's told to (the session sends it again).
                    if crate::video::capture::enabled() {
                        log!("child: this starter's frames stop going to the split-screen window");
                        crate::video::set_capture(false, None, None, None, false);
                    }
                    if share {
                        crate::ipc::share_with_child();
                    } else {
                        crate::ipc::hand_over();
                    }
                    if should_signal_parent_on_child_handover(
                        false,
                        is_shared_follow(std::process::id()),
                        crate::config::HookConfig::global().process.share_overlay,
                    ) {
                        signal_parent_handover();
                    }
                    if let Some(g) = grant {
                        // SAFETY: `g` is a valid event handle removed from `STATE`.
                        unsafe { windows_sys::Win32::System::Threading::SetEvent(g as _) };
                    }
                }
            }
            for h in handles
                .iter()
                .take(n)
                .copied()
                .chain((share_ev != 0).then_some(share_ev as HANDLE))
                .chain(grant.map(|g| g as HANDLE))
            {
                // SAFETY: Each handle is owned exclusively by this waiter thread and closed once.
                unsafe { CloseHandle(h) };
            }
        })
    {
        log!("child: could not start hand-over waiter for pid {pid}: {e}");
        let grant = STATE.remove_grant(pid);
        for h in [event, share_ev, child]
            .into_iter()
            .filter(|&h| h != 0)
            .chain(grant)
            .map(|h| h as HANDLE)
        {
            // SAFETY: Thread spawn failed, so this function owns each handle and closes it once.
            unsafe { CloseHandle(h) };
        }
    }
}

/// A starter that started its LAN before the game it started said it is the game (it
/// waited long enough to take itself for the game: a menu before the game starts, with
/// internet play set up) lets it go: its player slot goes to the game, which waits for
/// it (core's `take_slot_from`), and its peers see it leave.
fn give_up_lan() {
    let Some(lan) = crate::net::lan_if_started() else {
        return;
    };
    // A starter that loaded a game SDK itself still holds its slot, which the game waits
    // for: it goes all the same, as the game is the other program now.
    let sdk = if sdk_seen() {
        " (it loaded a game SDK, but the game is the program it started)"
    } else {
        ""
    };
    log!("child: this starter's LAN goes, so the game it started is this PC's player{sdk}");
    lan.release_port_maps();
    lan.shutdown();
    lan.release_slot();
}

/// The process that started this one, opened to wait on (None if it is gone already).
fn parent_process() -> Option<usize> {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, PROCESS_SYNCHRONIZE,
    };
    #[repr(C)]
    struct BasicInfo {
        exit_status: isize,
        peb: usize,
        affinity: usize,
        priority: isize,
        pid: usize,
        parent: usize,
    }
    // SAFETY: `ntdll.dll` is a static NUL-terminated UTF-16 module name live for the call.
    let ntdll = unsafe { GetModuleHandleW(wide("ntdll.dll").as_ptr()) };
    // SAFETY: `ntdll` is the loaded `ntdll.dll` handle and the symbol name is a static C string.
    let f = unsafe { GetProcAddress(ntdll, c"NtQueryInformationProcess".as_ptr().cast()) }?;
    // SAFETY: `NtQueryInformationProcess` matches this `extern "system"` signature for class 0.
    let query: unsafe extern "system" fn(isize, u32, *mut BasicInfo, u32, *mut u32) -> i32 =
        unsafe { std::mem::transmute(f) };
    // SAFETY: `BasicInfo` is a `repr(C)` struct of integer fields valid when zero-initialized.
    let mut info: BasicInfo = unsafe { std::mem::zeroed() };
    // SAFETY: `GetCurrentProcess` returns the pseudo-handle for this process and `info` is a
    // writable `BasicInfo` buffer of exact size `size_of::<BasicInfo>()`.
    if unsafe {
        query(
            GetCurrentProcess() as isize,
            0,
            &mut info,
            std::mem::size_of::<BasicInfo>() as u32,
            std::ptr::null_mut(),
        )
    } != 0
    {
        return None;
    }
    // Query rights too: `claim_later` asks the handle for the parent's id, and
    // GetProcessId answers 0 on a handle that can only be waited on.
    use windows_sys::Win32::System::Threading::PROCESS_QUERY_LIMITED_INFORMATION;
    // SAFETY: `info.parent` is the parent PID returned by `NtQueryInformationProcess`.
    let mut h = unsafe {
        OpenProcess(
            PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            0,
            info.parent as u32,
        )
    };
    if h.is_null() {
        // SAFETY: `info.parent` is the parent PID returned by `NtQueryInformationProcess`.
        h = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, info.parent as u32) };
    }
    (!h.is_null()).then_some(h as usize)
}

/// The smallest window taken for a game's: 640x360, or half a split-screen pane when
/// that is smaller (a game kept in a quarter of an 800-line screen is 400 lines tall).
pub(super) fn game_window_min(pane: Option<(u32, u32)>) -> (i32, i32) {
    let (w, h) = pane.map_or((640, 360), |(w, h)| ((w / 2).min(640), (h / 2).min(360)));
    (w.max(1) as i32, h.max(1) as i32)
}

/// Whether this process shows a window the size of a game's (not a splash or a tray
/// helper's).
fn game_window() -> bool {
    use windows_sys::Win32::Foundation::{HWND, LPARAM, RECT};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowRect, GetWindowThreadProcessId, IsWindowVisible,
    };
    struct Look {
        min: (i32, i32),
        found: bool,
    }
    crate::sys::ffi::ffi_fn! {
        unsafe extern "system" fn each(w: HWND, look: LPARAM) -> i32 {
            // SAFETY: `EnumWindows` passes back `&mut look` from `game_window` synchronously on
            // this thread.
            let look = unsafe { &mut *(look as *mut Look) };
            let mut pid = 0u32;
            // SAFETY: `w` is a window handle from `EnumWindows` and `pid` is a valid out-parameter.
            unsafe { GetWindowThreadProcessId(w, &mut pid) };
            // SAFETY: `w` is a window handle provided by `EnumWindows`.
            if pid != std::process::id() || unsafe { IsWindowVisible(w) } == 0 {
                return 1;
            }
            let mut r = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            // SAFETY: `w` is a window handle from `EnumWindows` and `r` is a valid out-parameter.
            if unsafe { GetWindowRect(w, &mut r) } != 0
                && r.right - r.left >= look.min.0
                && r.bottom - r.top >= look.min.1
            {
                look.found = true;
                return 0;
            }
            1
        }
    }
    let mut look = Look {
        min: game_window_min(crate::window::virtual_size()),
        found: false,
    };
    // SAFETY: `each` is our `extern "system"` callback and `look` outlives the synchronous call.
    unsafe { EnumWindows(Some(each), &mut look as *mut Look as LPARAM) };
    look.found
}

/// Runs `op` at most once (when it returns `true`), using an `AtomicU8` state
/// (`0 = idle`, `1 = in progress`, `2 = done`) so concurrent callers wait until the
/// first caller finishes its grant wait before returning, without holding a mutex
/// across Win32 waits.
pub(super) fn run_once_after_wait(state: &std::sync::atomic::AtomicU8, op: impl FnOnce() -> bool) {
    use std::sync::atomic::Ordering;
    const IDLE: u8 = 0;
    const IN_PROGRESS: u8 = 1;
    const DONE: u8 = 2;

    loop {
        match state.compare_exchange(IDLE, IN_PROGRESS, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => {
                let next = if op() { DONE } else { IDLE };
                state.store(next, Ordering::Release);
                return;
            }
            Err(DONE) => return,
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(5)),
        }
    }
}

/// In a pure starter/bridge helper (`is_helper()`) that never calls `claim_later()`
/// itself: when it launches the real game (`Follow::HandOver`), signal its own parent's
/// follow event (if any) and wait for its grant event (or exit) before resuming the
/// grandchild, so the parent finishes releasing the host IPC pipe, split-screen capture,
/// and LAN slot before the grandchild connects.
pub(super) fn signal_parent_handover() {
    use std::sync::atomic::AtomicU8;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        EVENT_MODIFY_STATE, OpenEventW, SetEvent, WaitForMultipleObjects,
    };
    const SYNCHRONIZE: u32 = 0x0010_0000;
    static SIGNALED: AtomicU8 = AtomicU8::new(0);
    run_once_after_wait(&SIGNALED, || {
        let pid = std::process::id();
        // SAFETY: `follow_event(pid)` is a NUL-terminated UTF-16 string live for the call.
        let event = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, follow_event(pid).as_ptr()) };
        if event.is_null() {
            return false;
        }
        // SAFETY: `grant_event(pid)` is a NUL-terminated UTF-16 string live for the call.
        let grant = unsafe { OpenEventW(SYNCHRONIZE, 0, grant_event(pid).as_ptr()) };
        let parent = parent_process();
        // SAFETY: `event` is a valid open handle owned by this function and closed once.
        let signaled = unsafe { SetEvent(event) != 0 };
        // SAFETY: `event` is a valid open handle owned by this function and closed once.
        unsafe { CloseHandle(event) };
        if !signaled {
            if !grant.is_null() {
                // SAFETY: `grant` is a valid open handle owned by this function and closed once.
                unsafe { CloseHandle(grant) };
            }
            if let Some(p) = parent {
                // SAFETY: `p` is a valid open process handle owned by this function and closed once.
                unsafe { CloseHandle(p as _) };
            }
            return false;
        }
        if !grant.is_null() {
            let mut handles = [grant, std::ptr::null_mut()];
            let mut count = 1u32;
            if let Some(p) = parent {
                handles[1] = p as _;
                count = 2;
            }
            // SAFETY: `handles[..count]` contains valid open handles live for the wait; `grant` is closed once.
            unsafe {
                WaitForMultipleObjects(count, handles.as_ptr(), 0, 5_000);
                CloseHandle(grant);
            }
        }
        if let Some(p) = parent {
            // SAFETY: `p` is a valid open process handle owned by this function and closed once.
            unsafe { CloseHandle(p as _) };
        }
        true
    });
}

/// In a child a parent followed (it made our event): true, and the pipe to the launcher
/// waits until this process turns out to be the game (a game SDK, a game-sized window,
/// or the parent gone), then connects. False otherwise: connect now.
pub fn claim_later() -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        EVENT_MODIFY_STATE, OpenEventW, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
    };
    const SYNCHRONIZE: u32 = 0x0010_0000;
    // SAFETY: `follow_event(...)` is a NUL-terminated UTF-16 string live for the call.
    let event = unsafe {
        OpenEventW(
            EVENT_MODIFY_STATE,
            0,
            follow_event(std::process::id()).as_ptr(),
        )
    };
    if event.is_null() {
        return false;
    }
    STATE.mark_followed();
    let event = event as usize;
    let parent = parent_process();
    // A slot the starter holds is ours once this is the game (`give_up_lan` there),
    // unless the parent is sharing the overlay while keeping its LAN bridge (`Follow::Share`).
    let shared = is_shared_follow(std::process::id())
        || crate::config::HookConfig::global().process.share_overlay;
    if shared {
        log!(
            "child: running in overlay-only mode (Follow::Share); parent launcher keeps networking active"
        );
    }
    if !shared && let Some(p) = parent {
        // SAFETY: `p` is a valid open process handle returned by `parent_process()`.
        let pid = unsafe { windows_sys::Win32::System::Threading::GetProcessId(p as _) };
        if pid != 0 {
            peerparty_core::take_slot_from(pid);
        }
    }
    log!(
        "child: started by a starter that passed peerparty on; the overlay comes here once this is the game"
    );
    if let Err(e) = std::thread::Builder::new()
        .name("peerparty-claim".into())
        .spawn(move || {
            let why = loop {
                // A program this one started took the pipe first: nothing to claim.
                if crate::ipc::handed_over() {
                    if shared {
                        signal_parent_handover();
                    }
                    // SAFETY: `event` and `parent` are owned by this thread and closed once.
                    unsafe {
                        CloseHandle(event as _);
                        if let Some(p) = parent {
                            CloseHandle(p as _);
                        }
                    }
                    return;
                }
                if STATE.sdk_seen() {
                    break "a game SDK loaded";
                }
                if game_window() {
                    break "it shows a game-sized window";
                }
                // SAFETY: `p` is a valid open process handle owned by this thread.
                if parent.is_none_or(|p| unsafe { WaitForSingleObject(p as _, 0) } == 0) {
                    break "the program that started it has ended";
                }
                std::thread::sleep(std::time::Duration::from_millis(250));
            };
            log!("child: this is the game ({why}): asking for the launcher's pipe");
            // The parent's answer: its grant (no other program took the overlay first), or
            // its end (then nothing else holds the pipe).
            // SAFETY: `grant_event(...)` is a NUL-terminated UTF-16 string live for the call.
            let grant =
                unsafe { OpenEventW(SYNCHRONIZE, 0, grant_event(std::process::id()).as_ptr()) };
            // SAFETY: `event` is a valid open event handle owned by this thread and closed once.
            unsafe {
                SetEvent(event as _);
                CloseHandle(event as _);
            }
            let granted = match (grant.is_null(), parent) {
                (true, _) | (_, None) => true,
                (false, Some(p)) => {
                    let handles = [grant, p as _];
                    // SAFETY: `grant` and `p` are both valid open handles for the wait.
                    let r = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, 10_000) };
                    r == 0 || r == 1
                }
            };
            // SAFETY: `grant` (if non-null) and `parent` (if Some) are owned here and closed once.
            unsafe {
                if !grant.is_null() {
                    CloseHandle(grant);
                }
                if let Some(p) = parent {
                    CloseHandle(p as _);
                }
            }
            if !granted {
                log!("child: the overlay went to another program; this one goes without it");
                return;
            }
            crate::ipc::start();
        })
    {
        log!("child: could not start claim waiter: {e}; connecting IPC directly");
        // SAFETY: Thread spawn failed, so this function owns `event` and `parent` and closes them.
        unsafe {
            CloseHandle(event as _);
            if let Some(p) = parent {
                CloseHandle(p as _);
            }
        }
        return false;
    }
    true
}
