//! PROS / Hydra 5 Friends and AsyncMessaging services backed by PeerParty's LAN engine.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::OnceLock;

use peerparty_core::PeerId;
use peerparty_core::sync::traced::Mutex;

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::time::unix_now;

use super::super::CHAT_SOCK;
use super::super::auth::{local_identity, peer_user_id};
use super::super::pb::{PbReader, PbWriter, WIRE_LEN, encode_timestamp};
use super::super::push_ws::{PUSH_MSG_MESSAGING_USER_UPDATE, broadcast_push, ensure_pump};

pub(super) fn extract_string_field(body: &[u8], field: u32) -> String {
    let mut r = PbReader::new(body);
    while let Some((f, wire)) = r.next_tag() {
        if f == field && wire == WIRE_LEN {
            return r.read_string().unwrap_or_default();
        }
        if r.skip(wire).is_none() {
            break;
        }
    }
    String::new()
}

const MAX_CHAT_CHANNELS: usize = 32;
const MAX_MESSAGES_PER_CHANNEL: usize = 64;
const MAX_CHAT_TEXT_LEN: usize = 2048;
pub(super) const MAX_CHANNEL_NAME_LEN: usize = 128;

/// `FriendState::ONLINE = 2`.
const FRIEND_STATE_ONLINE: i32 = 2;

#[derive(Clone)]
pub(super) struct ChatMsg {
    sender: String,
    text: String,
    created_at: i64,
}

#[derive(Default)]
pub(super) struct SocialState {
    pub(super) channels: HashMap<String, VecDeque<ChatMsg>>,
    joined_channels: HashSet<String>,
    friends: HashSet<String>,
}

pub(super) fn social() -> &'static Mutex<SocialState> {
    static STATE: OnceLock<Mutex<SocialState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("pros.social", SocialState::default()))
}

/// Handles `Hydra.Api.Friends.FriendServiceApi/*`.
pub fn handle_friends(method: &str, body: &[u8]) -> Vec<u8> {
    ensure_pump();
    match method {
        "Connect" | "GetFriends" => {
            let now = unix_now();
            let mut peer_ids: Vec<String> = crate::net::lan()
                .map(|lan| {
                    lan.peers()
                        .into_iter()
                        .map(|(id, _)| peer_user_id(id))
                        .collect()
                })
                .unwrap_or_default();
            {
                let st = lock_ordered(social(), LockLevel::SdkState, "pros.social");
                for f in &st.friends {
                    if !peer_ids.contains(f) {
                        peer_ids.push(f.clone());
                    }
                }
            }
            let mut resp = PbWriter::new();
            for uid in peer_ids {
                let mut f = PbWriter::new();
                f.write_message_always(1, &encode_timestamp(now));
                f.write_string(2, &uid);
                f.write_i32(4, FRIEND_STATE_ONLINE);
                f.write_message_always(6, &encode_timestamp(now));
                resp.write_message_always(1, &f.into_bytes());
            }
            resp.into_bytes()
        }
        "SendFriendRequest" | "AcceptFriendRequest" => {
            let uid = extract_string_field(body, 2);
            if !uid.is_empty() {
                let mut st = lock_ordered(social(), LockLevel::SdkState, "pros.social");
                if st.friends.len() < 256 {
                    st.friends.insert(uid);
                }
            }
            Vec::new()
        }
        "RemoveFriend" => {
            let uid = extract_string_field(body, 2);
            lock_ordered(social(), LockLevel::SdkState, "pros.social")
                .friends
                .remove(&uid);
            Vec::new()
        }
        _ => Vec::new(),
    }
}

fn encode_channel_history<'a>(
    channel_name: &str,
    msgs: impl ExactSizeIterator<Item = &'a ChatMsg>,
) -> Vec<u8> {
    let mut ch = PbWriter::new();
    ch.write_string(1, channel_name);

    let mut ch_info = PbWriter::new();
    ch_info.write_message_always(1, &ch.into_bytes());
    ch_info.write_i64(2, msgs.len() as i64);

    let mut hist = PbWriter::new();
    hist.write_message_always(1, &ch_info.into_bytes());
    for m in msgs {
        let mut cm = PbWriter::new();
        cm.write_string(1, &m.text);
        let mut cu = PbWriter::new();
        cu.write_string(1, &m.sender);
        let mut info = PbWriter::new();
        info.write_message_always(1, &cm.into_bytes());
        info.write_message_always(2, &cu.into_bytes());
        info.write_message_always(3, &encode_timestamp(m.created_at));
        hist.write_message_always(2, &info.into_bytes());
    }
    hist.into_bytes()
}

fn push_channel_msg(list: &mut VecDeque<ChatMsg>, msg: ChatMsg) {
    if list.len() >= MAX_MESSAGES_PER_CHANNEL {
        list.pop_front();
    }
    list.push_back(msg);
}

