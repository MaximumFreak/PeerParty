//! Epic Online Services (EOS) SDK interception layer for PeerParty.

#[allow(unused_imports)]
pub(crate) use peerparty_hook_rt::{log, log_throttled, sys, util};
pub(crate) use peerparty_hook_voice as voice;

mod host;
pub(crate) use host::{hub, invite, ipc, net, overlay, saves, watch};

mod eos;

pub use eos::{
    LOBBY_NS, SESSIONS_NS, answer_restart_check, attach, current_lobby, enabled, is_custom_invite,
    is_request_response, is_request_to_join, join_info, on_overlay_visible, product_user_id,
    reject_request_to_join, takes_presence_joins,
};
pub use host::{EosHost, InviteDecision, set_host};
