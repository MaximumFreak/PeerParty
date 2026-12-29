use super::*;

vmethod! {
    pub(super) fn get_lobby_data(_this: usize, lobby: Gid, key: *const c_char) -> *const c_char {
        ours();
        let v = view(gid(lobby)).and_then(|l| visible_text(&l, &s(key))).unwrap_or_default();
        c_str(&v)
    }
}

vmethod! {
    pub(super) fn get_lobby_data_copy(_this: usize, lobby: Gid, key: *const c_char, buf: *mut c_char, len: u32) {
        ours();
        let v = view(gid(lobby)).and_then(|l| visible_text(&l, &s(key))).unwrap_or_default();
        copy_out(&v, buf, len);
    }
}

vmethod! {
    pub(super) fn set_lobby_data(_this: usize, lobby: Gid, key: *const c_char, value: *const c_char, listener: usize) {
        ours();
        let id = gid(lobby);
        let (k, v) = (s(key), s(value));
        if k.is_empty() || is_hidden(&k) {
            data_updated(id, false, listener);
            return;
        }
        let ok = edit(id, |l| {
            if v.is_empty() {
                peerparty_core::remove_attr(&mut l.attrs, &k);
            } else {
                peerparty_core::set_attr(&mut l.attrs, Attr { key: k, value: Value::Str(v), public: true });
            }
        });
        data_updated(id, ok, listener);
    }
}

vmethod! {
    pub(super) fn get_lobby_data_count(_this: usize, lobby: Gid) -> u32 {
        ours();
        view(gid(lobby)).map_or(0, |l| l.attrs.iter().filter(|a| !is_hidden(&a.key)).count() as u32)
    }
}

vmethod! {
    pub(super) fn get_lobby_data_by_index(_this: usize, lobby: Gid, index: u32, key: *mut c_char, klen: u32, value: *mut c_char, vlen: u32) -> bool {
        ours();
        let Some(l) = view(gid(lobby)) else { return false };
        let Some(a) = l.attrs.iter().filter(|a| !is_hidden(&a.key)).nth(index as usize) else {
            return false;
        };
        copy_out(&a.key, key, klen);
        copy_out(&a.value.text(), value, vlen);
        true
    }
}

vmethod! {
    pub(super) fn delete_lobby_data(_this: usize, lobby: Gid, key: *const c_char, listener: usize) {
        ours();
        let id = gid(lobby);
        let k = s(key);
        if is_hidden(&k) {
            data_updated(id, false, listener);
            return;
        }
        let ok = edit(id, |l| {
            peerparty_core::remove_attr(&mut l.attrs, &k);
        });
        data_updated(id, ok, listener);
    }
}

pub(in crate::galaxy) fn member_attr(lobby: u64, member: u64, key: &str) -> Option<String> {
    if is_hidden(key) {
        return None;
    }
    let l = view(lobby)?;
    let p = peer_of(member)?;
    l.member(p)?
        .attrs
        .iter()
        .find(|a| a.key.eq_ignore_ascii_case(key) && !is_hidden(&a.key))
        .map(|a| a.value.text())
}

vmethod! {
    pub(super) fn get_member_data(_this: usize, lobby: Gid, member: Gid, key: *const c_char) -> *const c_char {
        ours();
        c_str(&member_attr(gid(lobby), gid(member), &s(key)).unwrap_or_default())
    }
}

vmethod! {
    pub(super) fn get_member_data_copy(_this: usize, lobby: Gid, member: Gid, key: *const c_char, buf: *mut c_char, len: u32) {
        ours();
        copy_out(&member_attr(gid(lobby), gid(member), &s(key)).unwrap_or_default(), buf, len);
    }
}

pub(in crate::galaxy) fn member_data_updated(lobby: u64, ok: bool, listener: usize) {
    let me = my_id();
    listener_live(listener);
    let to = if listener != 0 {
        vec![listener]
    } else {
        targets(LOBBY_MEMBER_DATA_UPDATE, 0)
    };
    later(move || {
        for l in to {
            if ok {
                virt!(l, 1, fn(*const u64, *const u64), &lobby, &me);
            } else {
                virt!(l, 2, fn(*const u64, *const u64, u32), &lobby, &me, 1);
            }
        }
    });
}

