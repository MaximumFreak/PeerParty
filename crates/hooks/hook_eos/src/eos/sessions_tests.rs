//! Tests for EOS Sessions structs, modification handles, search, details, and players bounds.

use super::super::shared_handles::{MAX_INVITES, SearchEntry};
use super::query_events::{hand_out_details, visible};
use super::*;
use peerparty_core::Query;

#[test]
fn structs_match_the_sdk() {
    let p = size_of::<usize>();
    // ApiVersion, then pointer-sized fields.
    assert_eq!(std::mem::offset_of!(DetailsInfo, SessionId), p);
    assert_eq!(std::mem::offset_of!(ActiveInfo, SessionDetails), 4 * p);
    assert_eq!(
        std::mem::offset_of!(JoinAcceptedInfo, UiEventId),
        (2 * p).max(8)
    );
    assert_eq!(std::mem::offset_of!(UpdateInfo, SessionId), 3 * p);
}

#[test]
fn registered_players_round_trip() {
    let mut l = Lobby::new(NS);
    let a = peerparty_core::PeerId::random();
    let b = peerparty_core::PeerId::random();
    set_registered(&mut l, &[a, b]);
    assert_eq!(registered(&l), vec![a, b]);
    assert!(visible(&l).is_empty(), "hidden from the game");
    assert_eq!(state(&l), STATE_PENDING);
}

#[test]
fn hidden_attributes_cannot_be_removed_and_search_release_cancels_pending_finds() {
    let mut l = Lobby::new(NS);
    set_hidden(&mut l, KEY_STATE, STATE_IN_PROGRESS.to_string());
    let m = Box::new(ModObj {
        name: "test-session".into(),
        creating: false,
        edited: l,
        presence: false,
    });
    let mh = handle_key(&*m);
    crate::eos::lock_sdk(&H, "eos.sessions.h")
        .mods
        .insert(mh, m);
    let opts = abi::KeyOptions {
        ApiVersion: 1,
        Key: c"PEERPARTY:state".as_ptr(),
    };
    assert_eq!(
        // SAFETY: `mh` is valid and `opts` lives for the call.
        unsafe { mod_remove_attribute(mh, &opts) },
        INVALID_PARAMETERS
    );
    assert_eq!(
        hidden(
            &crate::eos::lock_sdk(&H, "eos.sessions.h").mods[&mh].edited,
            KEY_STATE
        )
        .as_deref(),
        Some("4")
    );
    // SAFETY: Releases the modification handle created above.
    unsafe { mod_release(mh) };

    let s = Box::new(SearchEntry {
        query: Query::new(NS),
        results: Vec::new(),
        searching: false,
    });
    let sh = handle_key(&*s);
    {
        let mut h = crate::eos::lock_sdk(&H, "eos.sessions.h");
        h.search.searches.insert(sh, s);
        h.search.finds.insert(99_999, (sh, 1, 2, false));
    }
    // SAFETY: Releases the search handle created above.
    unsafe { search_release(sh) };
    assert!(
        !crate::eos::lock_sdk(&H, "eos.sessions.h")
            .search
            .finds
            .contains_key(&99_999)
    );
}

#[test]
fn invites_and_ui_events_are_bounded() {
    let mut h = Handles::default();
    let from = peerparty_core::PeerId([6; 16]);
    let mut last = (String::new(), 0);
    for _ in 0..100 {
        last = h.record_invite(Lobby::new(NS), from);
    }
    assert_eq!(h.invites.invites.len(), MAX_INVITES);
    assert_eq!(h.invites.ui_events.len(), MAX_INVITES);
    assert!(h.invites.ui_events.contains_key(&last.1));
    assert!(!h.invites.ui_events.contains_key(&1));
}

