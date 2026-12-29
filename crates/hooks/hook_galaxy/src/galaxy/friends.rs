use super::*;

// ---- IFriends ----

pub(super) fn friends() -> Vec<(&'static str, usize)> {
    vec![
        (
            "RequestUserInformation",
            request_user_information as *const () as usize,
        ),
        (
            "IsUserInformationAvailable",
            is_user_information_available as *const () as usize,
        ),
        ("GetPersonaName", get_persona_name as *const () as usize),
        (
            "GetPersonaNameCopy",
            get_persona_name_copy as *const () as usize,
        ),
        ("GetPersonaState", persona_online as *const () as usize),
        (
            "GetFriendPersonaName",
            get_friend_persona_name as *const () as usize,
        ),
        (
            "GetFriendPersonaNameCopy",
            get_friend_persona_name_copy as *const () as usize,
        ),
        (
            "GetFriendPersonaState",
            get_friend_persona_state as *const () as usize,
        ),
        (
            "GetFriendAvatarImageID",
            get_friend_avatar_image_id as *const () as usize,
        ),
        (
            "IsFriendAvatarImageRGBAAvailable",
            is_avatar_available as *const () as usize,
        ),
        (
            "RequestFriendList",
            request_friend_list as *const () as usize,
        ),
        ("IsFriend", is_friend as *const () as usize),
        ("GetFriendCount", get_friend_count as *const () as usize),
        (
            "GetFriendByIndex",
            get_friend_by_index as *const () as usize,
        ),
        ("SetRichPresence", set_rich_presence as *const () as usize),
        (
            "DeleteRichPresence",
            delete_rich_presence as *const () as usize,
        ),
        (
            "ClearRichPresence",
            clear_rich_presence as *const () as usize,
        ),
        (
            "RequestRichPresence",
            request_rich_presence as *const () as usize,
        ),
        ("GetRichPresence", get_rich_presence as *const () as usize),
        (
            "GetRichPresenceCopy",
            get_rich_presence_copy as *const () as usize,
        ),
        (
            "GetRichPresenceCount",
            get_rich_presence_count as *const () as usize,
        ),
        (
            "GetRichPresenceByIndex",
            get_rich_presence_by_index as *const () as usize,
        ),
        (
            "GetRichPresenceKeyByIndex",
            get_rich_presence_key_by_index as *const () as usize,
        ),
        (
            "GetRichPresenceKeyByIndexCopy",
            get_rich_presence_key_by_index_copy as *const () as usize,
        ),
        (
            "ShowOverlayInviteDialog",
            show_overlay_invite_dialog as *const () as usize,
        ),
        ("SendInvitation", send_invitation as *const () as usize),
        (
            "IsUserInTheSameGame",
            is_user_in_the_same_game as *const () as usize,
        ),
    ]
}

/// A LAN player's name, or Galaxy's answer for anyone else.
pub(super) fn name_of(id: u64) -> Option<String> {
    if id == my_id() {
        return Some(my_name());
    }
    let p = peer_of(id)?;
    lan()?.peer_name(p)
}

vmethod! {
    fn request_user_information(this: usize, user: Gid, criteria: u32, listener: usize) {
        let id = gid(user);
        if peer_of(id).is_none() {
            return real!(this, "RequestUserInformation", fn(Gid, u32, usize) -> (), (), user, criteria, listener);
        }
        ours();
        // SDKs before 1.126 have no retrieve listener: their games hear of a player's
        // details through the persona listeners.
        let (to, persona) = match listener_type(USER_INFORMATION_RETRIEVE) {
            Some(_) => (targets(USER_INFORMATION_RETRIEVE, listener), Vec::new()),
            None => (Vec::new(), targets(PERSONA_DATA_CHANGED, 0)),
        };
        later(move || {
            for l in to {
                virt!(l, 1, fn(Gid), by_value(&id));
            }
            for l in persona {
                virt!(l, 1, fn(Gid, u32), by_value(&id), PERSONA_CHANGE_NAME);
            }
        });
    }
}

