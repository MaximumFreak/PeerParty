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

/// In the parent, before the child `pid` runs: the event it signals once it is the game
/// (and its grant, `grant_event`, made with it).
pub(super) fn make_follow_event(pid: u32) -> Option<usize> {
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
    STATE.push_grant(pid, grant as usize);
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
        unsafe { windows_sys::Win32::Foundation::CloseHandle(grant) };
        return None;
    }
    Some(event as usize)
}

/// In the parent: once the child `pid` signals `event` (it is the game), let the
/// launcher's pipe go to it. A child that ends without becoming the game ends the wait.
pub(super) fn hand_over_when_claimed(event: usize, process: usize, pid: u32, image: &str) {
    use windows_sys::Win32::Foundation::{
        CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, INFINITE, WaitForMultipleObjects,
    };
    // Our own handle to the child: the caller may close the one CreateProcess gave it.
    let mut child: HANDLE = std::ptr::null_mut();
    let me = unsafe { GetCurrentProcess() };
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
    let child = if dup { child as usize } else { 0 };
    let image = image.to_string();
    if let Err(e) = std::thread::Builder::new()
        .name("peerparty-follow".into())
        .spawn(move || {
            let handles: Vec<HANDLE> = [event, child]
                .into_iter()
                .filter(|&h| h != 0)
                .map(|h| h as HANDLE)
                .collect();
            let claimed = unsafe {
                WaitForMultipleObjects(handles.len() as u32, handles.as_ptr(), 0, INFINITE)
            } == 0;
            let grant = STATE.remove_grant(pid);
            if claimed {
                // Once: a second program that looks like the game too doesn't take the
                // overlay from the first.
                if STATE.claim_grant() || crate::ipc::handed_over() {
                    log!(
                        "child: {image} (pid {pid}) looks like the game too, but the overlay went to another program already"
                    );
                } else {
                    log!("child: {image} (pid {pid}) is the game: the launcher goes to it");
                    give_up_lan();
                    // Its frames aren't the game's: the game's copy of the hook shares its own
                    // into the same ring once it's told to (the session sends it again).
                    if crate::video::capture::enabled() {
                        log!("child: this starter's frames stop going to the split-screen window");
                        crate::video::set_capture(false, None, None, None, false);
                    }
                    crate::ipc::hand_over();
                    if let Some(g) = grant {
                        unsafe { windows_sys::Win32::System::Threading::SetEvent(g as _) };
                    }
                }
            }
            for h in handles.into_iter().chain(grant.map(|g| g as HANDLE)) {
                unsafe { CloseHandle(h) };
            }
        })
    {
        log!("child: could not start hand-over waiter for pid {pid}: {e}");
        let grant = STATE.remove_grant(pid);
        for h in [event, child]
            .into_iter()
            .filter(|&h| h != 0)
            .chain(grant)
            .map(|h| h as HANDLE)
        {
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
    let ntdll = unsafe { GetModuleHandleW(wide("ntdll.dll").as_ptr()) };
    let f = unsafe { GetProcAddress(ntdll, c"NtQueryInformationProcess".as_ptr().cast()) }?;
    let query: unsafe extern "system" fn(isize, u32, *mut BasicInfo, u32, *mut u32) -> i32 =
        unsafe { std::mem::transmute(f) };
    let mut info: BasicInfo = unsafe { std::mem::zeroed() };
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
    let mut h = unsafe {
        OpenProcess(
            PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            0,
            info.parent as u32,
        )
    };
    if h.is_null() {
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
    unsafe extern "system" fn each(w: HWND, look: LPARAM) -> i32 {
        let look = unsafe { &mut *(look as *mut Look) };
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(w, &mut pid) };
        if pid != std::process::id() || unsafe { IsWindowVisible(w) } == 0 {
            return 1;
        }
        let mut r = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        if unsafe { GetWindowRect(w, &mut r) } != 0
            && r.right - r.left >= look.min.0
            && r.bottom - r.top >= look.min.1
        {
            look.found = true;
            return 0;
        }
        1
    }
    let mut look = Look {
        min: game_window_min(crate::window::virtual_size()),
        found: false,
    };
    unsafe { EnumWindows(Some(each), &mut look as *mut Look as LPARAM) };
    look.found
}

/// In a pure starter/bridge helper (`is_helper()`) that never calls `claim_later()`
/// itself: when it launches the real game (`Follow::HandOver`), signal its own parent's
/// follow event (if any) and wait for its grant event (or exit) before resuming the
/// grandchild, so the parent finishes releasing the host IPC pipe, split-screen capture,
/// and LAN slot before the grandchild connects.
pub(super) fn signal_parent_handover() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        EVENT_MODIFY_STATE, OpenEventW, SetEvent, WaitForMultipleObjects,
    };
    const SYNCHRONIZE: u32 = 0x0010_0000;
    static SIGNALED: AtomicBool = AtomicBool::new(false);
    if SIGNALED.swap(true, Ordering::AcqRel) {
        return;
    }
    let pid = std::process::id();
    let event = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, follow_event(pid).as_ptr()) };
    if event.is_null() {
        return;
    }
    let grant = unsafe { OpenEventW(SYNCHRONIZE, 0, grant_event(pid).as_ptr()) };
    let parent = parent_process();
    unsafe {
        SetEvent(event);
        CloseHandle(event);
    }
    if !grant.is_null() {
        let mut handles = vec![grant];
        if let Some(p) = parent {
            handles.push(p as _);
        }
        unsafe {
            WaitForMultipleObjects(handles.len() as u32, handles.as_ptr(), 0, 5_000);
            CloseHandle(grant);
        }
    }
    if let Some(p) = parent {
        unsafe { CloseHandle(p as _) };
    }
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
    // A slot the starter holds is ours once this is the game (`give_up_lan` there).
    if let Some(p) = parent {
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
                if parent.is_none_or(|p| unsafe { WaitForSingleObject(p as _, 0) } == 0) {
                    break "the program that started it has ended";
                }
                std::thread::sleep(std::time::Duration::from_millis(250));
            };
            log!("child: this is the game ({why}): asking for the launcher's pipe");
            // The parent's answer: its grant (no other program took the overlay first), or
            // its end (then nothing else holds the pipe).
            let grant =
                unsafe { OpenEventW(SYNCHRONIZE, 0, grant_event(std::process::id()).as_ptr()) };
            unsafe {
                SetEvent(event as _);
                CloseHandle(event as _);
            }
            let granted = match (grant.is_null(), parent) {
                (true, _) | (_, None) => true,
                (false, Some(p)) => {
                    let handles = [grant, p as _];
                    let r = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, 10_000) };
                    r == 0 || r == 1
                }
            };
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
