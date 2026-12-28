use super::dispatch::{
    IN_RUN_CALLBACKS, detour_register, detour_run_frame, detour_unregister, find,
    run_callbacks_by_name, server_run_callbacks_by_name,
};
use super::utils::{polled, take_polled_result, take_result};
use super::*;
use crate::sys::pe::Export;

static COMPLETED_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn take_polled_result_handles_inject_miss_and_completed_hit() {
    let _guard = COMPLETED_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // 1. Direct miss when call is neither in `completed` nor in `inject`.
    let missing = new_call();
    let mut buf = [0u8; 8];
    let mut failed = false;
    // SAFETY: `buf` is an 8-byte stack buffer and `failed` is a valid stack `bool`.
    assert!(!unsafe { take_polled_result(missing, buf.as_mut_ptr().cast(), 8, 1234, &mut failed) });
    assert!(!failed);

    // 2. Miss in `completed`, hit in `inject` with wrong callback stores it and sets `failed`.
    let call_wrong = new_call();
    complete(call_wrong, 1234, vec![5, 6, 7, 8]);
    // SAFETY: `buf` is an 8-byte stack buffer and `failed` is a valid stack `bool`.
    assert!(!unsafe {
        take_polled_result(call_wrong, buf.as_mut_ptr().cast(), 8, 999, &mut failed)
    });
    assert!(failed);
    assert!(
        !crate::sys::lock(&STATE.inject)
            .iter()
            .any(|p| p.call == call_wrong)
    );
    // Subsequent hit in `completed` with matching callback succeeds and removes it.
    // SAFETY: `buf` is an 8-byte stack buffer and `failed` is a valid stack `bool`.
    assert!(unsafe {
        take_polled_result(call_wrong, buf.as_mut_ptr().cast(), 8, 1234, &mut failed)
    });
    assert!(!failed);
    assert_eq!(&buf[..4], &[5, 6, 7, 8]);
    assert!(!polled(call_wrong));

    // 3. Miss in `completed`, hit in `inject` with matching callback delivers directly.
    let call_direct = new_call();
    complete(call_direct, 4321, vec![9, 10, 11, 12]);
    let mut buf2 = [0u8; 8];
    failed = true;
    // SAFETY: `buf2` is an 8-byte stack buffer and `failed` is a valid stack `bool`.
    assert!(unsafe {
        take_polled_result(call_direct, buf2.as_mut_ptr().cast(), 8, 4321, &mut failed)
    });
    assert!(!failed);
    assert_eq!(&buf2[..4], &[9, 10, 11, 12]);
    assert!(!polled(call_direct));
}

#[test]
fn a_polled_call_is_handed_over_once() {
    let _guard = COMPLETED_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let call = new_call();
    complete(call, 1234, vec![1, 2, 3, 4]);
    assert!(polled(call));
    // Moved out of the dispatch queue: no CCallResult gets it as well.
    assert!(
        !crate::sys::lock(&STATE.inject)
            .iter()
            .any(|p| p.call == call)
    );
    let mut buf = [0u8; 8];
    let mut failed = true;
    // Asked for the wrong callback: failed, and still there.
    // SAFETY: `buf` is an 8-byte stack buffer and `failed` is a valid stack `bool`.
    assert!(!unsafe { take_result(call, buf.as_mut_ptr().cast(), 8, 999, &mut failed) });
    assert!(failed);
    // SAFETY: `buf` is an 8-byte stack buffer and `failed` is a valid stack `bool`.
    assert!(unsafe { take_result(call, buf.as_mut_ptr().cast(), 8, 1234, &mut failed) });
    assert!(!failed);
    assert_eq!(&buf[..4], &[1, 2, 3, 4]);
    // Taken: no longer complete.
    assert!(!polled(call));
}

/// Every form of starting Steam's client counts when the by-name log sees it (a DLL
/// sharing one stub between them gets no typed hooks); a game server's start doesn't.
#[test]
fn a_client_start_seen_by_name_counts() {
    for name in [
        "SteamAPI_Init",
        "SteamAPI_InitSafe",
        "SteamAPI_InitFlat",
        "SteamInternal_SteamAPI_Init",
        "SteamAPI_InitAnonymousUser",
    ] {
        assert!(is_client_init(name), "{name}");
    }
    for name in [
        "SteamGameServer_Init",
        "SteamInternal_GameServer_Init",
        "SteamInternal_GameServer_Init_V2",
        "SteamAPI_RunCallbacks",
        "SteamAPI_Init2",
    ] {
        assert!(!is_client_init(name), "{name}");
    }
}

#[test]
fn steam_apis_own_manual_dispatch_inside_run_callbacks_keeps_the_game_classic() {
    // A steam_api whose SteamAPI_RunCallbacks calls its own ManualDispatch_RunFrame:
    // the game still dispatches classically, so PeerParty's callbacks must still go
    // out after SteamAPI_RunCallbacks (no test sets MANUAL; it's the hook's global).
    IN_RUN_CALLBACKS.with(|c| c.set(true));
    // SAFETY: no real detour is armed in unit tests; returns immediately after checking `IN_RUN_CALLBACKS`.
    unsafe { detour_run_frame(1) };
    IN_RUN_CALLBACKS.with(|c| c.set(false));
    assert!(!STATE.atomics.manual.load(Ordering::Relaxed));
}