vmethod! {
    fn is_user_information_available(this: usize, user: Gid) -> bool {
        if peer_of(gid(user)).is_some() {
            ours();
            return true;
        }
        real!(this, "IsUserInformationAvailable", fn(Gid) -> bool, false, user)
    }
}

vmethod! { fn get_persona_name(_this: usize) -> *const c_char { ours(); c_str(&my_name()) } }

vmethod! {
    fn get_persona_name_copy(_this: usize, buf: *mut c_char, len: u32) {
        ours();
        copy_out(&my_name(), buf, len);
    }
}

vmethod! { fn persona_online(_this: usize) -> u32 { ours(); 1 } }

vmethod! {
    fn get_friend_persona_name(this: usize, user: Gid) -> *const c_char {
        match name_of(gid(user)) {
            Some(n) => {
                ours();
                c_str(&n)
            }
            None => real!(this, "GetFriendPersonaName", fn(Gid) -> *const c_char, c_str(""), user),
        }
    }
}

vmethod! {
    fn get_friend_persona_name_copy(this: usize, user: Gid, buf: *mut c_char, len: u32) {
        match name_of(gid(user)) {
            Some(n) => {
                ours();
                copy_out(&n, buf, len);
            }
            None => real!(this, "GetFriendPersonaNameCopy", fn(Gid, *mut c_char, u32) -> (), (), user, buf, len),
        }
    }
}

vmethod! {
    fn get_friend_persona_state(this: usize, user: Gid) -> u32 {
        if peer_of(gid(user)).is_some() {
            ours();
            return 1;
        }
        real!(this, "GetFriendPersonaState", fn(Gid) -> u32, 0, user)
    }
}

vmethod! {
    fn get_friend_avatar_image_id(this: usize, user: Gid, kind: u32) -> u32 {
        if peer_of(gid(user)).is_some() {
            ours();
            return 0;
        }
        real!(this, "GetFriendAvatarImageID", fn(Gid, u32) -> u32, 0, user, kind)
    }
}

vmethod! {
    fn is_avatar_available(this: usize, user: Gid, kind: u32) -> bool {
        if peer_of(gid(user)).is_some() {
            ours();
            return false;
        }
        real!(this, "IsFriendAvatarImageRGBAAvailable", fn(Gid, u32) -> bool, false, user, kind)
    }
}

vmethod! {
    fn request_friend_list(_this: usize, listener: usize) {
        ours();
        let to = targets(FRIEND_LIST_RETRIEVE, listener);
        later(move || {
            for l in to {
                virt!(l, 1, fn());
            }
        });
    }
}

vmethod! {
    fn is_friend(_this: usize, user: Gid) -> bool {
        ours();
        let id = gid(user);
        id != my_id() && peer_of(id).is_some()
    }
}

vmethod! { fn get_friend_count(_this: usize) -> u32 { ours(); friends_list().len() as u32 } }

vmethod! {
    fn get_friend_by_index(_this: usize, ret: *mut u64, index: u32) -> *mut u64 {
        ours();
        let id = friends_list().get(index as usize).map_or(0, |(p, _)| galaxy_id(*p));
        if !ret.is_null() {
            // SAFETY: caller provides a writable `GalaxyID` out-pointer when non-null.
            unsafe { *ret = id };
        }
        ret
    }
}

pub(super) fn rich_changed(listener: usize) {
    publish();
    let to = targets(RICH_PRESENCE_CHANGE, listener);
    later(move || {
        for l in to {
            virt!(l, 1, fn());
        }
    });
}

vmethod! {
    fn set_rich_presence(_this: usize, key: *const c_char, value: *const c_char, listener: usize) {
        ours();
        let (k, v) = (s(key), s(value));
        if !k.is_empty() {
            log!("galaxy rich presence {k} = {v}");
            crate::galaxy::lock_sdk(&S, "galaxy.s").rich.insert(k, v);
        }
        rich_changed(listener);
    }
}

