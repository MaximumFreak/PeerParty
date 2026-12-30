//! Room event routing and inbound socket/RPC/datagram dispatch for ODIN Voice 2.x.

use peerparty_core::{Lan, PeerId};
use peerparty_hook_rt::util::{encoding, json};

use crate::net::{self, Front};
use crate::voice::{self, RoomEvent};

use super::super::state::{
    MAX_MSG_LEN, MAX_USER_DATA, decode_hello, decode_position, decode_v2_datagram,
    decode_v2_socket_data, decode_v2_socket_reset, encode_hello, peer_id_u32, wire,
};
use super::super::x64::to_cstring;
use super::dispatch::{STATE, dispatch_calls, rpc_notification};
use super::types::{
    MAX_PEERS_PER_ROOM, OdinDatagramProperties, OdinSocket, OdinSocketKind, PendingV2Call,
    SocketState, V2State,
};

pub(super) const MAX_INBOUND_SOCKETS_PER_PEER: usize = 64;
pub(super) const MAX_INBOUND_SOCKETS_PER_ROOM: usize = 256;

pub(super) fn handle_socket_data(
    s: &mut V2State,
    rid: usize,
    peer: PeerId,
    bytes: &[u8],
    calls: &mut Vec<PendingV2Call>,
) {
    let Some((kind_byte, label, priority, payload)) = decode_v2_socket_data(bytes) else {
        return;
    };
    let room_meta = s.rooms.get(&rid).map(|r| {
        let odin_id = r
            .peers
            .get(&peer)
            .map_or_else(|| peer_id_u32(peer), |rp| rp.odin_id);
        (r.ptr, odin_id, r.callbacks)
    });
    let Some((room_ptr, odin_id, cbs)) = room_meta else {
        return;
    };
    let Some(on_socket) = cbs.on_socket else {
        return;
    };
    let key = (rid, odin_id, label);
    let sock_ptr = if let Some(&existing_id) = s.inbound_sockets.get(&key)
        && let Some(sk) = s.sockets.get(&existing_id)
    {
        sk.ptr
    } else {
        let (mut room_count, mut peer_count) = (0usize, 0usize);
        for &(k_rid, k_peer, _) in s.inbound_sockets.keys() {
            if k_rid == rid {
                room_count += 1;
                if k_peer == odin_id {
                    peer_count += 1;
                }
            }
        }
        if peer_count >= MAX_INBOUND_SOCKETS_PER_PEER || room_count >= MAX_INBOUND_SOCKETS_PER_ROOM
        {
            crate::log::throttled_key(("odin v2 inbound socket cap", &odin_id), 10, |n| {
                crate::log!(
                    "odin(v2): dropping inbound socket label={label} peer={odin_id} room={rid} (peer={peer_count}/{MAX_INBOUND_SOCKETS_PER_PEER}, room={room_count}/{MAX_INBOUND_SOCKETS_PER_ROOM}) n={n}"
                );
            });
            return;
        }
        let sid = s.alloc_id();
        let raw_sock = Box::into_raw(Box::new(OdinSocket { id: sid })) as usize;
        let kind = if kind_byte == 1 {
            OdinSocketKind::Unreliable
        } else {
            OdinSocketKind::Reliable
        };
        s.sockets.insert(
            sid,
            SocketState {
                ptr: raw_sock,
                room_id: rid,
                room_ptr,
                kind,
                is_inbound: true,
                remote_peer_id: odin_id,
                label,
                priority,
                send_closed: false,
            },
        );
        s.inbound_sockets.insert(key, sid);
        raw_sock
    };
    calls.push(PendingV2Call::Socket {
        socket_ptr: sock_ptr,
        cb: on_socket,
        user_data: cbs.user_data,
        bytes: payload.to_vec(),
    });
}

