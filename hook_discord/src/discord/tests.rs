//! Unit tests for the Discord Game SDK stand-in (ABI layouts, v2/v3 compatibility,
//! lobbies, search, presence/invites, P2P networking, overlay, storage, voice, store).

use std::ffi::{CStr, CString, c_char, c_void};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};

use peerparty_core::{Event, Lobby, MemberStatus, PeerId};

use super::abi::{
    DISCORD_ACTIVITY_ACTION_JOIN, DISCORD_LOBBY_TYPE_PRIVATE, DISCORD_LOBBY_TYPE_PUBLIC,
    DISCORD_RESULT_INSUFFICIENT_BUFFER, DISCORD_RESULT_INVALID_FILENAME,
    DISCORD_RESULT_INVALID_LOBBY_SECRET, DISCORD_RESULT_INVALID_PAYLOAD,
    DISCORD_RESULT_INVALID_VERSION, DISCORD_RESULT_NOT_FOUND, DISCORD_RESULT_OK,
    DISCORD_RESULT_SERVICE_UNAVAILABLE, DISCORD_SEARCH_CAST_NUMBER, DISCORD_SEARCH_CAST_STRING,
    DISCORD_SEARCH_CMP_EQ, DISCORD_SEARCH_CMP_GE, DISCORD_VERSION_2, DISCORD_VERSION_3,
    DiscordActivityV2, DiscordActivityV3, DiscordCreateParams, DiscordFileStat, DiscordInputMode,
    DiscordLobby, DiscordLobbyId, DiscordRelationshipV2, DiscordRelationshipV3, DiscordUser,
    DiscordUserAchievement, IDiscordActivityEvents, IDiscordCore, IDiscordLobbyEvents,
    IDiscordNetworkEvents, IDiscordOverlayEvents, IDiscordRelationshipEvents, IDiscordUserEvents,
};
use super::state::{
    CoreObject, State, copy_cstr_out, discord_lobby_id, generate_lobby_id, lock_sdk,
    parse_activity_secret, read_fixed_cstr, write_fixed_cstr,
};
use super::{create_core, handle_lan_event, my_connect, overlay_changed, takes_joins};

fn cstr(ptr: *const c_char) -> String {
    unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned()
}

#[test]
fn abi_v2_vs_v3_struct_layouts_differ_only_in_new_fields() {
    assert!(size_of::<DiscordActivityV3>() > size_of::<DiscordActivityV2>());
    assert!(size_of::<DiscordRelationshipV3>() > size_of::<DiscordRelationshipV2>());
    assert!(size_of::<DiscordUser>() > 8 + 256 + 8 + 128);
    assert!(size_of::<DiscordLobby>() > 8 + 4 + 8 + 128 + 4);
    assert_eq!(parse_activity_secret("12345:abc"), Some((12345, "abc")));
    assert_eq!(parse_activity_secret("bad"), None);
    assert_eq!(parse_activity_secret("0:abc"), None);
    assert_eq!(parse_activity_secret("123:"), None);
}

#[test]
fn create_rejects_null_and_invalid_version() {
    let mut core: *mut IDiscordCore = std::ptr::null_mut();
    let mut params = DiscordCreateParams::default();
    assert_eq!(
        unsafe { create_core(DISCORD_VERSION_3, std::ptr::null_mut(), &mut core) },
        DISCORD_RESULT_INVALID_PAYLOAD
    );
    assert_eq!(
        unsafe { create_core(DISCORD_VERSION_3, &mut params, std::ptr::null_mut()) },
        DISCORD_RESULT_INVALID_PAYLOAD
    );
    assert_eq!(
        unsafe { create_core(99, &mut params, &mut core) },
        DISCORD_RESULT_INVALID_VERSION
    );
    assert!(core.is_null());
}

