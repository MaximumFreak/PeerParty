//! Additional unit tests for Discord Game SDK event tables, storage bounds,
//! transaction metadata ordering, membership disconnects, and null-buffer rejection.

use std::ffi::{c_char, c_void};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicUsize, Ordering};

use peerparty_core::{Event, Lobby, MemberStatus, PeerId};

use super::cstr;
use crate::discord::abi::{
    DISCORD_LOBBY_TYPE_PUBLIC, DISCORD_RESULT_INVALID_PAYLOAD, DISCORD_RESULT_NOT_FOUND,
    DISCORD_RESULT_OK, DISCORD_VERSION_3, DiscordCreateParams, DiscordFileStat, DiscordLobby,
    DiscordLobbyId, DiscordUser, IDiscordCore, IDiscordLobbyEvents, IDiscordOverlayEvents,
    IDiscordUserEvents,
};
use crate::discord::state::{CoreObject, State, lock_sdk};
use crate::discord::{create_core, handle_lan_event, overlay_changed};

#[test]
fn event_tables_are_read_live_after_create() {
    let _g = crate::test_guard();
    static USER_FIRED: AtomicBool = AtomicBool::new(false);
    unsafe extern "C" fn on_user(_: *mut c_void) {
        USER_FIRED.store(true, Ordering::SeqCst);
    }
    USER_FIRED.store(false, Ordering::SeqCst);

    // Managed SDK wrappers allocate event tables with uninitialized heap memory
    // and populate the function pointers only after DiscordCreate returns.
    let mut user_ev = IDiscordUserEvents {
        on_current_user_update: None,
    };
    let mut params = DiscordCreateParams {
        client_id: 777,
        user_events: &mut user_ev,
        ..Default::default()
    };
    let mut core: *mut IDiscordCore = std::ptr::null_mut();
    assert_eq!(
        // SAFETY: `params` and `core` are valid stack locals.
        unsafe { create_core(DISCORD_VERSION_3, &mut params, &mut core) },
        DISCORD_RESULT_OK
    );

    // Populate the callback after create_core returns; run_callbacks must see it.
    // SAFETY: `user_ev.on_current_user_update` is a valid mutable stack field.
    unsafe { std::ptr::write_volatile(&mut user_ev.on_current_user_update, Some(on_user)) };

    // SAFETY: `core` was initialized by `create_core` and is destroyed at the end of this block.
    unsafe {
        assert_eq!(((*core).run_callbacks)(core), DISCORD_RESULT_OK);
        assert!(USER_FIRED.load(Ordering::SeqCst));
        ((*core).destroy)(core);
    }
}

#[test]
fn event_table_clear_after_create_is_observed_live() {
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
        client_id: 778,
        user_events: &mut user_ev,
        ..Default::default()
    };
    let mut core: *mut IDiscordCore = std::ptr::null_mut();
    assert_eq!(
        // SAFETY: `params` and `core` are valid stack locals.
        unsafe { create_core(DISCORD_VERSION_3, &mut params, &mut core) },
        DISCORD_RESULT_OK
    );

    // Clearing the slot before run_callbacks must prevent invoking a stale pointer.
    // SAFETY: `user_ev.on_current_user_update` is a valid mutable stack field.
    unsafe { std::ptr::write_volatile(&mut user_ev.on_current_user_update, None) };
    assert!(user_ev.on_current_user_update.is_none());

    // SAFETY: `core` was initialized by `create_core` and is destroyed at the end of this block.
    unsafe {
        assert_eq!(((*core).run_callbacks)(core), DISCORD_RESULT_OK);
        assert!(!USER_FIRED.load(Ordering::SeqCst));
        ((*core).destroy)(core);
    }
}

