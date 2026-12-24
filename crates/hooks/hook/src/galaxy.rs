pub(crate) use peerparty_hook_galaxy::attach;

pub(crate) static INVITES: crate::invite::InviteCarrier = crate::invite::InviteCarrier {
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
pub(crate) static OVERLAY: crate::overlay::OverlayListener = crate::overlay::OverlayListener {
    on_overlay_visible: peerparty_hook_galaxy::overlay_changed,
};

pub(crate) fn register_host() {
    crate::register_host_services();
}
