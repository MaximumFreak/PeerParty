pub(crate) use peerparty_hook_eos::{
    answer_restart_check, attach, current_lobby, enabled, is_custom_invite, is_request_to_join,
    join_info, product_user_id, reject_request_to_join, takes_presence_joins,
};

/// PeerParty's overlay opened or closed: games listening for EOS's display settings
/// hear it as Epic's overlay.
pub(crate) static OVERLAY: crate::overlay::OverlayListener = crate::overlay::OverlayListener {
    on_overlay_visible: peerparty_hook_eos::on_overlay_visible,
};

/// EOS lobbies, sessions and presence carry invites; its custom invites and requests to
/// join are EOS's alone (`hook_eos/src/eos/custominvites.rs`).
pub(crate) static INVITES: crate::invite::InviteCarrier = crate::invite::InviteCarrier {
    front: crate::net::Front::Eos,
    namespaces: &[
        peerparty_hook_eos::LOBBY_NS,
        peerparty_hook_eos::SESSIONS_NS,
    ],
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

/// Wires the host `hook` crate's callbacks into `peerparty_hook_rt::host`.
pub(crate) fn register_host() {
    crate::register_host_services();
}
