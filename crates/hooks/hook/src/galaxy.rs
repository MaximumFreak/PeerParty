use crate::service_types::{Claim, Front, InviteCarrier, OverlayListener};

pub(crate) use peerparty_hook_galaxy::attach;

pub(crate) static INVITES: InviteCarrier = InviteCarrier {
    front: Front::Galaxy,
    namespaces: &[peerparty_hook_galaxy::NS],
    current_lobby: || None,
    my_connect: peerparty_hook_galaxy::my_connect,
    in_our_session: |_| false,
    accept_invite: |connect, ns| {
        if ns.is_none() && !connect.is_empty() && peerparty_hook_galaxy::takes_joins() {
            Claim::Takes
        } else {
            Claim::No
        }
    },
    join_requests: None,
    diagnosis: || None,
};

/// The game hears PeerParty's overlay as Galaxy's (`IOverlayVisibilityChangeListener`).
pub(crate) static OVERLAY: OverlayListener = OverlayListener {
    on_overlay_visible: peerparty_hook_galaxy::overlay_changed,
};
