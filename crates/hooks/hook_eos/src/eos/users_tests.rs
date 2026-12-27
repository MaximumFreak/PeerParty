use super::{abi, describe_login};

#[test]
fn external_ids_copy_like_the_sdk() {
    let mut buf = [0 as std::ffi::c_char; 8];
    let mut len = 3;
    assert_eq!(
        // SAFETY: `buf` and `len` are valid stack locals.
        unsafe { super::ids::copy_cstr_i32("12345", buf.as_mut_ptr(), &mut len) },
        super::LIMIT_EXCEEDED
    );
    assert_eq!(len, 6);
    assert_eq!(
        // SAFETY: `buf` has space for 8 bytes and `len` is valid.
        unsafe { super::ids::copy_cstr_i32("12345", buf.as_mut_ptr(), &mut len) },
        super::SUCCESS
    );
    assert_eq!(
        // SAFETY: `copy_cstr_i32` wrote a NUL-terminated string into `buf`.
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

    // SAFETY: `puid_is_valid` and `epic_is_valid` take integer handles only.
    assert_eq!(unsafe { super::puid_is_valid(pid) }, 1);
    // SAFETY: Integer handle only.
    assert_eq!(unsafe { super::puid_is_valid(eid) }, 0);
    // SAFETY: Integer handle only.
    assert_eq!(unsafe { super::puid_is_valid(0) }, 0);
    // SAFETY: Integer handle only.
    assert_eq!(unsafe { super::epic_is_valid(eid) }, 1);
    // SAFETY: Integer handle only.
    assert_eq!(unsafe { super::epic_is_valid(pid) }, 0);
    // SAFETY: Integer handle only.
    assert_eq!(unsafe { super::epic_is_valid(0) }, 0);

    let mut buf = [0 as std::ffi::c_char; 40];
    let mut len = 40;
    assert_eq!(
        // SAFETY: `buf` and `len` are valid stack locals.
        unsafe { super::puid_to_string(pid, buf.as_mut_ptr(), &mut len) },
        super::SUCCESS
    );
    // SAFETY: `buf` contains a NUL-terminated string written by `puid_to_string`.
    assert_eq!(unsafe { super::puid_from_string(buf.as_ptr()) }, pid);
    len = 40;
    assert_eq!(
        // SAFETY: `buf` and `len` are valid stack locals.
        unsafe { super::epic_to_string(eid, buf.as_mut_ptr(), &mut len) },
        super::SUCCESS
    );
    // SAFETY: `buf` contains a NUL-terminated string written by `epic_to_string`.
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
        // SAFETY: Null option pointer is guarded.
        unsafe { super::connect_account_count(0, std::ptr::null()) },
        0
    );
    // SAFETY: `bad_target` is a valid stack local.
    assert_eq!(unsafe { super::connect_account_count(0, &bad_target) }, 0);
    // SAFETY: `target` is a valid stack local.
    assert_eq!(unsafe { super::connect_account_count(0, &target) }, 1);

    let mut out = 0usize;
    assert_eq!(
        // SAFETY: Null option pointer is guarded.
        unsafe { super::connect_copy_user_info(0, std::ptr::null(), &mut out) },
        super::INVALID_PARAMETERS
    );
    assert_eq!(
        // SAFETY: Null output pointer is guarded.
        unsafe { super::connect_copy_user_info(0, &target, std::ptr::null_mut()) },
        super::INVALID_PARAMETERS
    );
    assert_eq!(
        // SAFETY: `bad_target` and `out` are valid stack locals.
        unsafe { super::connect_copy_user_info(0, &bad_target, &mut out) },
        super::INVALID_USER
    );
    assert_eq!(
        // SAFETY: `target` and `out` are valid stack locals.
        unsafe { super::connect_copy_user_info(0, &target, &mut out) },
        super::SUCCESS
    );
    // SAFETY: `connect_copy_user_info` succeeded and wrote a valid `ExternalAccountInfo` handle to `out`.
    let info = unsafe { &*(out as *const abi::ExternalAccountInfo) };
    assert_eq!(info.ProductUserId, pid);
    assert_eq!(info.AccountIdType, super::EAT_EPIC);
    // SAFETY: `out` was handed out by `connect_copy_user_info` and is released once.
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
        // SAFETY: `idx1` and `out` are valid stack locals.
        unsafe { super::connect_copy_by_index(0, &idx1, &mut out) },
        super::NOT_FOUND
    );
    assert_eq!(
        // SAFETY: `idx0` and `out` are valid stack locals.
        unsafe { super::connect_copy_by_index(0, &idx0, &mut out) },
        super::SUCCESS
    );
    // SAFETY: `out` was handed out by `connect_copy_by_index`.
    unsafe { super::free(out) };

    // By account type: EPIC / XBL / STEAM succeed, PSN (2) returns NOT_FOUND.
    let psn = abi::CopyByAccountTypeOptions {
        ApiVersion: 1,
        TargetUserId: pid,
        AccountIdType: 2,
    };
    assert_eq!(
        // SAFETY: `psn` and `out` are valid stack locals.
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
            // SAFETY: `opt` and `out` are valid stack locals.
            unsafe { super::connect_copy_by_account_type(0, &opt, &mut out) },
            super::SUCCESS
        );
        // SAFETY: `connect_copy_by_account_type` succeeded and wrote a valid `ExternalAccountInfo`.
        let rec = unsafe { &*(out as *const abi::ExternalAccountInfo) };
        assert_eq!(rec.AccountIdType, kind);
        // SAFETY: `out` was handed out by `connect_copy_by_account_type`.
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
        // SAFETY: Null option pointer is guarded.
        unsafe { super::connect_get_puid_mapping(0, std::ptr::null(), buf.as_mut_ptr(), &mut len) },
        super::INVALID_PARAMETERS
    );
    assert_eq!(
        // SAFETY: `map_opt`, `buf`, and `len` are valid stack locals.
        unsafe { super::connect_get_puid_mapping(0, &map_opt, buf.as_mut_ptr(), &mut len) },
        super::LIMIT_EXCEEDED
    );
    assert_eq!(len, 33);
    assert_eq!(
        // SAFETY: `map_opt`, `buf`, and `len` are valid stack locals.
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
        // SAFETY: `psn_map`, `buf`, and `len` are valid stack locals.
        unsafe { super::connect_get_puid_mapping(0, &psn_map, buf.as_mut_ptr(), &mut len) },
        super::NOT_FOUND
    );

    // Connect ID token.
    let local_opt = abi::LocalUserOptions {
        ApiVersion: 1,
        LocalUserId: pid,
    };
    assert_eq!(
        // SAFETY: `local_opt` and `out` are valid stack locals.
        unsafe { super::connect_copy_id_token(0, &local_opt, &mut out) },
        super::SUCCESS
    );
    // SAFETY: `connect_copy_id_token` succeeded and wrote a valid `ConnectIdToken`.
    let tok = unsafe { &*(out as *const abi::ConnectIdToken) };
    assert_eq!(tok.ProductUserId, pid);
    // SAFETY: `tok.JsonWebToken` is a live NUL-terminated string owned by `out`.
    let jwt = unsafe { std::ffi::CStr::from_ptr(tok.JsonWebToken) }
        .to_str()
        .unwrap();
    assert!(jwt.starts_with("peerparty."));
    // SAFETY: `out` was handed out by `connect_copy_id_token`.
    unsafe { super::free(out) };
}

