//! LAN event to Steam `ISteamNetworking` callback translation.

use super::{
    CloseReason, ConnectFail, Event, P2P_SESSION_CONNECT_FAIL, P2P_SESSION_REQUEST, P2P_TIMEOUT,
    SOCKET, STATE, SessionRequest, TO_CLIENT, TO_SERVER, bytes, first_failure, is_steam_p2p,
    is_to_server, lan, log, steam_id,
};

pub fn on_event(ev: &Event) {
    match ev {
        Event::ChanRequest { peer, socket }
            if socket == TO_CLIENT
                && crate::steam::lock_sdk(&STATE.contacted, "steam.p2p.contacted")
                    .contains(peer) =>
        {
            if let Some(lan) = lan() {
                lan.accept(*peer, TO_CLIENT);
            }
        }
        Event::ChanRequest { peer, socket } if is_steam_p2p(socket) => {
            let remote = if socket == TO_CLIENT {
                crate::steam::gs::server_id_of(*peer).unwrap_or_else(|| steam_id(*peer))
            } else {
                steam_id(*peer)
            };
            log!("steam-lan P2P session request from {remote}");
            crate::steam::inject(P2P_SESSION_REQUEST, bytes(&SessionRequest { remote }));
        }
        Event::ChanRequest { peer, socket } if is_to_server(socket) => {
            let remote = steam_id(*peer);
            log!("steam-lan game server P2P session request from {remote}");
            crate::steam::inject_server(P2P_SESSION_REQUEST, bytes(&SessionRequest { remote }));
        }
        Event::ChanClosed {
            peer,
            socket,
            reason: CloseReason::Lost,
        } if is_steam_p2p(socket) || is_to_server(socket) => {
            // The game-server sockets carry both directions: a client that sent to
            // this host's game server hears that the game server is gone; the host's
            // game server hears that the player is.
            let server_link = socket == TO_SERVER || socket == TO_CLIENT;
            let client_side = !server_link
                || crate::steam::lock_sdk(&STATE.contacted, "steam.p2p.contacted").contains(peer);
            let remote = if server_link && client_side {
                crate::steam::gs::server_id_of(*peer).unwrap_or_else(|| steam_id(*peer))
            } else {
                steam_id(*peer)
            };
            // Both of a game server link's sockets close together: one callback.
            if !first_failure(!client_side, remote) {
                return;
            }
            crate::steam::lock_sdk(&STATE.used, "steam.p2p.used").remove(&(!client_side, remote));
            super::bump_used_epoch();
            let recv_socket = if !client_side {
                TO_SERVER
            } else if server_link {
                TO_CLIENT
            } else {
                SOCKET
            };
            crate::steam::lock_sdk(&STATE.ext_inbox, "steam.p2p.ext_inbox").drop_peer(
                !client_side,
                *peer,
                Some(recv_socket),
            );
            let fail = bytes(&ConnectFail {
                remote,
                error: P2P_TIMEOUT,
            });
            if client_side {
                crate::steam::inject(P2P_SESSION_CONNECT_FAIL, fail);
            } else {
                crate::steam::inject_server(P2P_SESSION_CONNECT_FAIL, fail);
            }
        }
        Event::PeerLeft(peer) => {
            crate::steam::lock_sdk(&STATE.contacted, "steam.p2p.contacted").remove(peer);
            super::bump_contacted_epoch();
            let mut ids = crate::steam::lan::known_steam_ids(*peer);
            ids.extend(crate::steam::gs::server_ids_of(*peer));
            {
                let mut used = crate::steam::lock_sdk(&STATE.used, "steam.p2p.used");
                for id in &ids {
                    used.remove(&(false, *id));
                    used.remove(&(true, *id));
                }
            }
            super::bump_used_epoch();
            {
                let mut fail =
                    crate::steam::lock_sdk(&STATE.last_failure, "steam.p2p.last_failure");
                for id in &ids {
                    fail.remove(&(false, *id));
                    fail.remove(&(true, *id));
                }
            }
            let mut ext = crate::steam::lock_sdk(&STATE.ext_inbox, "steam.p2p.ext_inbox");
            ext.drop_peer(false, *peer, None);
            ext.drop_peer(true, *peer, None);
        }
        _ => {}
    }
}