fn handle_room_data(
    s: &mut V2State,
    rid: usize,
    peer: PeerId,
    bytes: &[u8],
    calls: &mut Vec<PendingV2Call>,
) {
    let Some(&tag) = bytes.first() else {
        return;
    };
    match tag {
        wire::HELLO => {
            let Some(hello) = decode_hello(bytes) else {
                return;
            };
            if let Some(r) = s.rooms.get_mut(&rid)
                && !r.peers.contains_key(&peer)
            {
                if r.peers.len() >= MAX_PEERS_PER_ROOM {
                    return;
                }
                let ud_b64 = encoding::base64(&hello.user_data);
                r.peers.insert(
                    peer,
                    super::RemotePeerV2 {
                        lan_peer: peer,
                        odin_id: hello.peer_id,
                        user_id: hello.user_id.clone(),
                    },
                );
                if let Some(on_rpc) = r.callbacks.on_rpc {
                    calls.push(PendingV2Call::Rpc {
                        room_ptr: r.ptr,
                        cb: on_rpc,
                        user_data: r.callbacks.user_data,
                        json: rpc_notification(
                            "PeerJoined",
                            json::Json::obj(vec![
                                ("peer_id", json::Json::u64(u64::from(hello.peer_id))),
                                ("user_id", json::Json::str(hello.user_id)),
                                ("user_data", json::Json::str(ud_b64)),
                            ]),
                        ),
                    });
                }
            }
        }
        wire::PEER_USER_DATA => {
            let payload: Vec<u8> = bytes
                .get(1..)
                .unwrap_or(&[])
                .iter()
                .copied()
                .take(MAX_USER_DATA)
                .collect();
            if let Some(r) = s.rooms.get(&rid)
                && let Some(rp) = r.peers.get(&peer)
            {
                let odin_id = rp.odin_id;
                if let Some(on_rpc) = r.callbacks.on_rpc {
                    calls.push(PendingV2Call::Rpc {
                        room_ptr: r.ptr,
                        cb: on_rpc,
                        user_data: r.callbacks.user_data,
                        json: rpc_notification(
                            "PeerUserDataChanged",
                            json::Json::obj(vec![
                                ("peer_id", json::Json::u64(u64::from(odin_id))),
                                ("user_data", json::Json::str(encoding::base64(&payload))),
                            ]),
                        ),
                    });
                }
            }
        }
        wire::ROOM_USER_DATA => {
            let payload: Vec<u8> = bytes
                .get(1..)
                .unwrap_or(&[])
                .iter()
                .copied()
                .take(MAX_USER_DATA)
                .collect();
            if let Some(r) = s.rooms.get_mut(&rid) {
                r.room_user_data = payload.clone();
                if let Some(on_rpc) = r.callbacks.on_rpc {
                    calls.push(PendingV2Call::Rpc {
                        room_ptr: r.ptr,
                        cb: on_rpc,
                        user_data: r.callbacks.user_data,
                        json: rpc_notification(
                            "RoomUserDataChanged",
                            json::Json::obj(vec![(
                                "user_data",
                                json::Json::str(encoding::base64(&payload)),
                            )]),
                        ),
                    });
                }
            }
        }
        wire::POSITION => {
            let _ = decode_position(bytes);
        }
        wire::MESSAGE => {
            let payload: Vec<u8> = bytes
                .get(1..)
                .unwrap_or(&[])
                .iter()
                .copied()
                .take(MAX_MSG_LEN)
                .collect();
            if let Some(r) = s.rooms.get_mut(&rid) {
                let odin_id = r
                    .peers
                    .get(&peer)
                    .map_or_else(|| peer_id_u32(peer), |rp| rp.odin_id);
                if let Some(on_rpc) = r.callbacks.on_rpc {
                    calls.push(PendingV2Call::Rpc {
                        room_ptr: r.ptr,
                        cb: on_rpc,
                        user_data: r.callbacks.user_data,
                        json: rpc_notification(
                            "MessageReceived",
                            json::Json::obj(vec![
                                ("sender_peer_id", json::Json::u64(u64::from(odin_id))),
                                ("message", json::Json::str(encoding::base64(&payload))),
                            ]),
                        ),
                    });
                }
            }
        }
        wire::V2_DATAGRAM => {
            if let Some((channel_mask, ssrc_id, payload)) = decode_v2_datagram(bytes)
                && let Some(r) = s.rooms.get_mut(&rid)
            {
                r.stats.udp_rx_datagrams = r.stats.udp_rx_datagrams.saturating_add(1);
                r.stats.udp_rx_bytes = r.stats.udp_rx_bytes.saturating_add(payload.len() as u64);
                let odin_id = r
                    .peers
                    .get(&peer)
                    .map_or_else(|| peer_id_u32(peer), |rp| rp.odin_id);
                if let Some(on_datagram) = r.callbacks.on_datagram {
                    calls.push(PendingV2Call::Datagram {
                        room_ptr: r.ptr,
                        cb: on_datagram,
                        user_data: r.callbacks.user_data,
                        props: OdinDatagramProperties {
                            peer_id: odin_id,
                            channel_mask,
                            ssrc_id,
                            reserved: [0; 4],
                        },
                        bytes: payload.to_vec(),
                        cipher_ptr: r.cipher_ptr,
                    });
                }
            }
        }
        wire::V2_SOCKET_DATA => handle_socket_data(s, rid, peer, bytes, calls),
        wire::V2_SOCKET_RESET => {
            if let Some(label) = decode_v2_socket_reset(bytes) {
                let odin_id = s.rooms.get(&rid).map(|r| {
                    r.peers
                        .get(&peer)
                        .map_or_else(|| peer_id_u32(peer), |rp| rp.odin_id)
                });
                if let Some(odin_id) = odin_id
                    && let Some(&sid) = s.inbound_sockets.get(&(rid, odin_id, label))
                    && let Some(sk) = s.sockets.get_mut(&sid)
                {
                    sk.send_closed = true;
                }
            }
        }
        wire::V2_RPC => {
            if let Some(rest) = bytes.get(1..)
                && let Ok(text) = std::str::from_utf8(rest)
                && let Some(r) = s.rooms.get(&rid)
                && let Some(on_rpc) = r.callbacks.on_rpc
            {
                calls.push(PendingV2Call::Rpc {
                    room_ptr: r.ptr,
                    cb: on_rpc,
                    user_data: r.callbacks.user_data,
                    json: to_cstring(text),
                });
            }
        }
        _ => {}
    }
}

