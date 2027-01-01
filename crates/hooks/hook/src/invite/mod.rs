//! LAN invites, for games with an invite button and for games without one.
//!
//! An invite carries where to go: the game's Steam rich presence `connect` string (what
//! a Steam friend joining us would get) or its EOS presence join info, and/or the EOS
//! lobby or session or Steam lobby we're in. The receiving
//! copy accepts it through whichever SDK the game listens on (see net.rs).
//!
//! Without an in-game invite button, any of these invites every other player of this game
//! to where we are:
//! - the overlay's "Invite everyone" button (a command over ipc.rs).
//! - `peerparty --invite` (for a keyboard hotkey, e.g. from AutoHotkey), which sets the
//!   named event `Local\peerparty.invite`.
//! - the launcher's "Invite local players" button, for the game that was in front.
//!
//! A game that never publishes where to join (no Steam rich presence `connect`, no SDK
//! lobby PeerParty can hand over) but sends invites of its own (its friends list, through
//! Steam's InviteUserToGame) shows PeerParty what an invite looks like: when that invite
//! names the lobby the game is in (a Unity lobby's id, say), it's kept for this game
//! (`%LOCALAPPDATA%\peerparty\invite-templates`) with the lobby id as a placeholder, and
//! from then on PeerParty's own invites and Join requests send it with the current
//! lobby's id. Until the game has sent one, the overlay says so.
//!
//! Invites that arrive are accepted at once only when the player turned that on
//! (`PEERPARTY_INVITES=auto`, or the setting; see settings.rs). Otherwise each front end
//! tells the game one arrived, where its SDK has such an event, and the invite waits here
//! until the player accepts or declines it in the overlay. Accepting delivers it again,
//! and the front ends then send the SDK's "accepted" event (`decision` says which).

mod delivery;
mod join;
mod learned;
mod queue;
mod state;
mod triggers;
mod types;
pub(crate) mod typing;

use peerparty_core::{Lobby, PeerId};
use peerparty_protocol::ipc::Notice;

use crate::log;
use crate::net::{self, Front};

pub use delivery::current_lobby;
pub(crate) use delivery::register_carriers;
pub use join::{can_invite, in_our_session, join_answered, join_requested, request_join, why_not};
pub use queue::{accept, arrived, code_arrived, decision, decline, pending, type_clipboard};
pub use types::Claim;

use std::sync::OnceLock;

use delivery::{beep, carriers, deliver_to, here, my_connect, name_of, real_connect};
use learned::learn;
#[cfg(test)]
use types::pick_connect;

pub(crate) struct InviteHostHooks {
    pub dialog_target: fn() -> Option<(String, Option<Lobby>)>,
    pub overlay_visible: fn() -> bool,
    pub ipc_enabled: fn() -> bool,
    pub note_notice: fn(Notice),
    pub official_in_use: fn() -> Vec<&'static str>,
}

static HOST_HOOKS: OnceLock<InviteHostHooks> = OnceLock::new();

pub(crate) fn register_host_hooks(hooks: InviteHostHooks) {
    if HOST_HOOKS.set(hooks).is_err() {
        crate::log!(
            "warning: invite::register_host_hooks called more than once; ignoring duplicate"
        );
    }
}

fn dialog_target() -> Option<(String, Option<Lobby>)> {
    HOST_HOOKS.get().and_then(|h| (h.dialog_target)())
}

pub(super) fn overlay_visible() -> bool {
    HOST_HOOKS.get().is_some_and(|h| (h.overlay_visible)())
}

pub(super) fn ipc_enabled() -> bool {
    HOST_HOOKS.get().is_some_and(|h| (h.ipc_enabled)())
}

pub(super) fn note_notice(notice: Notice) {
    if let Some(h) = HOST_HOOKS.get() {
        (h.note_notice)(notice);
    }
}

pub(super) fn official_in_use() -> Vec<&'static str> {
    HOST_HOOKS
        .get()
        .map(|h| (h.official_in_use)())
        .unwrap_or_default()
}

/// Starts the OS invite trigger thread.
pub(crate) fn start() {
    triggers::start(everyone);
}

