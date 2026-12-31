use std::collections::HashMap;
use std::time::Duration;

use peerparty_core::{Attr, Lobby, Member, Permission, Value};

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::encoding::uuid;
use crate::util::json::Json;
use crate::util::time::now_iso;

use super::super::auth::{local_identity, peer_from_user_id, peer_user_id};
use super::{
    CHAT_SOCK, MAX_RELAY_PAYLOAD, MAX_SESSION_ATTRS, MAX_TRACKED_LOBBIES, PARTY_NS, SIG_SOCK,
    all_friend_ids, encode_lobby_message, generate_join_code, parse_lobby_message,
    register_join_waiter, state,
};

pub(super) fn join_bracketed(items: &[String]) -> String {
    if items.is_empty() {
        return String::from("[]");
    }
    let content_len: usize = items.iter().map(String::len).sum();
    let mut out = String::with_capacity(1 + content_len + items.len());
    out.push('[');
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(item);
    }
    out.push(']');
    out
}

pub(super) fn repeat_bracketed(item: &str, count: usize) -> String {
    if count == 0 {
        return String::from("[]");
    }
    let mut out = String::with_capacity(1 + (item.len() + 1) * count);
    out.push('[');
    for i in 0..count {
        if i > 0 {
            out.push(',');
        }
        out.push_str(item);
    }
    out.push(']');
    out
}

fn handle_friend_or_status(
    msg_type: &str,
    id: &str,
    fields: &HashMap<String, String>,
) -> Option<String> {
    match msg_type {
        "offlineNotificationRequest" => Some(encode_lobby_message(&[
            ("type", "offlineNotificationResponse"),
            ("id", id),
            ("code", "0"),
        ])),
        "listOfFriendsRequest" => {
            let list = join_bracketed(&all_friend_ids());
            Some(encode_lobby_message(&[
                ("type", "listOfFriendsResponse"),
                ("id", id),
                ("code", "0"),
                ("friendsId", &list),
            ]))
        }
        "listIncomingFriendsRequest" => Some(encode_lobby_message(&[
            ("type", "listIncomingFriendsResponse"),
            ("id", id),
            ("code", "0"),
            ("friendsId", "[]"),
        ])),
        "listOutgoingFriendsRequest" => Some(encode_lobby_message(&[
            ("type", "listOutgoingFriendsResponse"),
            ("id", id),
            ("code", "0"),
            ("friendsId", "[]"),
        ])),
        "friendsStatusRequest" => {
            let friends = all_friend_ids();
            let count = friends.len();
            let seen_now = now_iso();
            let f_str = join_bracketed(&friends);
            let a_str = repeat_bracketed("online", count);
            let act_str = repeat_bracketed("", count);
            let s_str = repeat_bracketed(&seen_now, count);
            Some(encode_lobby_message(&[
                ("type", "friendsStatusResponse"),
                ("id", id),
                ("code", "0"),
                ("friendsId", &f_str),
                ("availability", &a_str),
                ("activity", &act_str),
                ("lastSeenAt", &s_str),
            ]))
        }
        "setUserStatusRequest" => {
            let avail = fields
                .get("availability")
                .map(String::as_str)
                .unwrap_or("online");
            let act = fields.get("activity").map(String::as_str).unwrap_or("");
            {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
                st.availability = avail.chars().take(32).collect();
                st.activity = act.chars().take(128).collect();
            }
            Some(encode_lobby_message(&[
                ("type", "setUserStatusResponse"),
                ("id", id),
                ("code", "0"),
            ]))
        }
        _ => None,
    }
}

