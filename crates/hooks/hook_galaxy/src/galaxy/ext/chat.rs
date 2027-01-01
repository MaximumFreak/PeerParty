//! `IChat` and `ICustomNetworking` implementations split from `ext.rs`.

use super::*;

// ---- IChat ----

/// The same room id on both sides: from the pair of GalaxyIDs, in order.
pub fn room_of(a: u64, b: u64) -> u64 {
    let (lo, hi) = if a < b { (a, b) } else { (b, a) };
    let mut h = peerparty_core::hash::Fnv1a64::new();
    h.write_bytes(&lo.to_le_bytes());
    h.write_bytes(&hi.to_le_bytes());
    h.finish_u64() | 1
}

/// The messages GetChatRoomMessageByIndex reads, set as the listener call telling of
/// them is made: set earlier, a later message the same tick would replace them first.
pub(super) fn showing(room: u64, msgs: &[(u64, u64, u32, String)]) {
    let mut x = crate::galaxy::lock_sdk(&X, "galaxy.ext.x");
    x.current = msgs.to_vec();
    x.current_room = room;
}

const MAX_CHAT_ROOMS: usize = 256;
pub(super) const MAX_CHAT_HISTORY: usize = 512;
const MAX_CHAT_BYTES: usize = 16 * 1024;
const MAX_CHAT_PUMP: usize = 64;

pub(super) fn push_history(x: &mut Ext, room: u64, m: (u64, u64, u32, String)) {
    let hist = x.history.entry(room).or_default();
    while hist.len() >= MAX_CHAT_HISTORY {
        hist.pop_front();
    }
    hist.push_back(m);
}

pub(super) fn longest(v: &[(u64, u64, u32, String)]) -> u32 {
    v.iter()
        .map(|m| {
            u32::try_from(m.3.len())
                .unwrap_or(u32::MAX)
                .saturating_add(1)
        })
        .max()
        .unwrap_or(0)
}