vmethod! {
    fn delete_rich_presence(_this: usize, key: *const c_char, listener: usize) {
        ours();
        crate::galaxy::lock_sdk(&S, "galaxy.s").rich.remove(&s(key));
        rich_changed(listener);
    }
}

vmethod! {
    fn clear_rich_presence(_this: usize, listener: usize) {
        ours();
        crate::galaxy::lock_sdk(&S, "galaxy.s").rich.clear();
        rich_changed(listener);
    }
}

vmethod! {
    fn request_rich_presence(_this: usize, user: Gid, listener: usize) {
        ours();
        let id = gid(user);
        let id = if id == 0 { my_id() } else { id };
        // Before 1.126 there is no retrieve listener: the rich presence listeners hear it.
        let to = match listener_type(RICH_PRESENCE_RETRIEVE) {
            Some(_) => targets(RICH_PRESENCE_RETRIEVE, listener),
            None => targets(RICH_PRESENCE, 0),
        };
        later(move || {
            for l in to {
                virt!(l, 1, fn(Gid), by_value(&id));
            }
        });
    }
}

vmethod! {
    fn get_rich_presence(_this: usize, key: *const c_char, user: Gid) -> *const c_char {
        ours();
        let k = s(key);
        let v = presence_value_of(gid(user), &k).unwrap_or_default();
        c_str(&v)
    }
}

vmethod! {
    fn get_rich_presence_copy(_this: usize, key: *const c_char, buf: *mut c_char, len: u32, user: Gid) {
        ours();
        let k = s(key);
        let v = presence_value_of(gid(user), &k).unwrap_or_default();
        copy_out(&v, buf, len);
    }
}

vmethod! { fn get_rich_presence_count(_this: usize, user: Gid) -> u32 { ours(); presence_count_of(gid(user)) as u32 } }

vmethod! {
    fn get_rich_presence_by_index(_this: usize, index: u32, key: *mut c_char, klen: u32, value: *mut c_char, vlen: u32, user: Gid) {
        ours();
        if let Some((k, v)) = presence_of(gid(user)).get(index as usize) {
            copy_out(k, key, klen);
            copy_out(v, value, vlen);
        }
    }
}

vmethod! {
    fn get_rich_presence_key_by_index(_this: usize, index: u32, user: Gid) -> *const c_char {
        ours();
        let k = presence_of(gid(user)).get(index as usize).map(|(k, _)| k.clone()).unwrap_or_default();
        c_str(&k)
    }
}

vmethod! {
    fn get_rich_presence_key_by_index_copy(_this: usize, index: u32, buf: *mut c_char, len: u32, user: Gid) {
        ours();
        let k = presence_of(gid(user)).get(index as usize).map(|(k, _)| k.clone()).unwrap_or_default();
        copy_out(&k, buf, len);
    }
}

vmethod! {
    /// The overlay's invite dialog: every LAN friend is invited.
    fn show_overlay_invite_dialog(_this: usize, connect: *const c_char) {
        ours();
        // PeerParty's overlay opens on its invite page; without one every LAN friend is
        // invited (not room or public players), as with Steam's dialog.
        let c = s(connect);
        if !crate::overlay::invite_dialog(&c, None) {
            crate::invite::send(None, &c);
        }
    }
}

vmethod! {
    fn send_invitation(this: usize, user: Gid, connect: *const c_char, listener: usize) {
        let id = gid(user);
        let Some(p) = peer_of(id) else {
            return real!(this, "SendInvitation", fn(Gid, *const c_char, usize) -> (), (), user, connect, listener);
        };
        ours();
        let c = s(connect);
        crate::invite::send(Some(p), &c);
        let to = targets(INVITATION_SEND, listener);
        later(move || {
            let cs = if c.contains('\0') {
                CString::new(c.replace('\0', ""))
            } else {
                CString::new(c)
            }
            .unwrap_or_default();
            for l in to {
                virt!(l, 1, fn(Gid, *const c_char), by_value(&id), cs.as_ptr());
            }
        });
    }
}