fn handle_session_attr(
    msg_type: &str,
    id: &str,
    fields: &HashMap<String, String>,
) -> Option<String> {
    match msg_type {
        "setSessionAttributeRequest" => {
            let key = fields.get("key").map(String::as_str).unwrap_or("");
            let val = fields.get("value").map(String::as_str).unwrap_or("");
            if !key.is_empty() && key.len() <= 128 && val.len() <= 1024 {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
                if st.session_attrs.len() < MAX_SESSION_ATTRS || st.session_attrs.contains_key(key)
                {
                    st.session_attrs.insert(key.to_string(), val.to_string());
                }
            }
            Some(encode_lobby_message(&[
                ("type", "setSessionAttributeResponse"),
                ("id", id),
                ("code", "0"),
            ]))
        }
        "getSessionAttributeRequest" => {
            let key = fields.get("key").map(String::as_str).unwrap_or("");
            let val = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws")
                .session_attrs
                .get(key)
                .cloned()
                .unwrap_or_default();
            Some(encode_lobby_message(&[
                ("type", "getSessionAttributeResponse"),
                ("id", id),
                ("code", "0"),
                ("value", &val),
            ]))
        }
        "getAllSessionAttributeRequest" => {
            let attrs_json = {
                let st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
                let pairs: Vec<(String, Json)> = st
                    .session_attrs
                    .iter()
                    .map(|(k, v)| (k.clone(), Json::str(v)))
                    .collect();
                Json::Obj(pairs).to_string()
            };
            Some(encode_lobby_message(&[
                ("type", "getAllSessionAttributeResponse"),
                ("id", id),
                ("code", "0"),
                ("attributes", &attrs_json),
            ]))
        }
        _ => None,
    }
}

fn handle_chat_or_signal(
    msg_type: &str,
    id: &str,
    fields: &HashMap<String, String>,
) -> Option<String> {
    match msg_type {
        "joinDefaultChannelRequest" => Some(encode_lobby_message(&[
            ("type", "joinDefaultChannelResponse"),
            ("id", id),
            ("code", "0"),
            ("channelSlug", "default-channel"),
        ])),
        "channelChatRequest" => {
            let slug = fields
                .get("channelSlug")
                .map(String::as_str)
                .unwrap_or("default-channel");
            let payload = fields.get("payload").map(String::as_str).unwrap_or("");
            let pkt = Json::obj(vec![
                ("kind", Json::str("channel")),
                ("channelSlug", Json::str(slug)),
                ("payload", Json::str(payload)),
            ])
            .to_string();
            if pkt.len() <= MAX_RELAY_PAYLOAD
                && let Some(lan) = crate::net::lan()
            {
                for peer in lan.peer_ids() {
                    let res = lan.send(
                        peer,
                        CHAT_SOCK,
                        0,
                        pkt.as_bytes(),
                        peerparty_core::SendOpts::RELIABLE,
                    );
                    if !matches!(
                        res,
                        peerparty_core::SendResult::Sent | peerparty_core::SendResult::Held
                    ) {
                        crate::log!("accelbyte lobby_ws: chat lan.send returned {res:?}");
                    }
                }
            }
            Some(encode_lobby_message(&[
                ("type", "channelChatResponse"),
                ("id", id),
                ("code", "0"),
            ]))
        }
        "personalChatRequest" => {
            let to = fields.get("to").map(String::as_str).unwrap_or("");
            let payload = fields.get("payload").map(String::as_str).unwrap_or("");
            let pkt = Json::obj(vec![
                ("kind", Json::str("personal")),
                ("payload", Json::str(payload)),
            ])
            .to_string();
            if pkt.len() <= MAX_RELAY_PAYLOAD
                && let Some(target) = peer_from_user_id(to)
                && let Some(lan) = crate::net::lan()
            {
                let res = lan.send(
                    target,
                    CHAT_SOCK,
                    0,
                    pkt.as_bytes(),
                    peerparty_core::SendOpts::RELIABLE,
                );
                if !matches!(
                    res,
                    peerparty_core::SendResult::Sent | peerparty_core::SendResult::Held
                ) {
                    crate::log!("accelbyte lobby_ws: personal chat lan.send returned {res:?}");
                }
            }
            Some(encode_lobby_message(&[
                ("type", "personalChatResponse"),
                ("id", id),
                ("code", "0"),
            ]))
        }
        "partyChatRequest" => {
            let payload = fields.get("payload").map(String::as_str).unwrap_or("");
            let pkt = Json::obj(vec![
                ("kind", Json::str("party")),
                ("payload", Json::str(payload)),
            ])
            .to_string();
            if pkt.len() <= MAX_RELAY_PAYLOAD
                && let Some(lan) = crate::net::lan()
            {
                let party_id = {
                    let st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
                    st.ws_party_id
                        .clone()
                        .or_else(|| st.joined_parties.iter().next().cloned())
                };
                if let Some(pid) = party_id
                    && let Some(lobby) = lan.lobby(&pid)
                {
                    let me = lan.me();
                    for member in &lobby.members {
                        if member.id != me {
                            let res = lan.send(
                                member.id,
                                CHAT_SOCK,
                                0,
                                pkt.as_bytes(),
                                peerparty_core::SendOpts::RELIABLE,
                            );
                            if !matches!(
                                res,
                                peerparty_core::SendResult::Sent | peerparty_core::SendResult::Held
                            ) {
                                crate::log!("accelbyte lobby_ws: chat lan.send returned {res:?}");
                            }
                        }
                    }
                }
            }
            Some(encode_lobby_message(&[
                ("type", "partyChatResponse"),
                ("id", id),
                ("code", "0"),
            ]))
        }
        "signalingP2PNotif" => {
            let dest = fields
                .get("destinationId")
                .map(String::as_str)
                .unwrap_or("");
            let message = fields.get("message").map(String::as_str).unwrap_or("");
            let pkt = Json::obj(vec![("message", Json::str(message))]).to_string();
            if pkt.len() <= MAX_RELAY_PAYLOAD
                && let Some(target) = peer_from_user_id(dest)
                && let Some(lan) = crate::net::lan()
            {
                let res = lan.send(
                    target,
                    SIG_SOCK,
                    0,
                    pkt.as_bytes(),
                    peerparty_core::SendOpts::RELIABLE,
                );
                if !matches!(
                    res,
                    peerparty_core::SendResult::Sent | peerparty_core::SendResult::Held
                ) {
                    crate::log!("accelbyte lobby_ws: signaling lan.send returned {res:?}");
                }
            }
            None
        }
        _ => None,
    }
}