#[test]
fn is_hidden_and_state_and_error_helpers() {
    assert!(is_hidden("peerparty:host"));
    assert!(is_hidden("PEERPARTY:STATE"));
    assert!(is_hidden("PeerParty:custom"));
    assert!(!is_hidden("peerparty"));
    assert!(!is_hidden("map"));

    let mut l = Lobby::new(NS);
    assert_eq!(state(&l), STATE_PENDING);
    set_hidden(&mut l, KEY_STATE, STATE_IN_PROGRESS.to_string());
    assert_eq!(state(&l), STATE_IN_PROGRESS);
    set_hidden(&mut l, KEY_STATE, STATE_ENDED.to_string());
    assert_eq!(state(&l), STATE_ENDED);
    set_hidden(&mut l, KEY_STATE, "corrupt".into());
    assert_eq!(state(&l), STATE_PENDING);

    assert_eq!(lobby_error(LobbyError::NotFound), NOT_FOUND);
    assert_eq!(lobby_error(LobbyError::NotMember), NOT_FOUND);
    assert_eq!(lobby_error(LobbyError::AlreadyIn), SESSION_ALREADY_EXISTS);
    assert_eq!(lobby_error(LobbyError::NotOwner), SESSION_NOT_ALLOWED);
}

#[test]
fn create_modification_respects_api_versions_and_clamps_max_players() {
    // Null guards and empty session name.
    let mut mh = 0usize;
    assert_eq!(
        // SAFETY: Null options pointer is rejected cleanly.
        unsafe { create_modification(0, std::ptr::null(), &mut mh) },
        INVALID_PARAMETERS
    );
    assert_eq!(
        // SAFETY: Null options and out pointers are rejected cleanly.
        unsafe { create_modification(0, std::ptr::null(), std::ptr::null_mut()) },
        INVALID_PARAMETERS
    );

    // Version 1 struct: smaller layout without bPresenceEnabled or SessionId.
    #[repr(C)]
    #[expect(non_snake_case, reason = "EOS C ABI struct field names")]
    struct CreateOptionsV1 {
        ApiVersion: i32,
        SessionName: *const c_char,
        BucketId: *const c_char,
        MaxPlayers: u32,
        LocalUserId: usize,
    }
    let v1 = CreateOptionsV1 {
        ApiVersion: 1,
        SessionName: c"SessV1".as_ptr(),
        BucketId: c"bkt".as_ptr(),
        MaxPlayers: 0,
        LocalUserId: 0,
    };
    assert_eq!(
        // SAFETY: `ApiVersion == 1` ensures only `CreateOptionsV1` fields are read.
        unsafe { create_modification(0, (&v1 as *const CreateOptionsV1).cast(), &mut mh) },
        SUCCESS
    );
    {
        let h = crate::eos::lock_sdk(&H, "eos.sessions.h");
        let m = &h.mods[&mh];
        assert_eq!(m.name, "SessV1");
        assert_eq!(m.edited.bucket, "bkt");
        assert_eq!(m.edited.max_members, 1);
        assert!(!m.presence);
        assert!(m.edited.id.is_empty());
    }
    // SAFETY: Releases the modification handle created above.
    unsafe { mod_release(mh) };

    // Version 3 struct sets presence and custom SessionId.
    let v3 = CreateOptions {
        ApiVersion: 3,
        SessionName: c"SessV3".as_ptr(),
        BucketId: c"bkt3".as_ptr(),
        MaxPlayers: 6,
        LocalUserId: 0,
        bPresenceEnabled: 1,
        SessionId: c"custom-sid".as_ptr(),
    };
    // SAFETY: Stack-allocated `v3` and `&mut mh` live for the call.
    assert_eq!(unsafe { create_modification(0, &v3, &mut mh) }, SUCCESS);
    {
        let h = crate::eos::lock_sdk(&H, "eos.sessions.h");
        let m = &h.mods[&mh];
        assert!(m.presence);
        assert_eq!(m.edited.id, "custom-sid");
        assert_eq!(m.edited.max_members, 6);
    }
    // SAFETY: Releases the modification handle created above.
    unsafe { mod_release(mh) };
}