#[test]
fn bootstrap_callbacks_user_and_store_stay_honest() {
    let _g = crate::test_guard();
    static USER_UPDATED: AtomicBool = AtomicBool::new(false);
    static REL_REFRESHED: AtomicBool = AtomicBool::new(false);
    static ROUTE_SEEN: AtomicBool = AtomicBool::new(false);
    static LAST_RES: AtomicI32 = AtomicI32::new(-1);

    unsafe extern "C" fn on_user(_: *mut c_void) {
        USER_UPDATED.store(true, Ordering::SeqCst);
    }
    unsafe extern "C" fn on_refresh(_: *mut c_void) {
        REL_REFRESHED.store(true, Ordering::SeqCst);
    }
    unsafe extern "C" fn on_route(_: *mut c_void, route: *const c_char) {
        if !route.is_null() && cstr(route).starts_with("peerparty:") {
            ROUTE_SEEN.store(true, Ordering::SeqCst);
        }
    }
    unsafe extern "C" fn on_res(_: *mut c_void, res: i32) {
        LAST_RES.store(res, Ordering::SeqCst);
    }

    USER_UPDATED.store(false, Ordering::SeqCst);
    REL_REFRESHED.store(false, Ordering::SeqCst);
    ROUTE_SEEN.store(false, Ordering::SeqCst);

    let mut user_ev = IDiscordUserEvents {
        on_current_user_update: Some(on_user),
    };
    let mut rel_ev = IDiscordRelationshipEvents {
        on_refresh: Some(on_refresh),
        on_relationship_update: None,
    };
    let mut net_ev = IDiscordNetworkEvents {
        on_message: None,
        on_route_update: Some(on_route),
    };
    let mut params = DiscordCreateParams {
        client_id: 123456789,
        user_events: &mut user_ev,
        relationship_events: &mut rel_ev,
        network_events: &mut net_ev,
        ..Default::default()
    };
    let mut core: *mut IDiscordCore = std::ptr::null_mut();
    assert_eq!(
        unsafe { create_core(DISCORD_VERSION_3, &mut params, &mut core) },
        DISCORD_RESULT_OK
    );
    assert!(!core.is_null());

    unsafe {
        assert_eq!(((*core).run_callbacks)(core), DISCORD_RESULT_OK);
        assert!(USER_UPDATED.load(Ordering::SeqCst));
        assert!(REL_REFRESHED.load(Ordering::SeqCst));
        assert!(ROUTE_SEEN.load(Ordering::SeqCst));

        // User manager
        let um = ((*core).get_user_manager)(core);
        let mut u = DiscordUser::default();
        assert_eq!(((*um).get_current_user)(um, &mut u), DISCORD_RESULT_OK);
        assert!(u.id > 0);
        assert_eq!(read_fixed_cstr(&u.discriminator), "0000");

        // Application manager
        let am = ((*core).get_application_manager)(core);
        let mut loc = [0 as c_char; 128];
        ((*am).get_current_locale)(am, loc.as_mut_ptr());
        assert_eq!(cstr(loc.as_ptr()), "en-US");
        LAST_RES.store(-1, Ordering::SeqCst);
        ((*am).validate_or_exit)(am, std::ptr::null_mut(), Some(on_res));
        ((*core).run_callbacks)(core);
        assert_eq!(LAST_RES.load(Ordering::SeqCst), DISCORD_RESULT_OK);

        // Store manager NEVER unlocks entitlements
        let sm = ((*core).get_store_manager)(core);
        let mut skus = -1;
        ((*sm).count_skus)(sm, &mut skus);
        assert_eq!(skus, 0);
        let mut ents = -1;
        ((*sm).count_entitlements)(sm, &mut ents);
        assert_eq!(ents, 0);
        let mut has = true;
        assert_eq!(
            ((*sm).has_sku_entitlement)(sm, 42, &mut has),
            DISCORD_RESULT_OK
        );
        assert!(!has);
        LAST_RES.store(-1, Ordering::SeqCst);
        ((*sm).fetch_entitlements)(sm, std::ptr::null_mut(), Some(on_res));
        ((*core).run_callbacks)(core);
        assert_eq!(
            LAST_RES.load(Ordering::SeqCst),
            DISCORD_RESULT_SERVICE_UNAVAILABLE
        );

        ((*core).destroy)(core);
    }
}

#[test]
fn activity_v2_and_v3_and_overlay_toggle() {
    let _g = crate::test_guard();
    static JOIN_CALLED: AtomicBool = AtomicBool::new(false);
    static TOGGLE_LOCKED: AtomicI32 = AtomicI32::new(-1);
    static RES: AtomicI32 = AtomicI32::new(-1);

    unsafe extern "C" fn on_join(_: *mut c_void, _sec: *const c_char) {
        JOIN_CALLED.store(true, Ordering::SeqCst);
    }
    unsafe extern "C" fn on_toggle(_: *mut c_void, locked: bool) {
        TOGGLE_LOCKED.store(i32::from(locked), Ordering::SeqCst);
    }
    unsafe extern "C" fn on_res(_: *mut c_void, r: i32) {
        RES.store(r, Ordering::SeqCst);
    }

    for version in [DISCORD_VERSION_2, DISCORD_VERSION_3] {
        JOIN_CALLED.store(false, Ordering::SeqCst);
        TOGGLE_LOCKED.store(-1, Ordering::SeqCst);

        let mut act_ev = IDiscordActivityEvents {
            on_activity_join: Some(on_join),
            on_activity_spectate: None,
            on_activity_join_request: None,
            on_activity_invite: None,
        };
        let mut ov_ev = IDiscordOverlayEvents {
            on_toggle: Some(on_toggle),
        };
        let mut params = DiscordCreateParams {
            client_id: 999,
            activity_events: &mut act_ev,
            overlay_events: &mut ov_ev,
            ..Default::default()
        };
        let mut core: *mut IDiscordCore = std::ptr::null_mut();
        assert_eq!(
            unsafe { create_core(version, &mut params, &mut core) },
            DISCORD_RESULT_OK
        );
        assert!(takes_joins());

        unsafe {
            let act_mgr = ((*core).get_activity_manager)(core);
            if version == DISCORD_VERSION_2 {
                let mut a = DiscordActivityV2::default();
                write_fixed_cstr(&mut a.secrets.join, "secret-v2");
                write_fixed_cstr(&mut a.state, "In Lobby");
                ((*act_mgr).update_activity)(
                    act_mgr,
                    (&mut a as *mut DiscordActivityV2).cast(),
                    std::ptr::null_mut(),
                    Some(on_res),
                );
            } else {
                let mut a = DiscordActivityV3::default();
                write_fixed_cstr(&mut a.secrets.join, "secret-v3");
                write_fixed_cstr(&mut a.state, "In Match");
                ((*act_mgr).update_activity)(
                    act_mgr,
                    (&mut a as *mut DiscordActivityV3).cast(),
                    std::ptr::null_mut(),
                    Some(on_res),
                );
            }
            ((*core).run_callbacks)(core);
            assert_eq!(RES.load(Ordering::SeqCst), DISCORD_RESULT_OK);
            let expected = if version == DISCORD_VERSION_2 {
                "secret-v2"
            } else {
                "secret-v3"
            };
            assert_eq!(my_connect().as_deref(), Some(expected));

            // Overlay visibility forwards as locked = !visible
            overlay_changed(true);
            ((*core).run_callbacks)(core);
            assert_eq!(TOGGLE_LOCKED.load(Ordering::SeqCst), 0);
            let om = ((*core).get_overlay_manager)(core);
            let mut locked = true;
            ((*om).is_locked)(om, &mut locked);
            assert!(!locked);

            overlay_changed(false);
            ((*core).run_callbacks)(core);
            assert_eq!(TOGGLE_LOCKED.load(Ordering::SeqCst), 1);

            // Clear activity clears my_connect
            ((*act_mgr).clear_activity)(act_mgr, std::ptr::null_mut(), Some(on_res));
            ((*core).run_callbacks)(core);
            assert_eq!(my_connect(), None);

            ((*core).destroy)(core);
        }
    }
}