vmethod! {
    pub(super) fn set_member_data(_this: usize, lobby: Gid, key: *const c_char, value: *const c_char, listener: usize) {
        ours();
        let id = gid(lobby);
        let (k, v) = (s(key), s(value));
        if k.is_empty() || is_hidden(&k) {
            member_data_updated(id, false, listener);
            return;
        }
        let ok = lan().is_some_and(|lan| {
            if v.is_empty() {
                lan.update(&core_id(id), None, &[], std::slice::from_ref(&k)).is_ok()
            } else {
                lan.update(&core_id(id), None, &[Attr { key: k, value: Value::Str(v), public: false }], &[]).is_ok()
            }
        });
        member_data_updated(id, ok, listener);
    }
}

vmethod! {
    pub(super) fn get_member_data_count(_this: usize, lobby: Gid, member: Gid) -> u32 {
        ours();
        let (Some(l), Some(p)) = (view(gid(lobby)), peer_of(gid(member))) else { return 0 };
        l.member(p)
            .map_or(0, |m| m.attrs.iter().filter(|a| !is_hidden(&a.key)).count() as u32)
    }
}

vmethod! {
    pub(super) fn get_member_data_by_index(
        _this: usize,
        lobby: Gid,
        member: Gid,
        index: u32,
        key: *mut c_char,
        klen: u32,
        value: *mut c_char,
        vlen: u32,
    ) -> bool {
        ours();
        let (Some(l), Some(p)) = (view(gid(lobby)), peer_of(gid(member))) else { return false };
        let Some(m) = l.member(p) else { return false };
        let Some(a) = m.attrs.iter().filter(|a| !is_hidden(&a.key)).nth(index as usize) else {
            return false;
        };
        copy_out(&a.key, key, klen);
        copy_out(&a.value.text(), value, vlen);
        true
    }
}

vmethod! {
    pub(super) fn delete_member_data(_this: usize, lobby: Gid, key: *const c_char, listener: usize) {
        ours();
        let id = gid(lobby);
        let k = s(key);
        if is_hidden(&k) {
            member_data_updated(id, false, listener);
            return;
        }
        let ok = lan().is_some_and(|lan| lan.update(&core_id(id), None, &[], std::slice::from_ref(&k)).is_ok());
        member_data_updated(id, ok, listener);
    }
}

vmethod! {
    pub(super) fn get_lobby_owner(_this: usize, ret: *mut u64, lobby: Gid) -> *mut u64 {
        ours();
        let id = view(gid(lobby)).map_or(0, |l| galaxy_id(l.owner));
        if !ret.is_null() {
            // SAFETY: caller provides a writable `GalaxyID` out-pointer when non-null.
            unsafe { *ret = id };
        }
        ret
    }
}

vmethod! {
    pub(super) fn send_lobby_message(_this: usize, lobby: Gid, data: *const u8, size: u32) -> bool {
        ours();
        let id = gid(lobby);
        let (Some(lan), Some(l)) = (lan(), view(id)) else { return false };
        // Longer than the others take (MESSAGE_MAX), it would reach only the sender.
        if l.member(lan.me()).is_none() || size as usize > MESSAGE_MAX {
            return false;
        }
        let body: &[u8] = if data.is_null() || size == 0 {
            &[]
        } else {
            let len = size as usize;
            if !crate::sys::read::readable(data as usize, len) {
                return false;
            }
            // SAFETY: `data` was checked non-null, readable, and `len <= MESSAGE_MAX` above.
            match unsafe { crate::sys::ffi::bounded_bytes(data, len, MESSAGE_MAX) } {
                Some(slice) => slice,
                None => return false,
            }
        };
        let mut packet = Vec::with_capacity(8 + body.len());
        packet.extend_from_slice(&id.to_le_bytes());
        packet.extend_from_slice(body);
        for m in l.members.iter().filter(|m| m.id != lan.me()) {
            lan.send(
                m.id,
                CHAT,
                0,
                &packet,
                peerparty_core::SendOpts::RELIABLE,
            );
        }
        // The sender hears its own message too.
        received_message(id, my_id(), body.to_vec());
        true
    }
}