vmethod! {
    fn is_user_in_the_same_game(this: usize, user: Gid) -> bool {
        if peer_of(gid(user)).is_some() {
            ours();
            return true;
        }
        real!(this, "IsUserInTheSameGame", fn(Gid) -> bool, false, user)
    }
}

pub(super) fn friends_old_shape(base: &str, args: usize) -> Option<usize> {
    let f: usize = match (base, args) {
        ("SetRichPresence", 2) => set_rich_presence_2 as *const () as usize,
        ("DeleteRichPresence", 1) => delete_rich_presence_1 as *const () as usize,
        ("ClearRichPresence", 0) => clear_rich_presence_0 as *const () as usize,
        ("RequestFriendList", 0) => request_friend_list_0 as *const () as usize,
        ("SendInvitation", 2) => send_invitation_2 as *const () as usize,
        ("RequestUserInformation", 1) => request_user_information_1 as *const () as usize,
        ("RequestUserInformation", 2) => request_user_information_2 as *const () as usize,
        ("RequestRichPresence", 1) => request_rich_presence_1 as *const () as usize,
        _ => return None,
    };
    Some(f)
}

vmethod! {
    fn set_rich_presence_2(this: usize, key: *const c_char, value: *const c_char) -> bool {
        // SAFETY: `key` and `value` are passed directly from the caller's ABI call; listener 0 means global.
        unsafe { set_rich_presence(this, key, value, 0) };
        true
    }
}
vmethod! {
    fn delete_rich_presence_1(this: usize, key: *const c_char) -> bool {
        // SAFETY: `key` is passed directly from the caller's ABI call; listener 0 means global.
        unsafe { delete_rich_presence(this, key, 0) };
        true
    }
}
vmethod! {
    fn clear_rich_presence_0(this: usize) -> bool {
        // SAFETY: forwards `this` from the caller's ABI call with global listener 0.
        unsafe { clear_rich_presence(this, 0) };
        true
    }
}
vmethod! {
    fn request_friend_list_0(this: usize) {
        // SAFETY: forwards `this` from the caller's ABI call with global listener 0.
        unsafe { request_friend_list(this, 0) }
    }
}
// A player who isn't on the LAN is Galaxy's: its own method, in this SDK's shape.
vmethod! {
    fn send_invitation_2(this: usize, user: Gid, connect: *const c_char) {
        if peer_of(gid(user)).is_none() {
            return real!(this, "SendInvitation~2", fn(Gid, *const c_char) -> (), (), user, connect);
        }
        // SAFETY: `user` and `connect` are passed directly from the caller's ABI call; listener 0 means global.
        unsafe { send_invitation(this, user, connect, 0) }
    }
}
vmethod! {
    fn request_user_information_1(this: usize, user: Gid) {
        if peer_of(gid(user)).is_none() {
            return real!(this, "RequestUserInformation~1", fn(Gid) -> (), (), user);
        }
        // SAFETY: forwards `this` and `user` from the caller's ABI call with default criteria and global listener 0.
        unsafe { request_user_information(this, user, 0, 0) }
    }
}
vmethod! {
    fn request_user_information_2(this: usize, user: Gid, criteria: u32) {
        if peer_of(gid(user)).is_none() {
            return real!(this, "RequestUserInformation~2", fn(Gid, u32) -> (), (), user, criteria);
        }
        // SAFETY: forwards `this`, `user`, and `criteria` from the caller's ABI call with global listener 0.
        unsafe { request_user_information(this, user, criteria, 0) }
    }
}
vmethod! {
    fn request_rich_presence_1(this: usize, user: Gid) {
        // SAFETY: forwards `this` and `user` from the caller's ABI call with global listener 0.
        unsafe { request_rich_presence(this, user, 0) }
    }
}
