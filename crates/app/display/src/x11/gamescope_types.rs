//! Named parameter structs for Gamescope X11 window/focus helpers.

use super::ffi::{Atom, Window};

pub(super) struct PidFocusRequest {
    pub target_pid: u32,
    pub active: bool,
    pub app_id: u32,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct DemoteWindowInfo {
    pub is_peer: bool,
    pub is_steam_system: bool,
    pub is_steam_pid: bool,
    pub steam_game: Option<u32>,
    pub has_wine_hwnd_style: bool,
    pub is_session_child: bool,
    pub viewable: bool,
    pub width: i32,
    pub height: i32,
}

pub(super) struct SweepRequest<'a> {
    pub comp_win: Window,
    pub self_pid: u32,
    pub force_rewrite: bool,
    pub dump_reason: Option<&'a str>,
}

pub(super) struct RaiseCompositorRequest {
    pub win: Window,
    pub net_active_window: Atom,
    pub net_wm_state: Atom,
    pub above: Atom,
    pub in_gs: bool,
    pub reclaim_focus: bool,
}