/// The longest lobby message taken from another player.
pub(in crate::galaxy) const MESSAGE_MAX: usize = 64 * 1024;

pub(in crate::galaxy) fn received_message(lobby: u64, sender: u64, body: Vec<u8>) {
    // A message's id is its place in the lobby's list (lobbychat.rs keeps the latest).
    let len = body.len() as u32;
    let msg = crate::galaxy::lock_sdk(&S, "galaxy.s")
        .messages
        .push(lobby, (sender, body));
    let to = targets(LOBBY_MESSAGE, 0);
    later(move || {
        for l in to {
            virt!(
                l,
                1,
                fn(*const u64, *const u64, u32, u32),
                &lobby,
                &sender,
                msg,
                len
            );
        }
    });
}

pub(in crate::galaxy) fn read_lobby_message(
    lobby: u64,
    msg: u32,
    sender: *mut u64,
    buf: *mut c_char,
    len: u32,
) -> u32 {
    let st = crate::galaxy::lock_sdk(&S, "galaxy.s");
    let Some((from, body)) = st.messages.get(lobby, msg) else {
        return 0;
    };
    if !sender.is_null() {
        // SAFETY: caller provides a writable `GalaxyID` out-pointer when non-null.
        unsafe { *sender = *from };
    }
    if buf.is_null() || len == 0 {
        return body.len() as u32;
    }
    let n = body.len().min(len as usize);
    if n > 0 {
        // SAFETY: `buf` is non-null with caller-guaranteed capacity `len >= n`; `body` is a valid slice held under `st`.
        unsafe { std::ptr::copy_nonoverlapping(body.as_ptr(), buf as *mut u8, n) };
    }
    n as u32
}

vmethod! {
    pub(super) fn get_lobby_message(_this: usize, lobby: Gid, msg: u32, sender: *mut u64, buf: *mut c_char, len: u32) -> u32 {
        ours();
        read_lobby_message(gid(lobby), msg, sender, buf, len)
    }
}

pub(in crate::galaxy) fn matchmaking_old_shape(base: &str, args: usize) -> Option<usize> {
    let f: usize = match (base, args) {
        ("CreateLobby", 2) => create_lobby_2 as *const () as usize,
        ("CreateLobby", 4) => create_lobby_4 as *const () as usize,
        ("RequestLobbyList", 0) => request_lobby_list_0 as *const () as usize,
        ("RequestLobbyList", 1) => request_lobby_list_1 as *const () as usize,
        ("JoinLobby", 1) => join_lobby_1 as *const () as usize,
        ("LeaveLobby", 1) => leave_lobby_1 as *const () as usize,
        ("SetMaxNumLobbyMembers", 2) => set_max_members_2 as *const () as usize,
        ("SetLobbyType", 2) => set_lobby_type_2 as *const () as usize,
        ("SetLobbyJoinable", 2) => set_lobby_joinable_2 as *const () as usize,
        ("RequestLobbyData", 1) => request_lobby_data_1 as *const () as usize,
        ("SetLobbyData", 3) => set_lobby_data_3 as *const () as usize,
        ("DeleteLobbyData", 2) => delete_lobby_data_2 as *const () as usize,
        ("SetLobbyMemberData", 3) => set_member_data_3 as *const () as usize,
        ("DeleteLobbyMemberData", 2) => delete_member_data_2 as *const () as usize,
        ("SendLobbyMessage", 3) => send_lobby_message as *const () as usize,
        _ => return None,
    };
    Some(f)
}

