//! The messages between the launcher and the hook in the game: one line of JSON each,
//! with its type in `t`.
//!
//! Up, hook to launcher (`HookMsg`): `state` (who we are, the players, the lobby,
//! invites waiting, settings), `open` (the game asked for an overlay page), `note` (a
//! result for the player, as a `Notice`), `local_saves`, `close`, `log`, `viewport` (the
//! game's frame size, window and graphics API), `surface` (the shared textures and fences
//! of its frames for a compositor, `frame_ring`).
//!
//! Down, launcher to hook (`HostMsg`): `invite`, `accept` / `decline`, `paste` / `copy`,
//! `join`, `block` / `unblock`, `mic` / `mute`, `set`, `overlay`, `pads_held`, `note` (a
//! line for the game's log), `frame` (the overlay frame's block), `instance` (this copy's
//! `InstanceSpec`, changed), `input_shm` (its virtual input block), `capture` (its frames
//! for a compositor, on or off, with the `frame_ring` block and the event to set).
//!
//! Notices carry a code and their arguments, so the launcher says them in the player's
//! language without matching English sentences. Their English (`Notice::title` and
//! `detail`) goes along too, for logs and for a reader that doesn't know the code.

use std::io::BufRead;

#[cfg(test)]
use crate::json::Json;

mod messages;
mod notice;

pub use messages::{HookMsg, HostMsg, SurfaceMsg, WinInput};
#[cfg(test)]
use notice::MAX_ITEMS;
pub use notice::{InviteBlock, Notice, NoticeCode, msg_type};

/// The longest line the launcher takes from the hook (a state with many players and
/// lobbies is a few tens of KB).
pub const MAX_HOOK_LINE: usize = 4 << 20;
/// The longest line the hook takes from the launcher (a frame name, settings, a paste).
pub const MAX_HOST_LINE: usize = 1 << 20;

/// Named Windows event the hook's invite thread watches (`--invite` / Invite button).
pub const INVITE_EVENT: &str = "Local\\peerparty.invite";
/// Named Windows event inviting from the last foreground game window.
pub const INVITE_LAST_EVENT: &str = "Local\\peerparty.invite.last";
/// Named Windows acknowledgement event signaled by the hook once it handles an invite trigger.
pub const INVITE_ACK_EVENT: &str = "Local\\peerparty.invite.ack";

/// Reads one line of at most `max` bytes into `buf`, without its `\n` or `\r\n`: false at
/// the end, on an error, or for a line that runs past `max` or the end of the stream
/// (the sender is broken: the connection ends rather than growing without end).
pub fn read_line_capped<R: BufRead>(r: &mut R, buf: &mut Vec<u8>, max: usize) -> bool {
    use std::io::Read;
    buf.clear();
    match r
        .by_ref()
        .take((max as u64).saturating_add(1))
        .read_until(b'\n', buf)
    {
        Ok(0) | Err(_) => false,
        Ok(_) if buf.last() == Some(&b'\n') => {
            buf.pop();
            if buf.last() == Some(&b'\r') {
                buf.pop();
            }
            true
        }
        Ok(_) => false,
    }
}

#[cfg(test)]
mod tests;
