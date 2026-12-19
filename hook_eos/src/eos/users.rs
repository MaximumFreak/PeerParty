//! Who the player is: Connect (ProductUserIds), Auth (EpicAccountIds) and UserInfo.
//! Every login succeeds at once with the LAN identity; display names come from the LAN
//! peers' names. Nothing is checked against Epic, and nothing claims ownership.
//!
//! External accounts: an Xbox Live account (`EOS_EAT_XBL`) maps to the LAN player
//! listed under that XUID (xboxlive/mod.rs), both ways, so a GDK game that finds its
//! friends on Xbox Live can turn a friend into an EOS user.

use std::ffi::c_char;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::log;

use super::abi::{self, result::*};
use super::ids::{self, Kind};
use super::{
    Kind as Listen, add_listener, call, for_each_listener, hand_out, lan, later, owned_str,
    release, remove_listener, trace,
};

/// Process-global EOS Connect/Auth login flags.
///
/// # Lock ordering
/// Lock-free atomics only; no mutexes are held.
struct UsersState {
    connected: AtomicBool,
    authed: AtomicBool,
    device_id_created: AtomicBool,
}

impl UsersState {
    const fn new() -> Self {
        Self {
            connected: AtomicBool::new(false),
            authed: AtomicBool::new(false),
            device_id_created: AtomicBool::new(false),
        }
    }
}

static STATE: UsersState = UsersState::new();

pub fn resolve(name: &str) -> Option<usize> {
    Some(match name {
        "EOS_Connect_Login" => connect_login as *const () as usize,
        "EOS_Connect_Logout" => connect_logout as *const () as usize,
        "EOS_Connect_CreateUser" => connect_create_user as *const () as usize,
        "EOS_Connect_CreateDeviceId" => connect_create_device_id as *const () as usize,
        "EOS_Connect_DeleteDeviceId" => connect_delete_device_id as *const () as usize,
        "EOS_Connect_TransferDeviceIdAccount"
        | "EOS_Connect_LinkAccount"
        | "EOS_Connect_UnlinkAccount" => connect_link_or_transfer as *const () as usize,
        "EOS_Connect_VerifyIdToken" => connect_verify_id_token as *const () as usize,
        "EOS_Connect_GetLoggedInUsersCount" => connect_count as *const () as usize,
        "EOS_Connect_GetLoggedInUserByIndex" => connect_by_index as *const () as usize,
        "EOS_Connect_GetLoginStatus" => connect_status as *const () as usize,
        "EOS_Connect_AddNotifyAuthExpiration" => notify_never as *const () as usize,
        "EOS_Connect_RemoveNotifyAuthExpiration" => remove_notify as *const () as usize,
        "EOS_Connect_AddNotifyLoginStatusChanged" => connect_notify_status as *const () as usize,
        "EOS_Connect_RemoveNotifyLoginStatusChanged" => remove_notify as *const () as usize,
        "EOS_Connect_QueryProductUserIdMappings" => connect_query_ok as *const () as usize,
        "EOS_Connect_QueryExternalAccountMappings" => connect_query_ok as *const () as usize,
        "EOS_Connect_CopyProductUserInfo" => connect_copy_user_info as *const () as usize,
        "EOS_Connect_GetProductUserExternalAccountCount" => {
            connect_account_count as *const () as usize
        }
        "EOS_Connect_CopyProductUserExternalAccountByIndex" => {
            connect_copy_by_index as *const () as usize
        }
        "EOS_Connect_CopyProductUserExternalAccountByAccountType" => {
            connect_copy_by_account_type as *const () as usize
        }
        "EOS_Connect_CopyProductUserExternalAccountByAccountId" => {
            connect_copy_by_account_id as *const () as usize
        }
        "EOS_Connect_GetExternalAccountMapping" => connect_get_mapping as *const () as usize,
        "EOS_Connect_ExternalAccountInfo_Release" => free as *const () as usize,
        "EOS_Connect_CopyIdToken" => connect_copy_id_token as *const () as usize,
        "EOS_Connect_IdToken_Release" => free as *const () as usize,
        "EOS_ProductUserId_ToString" => puid_to_string as *const () as usize,
        "EOS_ProductUserId_FromString" => puid_from_string as *const () as usize,
        "EOS_ProductUserId_IsValid" => puid_is_valid as *const () as usize,

        "EOS_Auth_Login" => auth_login as *const () as usize,
        "EOS_Auth_Logout" => auth_logout as *const () as usize,
        "EOS_Auth_CancelLogin" => auth_cancel_login as *const () as usize,
        "EOS_Auth_DeletePersistentAuth" => auth_complete_ok as *const () as usize,
        "EOS_Auth_LinkAccount" => auth_link_account as *const () as usize,
        "EOS_Auth_QueryIdToken" => auth_query_id_token as *const () as usize,
        "EOS_Auth_VerifyUserAuth" => auth_complete_ok as *const () as usize,
        "EOS_Auth_GetLoggedInAccountsCount" => auth_count as *const () as usize,
        "EOS_Auth_GetLoggedInAccountByIndex" => auth_by_index as *const () as usize,
        "EOS_Auth_GetMergedAccountsCount" => auth_merged_count as *const () as usize,
        "EOS_Auth_GetMergedAccountByIndex" => auth_merged_by_index as *const () as usize,
        "EOS_Auth_GetLoginStatus" => auth_status as *const () as usize,
        "EOS_Auth_GetSelectedAccountId" => auth_selected as *const () as usize,
        "EOS_Auth_CopyUserAuthToken" => auth_copy_token as *const () as usize,
        "EOS_Auth_Token_Release" => free as *const () as usize,
        "EOS_Auth_CopyIdToken" => auth_copy_id_token as *const () as usize,
        "EOS_Auth_IdToken_Release" => free as *const () as usize,
        "EOS_Auth_AddNotifyLoginStatusChanged" => auth_notify_status as *const () as usize,
        "EOS_Auth_RemoveNotifyLoginStatusChanged" => remove_notify as *const () as usize,
        "EOS_EpicAccountId_ToString" => epic_to_string as *const () as usize,
        "EOS_EpicAccountId_FromString" => epic_from_string as *const () as usize,
        "EOS_EpicAccountId_IsValid" => epic_is_valid as *const () as usize,

        "EOS_Friends_QueryFriends" => friends_query as *const () as usize,
        "EOS_Friends_GetFriendsCount" => friends_count as *const () as usize,
        "EOS_Friends_GetFriendAtIndex" => friend_at_index as *const () as usize,
        "EOS_Friends_GetStatus" => friend_status as *const () as usize,
        "EOS_Friends_AddNotifyFriendsUpdate" => notify_never as *const () as usize,
        "EOS_Friends_RemoveNotifyFriendsUpdate" => remove_notify as *const () as usize,
        "EOS_Friends_GetBlockedUsersCount" => friends_blocked_count as *const () as usize,
        "EOS_Friends_GetBlockedUserAtIndex" => friends_blocked_at_index as *const () as usize,
        "EOS_Friends_AddNotifyBlockedUsersUpdate" => notify_never as *const () as usize,
        "EOS_Friends_RemoveNotifyBlockedUsersUpdate" => remove_notify as *const () as usize,

        "EOS_UserInfo_QueryUserInfo" => userinfo_query as *const () as usize,
        "EOS_UserInfo_QueryUserInfoByDisplayName" => {
            userinfo_query_by_display_name as *const () as usize
        }
        "EOS_UserInfo_QueryUserInfoByExternalAccount" => {
            userinfo_query_by_external_account as *const () as usize
        }
        "EOS_UserInfo_CopyUserInfo" => userinfo_copy as *const () as usize,
        "EOS_UserInfo_Release" => free as *const () as usize,
        "EOS_UserInfo_GetLocalPlatformType" => userinfo_local_platform as *const () as usize,
        "EOS_UserInfo_GetExternalUserInfoCount" => userinfo_external_count as *const () as usize,
        "EOS_UserInfo_CopyExternalUserInfoByIndex"
        | "EOS_UserInfo_CopyExternalUserInfoByAccountType"
        | "EOS_UserInfo_CopyExternalUserInfoByAccountId" => {
            userinfo_copy_external_not_found as *const () as usize
        }
        "EOS_UserInfo_ExternalUserInfo_Release" => free as *const () as usize,
        // Both options start with ApiVersion, LocalUserId, TargetUserId; the platform
        // asked for doesn't matter, a LAN player has one name.
        "EOS_UserInfo_CopyBestDisplayName" => userinfo_best_name as *const () as usize,
        "EOS_UserInfo_CopyBestDisplayNameWithPlatform" => userinfo_best_name as *const () as usize,
        "EOS_UserInfo_BestDisplayName_Release" => free as *const () as usize,
        "EOS_Connect_GetProductUserIdMapping" => connect_get_puid_mapping as *const () as usize,
        _ => return None,
    })
}

