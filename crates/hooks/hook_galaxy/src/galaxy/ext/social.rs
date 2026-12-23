//! `IUser` tokens/tickets/session and `IFriends` avatars/invitations/FindUser split from `ext.rs`.

use super::*;

// ---- IUser: tokens, tickets, session ----

/// PeerParty's ticket: a local identity string, not a GOG ticket.
fn ticket() -> Vec<u8> {
    format!("peerparty-galaxy-ticket:{}", my_id()).into_bytes()
}

pub(super) fn b64url(data: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..=c.len() {
            out.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    out
}

pub(super) fn id_token_for(id: u64, raw_name: &str, t: u64) -> String {
    let header = b64url(br#"{"alg":"none","typ":"JWT"}"#);
    let name: String = raw_name
        .chars()
        .filter(|c| !matches!(c, '"' | '\\') && !c.is_control())
        .collect();
    let body = b64url(
        format!(
            r#"{{"iss":"peerparty","sub":"{id}","name":"{name}","iat":{t},"exp":{}}}"#,
            t + 86400
        )
        .as_bytes(),
    );
    format!("{header}.{body}.")
}

/// Tokens name the player; the ID token is a JWT (unsigned) for games that read its
/// claims.
pub(super) fn token(kind: &str) -> String {
    let id = my_id();
    match kind {
        "id" => id_token_for(id, &my_name(), now() as u64),
        k => format!("peerparty-{k}-{id}"),
    }
}

vtable_group! {
    pub fn user() {
        "RequestEncryptedAppTicket~2" => request_ticket_2;
        "ReportInvalidAccessToken~1" => report_invalid_token_1;

        "SignOut" fn sign_out(_this: usize) {
            ours();
            if SIGNED_IN.swap(false, Ordering::Relaxed) {
                log!("galaxy signed out");
            }
            notify(OPERATIONAL_STATE_CHANGE, 0, |l| virt!(l, 1, fn(u32), 0));
        }
        "RequestEncryptedAppTicket" fn request_ticket(_this: usize, _data: *const u8, _size: u32, listener: usize) {
            ours();
            notify(ENCRYPTED_APP_TICKET_RETRIEVE, listener, |l| virt!(l, 1, fn()));
        }
        "GetEncryptedAppTicket" fn get_ticket(_this: usize, buf: *mut u8, max: u32, current: *mut u32) {
            ours();
            let t = ticket();
            if !current.is_null() {
                // SAFETY: caller provides a writable `u32` out-pointer when non-null.
                unsafe { *current = t.len() as u32 };
            }
            if !buf.is_null() {
                let n = t.len().min(max as usize);
                if n > 0 {
                    // SAFETY: `buf` is non-null with caller-guaranteed capacity `max >= n`; `t` is a fresh Vec.
                    unsafe { std::ptr::copy_nonoverlapping(t.as_ptr(), buf, n) };
                }
            }
        }
        "CreateOpenIDConnection" fn create_openid(_this: usize, _secret: *const c_char, _title: *const c_char, _connection: *const c_char, _ignore_nonce: bool, listener: usize) {
            ours();
            notify(PLAYFAB_CREATE_OPENID_CONNECTION, listener, |l| virt!(l, 1, fn(bool), true));
        }
        "LoginWithOpenIDConnect" fn login_openid(_this: usize, _title: *const c_char, _connection: *const c_char, _token: *const c_char, _create: bool, _request: *const c_char, _secret: *const c_char, listener: usize) {
            ours();
            notify(PLAYFAB_LOGIN_WITH_OPENID_CONNECT, listener, |l| virt!(l, 1, fn()));
        }
        "GetSessionID" fn session_id(_this: usize) -> u64 { ours(); *SESSION }
        "GetAccessToken" fn access_token(_this: usize) -> *const c_char { ours(); c_str(&token("access")) }
        "GetAccessTokenCopy" fn access_token_copy(_this: usize, buf: *mut c_char, len: u32) { ours(); copy_out(&token("access"), buf, len) }
        "GetRefreshToken" fn refresh_token(_this: usize) -> *const c_char { ours(); c_str(&token("refresh")) }
        "GetRefreshTokenCopy" fn refresh_token_copy(_this: usize, buf: *mut c_char, len: u32) { ours(); copy_out(&token("refresh"), buf, len) }
        "GetIDToken" fn id_token(_this: usize) -> *const c_char { ours(); c_str(&token("id")) }
        "GetIDTokenCopy" fn id_token_copy(_this: usize, buf: *mut c_char, len: u32) { ours(); copy_out(&token("id"), buf, len) }
        "ReportInvalidAccessToken" fn report_invalid_token(_this: usize, _token: *const c_char, _info: *const c_char) -> bool { ours(); false }
    }
}

// ---- IFriends: avatars, friend invitations, FindUser ----

static AVATAR_CRITERIA: AtomicU32 = AtomicU32::new(0);

/// A LAN player by name (any case) or GalaxyID.
fn find(spec: &str) -> Option<u64> {
    let spec = spec.trim();
    if let Ok(id) = spec.parse::<u64>()
        && peer_of(id).is_some()
    {
        return Some(id);
    }
    if spec.eq_ignore_ascii_case(&my_name()) {
        return Some(my_id());
    }
    friends_list()
        .into_iter()
        .map(|(p, _)| galaxy_id(p))
        .find(|id| name_of(*id).is_some_and(|n| n.eq_ignore_ascii_case(spec)))
}

vtable_group! {
    pub fn friends() {
        "GetFriendAvatarImageRGBA~4" => avatar_rgba_4;
        "SendFriendInvitation~1" => send_friend_invitation_1;
        "RequestFriendInvitationList~0" => request_invitation_list_0;
        "RequestSentFriendInvitationList~0" => request_sent_invitation_list_0;
        "RespondToFriendInvitation~2" => respond_to_invitation_2;
        "DeleteFriend~1" => delete_friend_1;
        "FindUser~1" => find_user_1;

        "GetDefaultAvatarCriteria" fn default_avatar_criteria(_this: usize) -> u32 { ours(); AVATAR_CRITERIA.load(Ordering::Relaxed) }
        // A uint32_t before the AvatarCriteria enum: the same call.
        "SetDefaultAvatarCriteria" | "SetDefaultAvatarCriteria~1" fn set_default_avatar_criteria(_this: usize, c: u32) { ours(); AVATAR_CRITERIA.store(c, Ordering::Relaxed) }
        "GetFriendAvatarUrl" fn avatar_url(this: usize, user: Gid, kind: u32) -> *const c_char {
            if peer_of(gid(user)).is_some() {
                ours();
                return c_str("");
            }
            real!(this, "GetFriendAvatarUrl", fn(Gid, u32) -> *const c_char, c_str(""), user, kind)
        }
        "GetFriendAvatarUrlCopy" fn avatar_url_copy(this: usize, user: Gid, kind: u32, buf: *mut c_char, len: u32) {
            if peer_of(gid(user)).is_some() {
                ours();
                return copy_out("", buf, len);
            }
            real!(this, "GetFriendAvatarUrlCopy", fn(Gid, u32, *mut c_char, u32) -> (), (), user, kind, buf, len)
        }
        "GetFriendAvatarImageRGBA" fn avatar_rgba(this: usize, user: Gid, kind: u32, buf: *mut u8, len: u32) {
            if peer_of(gid(user)).is_some() {
                ours();
                if !buf.is_null() {
                    // SAFETY: caller provides a writable buffer of at least `len` bytes when `buf` is non-null.
                    unsafe { std::ptr::write_bytes(buf, 0, len as usize) };
                }
                return;
            }
            real!(this, "GetFriendAvatarImageRGBA", fn(Gid, u32, *mut u8, u32) -> (), (), user, kind, buf, len)
        }
        // LAN players are friends already; GOG friend invitations have nothing to do.
        "SendFriendInvitation" fn send_friend_invitation(_this: usize, user: Gid, listener: usize) {
            ours();
            let id = gid(user);
            notify(FRIEND_INVITATION_SEND, listener, move |l| virt!(l, 1, fn(Gid), by_value(&id)));
        }
        "RequestFriendInvitationList" fn request_invitation_list(_this: usize, listener: usize) { ours(); notify(FRIEND_INVITATION_LIST_RETRIEVE, listener, |l| virt!(l, 1, fn())) }
        "RequestSentFriendInvitationList" fn request_sent_invitation_list(_this: usize, listener: usize) { ours(); notify(SENT_FRIEND_INVITATION_LIST_RETRIEVE, listener, |l| virt!(l, 1, fn())) }
        "GetFriendInvitationCount" fn invitation_count(_this: usize) -> u32 { ours(); 0 }
        "GetFriendInvitationByIndex" fn invitation_at(_this: usize, _index: u32, user: *mut u64, time: *mut u32) {
            ours();
            // SAFETY: caller provides writable `user` and `time` out-pointers when non-null.
            unsafe {
                if !user.is_null() {
                    *user = 0;
                }
                if !time.is_null() {
                    *time = 0;
                }
            }
        }
        "RespondToFriendInvitation" fn respond_to_invitation(_this: usize, user: Gid, accept: bool, listener: usize) {
            ours();
            let id = gid(user);
            notify(FRIEND_INVITATION_RESPOND_TO, listener, move |l| virt!(l, 1, fn(Gid, bool), by_value(&id), accept));
        }
        "DeleteFriend" fn delete_friend(_this: usize, user: Gid, listener: usize) {
            ours();
            let id = gid(user);
            notify(FRIEND_DELETE, listener, move |l| virt!(l, 1, fn(Gid), by_value(&id)));
        }
        "FindUser" fn find_user(_this: usize, spec: *const c_char, listener: usize) {
            ours();
            let sp = s(spec);
            let found = find(&sp);
            let cs = owned(&sp);
            notify(USER_FIND, listener, move |l| match found {
                Some(id) => virt!(l, 1, fn(*const c_char, Gid), cs.as_ptr(), by_value(&id)),
                None => virt!(l, 2, fn(*const c_char, u32), cs.as_ptr(), USER_NOT_FOUND),
            });
        }
    }
}

legacy_forward! {
    fn request_ticket_2(data: *const u8, size: u32) => request_ticket(..., 0);
    fn report_invalid_token_1(this: usize, token: *const c_char) -> bool => report_invalid_token(this, token, std::ptr::null()) != 0;

    fn send_friend_invitation_1(user: Gid) => send_friend_invitation(..., 0);
    fn request_invitation_list_0() => request_invitation_list(..., 0);
    fn request_sent_invitation_list_0() => request_sent_invitation_list(..., 0);
    fn respond_to_invitation_2(user: Gid, accept: bool) => respond_to_invitation(..., 0);
    fn delete_friend_1(user: Gid) => delete_friend(..., 0);
    fn find_user_1(spec: *const c_char) => find_user(..., 0);
}

vmethod! {
    /// `unsigned char*` before 1.114.9. A player who isn't on the LAN is Galaxy's, in
    /// this SDK's shape.
    fn avatar_rgba_4(this: usize, user: Gid, kind: u32, buf: *mut u8, len: u32) {
        if peer_of(gid(user)).is_none() {
            return real!(this, "GetFriendAvatarImageRGBA~4", fn(Gid, u32, *mut u8, u32) -> (), (), user, kind, buf, len);
        }
        // SAFETY: forwards caller arguments verbatim to `avatar_rgba`.
        unsafe { avatar_rgba(this, user, kind, buf, len) }
    }
}