pub(super) fn join_bracketed_members(members: &[Member]) -> String {
    if members.is_empty() {
        return String::from("[]");
    }
    let mut out = String::with_capacity(1 + 33 * members.len());
    out.push('[');
    for (i, m) in members.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&crate::util::encoding::hex(&m.id.0));
    }
    out.push(']');
    out
}

pub(super) fn party_info_fields(resp_type: &str, id: &str, l: &Lobby) -> String {
    let leader = peer_user_id(l.owner);
    let m_str = join_bracketed_members(&l.members);
    encode_lobby_message(&[
        ("type", resp_type),
        ("id", id),
        ("code", "0"),
        ("partyId", &l.id),
        ("leaderId", &leader),
        ("members", &m_str),
        ("invitees", "[]"),
        ("invitationToken", &l.id),
    ])
}

fn handle_party_msg(msg_type: &str, id: &str, fields: &HashMap<String, String>) -> Option<String> {
    match msg_type {
        "partyCreateRequest" => {
            let (me_uid, _) = local_identity();
            let party_id = uuid();
            let code = generate_join_code();
            if let Some(lan) = crate::net::lan() {
                let mut lobby = Lobby::new(PARTY_NS);
                lobby.id = party_id.clone();
                lobby.owner = lan.me();
                lobby.max_members = 8;
                lobby.permission = Permission::Public;
                lobby.join_by_id = true;
                lobby.attrs = vec![Attr {
                    key: "code".into(),
                    value: Value::Str(code.clone()),
                    public: true,
                }];
                lobby.members = vec![Member {
                    id: lan.me(),
                    attrs: Vec::new(),
                }];
                if let Err(e) = lan.create_lobby(lobby) {
                    crate::log!("accelbyte lobby_ws: lan.create_lobby failed: {e:?}");
                    return Some(encode_lobby_message(&[
                        ("type", "partyCreateResponse"),
                        ("id", id),
                        ("code", "11233"),
                    ]));
                }
            }
            let prev = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
                let prev = st.ws_party_id.replace(party_id.clone());
                if let Some(p) = prev.as_deref()
                    && p != party_id.as_str()
                {
                    st.joined_parties.remove(p);
                }
                if st.joined_parties.len() < MAX_TRACKED_LOBBIES {
                    st.joined_parties.insert(party_id.clone());
                }
                prev
            };
            if let Some(prev) = prev
                && prev != party_id
                && let Some(lan) = crate::net::lan()
                && let Err(e) = lan.leave(&prev)
            {
                crate::log!("accelbyte lobby_ws: lan.leave({prev}) failed: {e:?}");
            }
            let members = format!("[{me_uid}]");
            Some(encode_lobby_message(&[
                ("type", "partyCreateResponse"),
                ("id", id),
                ("code", "0"),
                ("partyId", &party_id),
                ("leaderId", &me_uid),
                ("members", &members),
                ("invitees", "[]"),
                ("invitationToken", &party_id),
                ("partyCode", &code),
            ]))
        }
        "partyInfoRequest" => {
            let pid = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws")
                .ws_party_id
                .clone();
            let Some(pid) = pid else {
                return Some(encode_lobby_message(&[
                    ("type", "partyInfoResponse"),
                    ("id", id),
                    ("code", "11233"),
                ]));
            };
            match crate::net::lan().and_then(|lan| lan.lobby(&pid)) {
                Some(l) => Some(party_info_fields("partyInfoResponse", id, &l)),
                None => Some(encode_lobby_message(&[
                    ("type", "partyInfoResponse"),
                    ("id", id),
                    ("code", "11233"),
                ])),
            }
        }
        "partyLeaveRequest" => {
            let pid = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
                let taken = st.ws_party_id.take();
                if let Some(ref p) = taken {
                    st.joined_parties.remove(p);
                }
                taken
            };
            if let Some(pid) = pid
                && let Some(lan) = crate::net::lan()
                && let Err(e) = lan.leave(&pid)
            {
                crate::log!("accelbyte lobby_ws: lan.leave({pid}) failed: {e:?}");
            }
            Some(encode_lobby_message(&[
                ("type", "partyLeaveResponse"),
                ("id", id),
                ("code", "0"),
            ]))
        }
        "partyJoinRequest" => {
            let pid = fields.get("partyId").map(String::as_str).unwrap_or("");
            if pid.is_empty() {
                return Some(encode_lobby_message(&[
                    ("type", "partyJoinResponse"),
                    ("id", id),
                    ("code", "11233"),
                ]));
            }
            let rx = register_join_waiter(pid);
            let started = crate::net::lan()
                .map(|lan| lan.join_by_id(PARTY_NS, pid).is_ok())
                .unwrap_or(false);
            if !started
                || !matches!(
                    rx.recv_timeout(Duration::from_secs(2)),
                    Ok(peerparty_core::JoinResult::Ok)
                )
            {
                return Some(encode_lobby_message(&[
                    ("type", "partyJoinResponse"),
                    ("id", id),
                    ("code", "11233"),
                ]));
            }
            match crate::net::lan().and_then(|lan| lan.lobby(pid)) {
                Some(l) => {
                    let mut st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
                    st.ws_party_id = Some(l.id.clone());
                    if st.joined_parties.len() < MAX_TRACKED_LOBBIES {
                        st.joined_parties.insert(l.id.clone());
                    }
                    drop(st);
                    Some(party_info_fields("partyJoinResponse", id, &l))
                }
                None => Some(encode_lobby_message(&[
                    ("type", "partyJoinResponse"),
                    ("id", id),
                    ("code", "11233"),
                ])),
            }
        }
        "partySendNotifRequest" => Some(encode_lobby_message(&[
            ("type", "partySendNotifResponse"),
            ("id", id),
            ("code", "0"),
        ])),
        _ => None,
    }
}