#[test]
fn uninitialized_event_table_garbage_pointers_are_ignored() {
    let _g = crate::test_guard();
    // Simulate a caller passing uninitialized heap memory (both a valid RW heap
    // address and an unmapped high address) in event tables that were never populated.
    let heap_buf = Box::new([0u8; 64]);
    let heap_addr = (&*heap_buf as *const [u8; 64]) as usize;
    let unmapped = if cfg!(target_pointer_width = "64") {
        0xffff_ffff_0000_0004u64 as usize
    } else {
        0xffff_0004usize
    };
    let mut user_ev = [heap_addr];
    let mut rel_ev = [unmapped, heap_addr];
    let mut net_ev = [heap_addr, unmapped];

    let mut params = DiscordCreateParams {
        client_id: 780,
        user_events: user_ev.as_mut_ptr().cast(),
        relationship_events: rel_ev.as_mut_ptr().cast(),
        network_events: net_ev.as_mut_ptr().cast(),
        ..Default::default()
    };
    let mut core: *mut IDiscordCore = std::ptr::null_mut();
    assert_eq!(
        // SAFETY: `params` and `core` are valid stack locals.
        unsafe { create_core(DISCORD_VERSION_3, &mut params, &mut core) },
        DISCORD_RESULT_OK
    );

    // SAFETY: `core` was initialized by `create_core` and is destroyed at the end of this block.
    unsafe {
        assert_eq!(((*core).run_callbacks)(core), DISCORD_RESULT_OK);
        ((*core).destroy)(core);
    }
}

#[test]
fn overlay_toggle_reads_event_table_on_run_callbacks() {
    let _g = crate::test_guard();
    static TOGGLE_FIRED: AtomicBool = AtomicBool::new(false);
    unsafe extern "C" fn on_toggle(_: *mut c_void, _locked: bool) {
        TOGGLE_FIRED.store(true, Ordering::SeqCst);
    }
    TOGGLE_FIRED.store(false, Ordering::SeqCst);

    let mut ov_ev = IDiscordOverlayEvents { on_toggle: None };
    let mut params = DiscordCreateParams {
        client_id: 779,
        overlay_events: &mut ov_ev,
        ..Default::default()
    };
    let mut core: *mut IDiscordCore = std::ptr::null_mut();
    assert_eq!(
        // SAFETY: `params` and `core` are valid stack locals.
        unsafe { create_core(DISCORD_VERSION_3, &mut params, &mut core) },
        DISCORD_RESULT_OK
    );

    // Queue toggle before the callback slot is populated; run_callbacks must observe it.
    overlay_changed(true);
    // SAFETY: `ov_ev.on_toggle` is a valid mutable stack field.
    unsafe { std::ptr::write_volatile(&mut ov_ev.on_toggle, Some(on_toggle)) };

    // SAFETY: `core` was initialized by `create_core` and is destroyed at the end of this block.
    unsafe {
        assert_eq!(((*core).run_callbacks)(core), DISCORD_RESULT_OK);
        assert!(TOGGLE_FIRED.load(Ordering::SeqCst));

        // Clearing the slot after overlay_changed must prevent invoking the stale pointer.
        TOGGLE_FIRED.store(false, Ordering::SeqCst);
        overlay_changed(false);
        std::ptr::write_volatile(&mut ov_ev.on_toggle, None);
        assert_eq!(((*core).run_callbacks)(core), DISCORD_RESULT_OK);
        assert!(!TOGGLE_FIRED.load(Ordering::SeqCst));

        ((*core).destroy)(core);
    }
}