fn handle_room_event(
    s: &mut V2State,
    rid: usize,
    voice_room: &str,
    ev: RoomEvent,
    hellos: &mut Vec<(String, PeerId, Vec<u8>)>,
    calls: &mut Vec<PendingV2Call>,
) {
    match ev {
        RoomEvent::Joined(peer) => {
            if let Some(r) = s.rooms.get(&rid) {
                let msg = encode_hello(
                    r.own_peer_id,
                    &r.own_user_id,
                    &r.own_user_data,
                    Some(r.own_pos),
                );
                hellos.push((voice_room.to_string(), peer, msg));
            }
        }
        RoomEvent::Left(peer) => {
            let removed = s.rooms.get_mut(&rid).and_then(|r| {
                r.peers
                    .remove(&peer)
                    .map(|p| (p.odin_id, r.ptr, r.callbacks))
            });
            if let Some((odin_id, room_ptr, cbs)) = removed
                && let Some(on_rpc) = cbs.on_rpc
            {
                calls.push(PendingV2Call::Rpc {
                    room_ptr,
                    cb: on_rpc,
                    user_data: cbs.user_data,
                    json: rpc_notification(
                        "PeerLeft",
                        json::Json::obj(vec![("peer_id", json::Json::u64(u64::from(odin_id)))]),
                    ),
                });
            }
        }
        RoomEvent::Data(peer, bytes) => handle_room_data(s, rid, peer, &bytes, calls),
        RoomEvent::Audio(_, _) | RoomEvent::Speaking(_, _) => {}
    }
}

pub(super) fn pump_once(lan: &Lan) {
    for ev in net::take(Front::Odin) {
        voice::on_event(lan, &ev);
    }
    voice::pump(lan);

    let mut calls: Vec<PendingV2Call> = Vec::new();
    let mut hellos: Vec<(String, PeerId, Vec<u8>)> = Vec::new();

    {
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        if !s.initialized {
            return;
        }
        let room_ids: Vec<usize> = s.rooms.keys().copied().collect();
        for rid in room_ids {
            let Some((voice_room, closed)) =
                s.rooms.get(&rid).map(|r| (r.voice_room.clone(), r.closed))
            else {
                continue;
            };
            if closed {
                continue;
            }
            for ev in voice::take(&voice_room) {
                handle_room_event(&mut s, rid, &voice_room, ev, &mut hellos, &mut calls);
            }
        }
    }

    for (voice_room, peer, msg) in hellos {
        voice::send_data_to(lan, &voice_room, &[peer], &msg);
    }
    dispatch_calls(calls);
}
