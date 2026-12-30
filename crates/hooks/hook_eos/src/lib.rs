//! Epic Online Services (EOS) SDK interception layer for PeerParty.

#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable)
)]

pub(crate) use peerparty_hook_rt::{log, log_throttled, sys, util};
pub(crate) use peerparty_hook_voice as voice;

pub(crate) use peerparty_hook_rt::host::{hub, invite, ipc, net, overlay, saves, swap, watch};

#[cfg_attr(
    not(windows),
    expect(
        dead_code,
        reason = "EOS detour entry points and dispatch graph are armed only on Windows"
    )
)]
mod eos;

pub use eos::{
    LOBBY_NS, SESSIONS_NS, answer_restart_check, attach, current_lobby, enabled, is_custom_invite,
    is_request_response, is_request_to_join, join_info, on_overlay_visible, product_user_id,
    reject_request_to_join, takes_presence_joins,
};
pub use peerparty_hook_rt::host::{HostServices as EosHost, InviteDecision, set_host};
