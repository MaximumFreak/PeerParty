//! Shared row context and argument structs for `players` and `players_rows`.

use std::borrow::Cow;

use eframe::egui::Color32;

use super::{ShellPlayerRow, ShellSessionView};

pub(super) struct LocalRowCtx<'a> {
    pub(super) view: &'a ShellSessionView,
    pub(super) active_copy: usize,
    pub(super) active_game: &'a peerparty_rt::game_state::GameState,
    pub(super) pl: &'a ShellPlayerRow,
    pub(super) col: Color32,
    pub(super) is_active: bool,
    pub(super) is_starting: bool,
    pub(super) matched_peer: Option<&'a peerparty_rt::game_state::Peer>,
    pub(super) expanded: bool,
    pub(super) has_own_ip: bool,
    pub(super) local_ip: Option<Cow<'a, str>>,
    pub(super) internet_ip: Option<&'a str>,
}

pub(super) struct LocalPlayerRowArgs<'a> {
    pub(super) view: &'a ShellSessionView,
    pub(super) active_copy: usize,
    pub(super) active_game: &'a peerparty_rt::game_state::GameState,
    pub(super) pl: &'a ShellPlayerRow,
    pub(super) matched_peer: Option<&'a peerparty_rt::game_state::Peer>,
}

pub(super) struct PeerRowArgs<'a> {
    pub(super) active_copy: usize,
    pub(super) total_players: usize,
    pub(super) game: &'a peerparty_rt::game_state::GameState,
    pub(super) peer: &'a peerparty_rt::game_state::Peer,
}