// Older IMatchmaking and IFriends shapes: the same calls without listeners. Those that
// returned bool say it worked.
// SDKs before lobby topologies: the owner's leaving has always moved the lobby on here.
vmethod! {
    fn create_lobby_2(this: usize, kind: u32, max: u32) {
        // SAFETY: forwards caller arguments to `create_lobby` with default joinable/topology and no listeners.
        unsafe { create_lobby(this, kind, max, true, TOPOLOGY_HOST_MIGRATION, 0, 0) }
    }
}
vmethod! {
    fn create_lobby_4(this: usize, kind: u32, max: u32, joinable: bool, topology: u32) {
        // SAFETY: forwards caller arguments to `create_lobby` with no listeners.
        unsafe { create_lobby(this, kind, max, joinable, topology, 0, 0) }
    }
}
vmethod! {
    fn request_lobby_list_0(this: usize) {
        // SAFETY: forwards `this` to `request_lobby_list` with default `allow_full` and global listener 0.
        unsafe { request_lobby_list(this, false, 0) }
    }
}
vmethod! {
    fn request_lobby_list_1(this: usize, allow_full: bool) {
        // SAFETY: forwards `this` and `allow_full` to `request_lobby_list` with global listener 0.
        unsafe { request_lobby_list(this, allow_full, 0) }
    }
}
vmethod! {
    fn join_lobby_1(this: usize, lobby: Gid) {
        // SAFETY: forwards `this` and `lobby` to `join_lobby` with global listener 0.
        unsafe { join_lobby(this, lobby, 0) }
    }
}
vmethod! {
    fn leave_lobby_1(this: usize, lobby: Gid) {
        // SAFETY: forwards `this` and `lobby` to `leave_lobby` with global listener 0.
        unsafe { leave_lobby(this, lobby, 0) }
    }
}
vmethod! {
    fn set_max_members_2(this: usize, lobby: Gid, max: u32) -> bool {
        // SAFETY: forwards caller arguments to `set_max_members` with global listener 0.
        unsafe { set_max_members(this, lobby, max, 0) };
        true
    }
}
vmethod! {
    fn set_lobby_type_2(this: usize, lobby: Gid, kind: u32) -> bool {
        // SAFETY: forwards caller arguments to `set_lobby_type` with global listener 0.
        unsafe { set_lobby_type(this, lobby, kind, 0) };
        true
    }
}
vmethod! {
    fn set_lobby_joinable_2(this: usize, lobby: Gid, joinable: bool) -> bool {
        // SAFETY: forwards caller arguments to `set_lobby_joinable` with global listener 0.
        unsafe { set_lobby_joinable(this, lobby, joinable, 0) };
        true
    }
}
vmethod! {
    fn request_lobby_data_1(this: usize, lobby: Gid) -> bool {
        // SAFETY: forwards caller arguments to `request_lobby_data` with global listener 0.
        unsafe { request_lobby_data(this, lobby, 0) };
        true
    }
}
vmethod! {
    fn set_lobby_data_3(this: usize, lobby: Gid, key: *const c_char, value: *const c_char) -> bool {
        // SAFETY: `key` and `value` are passed directly from the caller's ABI call; listener 0 means global.
        unsafe { set_lobby_data(this, lobby, key, value, 0) };
        true
    }
}
vmethod! {
    fn delete_lobby_data_2(this: usize, lobby: Gid, key: *const c_char) -> bool {
        // SAFETY: `key` is passed directly from the caller's ABI call; listener 0 means global.
        unsafe { delete_lobby_data(this, lobby, key, 0) };
        true
    }
}
vmethod! {
    fn set_member_data_3(this: usize, lobby: Gid, key: *const c_char, value: *const c_char) {
        // SAFETY: `key` and `value` are passed directly from the caller's ABI call; listener 0 means global.
        unsafe { set_member_data(this, lobby, key, value, 0) }
    }
}
vmethod! {
    fn delete_member_data_2(this: usize, lobby: Gid, key: *const c_char) {
        // SAFETY: `key` is passed directly from the caller's ABI call; listener 0 means global.
        unsafe { delete_member_data(this, lobby, key, 0) }
    }
}