#[test]
fn lobby_crud_metadata_search_and_messages() {
    let _g = crate::test_guard();
    static CREATED_ID: AtomicUsize = AtomicUsize::new(0);
    static LAST_RES: AtomicI32 = AtomicI32::new(-1);
    static MSG_LEN: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "C" fn on_lobby(_: *mut c_void, res: i32, lobby: *mut DiscordLobby) {
        LAST_RES.store(res, Ordering::SeqCst);
        if res == DISCORD_RESULT_OK && !lobby.is_null() {
            CREATED_ID.store(unsafe { (*lobby).id } as usize, Ordering::SeqCst);
        }
    }
    unsafe extern "C" fn on_res(_: *mut c_void, res: i32) {
        LAST_RES.store(res, Ordering::SeqCst);
    }
    unsafe extern "C" fn on_msg(
        _: *mut c_void,
        _lid: i64,
        _uid: i64,
        _data: *mut u8,
        len: u32,
    ) {
        MSG_LEN.store(len as usize, Ordering::SeqCst);
    }

    let mut lobby_ev = IDiscordLobbyEvents {
        on_lobby_update: None,
        on_lobby_delete: None,
        on_member_connect: None,
        on_member_update: None,
        on_member_disconnect: None,
        on_lobby_message: Some(on_msg),
        on_speaking: None,
        on_network_message: None,
    };
    let mut params = DiscordCreateParams {
        client_id: 555,
        lobby_events: &mut lobby_ev,
        ..Default::default()
    };
    let mut core: *mut IDiscordCore = std::ptr::null_mut();
    assert_eq!(
        unsafe { create_core(DISCORD_VERSION_3, &mut params, &mut core) },
        DISCORD_RESULT_OK
    );

    unsafe {
        let lm = ((*core).get_lobby_manager)(core);
        let mut txn = std::ptr::null_mut();
        assert_eq!(
            ((*lm).get_lobby_create_transaction)(lm, &mut txn),
            DISCORD_RESULT_OK
        );
        assert_eq!(
            ((*txn).set_type)(txn, DISCORD_LOBBY_TYPE_PUBLIC),
            DISCORD_RESULT_OK
        );
        assert_eq!(((*txn).set_capacity)(txn, 4), DISCORD_RESULT_OK);
        assert_eq!(
            ((*txn).set_metadata)(txn, c"mode".as_ptr(), c"coop".as_ptr()),
            DISCORD_RESULT_OK
        );
        assert_eq!(
            ((*txn).set_metadata)(txn, c"level".as_ptr(), c"10".as_ptr()),
            DISCORD_RESULT_OK
        );

        CREATED_ID.store(0, Ordering::SeqCst);
        ((*lm).create_lobby)(lm, txn, std::ptr::null_mut(), Some(on_lobby));
        ((*core).run_callbacks)(core);
        assert_eq!(LAST_RES.load(Ordering::SeqCst), DISCORD_RESULT_OK);
        let lid = CREATED_ID.load(Ordering::SeqCst) as DiscordLobbyId;
        assert!(lid > 0);

        // Metadata readback
        let mut val = [0 as c_char; 4096];
        assert_eq!(
            ((*lm).get_lobby_metadata_value)(lm, lid, c"mode".as_ptr(), val.as_mut_ptr()),
            DISCORD_RESULT_OK
        );
        assert_eq!(cstr(val.as_ptr()), "coop");

        // Activity secret & invalid secret rejection
        let mut sec = [0 as c_char; 128];
        assert_eq!(
            ((*lm).get_lobby_activity_secret)(lm, lid, sec.as_mut_ptr()),
            DISCORD_RESULT_OK
        );
        let sec_str = cstr(sec.as_ptr());
        assert!(sec_str.starts_with(&format!("{lid}:")));

        LAST_RES.store(-1, Ordering::SeqCst);
        ((*lm).connect_lobby)(
            lm,
            lid,
            c"wrong-secret".as_ptr(),
            std::ptr::null_mut(),
            Some(on_lobby),
        );
        ((*core).run_callbacks)(core);
        assert_eq!(
            LAST_RES.load(Ordering::SeqCst),
            DISCORD_RESULT_INVALID_LOBBY_SECRET
        );

        // Search with string & numeric filters
        let mut q = std::ptr::null_mut();
        assert_eq!(((*lm).get_search_query)(lm, &mut q), DISCORD_RESULT_OK);
        ((*q).filter)(
            q,
            c"mode".as_ptr(),
            DISCORD_SEARCH_CMP_EQ,
            DISCORD_SEARCH_CAST_STRING,
            c"coop".as_ptr(),
        );
        ((*q).filter)(
            q,
            c"level".as_ptr(),
            DISCORD_SEARCH_CMP_GE,
            DISCORD_SEARCH_CAST_NUMBER,
            c"5".as_ptr(),
        );
        ((*q).limit)(q, 10);
        ((*lm).search)(lm, q, std::ptr::null_mut(), Some(on_res));
        ((*core).run_callbacks)(core);
        assert_eq!(LAST_RES.load(Ordering::SeqCst), DISCORD_RESULT_OK);
        let mut count = 0;
        ((*lm).lobby_count)(lm, &mut count);
        assert_eq!(count, 1);
        let mut found_id = 0;
        assert_eq!(
            ((*lm).get_lobby_id)(lm, 0, &mut found_id),
            DISCORD_RESULT_OK
        );
        assert_eq!(found_id, lid);

        // Lobby chat echo
        let mut payload = b"hello".to_vec();
        MSG_LEN.store(0, Ordering::SeqCst);
        ((*lm).send_lobby_message)(
            lm,
            lid,
            payload.as_mut_ptr(),
            payload.len() as u32,
            std::ptr::null_mut(),
            Some(on_res),
        );
        ((*core).run_callbacks)(core);
        assert_eq!(MSG_LEN.load(Ordering::SeqCst), 5);

        // Update lobby to private -> no longer matches public search
        let mut utxn = std::ptr::null_mut();
        assert_eq!(
            ((*lm).get_lobby_update_transaction)(lm, lid, &mut utxn),
            DISCORD_RESULT_OK
        );
        ((*utxn).set_type)(utxn, DISCORD_LOBBY_TYPE_PRIVATE);
        ((*lm).update_lobby)(lm, lid, utxn, std::ptr::null_mut(), Some(on_res));
        ((*core).run_callbacks)(core);
        assert_eq!(LAST_RES.load(Ordering::SeqCst), DISCORD_RESULT_OK);

        let mut q2 = std::ptr::null_mut();
        ((*lm).get_search_query)(lm, &mut q2);
        ((*lm).search)(lm, q2, std::ptr::null_mut(), Some(on_res));
        ((*core).run_callbacks)(core);
        ((*lm).lobby_count)(lm, &mut count);
        assert_eq!(count, 0);

        // Delete lobby
        ((*lm).delete_lobby)(lm, lid, std::ptr::null_mut(), Some(on_res));
        ((*core).run_callbacks)(core);
        assert_eq!(LAST_RES.load(Ordering::SeqCst), DISCORD_RESULT_OK);
        let mut out = DiscordLobby::default();
        assert_eq!(
            ((*lm).get_lobby)(lm, lid, &mut out),
            DISCORD_RESULT_NOT_FOUND
        );

        ((*core).destroy)(core);
    }
}

