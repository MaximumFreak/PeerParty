//! Discord Game SDK (`discord_game_sdk.dll`) interception, lobbies, rich presence,
//! invites, P2P networking, and local storage layer for PeerParty.

pub(crate) use peerparty_hook_rt::{log, sys, util};

mod host;
pub(crate) use host::{invite, ipc, net, overlay};

mod discord;

pub use discord::{NS, attach, current_lobby, my_connect, overlay_changed, takes_joins};
pub use host::{DiscordHost, InviteDecision, set_host};
