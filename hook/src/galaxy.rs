pub use peerparty_hook_galaxy::attach;

pub static INVITES: crate::invite::InviteCarrier = crate::invite::InviteCarrier {
    front: crate::net::Front::Galaxy,
    namespaces: &[peerparty_hook_galaxy::NS],
    current_lobby: || None,
    my_connect: peerparty_hook_galaxy::my_connect,
    in_our_session: |_| false,
    accept_invite: |connect, ns| {
        if ns.is_none() && !connect.is_empty() && peerparty_hook_galaxy::takes_joins() {
            crate::invite::Claim::Takes
        } else {
            crate::invite::Claim::No
        }
    },
    join_requests: None,
    diagnosis: || None,
};

/// The game hears PeerParty's overlay as Galaxy's (`IOverlayVisibilityChangeListener`).
pub static OVERLAY: crate::overlay::OverlayListener = crate::overlay::OverlayListener {
    on_overlay_visible: peerparty_hook_galaxy::overlay_changed,
};

pub fn register_host() {
    peerparty_hook_galaxy::set_host(peerparty_hook_galaxy::GalaxyHost {
        invite_decision: |from, connect, lobby| match crate::invite::decision(from, connect, lobby) {
            crate::invite::Decision::Auto => peerparty_hook_galaxy::InviteDecision::Auto,
            crate::invite::Decision::Ask => peerparty_hook_galaxy::InviteDecision::Ask,
            crate::invite::Decision::Forced => peerparty_hook_galaxy::InviteDecision::Forced,
        },
        invite_send: crate::invite::send,
        ipc_enabled: crate::ipc::enabled,
        ipc_local_store: crate::ipc::local_store,
        ipc_note_notice: crate::ipc::note_notice,
        net_enabled: crate::net::enabled,
        net_lan: crate::net::lan,
        net_set_presence: crate::net::set_presence,
        net_subscribe_galaxy: || crate::net::subscribe(crate::net::Front::Galaxy),
        net_take_galaxy: || crate::net::take(crate::net::Front::Galaxy),
        overlay_visible: crate::overlay::visible,
        overlay_invite_dialog: crate::overlay::invite_dialog,
        saves_write_whole: crate::saves::write_whole,
    });
}
