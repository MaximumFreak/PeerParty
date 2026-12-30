//! Discord Game SDK (`discord_game_sdk.dll`) and Discord Social SDK (`discord_partner_sdk.dll`)
//! interception, lobbies, rich presence, invites, messaging, P2P networking, and local storage
//! layer for PeerParty.

#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable)
)]

pub(crate) use peerparty_hook_rt::{log, sys, util};

pub(crate) use peerparty_hook_rt::host::{invite, ipc, net, overlay, swap};

mod discord;
pub(crate) mod events;
mod social;

pub use discord::{NS, attach, overlay_changed};
pub use peerparty_hook_rt::host::{HostServices as DiscordHost, InviteDecision, set_host};
pub use social::attach as attach_social;

/// Our published Discord activity join secret, if any (Game SDK or Social SDK).
pub fn my_connect() -> Option<String> {
    discord::my_connect().or_else(social::my_connect)
}

/// Our currently connected Discord LAN lobby, if any (Game SDK or Social SDK).
pub fn current_lobby() -> Option<peerparty_core::Lobby> {
    discord::current_lobby().or_else(social::current_lobby)
}

/// Whether the game has registered Discord activity join/invite listeners (Game SDK or Social SDK).
pub fn takes_joins() -> bool {
    discord::takes_joins() || social::takes_joins()
}

#[cfg(test)]
pub(crate) fn test_guard() -> std::sync::MutexGuard<'static, ()> {
    static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}
