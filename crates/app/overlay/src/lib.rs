//! The overlay's pages, drawn with egui into a software canvas (raster.rs).
//!
//! Built for controllers first: every page is a list of rows, one selected at a time.
//! Up / down (d-pad, stick, arrow keys) moves, south (A / Cross, Enter, Space) does the
//! row's main action, west (X / Square, the Delete or X key) its second one, north (Y /
//! Triangle, the Y key) its details, left / right changes a setting, the shoulders (Q /
//! E, Page Up / Down) switch pages, east (B / Circle, Escape) goes back and closes. The
//! mouse works too: hovering selects a row, clicking acts.
//!
//! It's for what can be done in the game now; how it looks and opens is set in the
//! PeerParty window. Two pages: Players (what keeps them out, invites, everyone once, in
//! groups) and Network (this PC's firewall, the home network, the internet); a
//! split-screen session has a third, Split screen, first. A player's page and the
//! connection details open from them, and B goes back.

#![forbid(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable)
)]

mod render;
mod rows;
mod state;
#[cfg(test)]
mod tests_render;
#[cfg(test)]
mod tests_state;
mod types;

pub use peerparty_rt::game_state::{
    Firewall, GameState, LobbyInfo, NetInfo, Peer, PendingInvite, VoiceState, arrival_text,
    block_text, invite_text, layer_name, layer_off_effect, layer_off_text, layers, lobby_kind,
    notice_text, other_version_detail, other_version_title, sdk_label,
};
pub use render::{background, panel_rect};
pub use state::Overlay;
pub use types::{Cmd, Nav, NavAct, NavDir, Page, PlayerSeat, PlayersMode, Seats, Toast};

pub(crate) use peerparty_input::pad::Style;
pub(crate) use peerparty_protocol::ipc::InviteBlock;
pub(crate) use peerparty_ui_kit::icons::Icon;
pub(crate) use peerparty_ui_kit::theme::TEXT;
#[cfg(test)]
use types::toast_duration;
pub(crate) use types::{
    Action, BLOCK_ARMED, BLOCK_UNDO, BlockState, DIM, LIST_ROOM, MOVED_HOLD, PANEL, PANEL_TOP,
    PageRef, ROW, ROW_SEL, Row, Tone, arrow, tab_icon, tab_name,
};
