pub(crate) use peerparty_hook_discord::{attach, attach_social};

pub(crate) static INVITES: crate::invite::InviteCarrier = crate::invite::InviteCarrier {
    front: crate::net::Front::Discord,
    namespaces: &[peerparty_hook_discord::NS],
    current_lobby: peerparty_hook_discord::current_lobby,
    my_connect: peerparty_hook_discord::my_connect,
    in_our_session: |_| false,
    accept_invite: |connect, ns| {
        if (ns.is_none() || ns == Some(peerparty_hook_discord::NS))
            && !connect.is_empty()
            && peerparty_hook_discord::takes_joins()
        {
            crate::invite::Claim::Takes
        } else {
            crate::invite::Claim::No
        }
    },
    join_requests: None,
    diagnosis: || None,
};

/// The game hears PeerParty's overlay as Discord's (`IDiscordOverlayEvents::on_toggle`).
pub(crate) static OVERLAY: crate::overlay::OverlayListener = crate::overlay::OverlayListener {
    on_overlay_visible: peerparty_hook_discord::overlay_changed,
};

pub(crate) fn register_host() {
    crate::register_host_services();
}