#[test]
fn session_modification_setters_and_visibility_mapping() {
    let v1 = CreateOptions {
        ApiVersion: 1,
        SessionName: c"ModSess".as_ptr(),
        BucketId: c"init".as_ptr(),
        MaxPlayers: 4,
        LocalUserId: 0,
        bPresenceEnabled: 0,
        SessionId: std::ptr::null(),
    };
    let mut mh = 0usize;
    // SAFETY: Stack-allocated `v1` and `&mut mh` live for the call.
    assert_eq!(unsafe { create_modification(0, &v1, &mut mh) }, SUCCESS);

    assert_eq!(
        // SAFETY: Stack-allocated `PtrOptions` lives for the call.
        unsafe {
            mod_set_bucket(
                mh,
                &abi::PtrOptions {
                    ApiVersion: 1,
                    Value: c"new-bkt".as_ptr() as usize,
                },
            )
        },
        SUCCESS
    );
    assert_eq!(
        // SAFETY: Stack-allocated `PtrOptions` lives for the call.
        unsafe {
            mod_set_host(
                mh,
                &abi::PtrOptions {
                    ApiVersion: 1,
                    Value: c"10.0.0.5:7777".as_ptr() as usize,
                },
            )
        },
        SUCCESS
    );
    assert_eq!(
        // SAFETY: Stack-allocated `I32Options` lives for the call.
        unsafe {
            mod_set_permission(
                mh,
                &abi::I32Options {
                    ApiVersion: 1,
                    Value: 99,
                },
            )
        },
        INVALID_PARAMETERS
    );
    assert_eq!(
        // SAFETY: Stack-allocated `I32Options` lives for the call.
        unsafe {
            mod_set_permission(
                mh,
                &abi::I32Options {
                    ApiVersion: 1,
                    Value: 2,
                },
            )
        },
        SUCCESS
    );
    assert_eq!(
        // SAFETY: Stack-allocated `I32Options` lives for the call.
        unsafe {
            mod_set_jip(
                mh,
                &abi::I32Options {
                    ApiVersion: 1,
                    Value: 0,
                },
            )
        },
        SUCCESS
    );
    assert_eq!(
        // SAFETY: Stack-allocated `U32Options` lives for the call.
        unsafe {
            mod_set_max(
                mh,
                &abi::U32Options {
                    ApiVersion: 1,
                    Value: 0,
                },
            )
        },
        SUCCESS
    );
    assert_eq!(
        // SAFETY: Stack-allocated `I32Options` lives for the call.
        unsafe {
            mod_set_invites(
                mh,
                &abi::I32Options {
                    ApiVersion: 1,
                    Value: 0,
                },
            )
        },
        SUCCESS
    );

    // Sessions visibility: 1 = advertise (public), 0 = private.
    let pub_attr = abi::AttributeData {
        ApiVersion: 1,
        Key: c"gamemode".as_ptr(),
        Value: abi::AttrValue {
            AsUtf8: c"dm".as_ptr(),
        },
        ValueType: abi::ATTR_STRING,
    };
    assert_eq!(
        // SAFETY: Stack-allocated options and attribute data live for the call.
        unsafe {
            mod_add_attribute(
                mh,
                &abi::AddAttributeOptions {
                    ApiVersion: 1,
                    Attribute: &pub_attr,
                    Visibility: 1,
                },
            )
        },
        SUCCESS
    );
    let priv_attr = abi::AttributeData {
        ApiVersion: 1,
        Key: c"secret".as_ptr(),
        Value: abi::AttrValue { AsInt64: 7 },
        ValueType: abi::ATTR_INT64,
    };
    assert_eq!(
        // SAFETY: Stack-allocated options and attribute data live for the call.
        unsafe {
            mod_add_attribute(
                mh,
                &abi::AddAttributeOptions {
                    ApiVersion: 1,
                    Attribute: &priv_attr,
                    Visibility: 0,
                },
            )
        },
        SUCCESS
    );
    // Hidden key rejected on add.
    let hidden_attr = abi::AttributeData {
        ApiVersion: 1,
        Key: c"PeerParty:host".as_ptr(),
        Value: abi::AttrValue {
            AsUtf8: c"evil".as_ptr(),
        },
        ValueType: abi::ATTR_STRING,
    };
    assert_eq!(
        // SAFETY: Stack-allocated options and attribute data live for the call.
        unsafe {
            mod_add_attribute(
                mh,
                &abi::AddAttributeOptions {
                    ApiVersion: 1,
                    Attribute: &hidden_attr,
                    Visibility: 1,
                },
            )
        },
        INVALID_PARAMETERS
    );

    {
        let h = crate::eos::lock_sdk(&H, "eos.sessions.h");
        let l = &h.mods[&mh].edited;
        assert_eq!(l.bucket, "new-bkt");
        assert_eq!(l.max_members, 1);
        assert!(!l.allow_invites);
        assert_eq!(hidden(l, KEY_HOST).as_deref(), Some("10.0.0.5:7777"));
        assert_eq!(hidden(l, KEY_JIP).as_deref(), Some("0"));
        assert!(l.attr("gamemode").unwrap().public);
        assert!(!l.attr("secret").unwrap().public);
    }
    // SAFETY: Releases the modification handle created above.
    unsafe { mod_release(mh) };
}