/// Dispatches one parsed AccelByte Lobby WebSocket text message and returns any
/// immediate reply message.
pub(crate) fn handle_lobby_message(text: &str) -> Option<String> {
    let fields = parse_lobby_message(text);
    let msg_type = fields.get("type").map(String::as_str).unwrap_or("");
    let id = fields.get("id").map(String::as_str).unwrap_or("");

    match msg_type {
        "heartbeat" => Some(encode_lobby_message(&[
            ("type", "heartbeat"),
            ("id", id),
            ("code", "0"),
        ])),
        "signalingP2PNotif" => handle_chat_or_signal(msg_type, id, &fields),
        "offlineNotificationRequest"
        | "listOfFriendsRequest"
        | "listIncomingFriendsRequest"
        | "listOutgoingFriendsRequest"
        | "friendsStatusRequest"
        | "setUserStatusRequest" => handle_friend_or_status(msg_type, id, &fields),
        "setSessionAttributeRequest"
        | "getSessionAttributeRequest"
        | "getAllSessionAttributeRequest" => handle_session_attr(msg_type, id, &fields),
        "joinDefaultChannelRequest"
        | "channelChatRequest"
        | "personalChatRequest"
        | "partyChatRequest" => handle_chat_or_signal(msg_type, id, &fields),
        "partyCreateRequest"
        | "partyInfoRequest"
        | "partyLeaveRequest"
        | "partyJoinRequest"
        | "partySendNotifRequest" => handle_party_msg(msg_type, id, &fields),
        other => {
            if !other.is_empty() {
                crate::log::gap("accelbyte", &format!("lobby ws {other}"));
            }
            None
        }
    }
}
