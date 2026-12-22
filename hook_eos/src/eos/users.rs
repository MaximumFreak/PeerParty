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

#[path = "users_auth_info.rs"]
mod auth_info;
use auth_info::*;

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
            // SAFETY: Caller supplied completion callback `cb` and `info` lives for the call.
            unsafe { call(cb, &info) };
            if let (Some(me), false) = (me, was) {
                for_each_listener(Listen::ConnectLoginStatus, None, |f, cd| {
                    let status = abi::ConnectLoginStatusChangedInfo {
                        ClientData: cd,
                        LocalUserId: ids::puid(me),
                        PreviousStatus: 0,
                        CurrentStatus: abi::LOGIN_STATUS_LOGGED_IN,
                    };
                    // SAFETY: `f` is a registered `ConnectLoginStatus` callback and `status` lives for the call.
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
            // SAFETY: Caller supplied completion callback `cb` and `info` lives for the call.
            unsafe { call(cb, &info) };
            if let (Some(me), true) = (me, was) {
                for_each_listener(Listen::ConnectLoginStatus, None, |f, cd| {
                    let status = abi::ConnectLoginStatusChangedInfo {
                        ClientData: cd,
                        LocalUserId: ids::puid(me),
                        PreviousStatus: abi::LOGIN_STATUS_LOGGED_IN,
                        CurrentStatus: 0,
                    };
                    // SAFETY: `f` is a registered `ConnectLoginStatus` callback and `status` lives for the call.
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
            // SAFETY: Caller supplied completion callback `cb` and `info` lives for the call.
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
            // SAFETY: Caller supplied completion callback `cb` and `info` lives for the call.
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
            // SAFETY: `o` was checked non-null above.
            unsafe { (*o).IdToken }
        };
        let missing_token = token_ptr.is_null();
        let peer = if missing_token {
            None
        } else {
            // SAFETY: `token_ptr` was checked non-null above.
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
                // SAFETY: Caller supplied completion callback `cb` and `info` lives for the call.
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
            // SAFETY: Caller supplied completion callback `cb` and `info`/`account_id` live for the call.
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
        // SAFETY: Caller supplied completion callback `cb` and `info` lives for the call.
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
        // SAFETY: `o` was checked non-null above.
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
        // SAFETY: `out` was checked non-null above.
        unsafe { *out = 0 };
        // SAFETY: `o` was checked non-null above.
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
        // SAFETY: `out` was checked non-null above.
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
        // SAFETY: `out` was checked non-null above.
        unsafe { *out = 0 };
        // SAFETY: `o` was checked non-null above.
        if ids::peer_of_puid(unsafe { (*o).TargetUserId }).is_none() {
            return INVALID_USER;
        }
        // SAFETY: `o` was checked non-null above.
        if unsafe { (*o).ExternalAccountInfoIndex } != 0 {
            return NOT_FOUND;
        }
        // SAFETY: `CopyByIndexOptions` starts with the same layout as `ProductUserTarget`.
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
        // SAFETY: `o` was checked non-null above.
        let (kind, target) = unsafe { ((*o).AccountIdType, (*o).TargetProductUserId) };
        let Some(peer) = ids::peer_of_puid(target) else {
            return NOT_FOUND;
        };
        let Some(text) = external_id(peer, kind) else {
            return NOT_FOUND;
        };
        trace("EOS_Connect_GetProductUserIdMapping", || format!("type {kind} {peer:?} -> {text}"));
        // SAFETY: `len` was checked non-null above and `buf` is the caller's output buffer.
        unsafe { copy_text(&text, buf, len) }
    }
}

/// Copies `text` and its terminator into an EOS caller's buffer, or says how long it
/// must be (EOS_LimitExceeded).
///
/// # Safety
/// `len` must be valid to read and write an `i32`. If `buf` is non-null and `*len >= text.len() + 1`,
/// `buf` must be writable for `text.len() + 1` bytes.
unsafe fn copy_text(text: &str, buf: *mut c_char, len: *mut i32) -> i32 {
    let need = text.len() as i32 + 1;
    // SAFETY: Caller guarantees `len` is valid and `buf` has at least `*len` writable bytes when non-null.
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
        // SAFETY: `o` was checked non-null above.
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
        // SAFETY: `o` was checked non-null above.
        let kind = unsafe { (*o).AccountIdType };
        if kind == EAT_EPIC {
            // SAFETY: `CopyByAccountTypeOptions` starts with the same layout as `ProductUserTarget`.
            return unsafe { connect_copy_user_info(_h, o.cast(), out) };
        }
        // SAFETY: `out` was checked non-null above.
        unsafe { *out = 0 };
        // SAFETY: `o` was checked non-null above.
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
        // SAFETY: `out` was checked non-null above.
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
        // SAFETY: `out` was checked non-null above.
        unsafe { *out = 0 };
        // SAFETY: `o` was checked non-null above.
        let Some(peer) = ids::peer_of_puid(unsafe { (*o).TargetUserId }) else {
            return INVALID_USER;
        };
        // SAFETY: `o` was checked non-null above.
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
        // SAFETY: `out` was checked non-null above.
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
        // SAFETY: `out` was checked non-null above.
        unsafe { *out = 0 };
        // SAFETY: `o` was checked non-null above.
        let Some(peer) = ids::peer_of_puid(unsafe { (*o).LocalUserId }) else {
            return INVALID_USER;
        };
        let mut keep = Vec::new();
        let token = abi::ConnectIdToken {
            ApiVersion: abi::CONNECT_IDTOKEN_API,
            ProductUserId: ids::puid(peer),
            JsonWebToken: owned_str(&mut keep, &format!("peerparty.{}", peer.hex())),
        };
        // SAFETY: `out` was checked non-null above.
        unsafe { *out = hand_out(token, keep) };
        SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn puid_to_string(id: usize, buf: *mut c_char, len: *mut i32) -> i32 {
        // SAFETY: `buf` and `len` are forwarded from the EOS caller to `ids::to_string`.
        unsafe { ids::to_string(Kind::Product, id, buf, len) }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn puid_from_string(s: *const c_char) -> usize {
        // SAFETY: `s` is forwarded from the EOS caller to `ids::from_string`.
        unsafe { ids::from_string(Kind::Product, s) }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn puid_is_valid(id: usize) -> i32 {
        ids::peer_of_puid(id).is_some() as i32
    }
}

#[cfg(test)]
#[path = "users_tests.rs"]
mod tests;