fn me() -> Option<peerparty_core::PeerId> {
    lan().map(|l| l.me())
}

/// EOS_USERINFO_MAX_DISPLAYNAME_UTF8_LENGTH.
const MAX_NAME_BYTES: usize = 64;

fn name_of(peer: peerparty_core::PeerId) -> String {
    let name = lan()
        .and_then(|l| l.peer_name(peer))
        .unwrap_or_else(|| format!("Player {}", &peer.hex()[..6]));
    super::clamp(&name, MAX_NAME_BYTES).to_string()
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn free(p: usize) {
        release(p);
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn notify_never(_h: usize, _o: usize, cd: usize, f: usize) -> u64 {
        add_listener(Listen::Never, f, cd, None)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn remove_notify(_h: usize, id: u64) {
        remove_listener(id);
    }
}

// ---- Connect ----

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn connect_login(_h: usize, _o: usize, cd: usize, cb: usize) {
        let me = me();
        trace("EOS_Connect_Login", || format!("-> {me:?}"));
        let was = STATE.connected.swap(me.is_some(), Ordering::Relaxed);
        later(move || {
            let info = abi::ConnectLoginInfo {
                ResultCode: if me.is_some() { SUCCESS } else { NO_CONNECTION },
                ClientData: cd,
                LocalUserId: me.map_or(0, ids::puid),
                ContinuanceToken: 0,
            };
            unsafe { call(cb, &info) };
            if let (Some(me), false) = (me, was) {
                for_each_listener(Listen::ConnectLoginStatus, None, |f, cd| {
                    let status = abi::ConnectLoginStatusChangedInfo {
                        ClientData: cd,
                        LocalUserId: ids::puid(me),
                        PreviousStatus: 0,
                        CurrentStatus: abi::LOGIN_STATUS_LOGGED_IN,
                    };
                    unsafe { call(f, &status) };
                });
            }
        });
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn connect_logout(_h: usize, _o: usize, cd: usize, cb: usize) {
        let me = me();
        let was = STATE.connected.swap(false, Ordering::Relaxed);
        later(move || {
            let id = me.map_or(0, ids::puid);
            let info = abi::CompletionId {
                ResultCode: if me.is_some() { SUCCESS } else { NO_CONNECTION },
                ClientData: cd,
                Id: id,
            };
            unsafe { call(cb, &info) };
            if let (Some(me), true) = (me, was) {
                for_each_listener(Listen::ConnectLoginStatus, None, |f, cd| {
                    let status = abi::ConnectLoginStatusChangedInfo {
                        ClientData: cd,
                        LocalUserId: ids::puid(me),
                        PreviousStatus: abi::LOGIN_STATUS_LOGGED_IN,
                        CurrentStatus: 0,
                    };
                    unsafe { call(f, &status) };
                });
            }
        });
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn connect_create_user(_h: usize, _o: usize, cd: usize, cb: usize) {
        STATE.connected.store(me().is_some(), Ordering::Relaxed);
        complete_with_me(cd, cb, ids::puid);
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn connect_create_device_id(_h: usize, _o: usize, cd: usize, cb: usize) {
        let already = STATE.device_id_created.swap(true, Ordering::Relaxed);
        let r = if already { DUPLICATE_NOT_ALLOWED } else { SUCCESS };
        later(move || {
            let info = abi::Completion {
                ResultCode: r,
                ClientData: cd,
            };
            unsafe { call(cb, &info) };
        });
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn connect_delete_device_id(_h: usize, _o: usize, cd: usize, cb: usize) {
        STATE.device_id_created.store(false, Ordering::Relaxed);
        later(move || {
            let info = abi::Completion {
                ResultCode: SUCCESS,
                ClientData: cd,
            };
            unsafe { call(cb, &info) };
        });
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn connect_link_or_transfer(_h: usize, _o: usize, cd: usize, cb: usize) {
        STATE.connected.store(me().is_some(), Ordering::Relaxed);
        complete_with_me(cd, cb, ids::puid);
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn connect_verify_id_token(
        _h: usize,
        o: *const abi::ConnectVerifyIdTokenOptions,
        cd: usize,
        cb: usize,
    ) {
        let token_ptr = if o.is_null() {
            std::ptr::null()
        } else {
            unsafe { (*o).IdToken }
        };
        let missing_token = token_ptr.is_null();
        let peer = if missing_token {
            None
        } else {
            let puid = unsafe { (*token_ptr).ProductUserId };
            ids::peer_of_puid(puid)
        };
        later(move || {
            let Some(peer) = peer else {
                let info = abi::ConnectVerifyIdTokenInfo {
                    ResultCode: if missing_token {
                        INVALID_PARAMETERS
                    } else {
                        INVALID_USER
                    },
                    ClientData: cd,
                    ProductUserId: 0,
                    bIsAccountInfoPresent: 0,
                    AccountIdType: EAT_EPIC,
                    AccountId: c"".as_ptr(),
                    Platform: c"".as_ptr(),
                    DeviceType: c"".as_ptr(),
                    ClientId: c"".as_ptr(),
                    ProductId: c"".as_ptr(),
                    SandboxId: c"".as_ptr(),
                    DeploymentId: c"".as_ptr(),
                };
                unsafe { call(cb, &info) };
                return;
            };
            let account_id = std::ffi::CString::new(peer.hex()).unwrap_or_default();
            let info = abi::ConnectVerifyIdTokenInfo {
                ResultCode: SUCCESS,
                ClientData: cd,
                ProductUserId: ids::puid(peer),
                bIsAccountInfoPresent: 1,
                AccountIdType: EAT_EPIC,
                AccountId: account_id.as_ptr(),
                Platform: c"WIN".as_ptr(),
                DeviceType: c"".as_ptr(),
                ClientId: c"peerparty".as_ptr(),
                ProductId: c"peerparty".as_ptr(),
                SandboxId: c"peerparty".as_ptr(),
                DeploymentId: c"peerparty".as_ptr(),
            };
            unsafe { call(cb, &info) };
        });
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn connect_query_ok(_h: usize, _o: usize, cd: usize, cb: usize) {
        complete_with_me(cd, cb, ids::puid);
    }
}

/// Completes `{ResultCode, ClientData, LocalUserId}` with our id.
fn complete_with_me(cd: usize, cb: usize, id: fn(peerparty_core::PeerId) -> usize) {
    let me = me();
    later(move || {
        let info = abi::CompletionId {
            ResultCode: if me.is_some() { SUCCESS } else { NO_CONNECTION },
            ClientData: cd,
            Id: me.map_or(0, id),
        };
        unsafe { call(cb, &info) };
    });
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn connect_count(_h: usize) -> i32 {
        STATE.connected.load(Ordering::Relaxed) as i32
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn connect_by_index(_h: usize, index: i32) -> usize {
        match (index, me(), STATE.connected.load(Ordering::Relaxed)) {
            (0, Some(me), true) => ids::puid(me),
            _ => 0,
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn connect_status(_h: usize, id: usize) -> i32 {
        let mine = me().is_some_and(|m| ids::peer_of_puid(id) == Some(m));
        if mine && STATE.connected.load(Ordering::Relaxed) {
            abi::LOGIN_STATUS_LOGGED_IN
        } else {
            0
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn connect_notify_status(_h: usize, _o: usize, cd: usize, f: usize) -> u64 {
        add_listener(Listen::ConnectLoginStatus, f, cd, None)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn connect_account_count(
        _h: usize,
        o: *const abi::ProductUserTarget,
    ) -> u32 {
        if o.is_null() {
            return 0;
        }
        ids::peer_of_puid(unsafe { (*o).TargetUserId }).is_some() as u32
    }
}

crate::sys::ffi::ffi_fn! {
    /// One "external account" per player: the LAN identity, shown by its name.
    unsafe extern "system" fn connect_copy_user_info(
        _h: usize,
        o: *const abi::ProductUserTarget,
        out: *mut usize,
    ) -> i32 {
        if out.is_null() || o.is_null() {
            return INVALID_PARAMETERS;
        }
        unsafe { *out = 0 };
        let Some(peer) = ids::peer_of_puid(unsafe { (*o).TargetUserId }) else {
            return INVALID_USER;
        };
        let mut keep = Vec::new();
        let info = abi::ExternalAccountInfo {
            ApiVersion: abi::CONNECT_EXTERNALACCOUNTINFO_API,
            ProductUserId: ids::puid(peer),
            DisplayName: owned_str(&mut keep, &name_of(peer)),
            AccountId: owned_str(&mut keep, &peer.hex()),
            // EOS_EAT_EPIC
            AccountIdType: 0,
            LastLoginTime: -1,
        };
        unsafe { *out = hand_out(info, keep) };
        SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn connect_copy_by_index(
        h: usize,
        o: *const abi::CopyByIndexOptions,
        out: *mut usize,
    ) -> i32 {
        if out.is_null() || o.is_null() {
            return INVALID_PARAMETERS;
        }
        unsafe { *out = 0 };
        if ids::peer_of_puid(unsafe { (*o).TargetUserId }).is_none() {
            return INVALID_USER;
        }
        if unsafe { (*o).ExternalAccountInfoIndex } != 0 {
            return NOT_FOUND;
        }
        unsafe { connect_copy_user_info(h, o.cast(), out) }
    }
}

/// EOS_EExternalAccountType: EPIC 0, STEAM 1, PSN 2, XBL 3.
const EAT_EPIC: i32 = 0;
const EAT_STEAM: i32 = 1;
const EAT_XBL: i32 = 3;

/// The LAN player behind an external account id: an Xbox user by XUID, an Epic one by
/// the LAN id it's shown as.
fn peer_of_external(kind: i32, id: &str) -> Option<peerparty_core::PeerId> {
    match kind {
        EAT_XBL => crate::hub::accounts::peer_of_xuid(id.trim().parse().ok()?),
        EAT_EPIC => peerparty_core::PeerId::from_hex(id.trim()),
        EAT_STEAM => crate::hub::accounts::peer_of_steam_id(id.trim().parse().ok()?),
        _ => None,
    }
}

/// The account id of the type asked for behind a ProductUserId: Epic (LAN hex),
/// Xbox Live (XUID), or Steam; other external account types are not mapped.
fn external_id(peer: peerparty_core::PeerId, kind: i32) -> Option<String> {
    match kind {
        EAT_EPIC => Some(peer.hex()),
        EAT_XBL => Some(crate::hub::accounts::xuid(peer).to_string()),
        EAT_STEAM => Some(crate::hub::accounts::steam_id(peer).to_string()),
        _ => None,
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn connect_get_puid_mapping(
        _h: usize,
        o: *const abi::GetProductUserIdMappingOptions,
        buf: *mut c_char,
        len: *mut i32,
    ) -> i32 {
        if o.is_null() || len.is_null() {
            return INVALID_PARAMETERS;
        }
        let (kind, target) = unsafe { ((*o).AccountIdType, (*o).TargetProductUserId) };
        let Some(peer) = ids::peer_of_puid(target) else {
            return NOT_FOUND;
        };
        let Some(text) = external_id(peer, kind) else {
            return NOT_FOUND;
        };
        trace("EOS_Connect_GetProductUserIdMapping", || format!("type {kind} {peer:?} -> {text}"));
        unsafe { copy_text(&text, buf, len) }
    }
}

/// Copies `text` and its terminator into an EOS caller's buffer, or says how long it
/// must be (EOS_LimitExceeded).
unsafe fn copy_text(text: &str, buf: *mut c_char, len: *mut i32) -> i32 {
    let need = text.len() as i32 + 1;
    unsafe {
        if buf.is_null() || *len < need {
            *len = need;
            return LIMIT_EXCEEDED;
        }
        std::ptr::copy_nonoverlapping(text.as_ptr(), buf as *mut u8, text.len());
        *buf.add(text.len()) = 0;
        *len = need;
    }
    SUCCESS
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn connect_get_mapping(_h: usize, o: *const abi::GetExternalAccountMappingOptions) -> usize {
        if o.is_null() {
            return 0;
        }
        let (kind, id) = unsafe { ((*o).AccountIdType, (*o).TargetExternalUserId) };
        let id = if id.is_null() { String::new() } else { crate::sys::read::cstr(id as usize).unwrap_or_default() };
        let peer = peer_of_external(kind, &id);
        trace("EOS_Connect_GetExternalAccountMapping", || format!("type {kind} {id} -> {peer:?}"));
        peer.map_or(0, ids::puid)
    }
}

crate::sys::ffi::ffi_fn! {
    /// The player's account of the type asked for: Xbox Live (their XUID) or the LAN one.
    unsafe extern "system" fn connect_copy_by_account_type(
        _h: usize,
        o: *const abi::CopyByAccountTypeOptions,
        out: *mut usize,
    ) -> i32 {
        if out.is_null() || o.is_null() {
            return INVALID_PARAMETERS;
        }
        let kind = unsafe { (*o).AccountIdType };
        if kind == EAT_EPIC {
            return unsafe { connect_copy_user_info(_h, o.cast(), out) };
        }
        unsafe { *out = 0 };
        let Some(peer) = ids::peer_of_puid(unsafe { (*o).TargetUserId }) else {
            return INVALID_USER;
        };
        // A LAN player has an Xbox Live and a Steam account as the LAN layer shows them,
        // and no other kind: a record typed EPIC would be read as the kind asked for.
        let Some(ext) = external_id(peer, kind) else {
            return NOT_FOUND;
        };
        let mut keep = Vec::new();
        let info = abi::ExternalAccountInfo {
            ApiVersion: abi::CONNECT_EXTERNALACCOUNTINFO_API,
            ProductUserId: ids::puid(peer),
            DisplayName: owned_str(&mut keep, &name_of(peer)),
            AccountId: owned_str(&mut keep, &ext),
            AccountIdType: kind,
            LastLoginTime: -1,
        };
        unsafe { *out = hand_out(info, keep) };
        SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn connect_copy_by_account_id(
        _h: usize,
        o: *const abi::CopyByAccountIdOptions,
        out: *mut usize,
    ) -> i32 {
        if out.is_null() || o.is_null() {
            return INVALID_PARAMETERS;
        }
        unsafe { *out = 0 };
        let Some(peer) = ids::peer_of_puid(unsafe { (*o).TargetUserId }) else {
            return INVALID_USER;
        };
        let account_ptr = unsafe { (*o).AccountId };
        if account_ptr.is_null() {
            return INVALID_PARAMETERS;
        }
        let wanted = crate::sys::read::cstr(account_ptr as usize).unwrap_or_default();
        let wanted = wanted.trim();
        let (kind, ext) = if wanted.eq_ignore_ascii_case(&peer.hex()) {
            (EAT_EPIC, peer.hex())
        } else if external_id(peer, EAT_XBL).as_deref() == Some(wanted) {
            (EAT_XBL, wanted.to_string())
        } else if external_id(peer, EAT_STEAM).as_deref() == Some(wanted) {
            (EAT_STEAM, wanted.to_string())
        } else {
            return NOT_FOUND;
        };
        let mut keep = Vec::new();
        let info = abi::ExternalAccountInfo {
            ApiVersion: abi::CONNECT_EXTERNALACCOUNTINFO_API,
            ProductUserId: ids::puid(peer),
            DisplayName: owned_str(&mut keep, &name_of(peer)),
            AccountId: owned_str(&mut keep, &ext),
            AccountIdType: kind,
            LastLoginTime: -1,
        };
        unsafe { *out = hand_out(info, keep) };
        SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn connect_copy_id_token(
        _h: usize,
        o: *const abi::LocalUserOptions,
        out: *mut usize,
    ) -> i32 {
        if out.is_null() || o.is_null() {
            return INVALID_PARAMETERS;
        }
        unsafe { *out = 0 };
        let Some(peer) = ids::peer_of_puid(unsafe { (*o).LocalUserId }) else {
            return INVALID_USER;
        };
        let mut keep = Vec::new();
        let token = abi::ConnectIdToken {
            ApiVersion: abi::CONNECT_IDTOKEN_API,
            ProductUserId: ids::puid(peer),
            JsonWebToken: owned_str(&mut keep, &format!("peerparty.{}", peer.hex())),
        };
        unsafe { *out = hand_out(token, keep) };
        SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn puid_to_string(id: usize, buf: *mut c_char, len: *mut i32) -> i32 {
        unsafe { ids::to_string(Kind::Product, id, buf, len) }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn puid_from_string(s: *const c_char) -> usize {
        unsafe { ids::from_string(Kind::Product, s) }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn puid_is_valid(id: usize) -> i32 {
        ids::peer_of_puid(id).is_some() as i32
    }
}

// ---- Auth ----

/// EOS_ELoginCredentialType, as the log names it.
fn credential_name(kind: i32) -> &'static str {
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
fn describe_login(o: usize) -> String {
    use crate::sys::read::readable;
    if !readable(o, size_of::<abi::AuthLoginOptions>()) {
        return "options unreadable".into();
    }
    let creds =
        unsafe { (o as *const abi::AuthLoginOptions).read_unaligned() }.Credentials as usize;
    if !readable(creds, size_of::<abi::AuthCredentials>()) {
        return "no credentials".into();
    }
    let c = unsafe { (creds as *const abi::AuthCredentials).read_unaligned() };
    let token = c.Token as usize;
    let given = readable(token, 1) && unsafe { *(token as *const u8) } != 0;
    format!(
        "credential type {} ({}), token {}",
        credential_name(c.Type),
        c.Type,
        if given { "given" } else { "none" }
    )
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn auth_login(_h: usize, o: usize, cd: usize, cb: usize) {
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
            unsafe { call(cb, &info) };
            if me.is_some() && !was {
                for_each_listener(Listen::AuthLoginStatus, None, |f, cd| {
                    let status = abi::AuthLoginStatusChangedInfo {
                        ClientData: cd,
                        LocalUserId: id,
                        PrevStatus: 0,
                        CurrentStatus: abi::LOGIN_STATUS_LOGGED_IN,
                    };
                    unsafe { call(f, &status) };
                });
            }
        });
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn auth_logout(_h: usize, _o: usize, cd: usize, cb: usize) {
        let me = me();
        let was = STATE.authed.swap(false, Ordering::Relaxed);
        later(move || {
            let id = me.map_or(0, ids::epic);
            let info = abi::CompletionId {
                ResultCode: if me.is_some() { SUCCESS } else { NO_CONNECTION },
                ClientData: cd,
                Id: id,
            };
            unsafe { call(cb, &info) };
            if me.is_some() && was {
                for_each_listener(Listen::AuthLoginStatus, None, |f, cd| {
                    let status = abi::AuthLoginStatusChangedInfo {
                        ClientData: cd,
                        LocalUserId: id,
                        PrevStatus: abi::LOGIN_STATUS_LOGGED_IN,
                        CurrentStatus: 0,
                    };
                    unsafe { call(f, &status) };
                });
            }
        });
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn auth_cancel_login(_h: usize, _o: usize, cd: usize, cb: usize) {
        later(move || {
            let info = abi::Completion {
                ResultCode: NO_CHANGE,
                ClientData: cd,
            };
            unsafe { call(cb, &info) };
        });
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn auth_complete_ok(_h: usize, _o: usize, cd: usize, cb: usize) {
        later(move || {
            let info = abi::Completion {
                ResultCode: SUCCESS,
                ClientData: cd,
            };
            unsafe { call(cb, &info) };
        });
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn auth_link_account(_h: usize, _o: usize, cd: usize, cb: usize) {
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
            unsafe { call(cb, &info) };
        });
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn auth_query_id_token(
        _h: usize,
        o: *const abi::AuthQueryIdTokenOptions,
        cd: usize,
        cb: usize,
    ) {
        let (local, target) = if o.is_null() {
            (0, 0)
        } else {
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
            unsafe { call(cb, &info) };
        });
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn auth_merged_count(_h: usize, local: usize) -> u32 {
        u32::from(ids::peer_of_epic(local).is_some())
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn auth_merged_by_index(_h: usize, local: usize, index: u32) -> usize {
        if index == 0 && ids::peer_of_epic(local).is_some() {
            local
        } else {
            0
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn auth_count(_h: usize) -> i32 {
        STATE.authed.load(Ordering::Relaxed) as i32
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn auth_by_index(_h: usize, index: i32) -> usize {
        match (index, me(), STATE.authed.load(Ordering::Relaxed)) {
            (0, Some(me), true) => ids::epic(me),
            _ => 0,
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn auth_status(_h: usize, id: usize) -> i32 {
        let mine = me().is_some_and(|m| ids::peer_of_epic(id) == Some(m));
        if mine && STATE.authed.load(Ordering::Relaxed) {
            abi::LOGIN_STATUS_LOGGED_IN
        } else {
            0
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn auth_selected(_h: usize, local: usize, out: *mut usize) -> i32 {
        if out.is_null() {
            return INVALID_PARAMETERS;
        }
        if ids::peer_of_epic(local).is_none() {
            return INVALID_USER;
        }
        unsafe { *out = local };
        SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn auth_copy_token(
        _h: usize,
        _o: usize,
        local: usize,
        out: *mut usize,
    ) -> i32 {
        if out.is_null() {
            return INVALID_PARAMETERS;
        }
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
        unsafe { *out = hand_out(token, keep) };
        SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn auth_copy_id_token(
        _h: usize,
        o: *const abi::AuthCopyIdTokenOptions,
        out: *mut usize,
    ) -> i32 {
        if out.is_null() || o.is_null() {
            return INVALID_PARAMETERS;
        }
        unsafe { *out = 0 };
        let Some(peer) = ids::peer_of_epic(unsafe { (*o).AccountId }) else {
            return INVALID_USER;
        };
        let mut keep = Vec::new();
        let token = abi::AuthIdToken {
            ApiVersion: abi::AUTH_IDTOKEN_API,
            AccountId: ids::epic(peer),
            JsonWebToken: owned_str(&mut keep, &format!("peerparty.{}", peer.hex())),
        };
        unsafe { *out = hand_out(token, keep) };
        SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn auth_notify_status(_h: usize, _o: usize, cd: usize, f: usize) -> u64 {
        add_listener(Listen::AuthLoginStatus, f, cd, None)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn epic_to_string(id: usize, buf: *mut c_char, len: *mut i32) -> i32 {
        unsafe { ids::to_string(Kind::Epic, id, buf, len) }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn epic_from_string(s: *const c_char) -> usize {
        unsafe { ids::from_string(Kind::Epic, s) }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn epic_is_valid(id: usize) -> i32 {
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
    unsafe extern "system" fn friends_query(
        _h: usize,
        o: *const abi::LocalUserOptions,
        cd: usize,
        cb: usize,
    ) {
        let local = if o.is_null() {
            0
        } else {
            unsafe { (*o).LocalUserId }
        };
        later(move || {
            let info = abi::CompletionId {
                ResultCode: SUCCESS,
                ClientData: cd,
                Id: local,
            };
            unsafe { call(cb, &info) };
        });
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn friends_count(_h: usize, _o: usize) -> i32 {
        lan_friends().len() as i32
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn friend_at_index(_h: usize, o: *const abi::IndexOptions) -> usize {
        if o.is_null() {
            return 0;
        }
        let i = unsafe { (*o).Index } as usize;
        lan_friends().get(i).map_or(0, |p| ids::epic(*p))
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn friend_status(_h: usize, o: *const abi::FriendStatusOptions) -> i32 {
        if o.is_null() {
            return 0;
        }
        let target = ids::peer_of_epic(unsafe { (*o).TargetUserId });
        if target.is_some_and(|t| lan_friends().contains(&t)) {
            abi::FRIENDS_STATUS_FRIENDS
        } else {
            0
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn friends_blocked_count(_h: usize, _o: usize) -> i32 {
        0
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn friends_blocked_at_index(_h: usize, _o: usize) -> usize {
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
    unsafe extern "system" fn userinfo_query_by_display_name(
        _h: usize,
        o: *const abi::UserInfoByDisplayNameOptions,
        cd: usize,
        cb: usize,
    ) {
        let (local, wanted) = if o.is_null() {
            (0, String::new())
        } else {
            let ptr = unsafe { (*o).DisplayName };
            let name = if ptr.is_null() {
                String::new()
            } else {
                crate::sys::read::cstr(ptr as usize).unwrap_or_default()
            };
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
            unsafe { call(cb, &info) };
        });
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn userinfo_query_by_external_account(
        _h: usize,
        o: *const abi::UserInfoByExternalAccountOptions,
        cd: usize,
        cb: usize,
    ) {
        let (local, ext_id, kind) = if o.is_null() {
            (0, String::new(), 0)
        } else {
            let ptr = unsafe { (*o).ExternalAccountId };
            let ext = if ptr.is_null() {
                String::new()
            } else {
                crate::sys::read::cstr(ptr as usize).unwrap_or_default()
            };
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
            unsafe { call(cb, &info) };
        });
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn userinfo_local_platform(_h: usize, _o: usize) -> u32 {
        PLATFORM_EPIC
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn userinfo_external_count(_h: usize, _o: usize) -> u32 {
        0
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn userinfo_copy_external_not_found(
        _h: usize,
        o: usize,
        out: *mut usize,
    ) -> i32 {
        if out.is_null() || o == 0 {
            return INVALID_PARAMETERS;
        }
        unsafe { *out = 0 };
        NOT_FOUND
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn userinfo_query(
        _h: usize,
        o: *const abi::UserInfoTargetOptions,
        cd: usize,
        cb: usize,
    ) {
        let (local, target) = if o.is_null() {
            (0, 0)
        } else {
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
            unsafe { call(cb, &info) };
        });
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn userinfo_copy(
        _h: usize,
        o: *const abi::UserInfoTargetOptions,
        out: *mut usize,
    ) -> i32 {
        if out.is_null() || o.is_null() {
            return INVALID_PARAMETERS;
        }
        unsafe { *out = 0 };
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
        unsafe { *out = hand_out(info, keep) };
        SUCCESS
    }
}

/// EOS_OPT_Epic.
const PLATFORM_EPIC: u32 = 100;

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn userinfo_best_name(
        _h: usize,
        o: *const abi::UserInfoTargetOptions,
        out: *mut usize,
    ) -> i32 {
        if out.is_null() || o.is_null() {
            return INVALID_PARAMETERS;
        }
        unsafe { *out = 0 };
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
        unsafe { *out = hand_out(info, keep) };
        SUCCESS
    }
}

#[cfg(test)]
mod tests {
    use super::{abi, describe_login};

    #[test]
    fn external_ids_copy_like_the_sdk() {
        let mut buf = [0 as std::ffi::c_char; 8];
        let mut len = 3;
        assert_eq!(
            unsafe { super::copy_text("12345", buf.as_mut_ptr(), &mut len) },
            super::LIMIT_EXCEEDED
        );
        assert_eq!(len, 6);
        assert_eq!(
            unsafe { super::copy_text("12345", buf.as_mut_ptr(), &mut len) },
            super::SUCCESS
        );
        assert_eq!(
            unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) }
                .to_str()
                .unwrap(),
            "12345"
        );
    }

    fn login(kind: i32, token: &std::ffi::CStr) -> String {
        let creds = abi::AuthCredentials {
            ApiVersion: 3,
            Id: c"".as_ptr(),
            Token: token.as_ptr(),
            Type: kind,
        };
        let opts = abi::AuthLoginOptions {
            ApiVersion: 3,
            Credentials: &creds,
        };
        describe_login(&opts as *const _ as usize)
    }

    #[test]
    fn names_the_sign_in_method_but_not_the_token() {
        let launched = login(1, c"secret-code");
        assert_eq!(launched, "credential type exchange code (1), token given");
        assert!(!launched.contains("secret"));
        assert_eq!(
            login(1, c""),
            "credential type exchange code (1), token none"
        );
        assert_eq!(
            login(2, c""),
            "credential type persistent auth (a saved login) (2), token none"
        );
        assert_eq!(describe_login(0), "options unreadable");
    }

    #[test]
    fn resolve_covers_connect_auth_friends_and_userinfo() {
        for name in [
            "EOS_Connect_Login",
            "EOS_Connect_CopyProductUserInfo",
            "EOS_Connect_GetProductUserIdMapping",
            "EOS_ProductUserId_ToString",
            "EOS_ProductUserId_FromString",
            "EOS_ProductUserId_IsValid",
            "EOS_Auth_Login",
            "EOS_Auth_CopyUserAuthToken",
            "EOS_Auth_CopyIdToken",
            "EOS_EpicAccountId_ToString",
            "EOS_EpicAccountId_FromString",
            "EOS_EpicAccountId_IsValid",
            "EOS_Friends_QueryFriends",
            "EOS_Friends_GetFriendsCount",
            "EOS_UserInfo_CopyUserInfo",
            "EOS_UserInfo_CopyBestDisplayName",
        ] {
            assert!(super::resolve(name).is_some(), "missing {name}");
        }
        assert!(super::resolve("EOS_Connect_Unknown").is_none());
    }

    #[test]
    fn puid_and_epic_ffi_wrappers_and_credential_names() {
        let p = peerparty_core::PeerId([0x71; 16]);
        let pid = super::ids::puid(p);
        let eid = super::ids::epic(p);

        assert_eq!(unsafe { super::puid_is_valid(pid) }, 1);
        assert_eq!(unsafe { super::puid_is_valid(eid) }, 0);
        assert_eq!(unsafe { super::puid_is_valid(0) }, 0);
        assert_eq!(unsafe { super::epic_is_valid(eid) }, 1);
        assert_eq!(unsafe { super::epic_is_valid(pid) }, 0);
        assert_eq!(unsafe { super::epic_is_valid(0) }, 0);

        let mut buf = [0 as std::ffi::c_char; 40];
        let mut len = 40;
        assert_eq!(
            unsafe { super::puid_to_string(pid, buf.as_mut_ptr(), &mut len) },
            super::SUCCESS
        );
        assert_eq!(unsafe { super::puid_from_string(buf.as_ptr()) }, pid);
        len = 40;
        assert_eq!(
            unsafe { super::epic_to_string(eid, buf.as_mut_ptr(), &mut len) },
            super::SUCCESS
        );
        assert_eq!(unsafe { super::epic_from_string(buf.as_ptr()) }, eid);

        for kind in 0..=7 {
            assert_ne!(super::credential_name(kind), "unknown");
        }
        assert_eq!(super::credential_name(99), "unknown");
        assert_eq!(super::credential_name(-1), "unknown");
    }

    #[test]
    fn connect_account_copy_and_puid_mapping_and_id_token() {
        let p = peerparty_core::PeerId([0x72; 16]);
        let pid = super::ids::puid(p);
        let target = abi::ProductUserTarget {
            ApiVersion: 1,
            TargetUserId: pid,
        };
        let bad_target = abi::ProductUserTarget {
            ApiVersion: 1,
            TargetUserId: 0xBAD,
        };

        assert_eq!(
            unsafe { super::connect_account_count(0, std::ptr::null()) },
            0
        );
        assert_eq!(unsafe { super::connect_account_count(0, &bad_target) }, 0);
        assert_eq!(unsafe { super::connect_account_count(0, &target) }, 1);

        let mut out = 0usize;
        assert_eq!(
            unsafe { super::connect_copy_user_info(0, std::ptr::null(), &mut out) },
            super::INVALID_PARAMETERS
        );
        assert_eq!(
            unsafe { super::connect_copy_user_info(0, &target, std::ptr::null_mut()) },
            super::INVALID_PARAMETERS
        );
        assert_eq!(
            unsafe { super::connect_copy_user_info(0, &bad_target, &mut out) },
            super::INVALID_USER
        );
        assert_eq!(
            unsafe { super::connect_copy_user_info(0, &target, &mut out) },
            super::SUCCESS
        );
        let info = unsafe { &*(out as *const abi::ExternalAccountInfo) };
        assert_eq!(info.ProductUserId, pid);
        assert_eq!(info.AccountIdType, super::EAT_EPIC);
        unsafe { super::free(out) };

        // By index: 0 succeeds, 1 is NOT_FOUND.
        let idx0 = abi::CopyByIndexOptions {
            ApiVersion: 1,
            TargetUserId: pid,
            ExternalAccountInfoIndex: 0,
        };
        let idx1 = abi::CopyByIndexOptions {
            ApiVersion: 1,
            TargetUserId: pid,
            ExternalAccountInfoIndex: 1,
        };
        assert_eq!(
            unsafe { super::connect_copy_by_index(0, &idx1, &mut out) },
            super::NOT_FOUND
        );
        assert_eq!(
            unsafe { super::connect_copy_by_index(0, &idx0, &mut out) },
            super::SUCCESS
        );
        unsafe { super::free(out) };

        // By account type: EPIC / XBL / STEAM succeed, PSN (2) returns NOT_FOUND.
        let psn = abi::CopyByAccountTypeOptions {
            ApiVersion: 1,
            TargetUserId: pid,
            AccountIdType: 2,
        };
        assert_eq!(
            unsafe { super::connect_copy_by_account_type(0, &psn, &mut out) },
            super::NOT_FOUND
        );
        for kind in [super::EAT_EPIC, super::EAT_XBL, super::EAT_STEAM] {
            let opt = abi::CopyByAccountTypeOptions {
                ApiVersion: 1,
                TargetUserId: pid,
                AccountIdType: kind,
            };
            assert_eq!(
                unsafe { super::connect_copy_by_account_type(0, &opt, &mut out) },
                super::SUCCESS
            );
            let rec = unsafe { &*(out as *const abi::ExternalAccountInfo) };
            assert_eq!(rec.AccountIdType, kind);
            unsafe { super::free(out) };
        }

        // PUID mapping buffer bounds.
        let map_opt = abi::GetProductUserIdMappingOptions {
            ApiVersion: 1,
            LocalUserId: pid,
            AccountIdType: super::EAT_EPIC,
            TargetProductUserId: pid,
        };
        let mut buf = [0 as std::ffi::c_char; 40];
        let mut len = 4;
        assert_eq!(
            unsafe {
                super::connect_get_puid_mapping(0, std::ptr::null(), buf.as_mut_ptr(), &mut len)
            },
            super::INVALID_PARAMETERS
        );
        assert_eq!(
            unsafe { super::connect_get_puid_mapping(0, &map_opt, buf.as_mut_ptr(), &mut len) },
            super::LIMIT_EXCEEDED
        );
        assert_eq!(len, 33);
        assert_eq!(
            unsafe { super::connect_get_puid_mapping(0, &map_opt, buf.as_mut_ptr(), &mut len) },
            super::SUCCESS
        );

        // PUID mapping rejects unsupported external account types (e.g. PSN = 2).
        let psn_map = abi::GetProductUserIdMappingOptions {
            ApiVersion: 1,
            LocalUserId: pid,
            AccountIdType: 2,
            TargetProductUserId: pid,
        };
        assert_eq!(
            unsafe { super::connect_get_puid_mapping(0, &psn_map, buf.as_mut_ptr(), &mut len) },
            super::NOT_FOUND
        );

        // Connect ID token.
        let local_opt = abi::LocalUserOptions {
            ApiVersion: 1,
            LocalUserId: pid,
        };
        assert_eq!(
            unsafe { super::connect_copy_id_token(0, &local_opt, &mut out) },
            super::SUCCESS
        );
        let tok = unsafe { &*(out as *const abi::ConnectIdToken) };
        assert_eq!(tok.ProductUserId, pid);
        let jwt = unsafe { std::ffi::CStr::from_ptr(tok.JsonWebToken) }
            .to_str()
            .unwrap();
        assert!(jwt.starts_with("peerparty."));
        unsafe { super::free(out) };
    }

    #[test]
    fn auth_selected_tokens_and_userinfo_copy_and_null_guards() {
        let p = peerparty_core::PeerId([0x73; 16]);
        let eid = super::ids::epic(p);
        let mut out = 0usize;

        assert_eq!(
            unsafe { super::auth_selected(0, eid, std::ptr::null_mut()) },
            super::INVALID_PARAMETERS
        );
        assert_eq!(
            unsafe { super::auth_selected(0, 0xBAD, &mut out) },
            super::INVALID_USER
        );
        assert_eq!(
            unsafe { super::auth_selected(0, eid, &mut out) },
            super::SUCCESS
        );
        assert_eq!(out, eid);

        assert_eq!(
            unsafe { super::auth_copy_token(0, 0, eid, std::ptr::null_mut()) },
            super::INVALID_PARAMETERS
        );
        assert_eq!(
            unsafe { super::auth_copy_token(0, 0, 0xBAD, &mut out) },
            super::INVALID_USER
        );
        assert_eq!(
            unsafe { super::auth_copy_token(0, 0, eid, &mut out) },
            super::SUCCESS
        );
        let atok = unsafe { &*(out as *const abi::AuthToken) };
        assert_eq!(atok.AccountId, eid);
        unsafe { super::free(out) };

        let id_opt = abi::AuthCopyIdTokenOptions {
            ApiVersion: 1,
            AccountId: eid,
        };
        assert_eq!(
            unsafe { super::auth_copy_id_token(0, &id_opt, &mut out) },
            super::SUCCESS
        );
        unsafe { super::free(out) };

        // UserInfo copy and best display name.
        let ui_opt = abi::UserInfoTargetOptions {
            ApiVersion: 1,
            LocalUserId: eid,
            TargetUserId: eid,
        };
        let bad_ui = abi::UserInfoTargetOptions {
            ApiVersion: 1,
            LocalUserId: eid,
            TargetUserId: 0xBAD,
        };
        assert_eq!(
            unsafe { super::userinfo_copy(0, std::ptr::null(), &mut out) },
            super::INVALID_PARAMETERS
        );
        assert_eq!(
            unsafe { super::userinfo_copy(0, &bad_ui, &mut out) },
            super::NOT_FOUND
        );
        assert_eq!(
            unsafe { super::userinfo_copy(0, &ui_opt, &mut out) },
            super::SUCCESS
        );
        let uinfo = unsafe { &*(out as *const abi::UserInfo) };
        assert_eq!(uinfo.UserId, eid);
        assert_eq!(
            unsafe { std::ffi::CStr::from_ptr(uinfo.PreferredLanguage) }
                .to_str()
                .unwrap(),
            "en"
        );
        unsafe { super::free(out) };

        assert_eq!(
            unsafe { super::userinfo_best_name(0, &ui_opt, &mut out) },
            super::SUCCESS
        );
        let best = unsafe { &*(out as *const abi::BestDisplayName) };
        assert_eq!(best.PlatformType, super::PLATFORM_EPIC);
        unsafe { super::free(out) };

        // Friends null option guards.
        assert_eq!(unsafe { super::friend_at_index(0, std::ptr::null()) }, 0);
        assert_eq!(unsafe { super::friend_status(0, std::ptr::null()) }, 0);
        assert_eq!(unsafe { super::friends_blocked_count(0, 0) }, 0);
        assert_eq!(unsafe { super::friends_blocked_at_index(0, 0) }, 0);
        assert_eq!(
            unsafe { super::userinfo_local_platform(0, 0) },
            super::PLATFORM_EPIC
        );
        assert_eq!(unsafe { super::userinfo_external_count(0, 0) }, 0);
    }

    #[test]
    fn eos_1_16_device_id_verify_token_cancel_login_and_merged_accounts() {
        let _guard = super::super::test_lock();
        use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};

        for name in [
            "EOS_Connect_CreateDeviceId",
            "EOS_Connect_DeleteDeviceId",
            "EOS_Connect_TransferDeviceIdAccount",
            "EOS_Connect_LinkAccount",
            "EOS_Connect_UnlinkAccount",
            "EOS_Connect_VerifyIdToken",
            "EOS_Connect_CopyProductUserExternalAccountByAccountId",
            "EOS_Auth_CancelLogin",
            "EOS_Auth_DeletePersistentAuth",
            "EOS_Auth_LinkAccount",
            "EOS_Auth_QueryIdToken",
            "EOS_Auth_VerifyUserAuth",
            "EOS_Auth_GetMergedAccountsCount",
            "EOS_Auth_GetMergedAccountByIndex",
            "EOS_Friends_GetBlockedUsersCount",
            "EOS_Friends_GetBlockedUserAtIndex",
            "EOS_Friends_AddNotifyBlockedUsersUpdate",
            "EOS_Friends_RemoveNotifyBlockedUsersUpdate",
            "EOS_UserInfo_GetLocalPlatformType",
            "EOS_UserInfo_QueryUserInfoByDisplayName",
            "EOS_UserInfo_QueryUserInfoByExternalAccount",
            "EOS_UserInfo_GetExternalUserInfoCount",
            "EOS_UserInfo_CopyExternalUserInfoByIndex",
            "EOS_UserInfo_CopyExternalUserInfoByAccountType",
            "EOS_UserInfo_CopyExternalUserInfoByAccountId",
            "EOS_UserInfo_ExternalUserInfo_Release",
        ] {
            assert!(super::resolve(name).is_some(), "missing {name}");
        }

        // Device ID create -> duplicate -> delete -> create lifecycle.
        static COMP_RES: AtomicI32 = AtomicI32::new(-1);
        static COMP_CD: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "system" fn on_comp(info: *const abi::Completion) {
            let info = unsafe { &*info };
            COMP_RES.store(info.ResultCode, Ordering::SeqCst);
            COMP_CD.store(info.ClientData, Ordering::SeqCst);
        }
        unsafe { super::connect_delete_device_id(0, 0, 1, on_comp as *const () as usize) };
        super::super::run_later();
        assert_eq!(COMP_RES.load(Ordering::SeqCst), super::SUCCESS);

        unsafe { super::connect_create_device_id(0, 0, 2, on_comp as *const () as usize) };
        super::super::run_later();
        assert_eq!(COMP_RES.load(Ordering::SeqCst), super::SUCCESS);
        assert_eq!(COMP_CD.load(Ordering::SeqCst), 2);

        unsafe { super::connect_create_device_id(0, 0, 3, on_comp as *const () as usize) };
        super::super::run_later();
        assert_eq!(
            COMP_RES.load(Ordering::SeqCst),
            super::DUPLICATE_NOT_ALLOWED
        );

        unsafe { super::connect_delete_device_id(0, 0, 4, on_comp as *const () as usize) };
        super::super::run_later();
        assert_eq!(COMP_RES.load(Ordering::SeqCst), super::SUCCESS);

        // Auth_CancelLogin completes with EOS_NoChange.
        unsafe { super::auth_cancel_login(0, 0, 5, on_comp as *const () as usize) };
        super::super::run_later();
        assert_eq!(COMP_RES.load(Ordering::SeqCst), super::NO_CHANGE);
        assert_eq!(COMP_CD.load(Ordering::SeqCst), 5);

        // Connect_VerifyIdToken validates a peer's ProductUserId token.
        let p = peerparty_core::PeerId([0x77; 16]);
        let pid = super::ids::puid(p);
        let eid = super::ids::epic(p);
        static VERIFY_RES: AtomicI32 = AtomicI32::new(-1);
        static VERIFY_PUID: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "system" fn on_verify(info: *const abi::ConnectVerifyIdTokenInfo) {
            let info = unsafe { &*info };
            VERIFY_RES.store(info.ResultCode, Ordering::SeqCst);
            VERIFY_PUID.store(info.ProductUserId, Ordering::SeqCst);
        }
        let tok = abi::ConnectIdToken {
            ApiVersion: abi::CONNECT_IDTOKEN_API,
            ProductUserId: pid,
            JsonWebToken: c"peerparty.test".as_ptr(),
        };
        let vopts = abi::ConnectVerifyIdTokenOptions {
            ApiVersion: 1,
            IdToken: &tok,
        };
        unsafe { super::connect_verify_id_token(0, &vopts, 9, on_verify as *const () as usize) };
        super::super::run_later();
        assert_eq!(VERIFY_RES.load(Ordering::SeqCst), super::SUCCESS);
        assert_eq!(VERIFY_PUID.load(Ordering::SeqCst), pid);

        // Invalid ProductUserId in token must fail with INVALID_USER, never falling back to me().
        let bad_tok = abi::ConnectIdToken {
            ApiVersion: abi::CONNECT_IDTOKEN_API,
            ProductUserId: 0xBAD,
            JsonWebToken: c"peerparty.forged".as_ptr(),
        };
        let bad_vopts = abi::ConnectVerifyIdTokenOptions {
            ApiVersion: 1,
            IdToken: &bad_tok,
        };
        unsafe {
            super::connect_verify_id_token(0, &bad_vopts, 10, on_verify as *const () as usize)
        };
        super::super::run_later();
        assert_eq!(VERIFY_RES.load(Ordering::SeqCst), super::INVALID_USER);
        assert_eq!(VERIFY_PUID.load(Ordering::SeqCst), 0);

        // Null IdToken fails with INVALID_PARAMETERS.
        let null_vopts = abi::ConnectVerifyIdTokenOptions {
            ApiVersion: 1,
            IdToken: std::ptr::null(),
        };
        unsafe {
            super::connect_verify_id_token(0, &null_vopts, 11, on_verify as *const () as usize)
        };
        super::super::run_later();
        assert_eq!(VERIFY_RES.load(Ordering::SeqCst), super::INVALID_PARAMETERS);

        // CopyProductUserExternalAccountByAccountId matches peer hex.
        let hex_c = std::ffi::CString::new(p.hex()).unwrap();
        let copy_id_opts = abi::CopyByAccountIdOptions {
            ApiVersion: 1,
            TargetUserId: pid,
            AccountId: hex_c.as_ptr(),
        };
        let mut out = 0usize;
        assert_eq!(
            unsafe { super::connect_copy_by_account_id(0, &copy_id_opts, &mut out) },
            super::SUCCESS
        );
        assert_ne!(out, 0);
        unsafe { super::free(out) };

        // Merged accounts return the EpicAccountId at index 0.
        assert_eq!(unsafe { super::auth_merged_count(0, eid) }, 1);
        assert_eq!(unsafe { super::auth_merged_by_index(0, eid, 0) }, eid);
        assert_eq!(unsafe { super::auth_merged_by_index(0, eid, 1) }, 0);
        assert_eq!(unsafe { super::auth_merged_count(0, 0xBAD) }, 0);
    }
}
