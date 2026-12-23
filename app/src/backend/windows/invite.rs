//! `peerparty --invite` and the window's Invite button: named events the hook's invite
//! thread waits on (hook/src/invite/mod.rs), and the window's Close all.

use std::ptr;

use windows_sys::Win32::Foundation::CloseHandle;

use super::{os_error, wide};

pub use peerparty_protocol::ipc::{INVITE_ACK_EVENT, INVITE_EVENT, INVITE_LAST_EVENT};

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct InviteError(pub String);

/// Asks a running game to invite every player on the network: the game in front, or
/// with `last` the one that was last in front (for the launcher's own button, pressed
/// while the launcher is). Whether a game took it up: a game not in front, or none
/// running, doesn't, and saying "sent" then sent the player looking for an invite that
/// never went.
pub fn signal_invite(last: bool) -> Result<bool, InviteError> {
    signal_named(
        if last {
            INVITE_LAST_EVENT
        } else {
            INVITE_EVENT
        },
        INVITE_ACK_EVENT,
        1500,
    )
}

/// Sets `event` until a game answers on `ack` or `wait_ms` is up, then clears both. An
/// answer left from before doesn't count: `ack` is cleared first.
fn signal_named(event: &str, ack: &str, wait_ms: u32) -> Result<bool, InviteError> {
    use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
    use windows_sys::Win32::System::Threading::{
        CreateEventW, ResetEvent, SetEvent, WaitForSingleObject,
    };
    // SAFETY: `wide(name)` yields a NUL-terminated UTF-16 string alive for the duration of `CreateEventW`,
    // and the security attributes pointer is null (default descriptor).
    let open = |name: &str| unsafe { CreateEventW(ptr::null(), 1, 0, wide(name).as_ptr()) };
    // SAFETY: Handles returned by `open` are checked for null before use and closed exactly once.
    unsafe {
        let (event, ack) = (open(event), open(ack));
        if event.is_null() || ack.is_null() {
            let e = InviteError(os_error("CreateEvent"));
            for h in [event, ack] {
                if !h.is_null() {
                    CloseHandle(h);
                }
            }
            return Err(e);
        }
        ResetEvent(ack);
        SetEvent(event);
        // A game's trigger thread wakes on the event; one that is busy takes a moment.
        let taken = WaitForSingleObject(ack, wait_ms) == WAIT_OBJECT_0;
        ResetEvent(event);
        ResetEvent(ack);
        CloseHandle(event);
        CloseHandle(ack);
        Ok(taken)
    }
}

/// The event PeerParty's window sets to close the game this peerparty.exe (process
/// `pid`) started: Close all on its Now playing card.
pub fn close_event(pid: u32) -> Vec<u16> {
    wide(format!("Local\\peerparty-close-{pid}"))
}

/// Close all: asks the peerparty.exe of process `pid` to close the game it started.
/// Whether it was asked (it has the event while its game runs).
pub fn close_game(pid: u32) -> bool {
    use windows_sys::Win32::System::Threading::{EVENT_MODIFY_STATE, OpenEventW, SetEvent};
    // SAFETY: `close_event(pid)` is a live NUL-terminated UTF-16 buffer; `ev` is null-checked
    // before `SetEvent`/`CloseHandle` and closed once.
    unsafe {
        let ev = OpenEventW(EVENT_MODIFY_STATE, 0, close_event(pid).as_ptr());
        if ev.is_null() {
            return false;
        }
        let asked = SetEvent(ev) != 0;
        CloseHandle(ev);
        asked
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shared invite event constants are distinct non-empty Local\\ named events.
    #[test]
    fn invite_event_names_are_distinct_local_events() {
        let names = [INVITE_EVENT, INVITE_LAST_EVENT, INVITE_ACK_EVENT];
        for n in names {
            assert!(n.starts_with("Local\\peerparty.invite"), "unexpected {n}");
        }
        assert_ne!(INVITE_EVENT, INVITE_LAST_EVENT);
        assert_ne!(INVITE_EVENT, INVITE_ACK_EVENT);
        assert_ne!(INVITE_LAST_EVENT, INVITE_ACK_EVENT);
    }

    /// An invite reports whether a game took it: no game is a "no" (after the wait), an
    /// answer left from an earlier invite doesn't count, a game's answer is a "yes", and
    /// the event is cleared after either (a game started later isn't triggered by it).
    /// Names of its own, so a game running on this PC isn't asked.
    #[test]
    fn an_invite_says_whether_a_game_took_it() {
        use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
        use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};
        let id = std::process::id();
        let (event, ack) = (
            format!("Local\\peerparty.test.invite.{id}"),
            format!("Local\\peerparty.test.invite.ack.{id}"),
        );
        let open = |name: &str| {
            // SAFETY: `wide(name)` is a live NUL-terminated UTF-16 string and lpEventAttributes is null.
            let h = unsafe { CreateEventW(ptr::null(), 1, 0, wide(name).as_ptr()) };
            assert!(!h.is_null());
            h as usize
        };
        let (ev, ak) = (open(&event), open(&ack));
        // Nobody listening, and an old answer still set.
        // SAFETY: `ak` is a valid event handle created above and not yet closed.
        unsafe { SetEvent(ak as _) };
        let start = std::time::Instant::now();
        assert_eq!(signal_named(&event, &ack, 300), Ok(false));
        assert!(start.elapsed() >= std::time::Duration::from_millis(250));
        assert_eq!(
            // SAFETY: `ev` is a valid event handle created above and not yet closed.
            unsafe { WaitForSingleObject(ev as _, 0) },
            WAIT_TIMEOUT,
            "the event was left set"
        );
        // A game that answers, the way hook/src/invite.rs does.
        let game = std::thread::spawn(move || {
            // SAFETY: `ev` remains open until after `game.join()` below.
            let woke = unsafe { WaitForSingleObject(ev as _, 5000) } == WAIT_OBJECT_0;
            if woke {
                // SAFETY: `ak` remains open until after `game.join()` below.
                unsafe { SetEvent(ak as _) };
            }
            woke
        });
        assert_eq!(signal_named(&event, &ack, 5000), Ok(true));
        assert!(game.join().unwrap());
        assert_eq!(
            // SAFETY: `ev` is still valid until closed at the end of this test.
            unsafe { WaitForSingleObject(ev as _, 0) },
            WAIT_TIMEOUT,
            "the event was left set"
        );
        assert_eq!(
            // SAFETY: `ak` is still valid until closed at the end of this test.
            unsafe { WaitForSingleObject(ak as _, 0) },
            WAIT_TIMEOUT,
            "the answer was left set"
        );
        // SAFETY: Both handles were created by `open` and are closed once after `game.join()`.
        unsafe {
            CloseHandle(ev as _);
            CloseHandle(ak as _);
        }
    }
}
