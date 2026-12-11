pub use peerparty_hook_eos::{
    answer_restart_check, attach, current_lobby, enabled, is_custom_invite, is_request_to_join,
    join_info, product_user_id, reject_request_to_join, takes_presence_joins,
};

/// PeerParty's overlay opened or closed: games listening for EOS's display settings
/// hear it as Epic's overlay.
pub static OVERLAY: crate::overlay::OverlayListener = crate::overlay::OverlayListener {
    on_overlay_visible: peerparty_hook_eos::on_overlay_visible,
};

/// EOS lobbies, sessions and presence carry invites; its custom invites and requests to
/// join are EOS's alone (`hook_eos/src/eos/custominvites.rs`).
pub static INVITES: crate::invite::InviteCarrier = crate::invite::InviteCarrier {
    front: crate::net::Front::Eos,
    namespaces: &[peerparty_hook_eos::LOBBY_NS, peerparty_hook_eos::SESSIONS_NS],
    current_lobby,
    my_connect: || Some(join_info()).filter(|c| !c.is_empty()),
    in_our_session: |_| false,
    accept_invite: |connect, ns| {
        use crate::invite::Claim;
        if is_custom_invite(connect) {
            Claim::Sole
        } else if match ns {
            Some(n) => n == peerparty_hook_eos::LOBBY_NS || n == peerparty_hook_eos::SESSIONS_NS,
            None => !connect.is_empty() && takes_presence_joins(),
        } {
            Claim::Fallback
        } else {
            Claim::No
        }
    },
    join_requests: Some(crate::invite::JoinRequests {
        is_request: is_request_to_join,
        is_reply: peerparty_hook_eos::is_request_response,
        decline: reject_request_to_join,
    }),
    diagnosis: || None,
};

/// Wires the host `hook` crate's callbacks into `peerparty_hook_eos`.
pub(crate) fn register_host() {
    peerparty_hook_eos::set_host(peerparty_hook_eos::EosHost {
        hub_steam_id: crate::hub::accounts::steam_id,
        hub_peer_of_steam_id: crate::hub::accounts::peer_of_steam_id,
        hub_xuid: crate::hub::accounts::xuid,
        hub_peer_of_xuid: crate::hub::accounts::peer_of_xuid,
        invite_connect_of_steam: || crate::invite::connect_of(crate::net::Front::Steam),
        invite_decision: |from, connect, lobby| match crate::invite::decision(from, connect, lobby) {
            crate::invite::Decision::Auto => peerparty_hook_eos::InviteDecision::Auto,
            crate::invite::Decision::Ask => peerparty_hook_eos::InviteDecision::Ask,
            crate::invite::Decision::Forced => peerparty_hook_eos::InviteDecision::Forced,
        },
        ipc_local_store: crate::ipc::local_store,
        net_enabled: crate::net::enabled,
        net_lan: crate::net::lan,
        net_subscribe_eos: || crate::net::subscribe(crate::net::Front::Eos),
        net_take_eos: || crate::net::take(crate::net::Front::Eos),
        net_set_presence: crate::net::set_presence,
        overlay_visible: crate::overlay::visible,
        overlay_close: crate::overlay::close,
        overlay_page: crate::overlay::page,
        saves_write_whole: crate::saves::write_whole,
        swap_register: crate::sys::swap::register,
        swap_patch_imports: crate::sys::swap::patch_imports,
        watch_stop: crate::watch::stop,
    });
}