#[test]
fn session_search_details_and_players_bounds() {
    let mut sh = 0usize;
    assert_eq!(
        // SAFETY: Stack-allocated `U32Options` and `&mut sh` live for the call.
        unsafe {
            create_search(
                0,
                &abi::U32Options {
                    ApiVersion: 1,
                    Value: 10,
                },
                &mut sh,
            )
        },
        SUCCESS
    );
    assert_eq!(
        // SAFETY: Stack-allocated `U32Options` lives for the call.
        unsafe {
            search_set_max(
                sh,
                &abi::U32Options {
                    ApiVersion: 1,
                    Value: 0,
                },
            )
        },
        SUCCESS
    );
    assert_eq!(
        crate::eos::lock_sdk(&H, "eos.sessions.h").search.searches[&sh]
            .query
            .max_results,
        1
    );
    assert_eq!(
        // SAFETY: Stack-allocated `U32Options` lives for the call.
        unsafe {
            search_set_max(
                sh,
                &abi::U32Options {
                    ApiVersion: 1,
                    Value: 999,
                },
            )
        },
        SUCCESS
    );
    assert_eq!(
        crate::eos::lock_sdk(&H, "eos.sessions.h").search.searches[&sh]
            .query
            .max_results,
        200
    );

    let nonempty = abi::AttributeData {
        ApiVersion: 1,
        Key: c"nonemptyonly".as_ptr(),
        Value: abi::AttrValue { AsBool: 1 },
        ValueType: abi::ATTR_BOOL,
    };
    let emptyonly = abi::AttributeData {
        ApiVersion: 1,
        Key: c"emptyonly".as_ptr(),
        Value: abi::AttrValue { AsBool: 1 },
        ValueType: abi::ATTR_BOOL,
    };
    assert_eq!(
        // SAFETY: Stack-allocated options and attribute data live for the call.
        unsafe {
            search_set_parameter(
                sh,
                &abi::SetParameterOptions {
                    ApiVersion: 1,
                    Parameter: &nonempty,
                    ComparisonOp: 0,
                },
            )
        },
        SUCCESS
    );
    assert_eq!(
        // SAFETY: Stack-allocated options and attribute data live for the call.
        unsafe {
            search_set_parameter(
                sh,
                &abi::SetParameterOptions {
                    ApiVersion: 1,
                    Parameter: &emptyonly,
                    ComparisonOp: 0,
                },
            )
        },
        SUCCESS
    );
    assert_eq!(
        crate::eos::lock_sdk(&H, "eos.sessions.h").search.searches[&sh]
            .query
            .filters
            .len(),
        1
    );
    assert_eq!(
        // SAFETY: Stack-allocated options and static C string live for the call.
        unsafe {
            search_remove_parameter(
                sh,
                &RemoveParameterOptions {
                    ApiVersion: 1,
                    Key: c"NONEMPTYONLY".as_ptr(),
                    ComparisonOp: 0,
                },
            )
        },
        SUCCESS
    );
    assert!(
        crate::eos::lock_sdk(&H, "eos.sessions.h").search.searches[&sh]
            .query
            .filters
            .is_empty()
    );
    // SAFETY: Releases the search handle created above.
    unsafe { search_release(sh) };

    // Details copy info and visible attributes.
    let mut l = Lobby::new(NS);
    l.id = "sess-det-1".into();
    l.max_members = 4;
    let p1 = peerparty_core::PeerId([0x51; 16]);
    let p2 = peerparty_core::PeerId([0x52; 16]);
    set_registered(&mut l, &[p1, p2]);
    set_hidden(&mut l, KEY_HOST, "192.168.1.10".into());
    set_hidden(&mut l, KEY_JIP, "0".into());
    peerparty_core::set_attr(
        &mut l.attrs,
        Attr {
            key: "Map".into(),
            value: Value::Str("forest".into()),
            public: true,
        },
    );

    let mut dh = 0usize;
    assert_eq!(hand_out_details(l, &mut dh), SUCCESS);
    // SAFETY: `details_attr_count` ignores the options pointer.
    assert_eq!(unsafe { details_attr_count(dh, 0) }, 1);
    let mut info_ptr = 0usize;
    // SAFETY: `&mut info_ptr` is valid for writes.
    assert_eq!(unsafe { details_copy_info(dh, 0, &mut info_ptr) }, SUCCESS);
    // SAFETY: `details_copy_info` returned `SUCCESS` and allocated a valid `DetailsInfo`.
    let info = unsafe { &*(info_ptr as *const DetailsInfo) };
    assert_eq!(info.NumOpenPublicConnections, 2);
    // SAFETY: `info.Settings` points into the same `InfoBlock` allocation.
    let settings = unsafe { &*info.Settings };
    assert_eq!(settings.NumPublicConnections, 4);
    assert_eq!(settings.bAllowJoinInProgress, 0);
    // SAFETY: Releases the `InfoBlock` allocated by `details_copy_info`.
    unsafe { free(info_ptr) };

    let mut attr_ptr = 0usize;
    assert_eq!(
        // SAFETY: Stack-allocated `KeyOptions` and `&mut attr_ptr` live for the call.
        unsafe {
            details_attr_by_key(
                dh,
                &abi::KeyOptions {
                    ApiVersion: 1,
                    Key: c"map".as_ptr(),
                },
                &mut attr_ptr,
            )
        },
        SUCCESS
    );
    // SAFETY: Releases the attribute allocated by `details_attr_by_key`.
    unsafe { free(attr_ptr) };
    assert_eq!(
        // SAFETY: Stack-allocated `U32Options` and `&mut attr_ptr` live for the call.
        unsafe {
            details_attr_by_index(
                dh,
                &abi::U32Options {
                    ApiVersion: 1,
                    Value: 1,
                },
                &mut attr_ptr,
            )
        },
        NOT_FOUND
    );
    // SAFETY: Releases the details handle created above.
    unsafe { details_release(dh) };

    // Players helper bounds & filtering.
    let zero = PlayersOptions {
        ApiVersion: 1,
        SessionName: c"s".as_ptr(),
        Players: std::ptr::null(),
        Count: 0,
    };
    assert_eq!(players(&zero), Ok(Vec::new()));
    let null_nonzero = PlayersOptions {
        ApiVersion: 1,
        SessionName: c"s".as_ptr(),
        Players: std::ptr::null(),
        Count: 1,
    };
    assert_eq!(players(&null_nonzero), Err(INVALID_PARAMETERS));
    let overflow = PlayersOptions {
        ApiVersion: 1,
        SessionName: c"s".as_ptr(),
        Players: &0usize,
        Count: u32::MAX,
    };
    assert_eq!(players(&overflow), Err(INVALID_PARAMETERS));
    let mix = [ids::puid(p1), 0, 0xBAD, ids::puid(p2)];
    let valid = PlayersOptions {
        ApiVersion: 1,
        SessionName: c"s".as_ptr(),
        Players: mix.as_ptr(),
        Count: mix.len() as u32,
    };
    assert_eq!(players(&valid), Ok(vec![p1, p2]));
}
