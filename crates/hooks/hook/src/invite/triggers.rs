//! OS triggers for LAN invites (`--invite` event, launcher button, foreground PID slot, and chime).

use std::sync::Once;
use std::time::Duration;

use crate::log;
use crate::net;

use super::{EVENT_ACK, EVENT_LAST, EVENT_NAME, FRONT_MAP, everyone};

static START: Once = Once::new();

/// Where the last game in front writes its process id (null if it couldn't be shared).
fn front_slot() -> *mut u32 {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, FILE_MAP_ALL_ACCESS, MapViewOfFile, PAGE_READWRITE,
    };
    let name: Vec<u16> = FRONT_MAP.encode_utf16().chain(Some(0)).collect();
    // SAFETY: `name` is a NUL-terminated UTF-16 string; `map` is checked non-null before mapping,
    // and on map failure `CloseHandle(map)` releases it cleanly. On success `map` stays open for
    // the process lifetime so `Local\peerparty.front` remains in the Windows object namespace.
    unsafe {
        let map = CreateFileMappingW(
            INVALID_HANDLE_VALUE,
            std::ptr::null(),
            PAGE_READWRITE,
            0,
            4,
            name.as_ptr(),
        );
        if map.is_null() {
            return std::ptr::null_mut();
        }
        let view = MapViewOfFile(map, FILE_MAP_ALL_ACCESS, 0, 0, 4);
        if view.Value.is_null() {
            CloseHandle(map);
            return std::ptr::null_mut();
        }
        // Keep `map` open for the process lifetime: closing the last handle removes
        // `Local\peerparty.front` from the Windows object namespace even while this
        // view stays mapped, which isolates each game's PID slot into its own section.
        view.Value.cast()
    }
}

/// Triggers act in the game in front: `--invite` reaches every copy.
fn in_front() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowThreadProcessId,
    };
    let mut pid = 0u32;
    // SAFETY: `GetForegroundWindow` returns a window handle or null (accepted by
    // `GetWindowThreadProcessId`), and `&mut pid` is a valid aligned `u32` out-pointer.
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), &mut pid) };
    pid == std::process::id()
}

pub(super) fn beep(ok: bool) {
    use windows_sys::Win32::System::Diagnostics::Debug::MessageBeep;
    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONASTERISK, MB_ICONHAND};
    // SAFETY: `MessageBeep` takes a standard icon flag constant and has no pointer preconditions.
    unsafe { MessageBeep(if ok { MB_ICONASTERISK } else { MB_ICONHAND }) };
}

/// Starts the trigger thread (once).
pub(crate) fn start() {
    if !net::enabled() {
        return;
    }
    START.call_once(|| {
        if let Err(err) = std::thread::Builder::new()
            .name("peerparty-invite".into())
            .spawn(run)
        {
            crate::log!("invite: failed to spawn peerparty-invite thread: {err}");
        }
    });
}

/// Waits on the `--invite` event and the launcher's button.
fn run() {
    use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
    use windows_sys::Win32::System::Threading::{
        CreateEventW, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
    };
    // Manual reset: `peerparty --invite` sets it, then clears it a moment later.
    let open = |name: &str| {
        let name: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        // SAFETY: `name` is a NUL-terminated UTF-16 string and null security attributes use defaults.
        unsafe { CreateEventW(std::ptr::null(), 1, 0, name.as_ptr()) }
    };
    let (event, last, ack) = (open(EVENT_NAME), open(EVENT_LAST), open(EVENT_ACK));
    let front = front_slot();
    let me = std::process::id();
    let mut last_was_set = false;
    log!("invite triggers: `peerparty --invite`, the launcher's button, the overlay");
    let mut was_set = false;
    loop {
        let wait = if !was_set && !last_was_set { 1000 } else { 50 };
        if event.is_null() {
            std::thread::sleep(Duration::from_millis(u64::from(wait)));
        } else {
            // Sleeps until either is set, or the time is up.
            if last.is_null() {
                // SAFETY: `event` is checked non-null above and remains open for the thread lifetime.
                unsafe { WaitForSingleObject(event, wait) };
            } else {
                // SAFETY: Both `event` and `last` are non-null open handles in the stack array of length 2.
                unsafe { WaitForMultipleObjects(2, [event, last].as_ptr(), 0, wait) };
            }
            // SAFETY: `event` is a non-null open event handle.
            let set = unsafe { WaitForSingleObject(event, 0) } == WAIT_OBJECT_0;
            let in_front = in_front();
            if in_front && !front.is_null() {
                // SAFETY: `front` is a non-null 4-byte aligned mapping view kept mapped for the process lifetime.
                unsafe { front.write_volatile(me) };
            }
            // The launcher's button: its window is in front, so the game meant is the
            // one that was before it.
            // SAFETY: `last` is checked non-null before calling `WaitForSingleObject`.
            let last_set =
                !last.is_null() && unsafe { WaitForSingleObject(last, 0) } == WAIT_OBJECT_0;
            // SAFETY: `front` is checked non-null before reading; it points to a 4-byte mapped PID slot.
            let mine = in_front || (!front.is_null() && unsafe { front.read_volatile() } == me);
            if (set && !was_set && in_front) || (last_set && !last_was_set && mine) {
                log!(
                    "invite: triggered by {}",
                    if set {
                        "peerparty --invite"
                    } else {
                        "the launcher"
                    }
                );
                if !ack.is_null() {
                    // SAFETY: `ack` is checked non-null and is an open event handle.
                    unsafe { SetEvent(ack) };
                }
                everyone();
            }
            if set || last_set {
                // Still set: don't spin on it until the sender clears it.
                std::thread::sleep(Duration::from_millis(50));
            }
            was_set = set;
            last_was_set = last_set;
        }
    }
}