#[test]
fn shared_folded_exports_are_not_typed_hooked() {
    let exp = |name: &str, addr: usize| Export {
        name: name.into(),
        addr: addr as *const (),
    };
    let exports = vec![
        exp("SteamAPI_Init", 0x1000),
        exp("SteamAPI_InitSafe", 0x1000),
        exp("SteamAPI_ManualDispatch_GetAPICallResult", 0x2000),
        exp("SteamAPI_ISteamApps_BIsAppInstalled", 0x2000),
        exp("SteamAPI_RunCallbacks", 0x3000),
    ];
    let mut out = Typed {
        skip: HashSet::new(),
        hooked: 0,
    };
    // SteamAPI_Init / SteamAPI_InitSafe share an entry point as aliases: hooked once.
    assert_eq!(
        find(&out, &exports, "SteamAPI_Init").map(|e| e.addr as usize),
        Some(0x1000)
    );
    out.skip.insert(0x1000);
    assert!(find(&out, &exports, "SteamAPI_InitSafe").is_none());
    // Unrelated folded exports are skipped so their calls aren't taken for manual dispatch.
    assert!(find(&out, &exports, "SteamAPI_ManualDispatch_GetAPICallResult").is_none());
    // Unique exports are still found.
    assert_eq!(
        find(&out, &exports, "SteamAPI_RunCallbacks").map(|e| e.addr as usize),
        Some(0x3000)
    );
}

/// A steam_api that folded every RunCallbacks export into one body still gets its
/// dispatch hooked there (the body is the dispatch whichever name is called), but not
/// when an unrelated export shares it too.
#[test]
fn folded_run_callbacks_exports_are_one_dispatch() {
    let exp = |name: &str, addr: usize| Export {
        name: name.into(),
        addr: addr as *const (),
    };
    let out = Typed {
        skip: HashSet::new(),
        hooked: 0,
    };
    let folded = vec![
        exp("SteamAPI_RunCallbacks", 0x3000),
        exp("SteamGameServer_RunCallbacks", 0x3000),
        exp("SteamContentServer_RunCallbacks", 0x3000),
        exp("Steam_RunCallbacks", 0x3000),
    ];
    assert_eq!(
        find(&out, &folded, "SteamAPI_RunCallbacks").map(|e| e.addr as usize),
        Some(0x3000)
    );
    let mut shared = folded.clone();
    shared.push(exp("SteamAPI_ISteamApps_BIsAppInstalled", 0x3000));
    assert!(find(&out, &shared, "SteamAPI_RunCallbacks").is_none());
}

/// The by-name answer for the dispatch is only given while the code has no hook, and
/// only for steam_api's dispatch exports.
#[test]
fn dispatch_is_taken_by_name_only_without_a_hook() {
    let exp = |name: &str, addr: usize| Export {
        name: name.into(),
        addr: addr as *const (),
    };
    note_dispatch(&[
        exp("SteamAPI_RunCallbacks", 0x3000),
        exp("SteamGameServer_RunCallbacks", 0x3000),
    ]);
    assert!(!run_callbacks_hooked(), "no test arms the real hook");
    assert_eq!(
        dispatch_swap("SteamAPI_RunCallbacks"),
        Some(run_callbacks_by_name as *const () as usize)
    );
    assert_eq!(
        dispatch_swap("SteamGameServer_RunCallbacks"),
        Some(server_run_callbacks_by_name as *const () as usize)
    );
    assert!(dispatch_swap("SteamAPI_Init").is_none());
    assert!(dispatch_swap("SteamAPI_ISteamFriends_ActivateGameOverlay").is_none());
    note_dispatch(&[]);
    assert!(dispatch_swap("SteamAPI_RunCallbacks").is_none());
    assert!(dispatch_swap("SteamGameServer_RunCallbacks").is_none());
}

#[test]
fn clearing_server_callbacks_leaves_client_ones() {
    const TEST_CLIENT: i32 = 999_001;
    const TEST_SERVER: i32 = 999_002;
    inject(TEST_CLIENT, vec![1]);
    inject_server(TEST_SERVER, vec![2]);
    assert!(clear_server_callbacks() >= 1);
    let q = crate::sys::lock(&STATE.inject);
    assert!(!q.iter().any(|p| p.server && p.id == TEST_SERVER));
    assert!(q.iter().any(|p| !p.server && p.id == TEST_CLIENT));
    drop(q);
    crate::sys::lock(&STATE.inject).retain(|p| p.id != TEST_CLIENT);
}