#[cfg(test)]
use join::why_not_for;
#[cfg(test)]
use learned::{fill, template_of};
#[cfg(test)]
use peerparty_core::Event;
#[cfg(test)]
use peerparty_protocol::ipc::InviteBlock;
#[cfg(test)]
use queue::{Accepted, accept_pending, auto_rule};
#[cfg(test)]
use state::{
    Decision, FORCED_FOR, FORCED_PENDING_FOR, ForcedEntry, PENDING_MAX, Pending, STATE, key,
    push_pending,
};
#[cfg(test)]
use std::time::Instant;

/// The front end that accepts an invite: one only, or the game would join twice. The
/// strongest claim among the SDKs the game uses (`fronts`) wins, the first in the table
/// on a tie; a `Sole` or `InGame` claim wins whether or not the game uses that SDK.
pub fn taker(connect: &str, ns: Option<&str>, fronts: &[Front]) -> Option<Front> {
    let mut best: Option<(Claim, Front)> = None;
    for c in carriers() {
        let claim = (c.accept_invite)(connect, ns);
        if claim == Claim::No || (claim < Claim::Sole && !fronts.contains(&c.front)) {
            continue;
        }
        if best.is_none_or(|(b, _)| claim > b) {
            best = Some((claim, c.front));
        }
    }
    best.map(|(_, f)| f)
}

/// The lobbies the carriers keep on the LAN that we're in.
pub fn my_carrier_lobbies(lan: &peerparty_core::Lan) -> Vec<Lobby> {
    carriers()
        .iter()
        .flat_map(|c| c.namespaces.iter())
        .flat_map(|ns| lan.my_lobbies(ns))
        .collect()
}

/// Whether `connect` is where one of the carriers' presence already points.
pub fn is_my_connect(connect: &str) -> bool {
    !connect.is_empty()
        && carriers()
            .iter()
            .any(|c| (c.my_connect)().is_some_and(|m| m == connect))
}

/// Where a friend joining us through `front`'s presence should go (empty: nowhere).
pub fn connect_of(front: Front) -> String {
    carriers()
        .iter()
        .find(|c| c.front == front)
        .and_then(|c| (c.my_connect)())
        .unwrap_or_default()
}

/// Sends an invite with an explicit connect string (the game's own invite button).
/// The lobby we're in rides along. Returns how many peers it reached.
pub fn send(to: Option<PeerId>, connect: &str) -> usize {
    let lobby = current_lobby();
    learn(connect, lobby.as_ref().map(|l| l.id.as_str()));
    deliver_to(to, connect, here()).len()
}

/// Invites to a Steam lobby (the game's "invite to lobby"), with our `connect` presence
/// for games that join through that instead.
pub fn send_lobby(to: Option<PeerId>, lobby: Lobby) -> usize {
    deliver_to(to, &real_connect().unwrap_or_default(), Some(lobby)).len()
}

/// Invites everyone on this network to wherever we are: our presence `connect` and/or
/// lobby. Room and public players are only ever invited one at a time, by name.
pub fn everyone() -> usize {
    to(None)
}

/// Invites one player (or everyone) to wherever we are, with a chime: an error chime
/// when we aren't anywhere yet.
pub fn to(target: Option<PeerId>) -> usize {
    let (connect, lobby) = dialog_target().unwrap_or_else(|| (my_connect(), here()));
    if connect.is_empty() && lobby.is_none() {
        let fronts = net::fronts();
        let why = join::why_not_with(&fronts);
        log!("invite: nothing to invite to: {}", why.english());
        for d in carriers()
            .iter()
            .filter(|c| fronts.contains(&c.front))
            .filter_map(|c| (c.diagnosis)())
        {
            log!("invite: {d}");
        }
        note_notice(Notice::cant_invite(why));
        beep(false);
        return 0;
    }
    let reached = deliver_to(target, &connect, lobby);
    let n = reached.len();
    if n > 0 {
        let names: Vec<String> = reached.iter().map(|p| name_of(*p)).collect();
        note_notice(Notice::invite_sent(&names));
    } else {
        note_notice(Notice::nobody_to_invite());
    }
    beep(n > 0);
    n
}

/// Whether a window belonging to this process currently has keyboard focus.
pub(super) fn game_in_front() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowThreadProcessId,
    };
    let mut pid = 0u32;
    // SAFETY: `GetForegroundWindow` returns a window handle or null (accepted by
    // `GetWindowThreadProcessId`), and `&mut pid` is a valid aligned `u32` out-pointer.
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), &mut pid) };
    pid == std::process::id()
}

#[cfg(test)]
mod tests;