/// Ingests an incoming LAN chat packet (`channel\0text`) into channel history and
/// pushes a `MESSAGING_USER_UPDATE` notification over Push WebSocket.
pub fn ingest_lan_chat(from: PeerId, raw: &[u8]) {
    let Some(sep) = raw.iter().position(|&b| b == 0) else {
        return;
    };
    let Some((ch_bytes, rest)) = raw.split_at_checked(sep) else {
        return;
    };
    let text_bytes = rest.get(1..).unwrap_or(&[]);
    let channel = String::from_utf8_lossy(ch_bytes).into_owned();
    let text = String::from_utf8_lossy(text_bytes).into_owned();
    if channel.is_empty() || channel.len() > MAX_CHANNEL_NAME_LEN || text.len() > MAX_CHAT_TEXT_LEN
    {
        return;
    }
    let msg = ChatMsg {
        sender: peer_user_id(from),
        text,
        created_at: unix_now(),
    };
    let hist_bytes = {
        let mut st = lock_ordered(social(), LockLevel::SdkState, "pros.social");
        if let Some(list) = st.channels.get_mut(&channel) {
            push_channel_msg(list, msg.clone());
        } else if st.channels.len() < MAX_CHAT_CHANNELS {
            let mut list = VecDeque::new();
            push_channel_msg(&mut list, msg.clone());
            st.channels.insert(channel.clone(), list);
        } else {
            return;
        }
        encode_channel_history(&channel, [msg].iter())
    };
    broadcast_push(PUSH_MSG_MESSAGING_USER_UPDATE, Some(&hist_bytes));
}

/// Handles `Hydra.Api.Messaging.AsyncMessagingApi/*`.
pub fn handle_messaging(method: &str, body: &[u8]) -> Vec<u8> {
    ensure_pump();
    match method {
        "JoinChannel" => {
            let channel = extract_string_field(body, 2);
            let valid = !channel.is_empty() && channel.len() <= MAX_CHANNEL_NAME_LEN;
            let msgs = {
                let mut st = lock_ordered(social(), LockLevel::SdkState, "pros.social");
                if valid && st.joined_channels.len() < MAX_CHAT_CHANNELS {
                    st.joined_channels.insert(channel.clone());
                }
                if valid {
                    st.channels.get(&channel).cloned().unwrap_or_default()
                } else {
                    VecDeque::new()
                }
            };
            let mut resp = PbWriter::new();
            if valid {
                resp.write_message_always(1, &encode_channel_history(&channel, msgs.iter()));
            }
            resp.into_bytes()
        }
        "LeaveChannel" => {
            let channel = extract_string_field(body, 2);
            lock_ordered(social(), LockLevel::SdkState, "pros.social")
                .joined_channels
                .remove(&channel);
            Vec::new()
        }
        "SendMessage" => {
            let channel = extract_string_field(body, 2);
            let text = extract_string_field(body, 3);
            if !channel.is_empty()
                && channel.len() <= MAX_CHANNEL_NAME_LEN
                && text.len() <= MAX_CHAT_TEXT_LEN
            {
                let (me_uid, _) = local_identity();
                let msg = ChatMsg {
                    sender: me_uid,
                    text: text.clone(),
                    created_at: unix_now(),
                };
                {
                    let mut st = lock_ordered(social(), LockLevel::SdkState, "pros.social");
                    if let Some(list) = st.channels.get_mut(&channel) {
                        push_channel_msg(list, msg);
                    } else if st.channels.len() < MAX_CHAT_CHANNELS {
                        let mut list = VecDeque::new();
                        push_channel_msg(&mut list, msg);
                        st.channels.insert(channel.clone(), list);
                    }
                }
                if let Some(lan) = crate::net::lan() {
                    let mut wire = Vec::with_capacity(channel.len() + 1 + text.len());
                    wire.extend_from_slice(channel.as_bytes());
                    wire.push(0);
                    wire.extend_from_slice(text.as_bytes());
                    for (peer_id, _) in lan.peers() {
                        let _ = lan.send(
                            peer_id,
                            CHAT_SOCK,
                            0,
                            &wire,
                            peerparty_core::SendOpts::RELIABLE,
                        );
                    }
                }
            }
            Vec::new()
        }
        "ReceiveMessages" => {
            let st = lock_ordered(social(), LockLevel::SdkState, "pros.social");
            let mut resp = PbWriter::new();
            for ch in &st.joined_channels {
                if let Some(msgs) = st.channels.get(ch) {
                    resp.write_message_always(1, &encode_channel_history(ch, msgs.iter()));
                }
            }
            resp.into_bytes()
        }
        _ => Vec::new(),
    }
}