vtable_group! {
    pub fn chat() {
        "RequestChatRoomWithUser~1" => chat_room_with_1;
        "RequestChatRoomMessages~3" => chat_messages_3;
        "SendChatRoomMessage~2" => chat_send_2;
        "GetChatRoomMessageByIndex~7" => chat_message_at_room;
        "GetChatRoomMessageByIndex~6" => chat_message_at_6;

        "RequestChatRoomWithUser" fn chat_room_with(_this: usize, user: Gid, listener: usize) {
            ours();
            let id = gid(user);
            if peer_of(id).is_none() || id == my_id() {
                notify(CHAT_ROOM_WITH_USER_RETRIEVE, listener, move |l| virt!(l, 2, fn(Gid, u32), by_value(&id), CHAT_CONNECTION_FAILURE));
                return;
            }
            let room = room_of(my_id(), id);
            {
                let mut x = crate::galaxy::lock_sdk(&X, "galaxy.ext.x");
                if !x.rooms.contains_key(&room) && x.rooms.len() >= MAX_CHAT_ROOMS {
                    drop(x);
                    notify(CHAT_ROOM_WITH_USER_RETRIEVE, listener, move |l| virt!(l, 2, fn(Gid, u32), by_value(&id), CHAT_CONNECTION_FAILURE));
                    return;
                }
                x.rooms.insert(room, id);
            }
            notify(CHAT_ROOM_WITH_USER_RETRIEVE, listener, move |l| virt!(l, 1, fn(Gid, u64), by_value(&id), room));
        }
        "RequestChatRoomMessages" fn chat_messages(_this: usize, room: u64, limit: u32, before: u64, listener: usize) {
            ours();
            let msgs: Vec<_> = {
                let x = crate::galaxy::lock_sdk(&X, "galaxy.ext.x");
                match x.history.get(&room) {
                    Some(all) => {
                        let upto = if before == 0 {
                            all.len()
                        } else {
                            all.iter().position(|m| m.0 == before).unwrap_or(all.len())
                        };
                        let from = upto.saturating_sub(if limit == 0 {
                            upto
                        } else {
                            limit as usize
                        });
                        all.iter().skip(from).take(upto - from).cloned().collect()
                    }
                    None => Vec::new(),
                }
            };
            let (count, long) = (msgs.len() as u32, longest(&msgs));
            notify(CHAT_ROOM_MESSAGES_RETRIEVE, listener, move |l| {
                showing(room, &msgs);
                virt!(l, 1, fn(u64, u32, u32), room, count, long);
            });
        }
        "SendChatRoomMessage" fn chat_send(_this: usize, room: u64, msg: *const c_char, listener: usize) -> u32 {
            ours();
            let index = NEXT_INDEX.fetch_add(1, Ordering::Relaxed);
            let text = s(msg);
            let to = crate::galaxy::lock_sdk(&X, "galaxy.ext.x").rooms.get(&room).copied();
            let sent = match (lan(), to.and_then(peer_of)) {
                (Some(lan), Some(peer)) => {
                    let mut packet = Vec::with_capacity(8 + text.len());
                    packet.extend_from_slice(&room.to_le_bytes());
                    packet.extend_from_slice(text.as_bytes());
                    let r = lan.send(
                        peer,
                        IM,
                        0,
                        &packet,
                        peerparty_core::SendOpts::RELIABLE,
                    );
                    crate::log_throttled!(4, |n| log!("galaxy chat message n={n} to {} -> {r:?}", to.unwrap_or(0)));
                    !matches!(r, peerparty_core::SendResult::Dropped | peerparty_core::SendResult::NoChannel)
                }
                _ => false,
            };
            if !sent {
                notify(CHAT_ROOM_MESSAGE_SEND, listener, move |l| virt!(l, 2, fn(u64, u32, u32), room, index, CHAT_CONNECTION_FAILURE));
                return index;
            }
            let id = NEXT_MESSAGE.fetch_add(1, Ordering::Relaxed);
            let t = now();
            push_history(&mut crate::galaxy::lock_sdk(&X, "galaxy.ext.x"), room, (id, my_id(), t, text));
            notify(CHAT_ROOM_MESSAGE_SEND, listener, move |l| virt!(l, 1, fn(u64, u32, u64, u32), room, index, id, t));
            index
        }
        "GetChatRoomMessageByIndex" fn chat_message_at(_this: usize, index: u32, id: *mut u64, kind: *mut u32, sender: *mut u64, time: *mut u32, buf: *mut c_char, len: u32) -> u32 {
            ours();
            let Some(m) = crate::galaxy::lock_sdk(&X, "galaxy.ext.x").current.get(index as usize).cloned() else { return 0 };
            // SAFETY: caller provides writable out-pointers for `id`, `kind`, `sender`, and `time` when non-null.
            unsafe {
                if !id.is_null() {
                    *id = m.0;
                }
                if !kind.is_null() {
                    *kind = 1; // CHAT_MESSAGE_TYPE_CHAT_MESSAGE
                }
                if !sender.is_null() {
                    *sender = m.1;
                }
                if !time.is_null() {
                    *time = m.2;
                }
            }
            // SAFETY: `buf` and `len` come from the caller's ABI call; `copy_cstr` checks null and bounds.
            unsafe { crate::sys::ffi::copy_cstr(buf.cast::<u8>(), len as usize, &m.3) as u32 }
        }
        "GetChatRoomMemberCount" fn chat_member_count(_this: usize, room: u64) -> u32 { ours(); if crate::galaxy::lock_sdk(&X, "galaxy.ext.x").rooms.contains_key(&room) { 2 } else { 0 } }
        "GetChatRoomMemberUserIDByIndex" fn chat_member_at(_this: usize, ret: *mut u64, room: u64, index: u32) -> *mut u64 {
            ours();
            let other = crate::galaxy::lock_sdk(&X, "galaxy.ext.x").rooms.get(&room).copied();
            if !ret.is_null() {
                // SAFETY: caller provides a writable `GalaxyID` out-pointer when non-null.
                unsafe {
                    *ret = match (index, other) {
                        (0, Some(_)) => my_id(),
                        (1, Some(o)) => o,
                        _ => 0,
                    }
                };
            }
            ret
        }
        "GetChatRoomUnreadMessageCount" fn chat_unread(_this: usize, room: u64) -> u32 { ours(); crate::galaxy::lock_sdk(&X, "galaxy.ext.x").unread.get(&room).copied().unwrap_or(0) }
        "MarkChatRoomAsRead" fn chat_read(_this: usize, room: u64) { ours(); crate::galaxy::lock_sdk(&X, "galaxy.ext.x").unread.remove(&room); }
    }
}