#[test]
fn handle_lan_event_ignores_foreign_namespaces() {
    static DELETED_LOBBY: AtomicI64 = AtomicI64::new(0);
    unsafe extern "C" fn on_delete(_: *mut c_void, lid: i64, _reason: u32) {
        DELETED_LOBBY.store(lid, Ordering::SeqCst);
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

    let mut pending_accept = Vec::new();
    handle_lan_event(
        &mut st,
        Event::MemberStatus {
            lobby: "foreign-steam-lobby".into(),
            member: PeerId([1; 16]),
            status: MemberStatus::Joined,
        },
        &mut pending_accept,
    );
    handle_lan_event(
        &mut st,
        Event::MemberUpdated {
            lobby: "foreign-steam-lobby".into(),
            member: PeerId([1; 16]),
        },
        &mut pending_accept,
    );
    handle_lan_event(
        &mut st,
        Event::Invite {
            from: PeerId([2; 16]),
            connect: "steam-connect".into(),
            lobby: Some(Lobby::new("steam.lobby")),
        },
        &mut pending_accept,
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
        &mut pending_accept,
    );
    assert!(pending_accept.is_empty());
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
        // SAFETY: `params` and `core` are valid stack locals.
        unsafe { create_core(DISCORD_VERSION_3, &mut params, &mut core) },
        DISCORD_RESULT_OK
    );

    let tmp = std::env::temp_dir().join(format!("peerparty-discord-bounds-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    {
        // SAFETY: `core` was initialized by `create_core` and points to a live `CoreObject`.
        let obj = unsafe { &*core.cast::<CoreObject>() };
        lock_sdk(&obj.state, "discord.test").storage_dir_override = Some(tmp.clone());
    }

    // SAFETY: `core` was initialized by `create_core` and is destroyed at the end of this block.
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

        let wait_cb = |core: *mut IDiscordCore| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while LAST_RES.load(Ordering::SeqCst) == -1 && std::time::Instant::now() < deadline {
                ((*core).run_callbacks)(core);
                if LAST_RES.load(Ordering::SeqCst) == -1 {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            }
        };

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
            wait_cb(core);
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
        wait_cb(core);
        assert_eq!(LAST_RES.load(Ordering::SeqCst), DISCORD_RESULT_OK);
        assert_eq!(LAST_LEN.load(Ordering::SeqCst), 4);

        ((*core).destroy)(core);
    }
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn lobby_and_member_transactions_preserve_metadata_op_order() {
    let _g = crate::test_guard();
    static CREATED_ID: AtomicI64 = AtomicI64::new(0);
    static LAST_RES: AtomicI32 = AtomicI32::new(-1);

    unsafe extern "C" fn on_lobby(_: *mut c_void, res: i32, lobby: *mut DiscordLobby) {
        LAST_RES.store(res, Ordering::SeqCst);
        if res == DISCORD_RESULT_OK && !lobby.is_null() {
            // SAFETY: Non-null `lobby` is valid for the duration of the callback.
            CREATED_ID.store(unsafe { (*lobby).id }, Ordering::SeqCst);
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
        // SAFETY: `params` and `core` are valid stack locals.
        unsafe { create_core(DISCORD_VERSION_3, &mut params, &mut core) },
        DISCORD_RESULT_OK
    );

    // SAFETY: `core` was initialized by `create_core` and is destroyed at the end of this block.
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
    let self_uid = crate::discord::state::discord_user_id(self_peer);
    let other_uid = crate::discord::state::discord_user_id(other_peer);
    assert_eq!(self_uid, crate::discord::state::my_user_id());

    let lid = 5001;
    st.lan_to_discord_lobby.insert("discord-5001".into(), lid);
    st.lobbies.insert(
        lid,
        crate::discord::state::LocalLobby {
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
    let mut pending_accept = Vec::new();
    handle_lan_event(
        &mut st,
        Event::MemberStatus {
            lobby: "discord-5001".into(),
            member: other_peer,
            status: MemberStatus::Disconnected,
        },
        &mut pending_accept,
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
        &mut pending_accept,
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
        // SAFETY: `params` and `core` are valid stack locals.
        unsafe { create_core(DISCORD_VERSION_3, &mut params, &mut core) },
        DISCORD_RESULT_OK
    );

    let tmp = std::env::temp_dir().join(format!("peerparty-discord-null-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let _ = std::fs::create_dir_all(tmp.join("subdir"));
    {
        // SAFETY: `core` was initialized by `create_core` and points to a live `CoreObject`.
        let obj = unsafe { &*core.cast::<CoreObject>() };
        lock_sdk(&obj.state, "discord.test").storage_dir_override = Some(tmp.clone());
    }

    // SAFETY: `core` was initialized by `create_core` and is destroyed at the end of this block.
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

#[test]
fn lobby_send_network_message_requires_lobby_network_and_open_channel() {
    let _g = crate::test_guard();
    static CREATED_ID: AtomicI64 = AtomicI64::new(0);
    static LAST_RES: AtomicI32 = AtomicI32::new(-1);

    unsafe extern "C" fn on_lobby(_: *mut c_void, res: i32, lobby: *mut DiscordLobby) {
        LAST_RES.store(res, Ordering::SeqCst);
        if res == DISCORD_RESULT_OK && !lobby.is_null() {
            // SAFETY: Non-null `lobby` is valid for the duration of the callback.
            CREATED_ID.store(unsafe { (*lobby).id }, Ordering::SeqCst);
        }
    }

    let mut params = DiscordCreateParams::default();
    let mut core: *mut IDiscordCore = std::ptr::null_mut();
    assert_eq!(
        // SAFETY: `params` and `core` are valid stack locals.
        unsafe { create_core(DISCORD_VERSION_3, &mut params, &mut core) },
        DISCORD_RESULT_OK
    );

    // SAFETY: `core` was initialized by `create_core` and is destroyed at the end of this block.
    unsafe {
        let lm = ((*core).get_lobby_manager)(core);
        let mut txn = std::ptr::null_mut();
        assert_eq!(
            ((*lm).get_lobby_create_transaction)(lm, &mut txn),
            DISCORD_RESULT_OK
        );
        CREATED_ID.store(0, Ordering::SeqCst);
        ((*lm).create_lobby)(lm, txn, std::ptr::null_mut(), Some(on_lobby));
        ((*core).run_callbacks)(core);
        let lid = CREATED_ID.load(Ordering::SeqCst);
        assert!(lid > 0);

        let mut payload = b"ping".to_vec();
        // Unknown lobby is rejected.
        assert_eq!(
            ((*lm).send_network_message)(lm, lid + 999, 2, 0, payload.as_mut_ptr(), 4),
            DISCORD_RESULT_NOT_FOUND
        );
        // Known lobby without connect_network is rejected.
        assert_eq!(
            ((*lm).send_network_message)(lm, lid, 2, 0, payload.as_mut_ptr(), 4),
            DISCORD_RESULT_NOT_FOUND
        );
        // Connected network without open_network_channel is rejected.
        assert_eq!(((*lm).connect_network)(lm, lid), DISCORD_RESULT_OK);
        assert_eq!(
            ((*lm).send_network_message)(lm, lid, 2, 0, payload.as_mut_ptr(), 4),
            DISCORD_RESULT_NOT_FOUND
        );
        // Opening channel 1 does not allow sending on channel 0.
        assert_eq!(
            ((*lm).open_network_channel)(lm, lid, 1, true),
            DISCORD_RESULT_OK
        );
        assert_eq!(
            ((*lm).send_network_message)(lm, lid, 2, 0, payload.as_mut_ptr(), 4),
            DISCORD_RESULT_NOT_FOUND
        );

        ((*core).destroy)(core);
    }
}

#[test]
fn lobby_connect_rejects_empty_secret_for_protected_lobby() {
    let _g = crate::test_guard();
    static CREATED_ID: AtomicI64 = AtomicI64::new(0);
    static LAST_RES: AtomicI32 = AtomicI32::new(-1);

    unsafe extern "C" fn on_lobby(_: *mut c_void, res: i32, lobby: *mut DiscordLobby) {
        LAST_RES.store(res, Ordering::SeqCst);
        if res == DISCORD_RESULT_OK && !lobby.is_null() {
            // SAFETY: Non-null `lobby` is valid for the duration of the callback.
            CREATED_ID.store(unsafe { (*lobby).id }, Ordering::SeqCst);
        }
    }

    let mut params = DiscordCreateParams::default();
    let mut core: *mut IDiscordCore = std::ptr::null_mut();
    assert_eq!(
        // SAFETY: `params` and `core` are valid stack locals.
        unsafe { create_core(DISCORD_VERSION_3, &mut params, &mut core) },
        DISCORD_RESULT_OK
    );

    // SAFETY: `core` was initialized by `create_core` and is destroyed at the end of this block.
    unsafe {
        let lm = ((*core).get_lobby_manager)(core);
        let mut txn = std::ptr::null_mut();
        assert_eq!(
            ((*lm).get_lobby_create_transaction)(lm, &mut txn),
            DISCORD_RESULT_OK
        );
        CREATED_ID.store(0, Ordering::SeqCst);
        ((*lm).create_lobby)(lm, txn, std::ptr::null_mut(), Some(on_lobby));
        ((*core).run_callbacks)(core);
        let lid = CREATED_ID.load(Ordering::SeqCst);
        assert!(lid > 0);

        LAST_RES.store(-1, Ordering::SeqCst);
        ((*lm).connect_lobby)(lm, lid, c"".as_ptr(), std::ptr::null_mut(), Some(on_lobby));
        ((*core).run_callbacks)(core);
        assert_eq!(
            LAST_RES.load(Ordering::SeqCst),
            crate::discord::abi::DISCORD_RESULT_INVALID_LOBBY_SECRET
        );

        ((*core).destroy)(core);
    }
}

#[test]
fn can_dispatch_lobby_packet_checks_lobby_membership_and_network() {
    let mut st = State::new(DISCORD_VERSION_3, 42);
    let lid = 7001;
    let member_uid = 100;
    let outsider_uid = 200;

    // Unknown lobby is always rejected.
    assert!(!crate::discord::can_dispatch_lobby_packet(
        &st, lid, member_uid, false
    ));

    st.lobbies.insert(
        lid,
        crate::discord::state::LocalLobby {
            id: lid,
            lan_id: "discord-7001".into(),
            r#type: DISCORD_LOBBY_TYPE_PUBLIC,
            owner_id: member_uid,
            secret: "sec".into(),
            capacity: 4,
            locked: false,
            metadata: Default::default(),
            members: vec![member_uid],
            member_names: Default::default(),
            member_metadata: Default::default(),
            connected: true,
        },
    );

    // Chat allows connected lobby member even without lobby_network_connected.
    assert!(crate::discord::can_dispatch_lobby_packet(
        &st, lid, member_uid, false
    ));
    // Outsider is rejected.
    assert!(!crate::discord::can_dispatch_lobby_packet(
        &st,
        lid,
        outsider_uid,
        false
    ));
    // Network packet requires lobby_network_connected.
    assert!(!crate::discord::can_dispatch_lobby_packet(
        &st, lid, member_uid, true
    ));
    st.lobby_network_connected.insert(lid);
    assert!(crate::discord::can_dispatch_lobby_packet(
        &st, lid, member_uid, true
    ));

    // Disconnected lobby rejects both chat and network packets.
    if let Some(l) = st.lobbies.get_mut(&lid) {
        l.connected = false;
    }
    assert!(!crate::discord::can_dispatch_lobby_packet(
        &st, lid, member_uid, false
    ));
    assert!(!crate::discord::can_dispatch_lobby_packet(
        &st, lid, member_uid, true
    ));
}

#[test]
fn core_chan_request_accepts_only_game_sdk_sockets() {
    let _g = crate::test_guard();
    let mut st = State::new(DISCORD_VERSION_3, 42);
    let mut pending_accept = Vec::new();
    let peer = PeerId([5; 16]);
    for sock in [
        crate::discord::state::SOCK_LOBBY_CHAT,
        crate::discord::state::SOCK_LOBBY_NET,
        crate::discord::state::SOCK_NET,
        "dsoc:dmsg",
        "foreign.socket",
    ] {
        handle_lan_event(
            &mut st,
            Event::ChanRequest {
                peer,
                socket: sock.to_string(),
            },
            &mut pending_accept,
        );
    }
    assert_eq!(
        pending_accept,
        vec![
            (peer, crate::discord::state::SOCK_LOBBY_CHAT.to_string()),
            (peer, crate::discord::state::SOCK_LOBBY_NET.to_string()),
            (peer, crate::discord::state::SOCK_NET.to_string()),
        ]
    );
}
