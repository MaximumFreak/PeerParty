//! EOS_Auth, EOS_Friends, and EOS_UserInfo implementations split from `users.rs`.

use super::*;

// ---- Auth ----

/// EOS_ELoginCredentialType, as the log names it.
pub(super) fn credential_name(kind: i32) -> &'static str {
    match kind {
        0 => "password",
        1 => "exchange code",
        2 => "persistent auth (a saved login)",
        3 => "device code",
        4 => "developer (Epic's Dev Auth Tool)",
        5 => "refresh token",
        6 => "account portal (Epic's sign-in page)",
        7 => "external auth (another platform's token)",
        _ => "unknown",
    }
}

/// How the game signs in to an Epic account: the credential type, and whether a token
/// came with it. Never the id or the token themselves.
pub(super) fn describe_login(o: usize) -> String {
    use crate::sys::read::readable;
    if !readable(o, size_of::<abi::AuthLoginOptions>()) {
        return "options unreadable".into();
    }
    // SAFETY: `readable` verified `o` holds a readable `AuthLoginOptions`.
    let creds =
        unsafe { (o as *const abi::AuthLoginOptions).read_unaligned() }.Credentials as usize;
    if !readable(creds, size_of::<abi::AuthCredentials>()) {
        return "no credentials".into();
    }
    // SAFETY: `readable` verified `creds` holds a readable `AuthCredentials`.
    let c = unsafe { (creds as *const abi::AuthCredentials).read_unaligned() };
    let token = c.Token as usize;
    // SAFETY: `readable(token, 1)` verified at least one byte is readable when true.
    let given = readable(token, 1) && unsafe { *(token as *const u8) } != 0;
    format!(
        "credential type {} ({}), token {}",
        credential_name(c.Type),
        c.Type,
        if given { "given" } else { "none" }
    )
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn auth_login(_h: usize, o: usize, cd: usize, cb: usize) {
        let me = me();
        crate::log_throttled!(4, |_| log!("eos-lan EOS_Auth_Login: {}", describe_login(o)));
        trace("EOS_Auth_Login", || format!("-> {me:?}"));
        let was = STATE.authed.swap(me.is_some(), Ordering::Relaxed);
        later(move || {
            let id = me.map_or(0, ids::epic);
            let info = abi::AuthLoginInfo {
                ResultCode: if me.is_some() { SUCCESS } else { NO_CONNECTION },
                ClientData: cd,
                LocalUserId: id,
                PinGrantInfo: 0,
                ContinuanceToken: 0,
                AccountFeatureRestrictedInfo: 0,
                SelectedAccountId: id,
            };
            // SAFETY: Caller supplied completion callback `cb` and `info` lives for the call.
            unsafe { call(cb, &info) };
            if me.is_some() && !was {
                for_each_listener(Listen::AuthLoginStatus, None, |f, cd| {
                    let status = abi::AuthLoginStatusChangedInfo {
                        ClientData: cd,
                        LocalUserId: id,
                        PrevStatus: 0,
                        CurrentStatus: abi::LOGIN_STATUS_LOGGED_IN,
                    };
                    // SAFETY: `f` is a registered `AuthLoginStatus` callback and `status` lives for the call.
                    unsafe { call(f, &status) };
                });
            }
        });
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn auth_logout(_h: usize, _o: usize, cd: usize, cb: usize) {
        let me = me();
        let was = STATE.authed.swap(false, Ordering::Relaxed);
        later(move || {
            let id = me.map_or(0, ids::epic);
            let info = abi::CompletionId {
                ResultCode: if me.is_some() { SUCCESS } else { NO_CONNECTION },
                ClientData: cd,
                Id: id,
            };
            // SAFETY: Caller supplied completion callback `cb` and `info` lives for the call.
            unsafe { call(cb, &info) };
            if me.is_some() && was {
                for_each_listener(Listen::AuthLoginStatus, None, |f, cd| {
                    let status = abi::AuthLoginStatusChangedInfo {
                        ClientData: cd,
                        LocalUserId: id,
                        PrevStatus: abi::LOGIN_STATUS_LOGGED_IN,
                        CurrentStatus: 0,
                    };
                    // SAFETY: `f` is a registered `AuthLoginStatus` callback and `status` lives for the call.
                    unsafe { call(f, &status) };
                });
            }
        });
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn auth_cancel_login(_h: usize, _o: usize, cd: usize, cb: usize) {
        later(move || {
            let info = abi::Completion {
                ResultCode: NO_CHANGE,
                ClientData: cd,
            };
            // SAFETY: Caller supplied completion callback `cb` and `info` lives for the call.
            unsafe { call(cb, &info) };
        });
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn auth_complete_ok(_h: usize, _o: usize, cd: usize, cb: usize) {
        later(move || {
            let info = abi::Completion {
                ResultCode: SUCCESS,
                ClientData: cd,
            };
            // SAFETY: Caller supplied completion callback `cb` and `info` lives for the call.
            unsafe { call(cb, &info) };
        });
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn auth_link_account(_h: usize, _o: usize, cd: usize, cb: usize) {
        let me = me();
        STATE.authed.store(me.is_some(), Ordering::Relaxed);
        later(move || {
            let id = me.map_or(0, ids::epic);
            let info = abi::AuthLinkAccountInfo {
                ResultCode: if me.is_some() { SUCCESS } else { NO_CONNECTION },
                ClientData: cd,
                LocalUserId: id,
                PinGrantInfo: 0,
                SelectedAccountId: id,
            };
            // SAFETY: Caller supplied completion callback `cb` and `info` lives for the call.
            unsafe { call(cb, &info) };
        });
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn auth_query_id_token(
        _h: usize,
        o: *const abi::AuthQueryIdTokenOptions,
        cd: usize,
        cb: usize,
    ) {
        let (local, target) = if o.is_null() {
            (0, 0)
        } else {
            // SAFETY: `o` was checked non-null above.
            unsafe { ((*o).LocalUserId, (*o).TargetAccountId) }
        };
        let r = if o.is_null() {
            INVALID_PARAMETERS
        } else if ids::peer_of_epic(target).is_some() {
            SUCCESS
        } else {
            INVALID_USER
        };
        later(move || {
            let info = abi::CompletionTwoIds {
                ResultCode: r,
                ClientData: cd,
                First: local,
                Second: target,
            };
            // SAFETY: Caller supplied completion callback `cb` and `info` lives for the call.
            unsafe { call(cb, &info) };
        });
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn auth_merged_count(_h: usize, local: usize) -> u32 {
        u32::from(ids::peer_of_epic(local).is_some())
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn auth_merged_by_index(_h: usize, local: usize, index: u32) -> usize {
        if index == 0 && ids::peer_of_epic(local).is_some() {
            local
        } else {
            0
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn auth_count(_h: usize) -> i32 {
        STATE.authed.load(Ordering::Relaxed) as i32
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn auth_by_index(_h: usize, index: i32) -> usize {
        match (index, me(), STATE.authed.load(Ordering::Relaxed)) {
            (0, Some(me), true) => ids::epic(me),
            _ => 0,
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn auth_status(_h: usize, id: usize) -> i32 {
        let mine = me().is_some_and(|m| ids::peer_of_epic(id) == Some(m));
        if mine && STATE.authed.load(Ordering::Relaxed) {
            abi::LOGIN_STATUS_LOGGED_IN
        } else {
            0
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn auth_selected(_h: usize, local: usize, out: *mut usize) -> i32 {
        if out.is_null() {
            return INVALID_PARAMETERS;
        }
        if ids::peer_of_epic(local).is_none() {
            return INVALID_USER;
        }
        // SAFETY: `out` was checked non-null above.
        unsafe { *out = local };
        SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn auth_copy_token(
        _h: usize,
        _o: usize,
        local: usize,
        out: *mut usize,
    ) -> i32 {
        if out.is_null() {
            return INVALID_PARAMETERS;
        }
        // SAFETY: `out` was checked non-null above.
        unsafe { *out = 0 };
        let Some(peer) = ids::peer_of_epic(local) else {
            return INVALID_USER;
        };
        let mut keep = Vec::new();
        let token = abi::AuthToken {
            ApiVersion: abi::AUTH_TOKEN_API,
            App: owned_str(&mut keep, "peerparty"),
            ClientId: owned_str(&mut keep, "peerparty"),
            AccountId: ids::epic(peer),
            AccessToken: owned_str(&mut keep, &format!("peerparty.{}", peer.hex())),
            ExpiresIn: 86400.0,
            ExpiresAt: owned_str(&mut keep, "2099-01-01T00:00:00.000Z"),
            // EOS_ATT_USER
            AuthType: 1,
            RefreshToken: owned_str(&mut keep, ""),
            RefreshExpiresIn: 0.0,
            RefreshExpiresAt: owned_str(&mut keep, ""),
        };
        let p = hand_out(token, keep);
        if p == 0 {
            return LIMIT_EXCEEDED;
        }
        // SAFETY: `out` was checked non-null above.
        unsafe { *out = p };
        SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn auth_copy_id_token(
        _h: usize,
        o: *const abi::AuthCopyIdTokenOptions,
        out: *mut usize,
    ) -> i32 {
        if out.is_null() || o.is_null() {
            return INVALID_PARAMETERS;
        }
        // SAFETY: `out` was checked non-null above.
        unsafe { *out = 0 };
        // SAFETY: `o` was checked non-null above.
        let Some(peer) = ids::peer_of_epic(unsafe { (*o).AccountId }) else {
            return INVALID_USER;
        };
        let mut keep = Vec::new();
        let token = abi::AuthIdToken {
            ApiVersion: abi::AUTH_IDTOKEN_API,
            AccountId: ids::epic(peer),
            JsonWebToken: owned_str(&mut keep, &format!("peerparty.{}", peer.hex())),
        };
        let p = hand_out(token, keep);
        if p == 0 {
            return LIMIT_EXCEEDED;
        }
        // SAFETY: `out` was checked non-null above.
        unsafe { *out = p };
        SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn auth_notify_status(_h: usize, _o: usize, cd: usize, f: usize) -> u64 {
        add_listener(Listen::AuthLoginStatus, f, cd, None)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn epic_to_string(id: usize, buf: *mut c_char, len: *mut i32) -> i32 {
        // SAFETY: `buf` and `len` are forwarded from the EOS caller to `ids::to_string`.
        unsafe { ids::to_string(Kind::Epic, id, buf, len) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn epic_from_string(s: *const c_char) -> usize {
        // SAFETY: `s` is forwarded from the EOS caller to `ids::from_string`.
        unsafe { ids::from_string(Kind::Epic, s) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn epic_is_valid(id: usize) -> i32 {
        ids::peer_of_epic(id).is_some() as i32
    }
}

// ---- Friends: every LAN player of this game ----

fn lan_friends() -> Vec<peerparty_core::PeerId> {
    let mut v: Vec<_> = lan()
        .map(|l| l.peers())
        .unwrap_or_default()
        .into_iter()
        .map(|(p, _)| p)
        .collect();
    v.sort();
    v
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn friends_query(
        _h: usize,
        o: *const abi::LocalUserOptions,
        cd: usize,
        cb: usize,
    ) {
        let local = if o.is_null() {
            0
        } else {
            // SAFETY: `o` was checked non-null above.
            unsafe { (*o).LocalUserId }
        };
        later(move || {
            let info = abi::CompletionId {
                ResultCode: SUCCESS,
                ClientData: cd,
                Id: local,
            };
            // SAFETY: Caller supplied completion callback `cb` and `info` lives for the call.
            unsafe { call(cb, &info) };
        });
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn friends_count(_h: usize, _o: usize) -> i32 {
        lan().map_or(0, |l| l.peers().len() as i32)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn friend_at_index(_h: usize, o: *const abi::IndexOptions) -> usize {
        if o.is_null() {
            return 0;
        }
        // SAFETY: `o` was checked non-null above.
        let i = unsafe { (*o).Index } as usize;
        lan_friends().get(i).map_or(0, |p| ids::epic(*p))
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn friend_status(_h: usize, o: *const abi::FriendStatusOptions) -> i32 {
        if o.is_null() {
            return 0;
        }
        // SAFETY: `o` was checked non-null above.
        let target = ids::peer_of_epic(unsafe { (*o).TargetUserId });
        if target.is_some_and(|t| lan().is_some_and(|l| l.peers().iter().any(|(p, _)| *p == t))) {
            abi::FRIENDS_STATUS_FRIENDS
        } else {
            0
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn friends_blocked_count(_h: usize, _o: usize) -> i32 {
        0
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn friends_blocked_at_index(_h: usize, _o: usize) -> usize {
        0
    }
}

// ---- UserInfo ----

fn find_peer_by_display_name(wanted: &str) -> Option<peerparty_core::PeerId> {
    let wanted = wanted.trim();
    if wanted.is_empty() {
        return None;
    }
    let mut candidates = lan_friends();
    if let Some(m) = me() {
        candidates.push(m);
    }
    candidates
        .into_iter()
        .find(|p| name_of(*p).eq_ignore_ascii_case(wanted))
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn userinfo_query_by_display_name(
        _h: usize,
        o: *const abi::UserInfoByDisplayNameOptions,
        cd: usize,
        cb: usize,
    ) {
        let (local, wanted) = if o.is_null() {
            (0, String::new())
        } else {
            // SAFETY: `o` was checked non-null above.
            let ptr = unsafe { (*o).DisplayName };
            let name = if ptr.is_null() {
                String::new()
            } else {
                // SAFETY: `ptr` was checked non-null; `ids::text` reads a bounded C string safely.
                unsafe { ids::text(ptr) }.unwrap_or_default()
            };
            // SAFETY: `o` was checked non-null above.
            (unsafe { (*o).LocalUserId }, name)
        };
        let found = find_peer_by_display_name(&wanted);
        let r = if o.is_null() || wanted.trim().is_empty() {
            INVALID_PARAMETERS
        } else if found.is_some() {
            SUCCESS
        } else {
            NOT_FOUND
        };
        let target = found.map_or(0, ids::epic);
        let display_c = std::ffi::CString::new(found.map_or(wanted, name_of)).unwrap_or_default();
        later(move || {
            let info = abi::UserInfoByDisplayNameInfo {
                ResultCode: r,
                ClientData: cd,
                LocalUserId: local,
                TargetUserId: target,
                DisplayName: display_c.as_ptr(),
            };
            // SAFETY: Caller supplied completion callback `cb` and `info`/`display_c` live for the call.
            unsafe { call(cb, &info) };
        });
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn userinfo_query_by_external_account(
        _h: usize,
        o: *const abi::UserInfoByExternalAccountOptions,
        cd: usize,
        cb: usize,
    ) {
        let (local, ext_id, kind) = if o.is_null() {
            (0, String::new(), 0)
        } else {
            // SAFETY: `o` was checked non-null above.
            let ptr = unsafe { (*o).ExternalAccountId };
            let ext = if ptr.is_null() {
                String::new()
            } else {
                // SAFETY: `ptr` was checked non-null; `ids::text` reads a bounded C string safely.
                unsafe { ids::text(ptr) }.unwrap_or_default()
            };
            // SAFETY: `o` was checked non-null above.
            unsafe { ((*o).LocalUserId, ext, (*o).AccountType) }
        };
        let found = peer_of_external(kind, &ext_id);
        let r = if o.is_null() || ext_id.trim().is_empty() {
            INVALID_PARAMETERS
        } else if found.is_some() {
            SUCCESS
        } else {
            NOT_FOUND
        };
        let target = found.map_or(0, ids::epic);
        let ext_c = std::ffi::CString::new(ext_id).unwrap_or_default();
        later(move || {
            let info = abi::UserInfoByExternalAccountInfo {
                ResultCode: r,
                ClientData: cd,
                LocalUserId: local,
                ExternalAccountId: ext_c.as_ptr(),
                AccountType: kind,
                TargetUserId: target,
            };
            // SAFETY: Caller supplied completion callback `cb` and `info`/`ext_c` live for the call.
            unsafe { call(cb, &info) };
        });
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn userinfo_local_platform(_h: usize, _o: usize) -> u32 {
        PLATFORM_EPIC
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn userinfo_external_count(_h: usize, _o: usize) -> u32 {
        0
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn userinfo_copy_external_not_found(
        _h: usize,
        o: usize,
        out: *mut usize,
    ) -> i32 {
        if out.is_null() || o == 0 {
            return INVALID_PARAMETERS;
        }
        // SAFETY: `out` was checked non-null above.
        unsafe { *out = 0 };
        NOT_FOUND
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn userinfo_query(
        _h: usize,
        o: *const abi::UserInfoTargetOptions,
        cd: usize,
        cb: usize,
    ) {
        let (local, target) = if o.is_null() {
            (0, 0)
        } else {
            // SAFETY: `o` was checked non-null above.
            unsafe { ((*o).LocalUserId, (*o).TargetUserId) }
        };
        let known = ids::peer_of_epic(target).is_some();
        later(move || {
            let info = abi::CompletionTwoIds {
                ResultCode: if known { SUCCESS } else { NOT_FOUND },
                ClientData: cd,
                First: local,
                Second: target,
            };
            // SAFETY: Caller supplied completion callback `cb` and `info` lives for the call.
            unsafe { call(cb, &info) };
        });
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn userinfo_copy(
        _h: usize,
        o: *const abi::UserInfoTargetOptions,
        out: *mut usize,
    ) -> i32 {
        if out.is_null() || o.is_null() {
            return INVALID_PARAMETERS;
        }
        // SAFETY: `out` was checked non-null above.
        unsafe { *out = 0 };
        // SAFETY: `o` was checked non-null above.
        let Some(peer) = ids::peer_of_epic(unsafe { (*o).TargetUserId }) else {
            return NOT_FOUND;
        };
        let name = name_of(peer);
        let mut keep = Vec::new();
        let info = abi::UserInfo {
            ApiVersion: abi::USERINFO_API,
            UserId: ids::epic(peer),
            Country: owned_str(&mut keep, ""),
            DisplayName: owned_str(&mut keep, &name),
            PreferredLanguage: owned_str(&mut keep, "en"),
            Nickname: owned_str(&mut keep, &name),
            DisplayNameSanitized: owned_str(&mut keep, &name),
        };
        let p = hand_out(info, keep);
        if p == 0 {
            return LIMIT_EXCEEDED;
        }
        // SAFETY: `out` was checked non-null above.
        unsafe { *out = p };
        SUCCESS
    }
}

/// EOS_OPT_Epic.
pub(super) const PLATFORM_EPIC: u32 = 100;

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn userinfo_best_name(
        _h: usize,
        o: *const abi::UserInfoTargetOptions,
        out: *mut usize,
    ) -> i32 {
        if out.is_null() || o.is_null() {
            return INVALID_PARAMETERS;
        }
        // SAFETY: `out` was checked non-null above.
        unsafe { *out = 0 };
        // SAFETY: `o` was checked non-null above.
        let Some(peer) = ids::peer_of_epic(unsafe { (*o).TargetUserId }) else {
            return NOT_FOUND;
        };
        let name = name_of(peer);
        let mut keep = Vec::new();
        let info = abi::BestDisplayName {
            ApiVersion: abi::BESTDISPLAYNAME_API,
            UserId: ids::epic(peer),
            DisplayName: owned_str(&mut keep, &name),
            DisplayNameSanitized: owned_str(&mut keep, &name),
            Nickname: owned_str(&mut keep, &name),
            PlatformType: PLATFORM_EPIC,
        };
        let p = hand_out(info, keep);
        if p == 0 {
            return LIMIT_EXCEEDED;
        }
        // SAFETY: `out` was checked non-null above.
        unsafe { *out = p };
        SUCCESS
    }
}