/// From ProcessData: chat messages LAN players sent us.
pub fn pump() {
    let Some(lan) = lan() else { return };
    let mut batch = Vec::new();
    lan.receive_batch_where_channel(MAX_CHAT_PUMP, |_, s| s == IM, &mut batch);
    for p in batch.drain(..) {
        let Some(room_bytes) = p.data.get(..8).and_then(|s| s.try_into().ok()) else {
            continue;
        };
        let from = galaxy_id(p.peer);
        let room = u64::from_le_bytes(room_bytes);
        if room != room_of(my_id(), from) {
            log!("galaxy chat message from {from} for a room that isn't ours; dropped");
            continue;
        }
        crate::log_throttled!(4, |n| log!("galaxy chat message n={n} from {from}"));
        let raw = p
            .data
            .get(8..p.data.len().min(8 + MAX_CHAT_BYTES))
            .unwrap_or_default();
        let text = String::from_utf8_lossy(raw).into_owned();
        let m = (
            NEXT_MESSAGE.fetch_add(1, Ordering::Relaxed),
            from,
            now(),
            text,
        );
        {
            let mut x = crate::galaxy::lock_sdk(&X, "galaxy.ext.x");
            if !x.rooms.contains_key(&room) && x.rooms.len() >= MAX_CHAT_ROOMS {
                continue;
            }
            x.rooms.insert(room, from);
            push_history(&mut x, room, m.clone());
            let unread = x.unread.entry(room).or_default();
            *unread = unread.saturating_add(1);
        }
        let msgs = vec![m];
        let long = longest(&msgs);
        notify(CHAT_ROOM_MESSAGES, 0, move |l| {
            showing(room, &msgs);
            virt!(l, 1, fn(u64, u32, u32), room, 1, long);
        });
    }
}

// ---- ICustomNetworking ----

vtable_group! {
    pub fn custom_networking() {
        "OpenConnection~1" => open_connection_1;
        "CloseConnection~1" => close_connection_1;

        "OpenConnection" fn open_connection(_this: usize, connect: *const c_char, listener: usize) {
            ours();
            let c = s(connect);
            crate::log::gap("galaxy", &format!("OpenConnection {c} (custom networking through GOG isn't carried; it fails)"));
            let cs = owned(&c);
            notify(CONNECTION_OPEN, listener, move |l| virt!(l, 2, fn(*const c_char, u32), cs.as_ptr(), CUSTOM_CONNECTION_FAILURE));
        }
        "CloseConnection" fn close_connection(_this: usize, id: u64, listener: usize) {
            ours();
            notify(CONNECTION_CLOSE, listener, move |l| virt!(l, 1, fn(u64, u32), id, 0));
        }
        "SendData" fn send_data(_this: usize, _id: u64, _data: *const u8, _size: u32) { ours(); }
        "GetAvailableDataSize" fn available_data(_this: usize, _id: u64) -> u32 { ours(); 0 }
        "PeekData" | "ReadData" fn read_data(_this: usize, _id: u64, _dest: *mut u8, _size: u32) { ours(); }
        "PopData" fn pop_data(_this: usize, _id: u64, _size: u32) { ours(); }
    }
}

legacy_forward! {
    fn chat_room_with_1(user: Gid) => chat_room_with(..., 0);
    fn chat_messages_3(room: u64, limit: u32, before: u64) => chat_messages(..., 0);
    fn chat_send_2(room: u64, msg: *const c_char) -> u32 => chat_send(..., 0);
    /// 1.104.4 to 1.109: no message type.
    fn chat_message_at_6(this: usize, index: u32, id: *mut u64, sender: *mut u64, time: *mut u32, buf: *mut c_char, len: u32) -> u32 => chat_message_at(this, index, id, std::ptr::null_mut(), sender, time, buf, len);
    fn open_connection_1(connect: *const c_char) => open_connection(..., 0);
    fn close_connection_1(id: u64) => close_connection(..., 0);
}

vmethod! {
    /// 1.104.3: the room first, no message type.
    fn chat_message_at_room(
        this: usize,
        index: u32,
        room: *mut u64,
        id: *mut u64,
        sender: *mut u64,
        time: *mut u32,
        buf: *mut c_char,
        len: u32,
    ) -> u32 {
        if !room.is_null() {
            // SAFETY: caller provides a writable `u64` out-pointer when non-null.
            unsafe { *room = crate::galaxy::lock_sdk(&X, "galaxy.ext.x").current_room };
        }
        // SAFETY: forwards caller out-pointers verbatim to `chat_message_at` with null `kind`.
        unsafe { chat_message_at(this, index, id, std::ptr::null_mut(), sender, time, buf, len) }
    }
}

#[cfg(test)]
pub(super) unsafe fn call_chat_message_at_for_test(
    index: u32,
    id: *mut u64,
    kind: *mut u32,
    sender: *mut u64,
    time: *mut u32,
    buf: *mut c_char,
    len: u32,
) -> u32 {
    // SAFETY: test helper forwarding caller pointers verbatim to `chat_message_at`.
    unsafe { chat_message_at(0, index, id, kind, sender, time, buf, len) }
}