#[test]
fn auth_selected_tokens_and_userinfo_copy_and_null_guards() {
    let p = peerparty_core::PeerId([0x73; 16]);
    let eid = super::ids::epic(p);
    let mut out = 0usize;

    assert_eq!(
        // SAFETY: Null output pointer is guarded.
        unsafe { super::auth_selected(0, eid, std::ptr::null_mut()) },
        super::INVALID_PARAMETERS
    );
    assert_eq!(
        // SAFETY: `out` is a valid stack local.
        unsafe { super::auth_selected(0, 0xBAD, &mut out) },
        super::INVALID_USER
    );
    assert_eq!(
        // SAFETY: `out` is a valid stack local.
        unsafe { super::auth_selected(0, eid, &mut out) },
        super::SUCCESS
    );
    assert_eq!(out, eid);

    assert_eq!(
        // SAFETY: Null output pointer is guarded.
        unsafe { super::auth_copy_token(0, 0, eid, std::ptr::null_mut()) },
        super::INVALID_PARAMETERS
    );
    assert_eq!(
        // SAFETY: `out` is a valid stack local.
        unsafe { super::auth_copy_token(0, 0, 0xBAD, &mut out) },
        super::INVALID_USER
    );
    assert_eq!(
        // SAFETY: `out` is a valid stack local.
        unsafe { super::auth_copy_token(0, 0, eid, &mut out) },
        super::SUCCESS
    );
    // SAFETY: `auth_copy_token` succeeded and wrote a valid `AuthToken`.
    let atok = unsafe { &*(out as *const abi::AuthToken) };
    assert_eq!(atok.AccountId, eid);
    // SAFETY: `out` was handed out by `auth_copy_token`.
    unsafe { super::free(out) };

    let id_opt = abi::AuthCopyIdTokenOptions {
        ApiVersion: 1,
        AccountId: eid,
    };
    assert_eq!(
        // SAFETY: `id_opt` and `out` are valid stack locals.
        unsafe { super::auth_copy_id_token(0, &id_opt, &mut out) },
        super::SUCCESS
    );
    // SAFETY: `out` was handed out by `auth_copy_id_token`.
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
        // SAFETY: Null option pointer is guarded.
        unsafe { super::userinfo_copy(0, std::ptr::null(), &mut out) },
        super::INVALID_PARAMETERS
    );
    assert_eq!(
        // SAFETY: `bad_ui` and `out` are valid stack locals.
        unsafe { super::userinfo_copy(0, &bad_ui, &mut out) },
        super::NOT_FOUND
    );
    assert_eq!(
        // SAFETY: `ui_opt` and `out` are valid stack locals.
        unsafe { super::userinfo_copy(0, &ui_opt, &mut out) },
        super::SUCCESS
    );
    // SAFETY: `userinfo_copy` succeeded and wrote a valid `UserInfo`.
    let uinfo = unsafe { &*(out as *const abi::UserInfo) };
    assert_eq!(uinfo.UserId, eid);
    assert_eq!(
        // SAFETY: `uinfo.PreferredLanguage` is a live NUL-terminated string owned by `out`.
        unsafe { std::ffi::CStr::from_ptr(uinfo.PreferredLanguage) }
            .to_str()
            .unwrap(),
        "en"
    );
    // SAFETY: `out` was handed out by `userinfo_copy`.
    unsafe { super::free(out) };

    assert_eq!(
        // SAFETY: `ui_opt` and `out` are valid stack locals.
        unsafe { super::userinfo_best_name(0, &ui_opt, &mut out) },
        super::SUCCESS
    );
    // SAFETY: `userinfo_best_name` succeeded and wrote a valid `BestDisplayName`.
    let best = unsafe { &*(out as *const abi::BestDisplayName) };
    assert_eq!(best.PlatformType, super::PLATFORM_EPIC);
    // SAFETY: `out` was handed out by `userinfo_best_name`.
    unsafe { super::free(out) };

    // Friends null option guards.
    // SAFETY: Null option pointer is guarded.
    assert_eq!(unsafe { super::friend_at_index(0, std::ptr::null()) }, 0);
    // SAFETY: Null option pointer is guarded.
    assert_eq!(unsafe { super::friend_status(0, std::ptr::null()) }, 0);
    // SAFETY: Arguments are ignored.
    assert_eq!(unsafe { super::friends_blocked_count(0, 0) }, 0);
    // SAFETY: Arguments are ignored.
    assert_eq!(unsafe { super::friends_blocked_at_index(0, 0) }, 0);
    assert_eq!(
        // SAFETY: Arguments are ignored.
        unsafe { super::userinfo_local_platform(0, 0) },
        super::PLATFORM_EPIC
    );
    // SAFETY: Arguments are ignored.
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
        // SAFETY: Callback is invoked with a valid stack `Completion` pointer.
        let info = unsafe { &*info };
        COMP_RES.store(info.ResultCode, Ordering::SeqCst);
        COMP_CD.store(info.ClientData, Ordering::SeqCst);
    }
    // SAFETY: `on_comp` matches the expected callback signature.
    unsafe { super::connect_delete_device_id(0, 0, 1, on_comp as *const () as usize) };
    super::super::run_later();
    assert_eq!(COMP_RES.load(Ordering::SeqCst), super::SUCCESS);

    // SAFETY: `on_comp` matches the expected callback signature.
    unsafe { super::connect_create_device_id(0, 0, 2, on_comp as *const () as usize) };
    super::super::run_later();
    assert_eq!(COMP_RES.load(Ordering::SeqCst), super::SUCCESS);
    assert_eq!(COMP_CD.load(Ordering::SeqCst), 2);

    // SAFETY: `on_comp` matches the expected callback signature.
    unsafe { super::connect_create_device_id(0, 0, 3, on_comp as *const () as usize) };
    super::super::run_later();
    assert_eq!(
        COMP_RES.load(Ordering::SeqCst),
        super::DUPLICATE_NOT_ALLOWED
    );

    // SAFETY: `on_comp` matches the expected callback signature.
    unsafe { super::connect_delete_device_id(0, 0, 4, on_comp as *const () as usize) };
    super::super::run_later();
    assert_eq!(COMP_RES.load(Ordering::SeqCst), super::SUCCESS);

    // Auth_CancelLogin completes with EOS_NoChange.
    // SAFETY: `on_comp` matches the expected callback signature.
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
        // SAFETY: `connect_verify_id_token` invokes `on_verify` with a valid stack pointer.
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
    // SAFETY: `vopts` points to valid stack locals and `on_verify` matches the expected signature.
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
    // SAFETY: `bad_vopts` points to valid stack locals and `on_verify` matches the expected signature.
    unsafe { super::connect_verify_id_token(0, &bad_vopts, 10, on_verify as *const () as usize) };
    super::super::run_later();
    assert_eq!(VERIFY_RES.load(Ordering::SeqCst), super::INVALID_USER);
    assert_eq!(VERIFY_PUID.load(Ordering::SeqCst), 0);

    // Null IdToken fails with INVALID_PARAMETERS.
    let null_vopts = abi::ConnectVerifyIdTokenOptions {
        ApiVersion: 1,
        IdToken: std::ptr::null(),
    };
    // SAFETY: `null_vopts` is a valid stack local and `on_verify` matches the expected signature.
    unsafe { super::connect_verify_id_token(0, &null_vopts, 11, on_verify as *const () as usize) };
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
        // SAFETY: `copy_id_opts` and `out` are valid stack locals.
        unsafe { super::connect_copy_by_account_id(0, &copy_id_opts, &mut out) },
        super::SUCCESS
    );
    assert_ne!(out, 0);
    // SAFETY: `out` was handed out by `connect_copy_by_account_id`.
    unsafe { super::free(out) };

    // Merged accounts return the EpicAccountId at index 0.
    // SAFETY: Integer handles only.
    assert_eq!(unsafe { super::auth_merged_count(0, eid) }, 1);
    // SAFETY: Integer handles only.
    assert_eq!(unsafe { super::auth_merged_by_index(0, eid, 0) }, eid);
    // SAFETY: Integer handles only.
    assert_eq!(unsafe { super::auth_merged_by_index(0, eid, 1) }, 0);
    // SAFETY: Integer handles only.
    assert_eq!(unsafe { super::auth_merged_count(0, 0xBAD) }, 0);
}