#[test]
fn storage_voice_and_achievements() {
    let _g = crate::test_guard();
    let mut params = DiscordCreateParams::default();
    let mut core: *mut IDiscordCore = std::ptr::null_mut();
    assert_eq!(
        unsafe { create_core(DISCORD_VERSION_3, &mut params, &mut core) },
        DISCORD_RESULT_OK
    );

    let tmp = std::env::temp_dir().join(format!("peerparty-discord-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    {
        let obj = unsafe { &*core.cast::<CoreObject>() };
        lock_sdk(&obj.state, "discord.test").storage_dir_override = Some(tmp.clone());
    }

    unsafe {
        // Storage: path traversal blocked, normal write/read/stat/delete work
        let sm = ((*core).get_storage_manager)(core);
        let mut data = b"save-bytes".to_vec();
        assert_eq!(
            ((*sm).write)(
                sm,
                c"../escape.bin".as_ptr(),
                data.as_mut_ptr(),
                data.len() as u32
            ),
            DISCORD_RESULT_INVALID_FILENAME
        );
        assert_eq!(
            ((*sm).write)(
                sm,
                c"slot1.sav".as_ptr(),
                data.as_mut_ptr(),
                data.len() as u32
            ),
            DISCORD_RESULT_OK
        );
        let mut exists = false;
        assert_eq!(
            ((*sm).exists)(sm, c"slot1.sav".as_ptr(), &mut exists),
            DISCORD_RESULT_OK
        );
        assert!(exists);

        let mut small = [0u8; 4];
        let mut got = 0u32;
        assert_eq!(
            ((*sm).read)(sm, c"slot1.sav".as_ptr(), small.as_mut_ptr(), 4, &mut got),
            DISCORD_RESULT_INSUFFICIENT_BUFFER
        );
        assert_eq!(got, 10);

        let mut buf = [0u8; 32];
        assert_eq!(
            ((*sm).read)(sm, c"slot1.sav".as_ptr(), buf.as_mut_ptr(), 32, &mut got),
            DISCORD_RESULT_OK
        );
        assert_eq!(&buf[..got as usize], b"save-bytes");

        let mut st = DiscordFileStat::default();
        assert_eq!(
            ((*sm).stat)(sm, c"slot1.sav".as_ptr(), &mut st),
            DISCORD_RESULT_OK
        );
        assert_eq!(st.size, 10);
        assert_eq!(
            ((*sm).delete_)(sm, c"slot1.sav".as_ptr()),
            DISCORD_RESULT_OK
        );

        // Voice manager
        let vm = ((*core).get_voice_manager)(core);
        assert_eq!(((*vm).set_self_mute)(vm, true), DISCORD_RESULT_OK);
        let mut muted = false;
        assert_eq!(((*vm).is_self_mute)(vm, &mut muted), DISCORD_RESULT_OK);
        assert!(muted);
        let mut mode = DiscordInputMode::default();
        assert_eq!(((*vm).get_input_mode)(vm, &mut mode), DISCORD_RESULT_OK);
        assert_eq!(((*vm).set_local_volume)(vm, 77, 150), DISCORD_RESULT_OK);
        let mut vol = 0u8;
        assert_eq!(
            ((*vm).get_local_volume)(vm, 77, &mut vol),
            DISCORD_RESULT_OK
        );
        assert_eq!(vol, 150);

        // Achievement manager
        let ach = ((*core).get_achievement_manager)(core);
        ((*ach).set_user_achievement)(ach, 101, 100, std::ptr::null_mut(), None);
        ((*core).run_callbacks)(core);
        let mut cnt = 0;
        ((*ach).count_user_achievements)(ach, &mut cnt);
        assert_eq!(cnt, 1);
        let mut ua = DiscordUserAchievement::default();
        assert_eq!(
            ((*ach).get_user_achievement)(ach, 101, &mut ua),
            DISCORD_RESULT_OK
        );
        assert_eq!(ua.percent_complete, 100);

        // Network manager peer ID
        let nm = ((*core).get_network_manager)(core);
        let mut pid = 0u64;
        ((*nm).get_peer_id)(nm, &mut pid);
        assert!(pid > 0);
        assert_eq!(
            ((*nm).open_peer)(nm, pid, CString::new("peerparty:local").unwrap().as_ptr()),
            DISCORD_RESULT_OK
        );
        assert_eq!(((*nm).open_channel)(nm, pid, 0, true), DISCORD_RESULT_OK);
        assert_eq!(((*nm).close_channel)(nm, pid, 0), DISCORD_RESULT_OK);
        assert_eq!(((*nm).close_peer)(nm, pid), DISCORD_RESULT_OK);

        // Overlay invite dialog action constant sanity
        assert_eq!(DISCORD_ACTIVITY_ACTION_JOIN, 1);

        ((*core).destroy)(core);
    }
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn cstr_helpers_preserve_utf8_boundaries() {
    let mut small = [0 as c_char; 5];
    write_fixed_cstr(&mut small, "a😀b");
    assert_eq!(read_fixed_cstr(&small), "a");

    let mut exact = [0 as c_char; 6];
    write_fixed_cstr(&mut exact, "a😀b");
    assert_eq!(read_fixed_cstr(&exact), "a😀");

    let mut out = [0 as c_char; 5];
    copy_cstr_out(out.as_mut_ptr(), out.len(), "a😀b");
    assert_eq!(cstr(out.as_ptr()), "a");

    copy_cstr_out(std::ptr::null_mut(), 8, "ignored");
    copy_cstr_out(out.as_mut_ptr(), 0, "ignored");
}

#[test]
fn generate_lobby_id_is_positive_distinct_and_roundtrips() {
    let id1 = generate_lobby_id(1);
    let id2 = generate_lobby_id(2);
    assert!(id1 > 0);
    assert!(id2 > 0);
    assert_ne!(id1, id2);
    assert_eq!(discord_lobby_id(&id1.to_string()), id1);
    assert_eq!(discord_lobby_id(&id2.to_string()), id2);
}

#[test]
fn event_tables_are_copied_by_value_during_create() {
    let _g = crate::test_guard();
    static USER_FIRED: AtomicBool = AtomicBool::new(false);
    unsafe extern "C" fn on_user(_: *mut c_void) {
        USER_FIRED.store(true, Ordering::SeqCst);
    }
    USER_FIRED.store(false, Ordering::SeqCst);

    let mut user_ev = IDiscordUserEvents {
        on_current_user_update: Some(on_user),
    };
    let mut params = DiscordCreateParams {
        client_id: 777,
        user_events: &mut user_ev,
        ..Default::default()
    };
    let mut core: *mut IDiscordCore = std::ptr::null_mut();
    assert_eq!(
        unsafe { create_core(DISCORD_VERSION_3, &mut params, &mut core) },
        DISCORD_RESULT_OK
    );

    // Mutating or dropping the caller's event table after create_core must not affect callbacks.
    unsafe { std::ptr::write_volatile(&mut user_ev.on_current_user_update, None) };
    assert!(user_ev.on_current_user_update.is_none());

    unsafe {
        assert_eq!(((*core).run_callbacks)(core), DISCORD_RESULT_OK);
        assert!(USER_FIRED.load(Ordering::SeqCst));
        ((*core).destroy)(core);
    }
}

#[test]
fn handle_lan_event_ignores_foreign_namespaces() {
    static DELETED_LOBBY: AtomicUsize = AtomicUsize::new(0);
    unsafe extern "C" fn on_delete(_: *mut c_void, lid: i64, _reason: u32) {
        DELETED_LOBBY.store(lid as usize, Ordering::SeqCst);
    }
    DELETED_LOBBY.store(0, Ordering::SeqCst);

    let mut st = State::new(DISCORD_VERSION_3, 42);
    st.lobby_events = Some(IDiscordLobbyEvents {
        on_lobby_update: None,
        on_lobby_delete: Some(on_delete),
        on_member_connect: None,
        on_member_update: None,
        on_member_disconnect: None,
        on_lobby_message: None,
        on_speaking: None,
        on_network_message: None,
    });

    handle_lan_event(
        &mut st,
        Event::MemberStatus {
            lobby: "foreign-steam-lobby".into(),
            member: PeerId([1; 16]),
            status: MemberStatus::Joined,
        },
    );
    handle_lan_event(
        &mut st,
        Event::MemberUpdated {
            lobby: "foreign-steam-lobby".into(),
            member: PeerId([1; 16]),
        },
    );
    handle_lan_event(
        &mut st,
        Event::Invite {
            from: PeerId([2; 16]),
            connect: "steam-connect".into(),
            lobby: Some(Lobby::new("steam.lobby")),
        },
    );
    assert!(st.queue.is_empty());

    // Known Discord lobby close cleans up network state and fires on_lobby_delete.
    st.lan_to_discord_lobby.insert("discord-1".into(), 999);
    st.lobby_network_connected.insert(999);
    st.lobby_channels.insert((999, 0), true);
    handle_lan_event(
        &mut st,
        Event::MemberStatus {
            lobby: "discord-1".into(),
            member: PeerId([1; 16]),
            status: MemberStatus::Closed,
        },
    );
    assert!(!st.lobby_network_connected.contains(&999));
    assert!(st.lobby_channels.is_empty());
    assert_eq!(st.queue.len(), 1);
    if let Some(cb) = st.queue.pop_front() {
        cb();
    }
    assert_eq!(DELETED_LOBBY.load(Ordering::SeqCst), 999);
}

#[test]
fn storage_read_null_buffer_and_partial_u64_bounds() {
    let _g = crate::test_guard();
    static LAST_RES: AtomicI32 = AtomicI32::new(-1);
    static LAST_LEN: AtomicUsize = AtomicUsize::new(usize::MAX);

    unsafe extern "C" fn on_read(_: *mut c_void, res: i32, _data: *mut u8, len: u32) {
        LAST_RES.store(res, Ordering::SeqCst);
        LAST_LEN.store(len as usize, Ordering::SeqCst);
    }

    let mut params = DiscordCreateParams::default();
    let mut core: *mut IDiscordCore = std::ptr::null_mut();
    assert_eq!(
        unsafe { create_core(DISCORD_VERSION_3, &mut params, &mut core) },
        DISCORD_RESULT_OK
    );

    let tmp = std::env::temp_dir().join(format!("peerparty-discord-bounds-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    {
        let obj = unsafe { &*core.cast::<CoreObject>() };
        lock_sdk(&obj.state, "discord.test").storage_dir_override = Some(tmp.clone());
    }

    unsafe {
        let sm = ((*core).get_storage_manager)(core);
        let mut payload = b"abcdef".to_vec();
        assert_eq!(
            ((*sm).write)(
                sm,
                c"partial.bin".as_ptr(),
                payload.as_mut_ptr(),
                payload.len() as u32,
            ),
            DISCORD_RESULT_OK
        );

        let mut got = 0u32;
        assert_eq!(
            ((*sm).read)(
                sm,
                c"partial.bin".as_ptr(),
                std::ptr::null_mut(),
                16,
                &mut got,
            ),
            DISCORD_RESULT_INVALID_PAYLOAD
        );

        // Out-of-range u64 offsets (including >= 4 GiB on 32-bit targets) must clamp to EOF.
        for offset in [1u64 << 32, u64::MAX] {
            LAST_RES.store(-1, Ordering::SeqCst);
            LAST_LEN.store(usize::MAX, Ordering::SeqCst);
            ((*sm).read_async_partial)(
                sm,
                c"partial.bin".as_ptr(),
                offset,
                16,
                std::ptr::null_mut(),
                Some(on_read),
            );
            ((*core).run_callbacks)(core);
            assert_eq!(LAST_RES.load(Ordering::SeqCst), DISCORD_RESULT_OK);
            assert_eq!(LAST_LEN.load(Ordering::SeqCst), 0);
        }

        // Huge length clamps cleanly to remaining bytes.
        LAST_RES.store(-1, Ordering::SeqCst);
        LAST_LEN.store(usize::MAX, Ordering::SeqCst);
        ((*sm).read_async_partial)(
            sm,
            c"partial.bin".as_ptr(),
            2,
            u64::MAX,
            std::ptr::null_mut(),
            Some(on_read),
        );
        ((*core).run_callbacks)(core);
        assert_eq!(LAST_RES.load(Ordering::SeqCst), DISCORD_RESULT_OK);
        assert_eq!(LAST_LEN.load(Ordering::SeqCst), 4);

        ((*core).destroy)(core);
    }
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn lobby_and_member_transactions_preserve_metadata_op_order() {
    let _g = crate::test_guard();
    static CREATED_ID: AtomicUsize = AtomicUsize::new(0);
    static LAST_RES: AtomicI32 = AtomicI32::new(-1);

    unsafe extern "C" fn on_lobby(_: *mut c_void, res: i32, lobby: *mut DiscordLobby) {
        LAST_RES.store(res, Ordering::SeqCst);
        if res == DISCORD_RESULT_OK && !lobby.is_null() {
            CREATED_ID.store(unsafe { (*lobby).id } as usize, Ordering::SeqCst);
        }
    }
    unsafe extern "C" fn on_res(_: *mut c_void, res: i32) {
        LAST_RES.store(res, Ordering::SeqCst);
    }

    let mut params = DiscordCreateParams {
        client_id: 888,
        ..Default::default()
    };
    let mut core: *mut IDiscordCore = std::ptr::null_mut();
    assert_eq!(
        unsafe { create_core(DISCORD_VERSION_3, &mut params, &mut core) },
        DISCORD_RESULT_OK
    );

    unsafe {
        let lm = ((*core).get_lobby_manager)(core);
        let um = ((*core).get_user_manager)(core);
        let mut me = DiscordUser::default();
        assert_eq!(((*um).get_current_user)(um, &mut me), DISCORD_RESULT_OK);

        // Create lobby: delete then set same key -> must keep final value; set then delete -> absent.
        let mut txn = std::ptr::null_mut();
        assert_eq!(
            ((*lm).get_lobby_create_transaction)(lm, &mut txn),
            DISCORD_RESULT_OK
        );
        assert_eq!(
            ((*txn).set_metadata)(txn, c"".as_ptr(), c"v".as_ptr()),
            DISCORD_RESULT_INVALID_PAYLOAD
        );
        assert_eq!(
            ((*txn).set_metadata)(txn, c"peerparty:discord:secret".as_ptr(), c"v".as_ptr()),
            DISCORD_RESULT_INVALID_PAYLOAD
        );
        assert_eq!(
            ((*txn).delete_metadata)(txn, c"peerparty:discord:locked".as_ptr()),
            DISCORD_RESULT_INVALID_PAYLOAD
        );
        ((*txn).delete_metadata)(txn, c"reset".as_ptr());
        ((*txn).set_metadata)(txn, c"reset".as_ptr(), c"kept".as_ptr());
        ((*txn).set_metadata)(txn, c"gone".as_ptr(), c"tmp".as_ptr());
        ((*txn).delete_metadata)(txn, c"gone".as_ptr());

        CREATED_ID.store(0, Ordering::SeqCst);
        ((*lm).create_lobby)(lm, txn, std::ptr::null_mut(), Some(on_lobby));
        ((*core).run_callbacks)(core);
        assert_eq!(LAST_RES.load(Ordering::SeqCst), DISCORD_RESULT_OK);
        let lid = CREATED_ID.load(Ordering::SeqCst) as DiscordLobbyId;

        let mut val = [0 as c_char; 4096];
        assert_eq!(
            ((*lm).get_lobby_metadata_value)(lm, lid, c"reset".as_ptr(), val.as_mut_ptr()),
            DISCORD_RESULT_OK
        );
        assert_eq!(cstr(val.as_ptr()), "kept");
        assert_eq!(
            ((*lm).get_lobby_metadata_value)(lm, lid, c"gone".as_ptr(), val.as_mut_ptr()),
            DISCORD_RESULT_NOT_FOUND
        );

        // Update lobby: delete then re-set "reset" in same transaction.
        let mut utxn = std::ptr::null_mut();
        assert_eq!(
            ((*lm).get_lobby_update_transaction)(lm, lid, &mut utxn),
            DISCORD_RESULT_OK
        );
        ((*utxn).delete_metadata)(utxn, c"reset".as_ptr());
        ((*utxn).set_metadata)(utxn, c"reset".as_ptr(), c"updated".as_ptr());
        ((*lm).update_lobby)(lm, lid, utxn, std::ptr::null_mut(), Some(on_res));
        ((*core).run_callbacks)(core);
        assert_eq!(LAST_RES.load(Ordering::SeqCst), DISCORD_RESULT_OK);
        assert_eq!(
            ((*lm).get_lobby_metadata_value)(lm, lid, c"reset".as_ptr(), val.as_mut_ptr()),
            DISCORD_RESULT_OK
        );
        assert_eq!(cstr(val.as_ptr()), "updated");

        // Member transaction: delete then set keeps final value; set then delete removes it.
        let mut mtxn = std::ptr::null_mut();
        assert_eq!(
            ((*lm).get_member_update_transaction)(lm, lid, me.id, &mut mtxn),
            DISCORD_RESULT_OK
        );
        ((*mtxn).delete_metadata)(mtxn, c"ready".as_ptr());
        ((*mtxn).set_metadata)(mtxn, c"ready".as_ptr(), c"1".as_ptr());
        ((*mtxn).set_metadata)(mtxn, c"ephemeral".as_ptr(), c"x".as_ptr());
        ((*mtxn).delete_metadata)(mtxn, c"ephemeral".as_ptr());
        ((*lm).update_member)(lm, lid, me.id, mtxn, std::ptr::null_mut(), Some(on_res));
        ((*core).run_callbacks)(core);
        assert_eq!(LAST_RES.load(Ordering::SeqCst), DISCORD_RESULT_OK);
        assert_eq!(
            ((*lm).get_member_metadata_value)(lm, lid, me.id, c"ready".as_ptr(), val.as_mut_ptr()),
            DISCORD_RESULT_OK
        );
        assert_eq!(cstr(val.as_ptr()), "1");
        assert_eq!(
            ((*lm).get_member_metadata_value)(
                lm,
                lid,
                me.id,
                c"ephemeral".as_ptr(),
                val.as_mut_ptr(),
            ),
            DISCORD_RESULT_NOT_FOUND
        );

        ((*core).destroy)(core);
    }
}

#[test]
fn member_status_disconnect_clears_local_and_remote_membership() {
    let mut st = State::new(DISCORD_VERSION_3, 42);
    let self_peer = PeerId([1, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0]);
    let other_peer = PeerId([2, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0]);
    let self_uid = super::state::discord_user_id(self_peer);
    let other_uid = super::state::discord_user_id(other_peer);
    assert_eq!(self_uid, super::state::my_user_id());

    let lid = 5001;
    st.lan_to_discord_lobby.insert("discord-5001".into(), lid);
    st.lobbies.insert(
        lid,
        super::state::LocalLobby {
            id: lid,
            lan_id: "discord-5001".into(),
            r#type: DISCORD_LOBBY_TYPE_PUBLIC,
            owner_id: self_uid,
            secret: "sec".into(),
            capacity: 4,
            locked: false,
            metadata: Default::default(),
            members: vec![self_uid, other_uid],
            member_names: [(self_uid, "Me".into()), (other_uid, "Peer".into())]
                .into_iter()
                .collect(),
            member_metadata: [
                (self_uid, Default::default()),
                (other_uid, Default::default()),
            ]
            .into_iter()
            .collect(),
            connected: true,
        },
    );
    st.lobby_network_connected.insert(lid);
    st.lobby_channels.insert((lid, 0), true);

    // Remote peer leaves -> removed from cached members, self stays connected.
    handle_lan_event(
        &mut st,
        Event::MemberStatus {
            lobby: "discord-5001".into(),
            member: other_peer,
            status: MemberStatus::Disconnected,
        },
    );
    let local = st.lobbies.get(&lid).expect("lobby present");
    assert!(local.connected);
    assert_eq!(local.members, vec![self_uid]);
    assert!(st.lobby_network_connected.contains(&lid));

    // Self kicked -> marked disconnected and lobby network state cleared.
    handle_lan_event(
        &mut st,
        Event::MemberStatus {
            lobby: "discord-5001".into(),
            member: self_peer,
            status: MemberStatus::Kicked,
        },
    );
    let local = st.lobbies.get(&lid).expect("lobby present");
    assert!(!local.connected);
    assert!(local.members.is_empty());
    assert!(!st.lobby_network_connected.contains(&lid));
    assert!(st.lobby_channels.is_empty());
}

#[test]
fn null_buffer_with_nonzero_len_and_stat_dir_are_rejected() {
    let _g = crate::test_guard();
    static LAST_RES: AtomicI32 = AtomicI32::new(-1);
    unsafe extern "C" fn on_res(_: *mut c_void, res: i32) {
        LAST_RES.store(res, Ordering::SeqCst);
    }

    let mut params = DiscordCreateParams::default();
    let mut core: *mut IDiscordCore = std::ptr::null_mut();
    assert_eq!(
        unsafe { create_core(DISCORD_VERSION_3, &mut params, &mut core) },
        DISCORD_RESULT_OK
    );

    let tmp = std::env::temp_dir().join(format!("peerparty-discord-null-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let _ = std::fs::create_dir_all(tmp.join("subdir"));
    {
        let obj = unsafe { &*core.cast::<CoreObject>() };
        lock_sdk(&obj.state, "discord.test").storage_dir_override = Some(tmp.clone());
    }

    unsafe {
        let sm = ((*core).get_storage_manager)(core);
        assert_eq!(
            ((*sm).write)(sm, c"save.bin".as_ptr(), std::ptr::null_mut(), 8),
            DISCORD_RESULT_INVALID_PAYLOAD
        );
        let mut st = DiscordFileStat::default();
        assert_eq!(
            ((*sm).stat)(sm, c"subdir".as_ptr(), &mut st),
            DISCORD_RESULT_NOT_FOUND
        );

        let lm = ((*core).get_lobby_manager)(core);
        LAST_RES.store(-1, Ordering::SeqCst);
        ((*lm).send_lobby_message)(
            lm,
            1,
            std::ptr::null_mut(),
            4,
            std::ptr::null_mut(),
            Some(on_res),
        );
        ((*core).run_callbacks)(core);
        assert_eq!(
            LAST_RES.load(Ordering::SeqCst),
            DISCORD_RESULT_INVALID_PAYLOAD
        );
        assert_eq!(
            ((*lm).send_network_message)(lm, 1, 2, 0, std::ptr::null_mut(), 4),
            DISCORD_RESULT_INVALID_PAYLOAD
        );

        let nm = ((*core).get_network_manager)(core);
        assert_eq!(
            ((*nm).send_message)(nm, 2, 0, std::ptr::null_mut(), 4),
            DISCORD_RESULT_INVALID_PAYLOAD
        );

        ((*core).destroy)(core);
    }
    let _ = std::fs::remove_dir_all(&tmp);
}
