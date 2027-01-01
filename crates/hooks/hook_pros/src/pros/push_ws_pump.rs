//! Background `Front::Pros` LAN event and packet pump for Hydra Push WebSockets.

use std::sync::OnceLock;
use std::time::Duration;

use peerparty_core::{Event, JoinResult, Lan, MemberStatus, PeerId};

use crate::net::Front;
use crate::sys::lock_order::{LockLevel, lock_ordered};

use super::super::auth::peer_user_id;
use super::super::presence;
use super::{
    CHAT_SOCK, INVITE_SOCK, MAX_RELAY_PAYLOAD, PARTY_NS, PUSH_MSG_PRESENCE_PARTY_UPDATE,
    PUSH_MSG_PRESENCE_SESSION_UPDATE, PUSH_MSG_PRESENCE_USER_UPDATE, PUSH_MSG_SIGNALING,
    SESSION_NS, SIG_SOCK, broadcast_push, ensure_signaling_sender, searches, state,
};

/// Background LAN pump interval.
const PUMP_POLL: Duration = Duration::from_millis(20);
/// Maximum packets drained per `receive_batch_where_channel` call.
const PACKET_BATCH_LIMIT: usize = 256;

/// Ensures the background `Front::Pros` LAN event/packet pump thread is running.
pub fn ensure_pump() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        crate::net::subscribe(Front::Pros);
        if let Err(e) = std::thread::Builder::new()
            .name("peerparty-pros-pump".into())
            .spawn(pump_loop)
        {
            crate::log!("pros: could not start event pump: {e}");
        }
    });
}

fn pump_loop() {
    let mut batch = Vec::new();
    loop {
        if let Some(lan) = crate::net::lan_if_started() {
            for ev in crate::net::take(Front::Pros) {
                handle_lan_event(lan, ev);
            }
            loop {
                batch.clear();
                if lan.receive_batch_where_channel(
                    PACKET_BATCH_LIMIT,
                    |_, s| s == SIG_SOCK || s == CHAT_SOCK || s == INVITE_SOCK,
                    &mut batch,
                ) == 0
                {
                    break;
                }
                let peer_ids = lan.peer_ids();
                for pkt in batch.drain(..) {
                    if peer_ids.contains(&pkt.peer) {
                        handle_lan_packet(lan, pkt.peer, &pkt.socket, &pkt.data);
                    }
                }
            }
        }
        crate::net::wait_events(Front::Pros, PUMP_POLL);
    }
}

fn handle_lan_event(lan: &Lan, ev: Event) {
    match ev {
        Event::ChanRequest { peer, socket } => {
            if socket == SIG_SOCK || socket == CHAT_SOCK || socket == INVITE_SOCK {
                lan.accept(peer, &socket);
            }
        }
        Event::JoinDone { lobby, result } => {
            let waiters = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "pros.push_ws");
                st.join_waiter_order.retain(|k| k != &lobby);
                st.join_waiters.remove(&lobby)
            };
            if let Some(list) = waiters {
                for (_, tx) in list {
                    let _ = tx.send(result);
                }
            }
            if result == JoinResult::Ok {
                notify_lobby_updated(lan, &lobby);
            }
        }
        Event::SearchDone { search, results } => {
            searches().complete(search, results);
        }
        Event::LobbyUpdated { lobby } => {
            notify_lobby_updated(lan, &lobby);
        }
        Event::MemberStatus {
            lobby,
            member: _,
            status: MemberStatus::Joined | MemberStatus::Left,
        } => {
            notify_lobby_updated(lan, &lobby);
        }
        Event::PeerJoined(peer) | Event::PresenceChanged(peer) => {
            let payload = presence::encode_user_presence_update(peer, true);
            broadcast_push(PUSH_MSG_PRESENCE_USER_UPDATE, Some(&payload));
        }
        Event::PeerLeft(peer) => {
            let payload = presence::encode_user_presence_update(peer, false);
            broadcast_push(PUSH_MSG_PRESENCE_USER_UPDATE, Some(&payload));
        }
        _ => {}
    }
}

fn notify_lobby_updated(lan: &Lan, lobby_id: &str) {
    let Some(lobby) = lan.lobby(lobby_id) else {
        return;
    };
    if lobby.namespace == SESSION_NS {
        let payload = presence::encode_session_update(&lobby, None);
        broadcast_push(PUSH_MSG_PRESENCE_SESSION_UPDATE, Some(&payload));
    } else if lobby.namespace == PARTY_NS {
        let payload = presence::encode_party_update(&lobby, None);
        broadcast_push(PUSH_MSG_PRESENCE_PARTY_UPDATE, Some(&payload));
    }
}

fn handle_lan_packet(lan: &Lan, from: PeerId, socket: &str, data: &[u8]) {
    if data.is_empty() || data.len() > MAX_RELAY_PAYLOAD {
        return;
    }
    if socket == SIG_SOCK {
        // Overwrite field 3 (`user_id_from`) with the verified sender peer's PROS user ID
        // so a LAN peer cannot spoof another peer's identity.
        if let Some(verified) = ensure_signaling_sender(data, &peer_user_id(from))
            && verified.len() <= MAX_RELAY_PAYLOAD
        {
            broadcast_push(PUSH_MSG_SIGNALING, Some(&verified));
        }
    } else if socket == CHAT_SOCK {
        presence::ingest_lan_chat(from, data);
    } else if socket == INVITE_SOCK {
        // Re-notify on invite packet if the peer is known and referenced a lobby.
        let text = String::from_utf8_lossy(data);
        notify_lobby_updated(lan, text.trim());
    }
}