#[test]
fn callback_state_reset_clears_queues_maps_and_atomics() {
    let state = SteamCallbackState::new();
    state.atomics.client_started.store(true, Ordering::Relaxed);
    state.atomics.manual.store(true, Ordering::Relaxed);
    state.atomics.outstanding_n.store(1, Ordering::Release);
    state
        .atomics
        .run_callbacks_export
        .store(0x1234, Ordering::Relaxed);
    state
        .atomics
        .server_run_callbacks_export
        .store(0x5678, Ordering::Relaxed);
    state.dispatched();
    assert!(state.dispatch_seen().is_some());
    crate::sys::lock(&state.inject).push_back(Pending {
        call: 1,
        id: 42,
        data: vec![7],
        server: false,
        waited: 0,
        at: std::time::Instant::now(),
    });
    crate::sys::lock(&state.completed).insert(1, (42, vec![7]));
    crate::sys::lock(&state.result_objs).insert(1, 0xbeef);
    crate::sys::lock(&state.outstanding).insert(1, vec![9]);
    crate::sys::lock(&state.registered).insert(42, vec![(0xdead, false)]);

    state.reset();

    assert!(!state.atomics.client_started.load(Ordering::Relaxed));
    assert!(!state.atomics.manual.load(Ordering::Relaxed));
    assert_eq!(state.atomics.outstanding_n.load(Ordering::Acquire), 0);
    assert_eq!(
        state.atomics.run_callbacks_export.load(Ordering::Relaxed),
        0
    );
    assert_eq!(
        state
            .atomics
            .server_run_callbacks_export
            .load(Ordering::Relaxed),
        0
    );
    assert!(state.dispatch_seen().is_none());
    assert!(crate::sys::lock(&state.inject).is_empty());
    assert!(crate::sys::lock(&state.completed).is_empty());
    assert!(crate::sys::lock(&state.result_objs).is_empty());
    assert!(crate::sys::lock(&state.outstanding).is_empty());
    assert!(crate::sys::lock(&state.registered).is_empty());
}

#[test]
fn sdk_state_lock_order_tracks_and_releases_cleanly() {
    use crate::sys::lock_order::{LockLevel, assert_no_locks_held, held_depth, is_held};
    assert_eq!(held_depth(), 0);
    {
        let _g = lock_sdk(&STATE.registered, "steam.registered");
        assert_eq!(held_depth(), 1);
        assert!(is_held(LockLevel::SdkState));
    }
    assert_eq!(held_depth(), 0);
    assert_no_locks_held("after_sdk_state_drop");
}

#[test]
#[should_panic(expected = "lock reentrancy")]
fn sdk_state_rejects_same_level_reentrancy() {
    let _g1 = lock_sdk(&STATE.registered, "steam.registered");
    let _g2 = lock_sdk(&STATE.result_objs, "steam.result_objs");
}

#[test]
#[should_panic(expected = "lock-order inversion")]
fn sdk_state_rejects_lower_level_acquisition() {
    use crate::sys::lock_order::{LockLevel, enter};
    let _g = lock_sdk(&STATE.registered, "steam.registered");
    let _lower = enter(LockLevel::Window, "test.window");
}

#[test]
#[should_panic(expected = "callout under lock")]
fn sdk_state_rejects_callout_under_lock() {
    let _g = lock_sdk(&STATE.registered, "steam.registered");
    crate::sys::lock_order::assert_no_locks_held("test.detour_arm");
}

#[test]
fn completed_call_results_evict_oldest_at_cap() {
    let _guard = COMPLETED_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let base = 0x5050_FFFF_0000_0000u64;
    for i in 0..(MAX_COMPLETED as u64 + 8) {
        store_completed(base + i, 500, vec![i as u8]);
    }
    let mut completed = crate::sys::lock(&STATE.completed);
    assert!(completed.len() <= MAX_COMPLETED);
    assert!(completed.contains_key(&(base + MAX_COMPLETED as u64 + 7)));
    for i in 0..(MAX_COMPLETED as u64 + 8) {
        completed.remove(&(base + i));
    }
}

#[test]
fn duplicate_register_callback_deduplicates_per_id() {
    #[repr(C)]
    struct FakeCallback {
        vtable: usize,
        flags: u8,
    }
    let mut cb = FakeCallback {
        vtable: 0,
        flags: 0,
    };
    let ptr = &raw mut cb;
    let obj = ptr as usize;
    let id = 990_001;
    // SAFETY: `cb` is a live `#[repr(C)]` struct with readable `flags` at offset `size_of::<usize>()`.
    unsafe {
        detour_register(obj, id);
        detour_register(obj, id);
    }
    {
        let reg = lock_sdk(&STATE.registered, "steam.registered");
        assert_eq!(reg.get(&id).map(Vec::as_slice), Some(&[(obj, false)][..]));
    }
    // SAFETY: `ptr` points to live stack variable `cb` and `detour_register` only reads `flags`.
    unsafe {
        (*ptr).flags = 2;
        detour_register(obj, id);
    }
    {
        let reg = lock_sdk(&STATE.registered, "steam.registered");
        assert_eq!(reg.get(&id).map(Vec::as_slice), Some(&[(obj, true)][..]));
    }
    // SAFETY: removes `obj` from `STATE.registered` with no detour armed.
    unsafe { detour_unregister(obj) };
    assert!(
        lock_sdk(&STATE.registered, "steam.registered")
            .get(&id)
            .is_none_or(Vec::is_empty)
    );
}
