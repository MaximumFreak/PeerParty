use super::*;

#[test]
fn xinput_reads_rest_while_the_overlay_shows() {
    let _turn = crate::overlay::test_turn();
    let _reset = PolicyReset;
    load("xinput1_4.dll");
    hook_xinput("xinput1_4.dll");
    let m = module("xinput1_4.dll").unwrap();
    // SAFETY: `XInputGetState` in `xinput1_4.dll` uses the `GetState` system ABI signature.
    let get: GetState =
        unsafe { std::mem::transmute(proc_addr(m, c"XInputGetState".as_ptr().cast()).unwrap()) };
    // Also test Virtual mode regardless of physical pad presence.
    let vpad = VirtualPad {
        connected: true,
        buttons: 0x2000,
        thumb_lx: 10000,
        packet_number: 9,
        ..Default::default()
    };
    *test_policy().lock() = Some(Policy::Virtual(InputSnapshot {
        mode: InputMode::Virtual,
        pad: vpad,
        ..Default::default()
    }));
    let mut s = [0u8; 16];
    // SAFETY: `s` is a valid 16-byte writable `XINPUT_STATE` buffer.
    assert_eq!(unsafe { get(0, s.as_mut_ptr()) }, 0);
    assert_eq!(u32::from_le_bytes(s[0..4].try_into().unwrap()), 9);
    assert_eq!(u16::from_le_bytes(s[4..6].try_into().unwrap()), 0x2000);
    assert_eq!(
        // SAFETY: `s` is a valid 16-byte writable `XINPUT_STATE` buffer.
        unsafe { get(1, s.as_mut_ptr()) },
        ERROR_DEVICE_NOT_CONNECTED,
        "slots 1..3 hidden"
    );
    *test_policy().lock() = None;

    let mut s = [0xAAu8; 16];
    // SAFETY: `s` is a valid 16-byte writable `XINPUT_STATE` buffer.
    if unsafe { get(0, s.as_mut_ptr()) } != 0 {
        eprintln!("no XInput pad in slot 0: physical BlockAll check skipped");
        return;
    }
    crate::overlay::set_visible_for_test(true);
    let before = GLOBALS.overlay_hold.held_xinput.load(Ordering::Relaxed);
    let mut s = [0xAAu8; 16];
    // SAFETY: `s` is a valid 16-byte writable `XINPUT_STATE` buffer.
    let rc = unsafe { get(0, s.as_mut_ptr()) };
    crate::overlay::set_visible_for_test(false);
    assert_eq!(rc, 0);
    assert_eq!(
        &s[4..16],
        &[0u8; 12],
        "buttons, triggers and sticks at rest"
    );
    assert!(GLOBALS.overlay_hold.held_xinput.load(Ordering::Relaxed) > before);
}

#[test]
fn focus_gain_suppresses_only_mouse_buttons_and_nests() {
    assert!(!suppress_mouse_button(0x01));
    {
        let _g1 = suppress_focus_click_buttons();
        for vk in [0x01, 0x02, 0x04, 0x05, 0x06] {
            assert!(
                suppress_mouse_button(vk),
                "mouse vk 0x{vk:x} suppressed during focus gain"
            );
        }
        assert!(!suppress_mouse_button(0x10), "keyboard shift unaffected");
        assert!(!suppress_mouse_button(0x41), "keyboard A unaffected");
        {
            let _g2 = suppress_focus_click_buttons();
            assert!(suppress_mouse_button(0x01));
        }
        assert!(suppress_mouse_button(0x01), "outer guard still active");
    }
    assert!(!suppress_mouse_button(0x01), "restored after drop");
}

#[test]
fn steam_input_native_mode_and_xinput_capabilities_ex() {
    let _turn = crate::overlay::test_turn();
    let _reset = PolicyReset;
    let snap = |connected, xinput_slot| InputSnapshot {
        mode: InputMode::Virtual,
        pad: VirtualPad {
            connected,
            xinput_slot,
            ..Default::default()
        },
        ..Default::default()
    };
    // XInput slot match vs native action mode (`-1`) fallback by connected handle index.
    *test_policy().lock() = Some(Policy::Virtual(snap(true, Some(1))));
    let handles = [0x101u64, 0x102u64, 0x103u64];
    assert!(!steam_input_held(0x102, |_| Some(1), || handles.to_vec()));
    assert!(steam_input_held(0x101, |_| Some(0), || handles.to_vec()));
    // Native Steam Input (`-1`): selects handles[1] instead of blocking all controllers.
    assert!(!steam_input_held(0x102, |_| Some(-1), || handles.to_vec()));
    assert!(steam_input_held(0x101, |_| Some(-1), || handles.to_vec()));
    assert!(steam_input_visible(0x102, |_| Some(-1), &handles));
    assert!(!steam_input_visible(0x101, |_| Some(-1), &handles));
    // Disconnected seat hides and holds all Steam Input handles.
    *test_policy().lock() = Some(Policy::Virtual(snap(false, None)));
    assert!(steam_input_held(0x101, |_| Some(-1), || handles.to_vec()));
    assert!(!steam_input_visible(0x101, |_| Some(-1), &handles));
    // XInputGetCapabilitiesEx (ordinal 108) routes virtual pad on 0 and hides 1..3.
    load("xinput1_4.dll");
    hook_xinput("xinput1_4.dll");
    let m = module("xinput1_4.dll").unwrap();
    if let Some(a) = proc_addr(m, 108 as *const u8) {
        // SAFETY: ordinal 108 in `xinput1_4.dll` is `XInputGetCapabilitiesEx`, matching `GetCapabilitiesEx`.
        let caps_ex: GetCapabilitiesEx = unsafe { std::mem::transmute(a) };
        *test_policy().lock() = Some(Policy::Virtual(snap(true, None)));
        let mut out = [0u8; 32];
        // SAFETY: `out` is a valid 32-byte writable `XINPUT_CAPABILITIES_EX` buffer.
        assert_eq!(unsafe { caps_ex(1, 0, 0, out.as_mut_ptr()) }, 0);
        assert_eq!(u16::from_le_bytes([out[20], out[21]]), 0x045E);
        assert_eq!(u16::from_le_bytes([out[22], out[23]]), 0x028E);
        assert_eq!(
            // SAFETY: `out` is a valid 32-byte writable `XINPUT_CAPABILITIES_EX` buffer.
            unsafe { caps_ex(1, 1, 0, out.as_mut_ptr()) },
            ERROR_DEVICE_NOT_CONNECTED
        );
    }
    *test_policy().lock() = None;
}

#[test]
fn seat_change_classification_and_caps_log_tags() {
    assert_eq!(
        classify_seat_change((false, 0, 0), (true, 1, 0x10)),
        (true, false)
    );
    assert_eq!(
        classify_seat_change((true, 1, 0x10), (false, 0, 0)),
        (false, true)
    );
    assert_eq!(
        classify_seat_change((false, 0, 0), (false, 0, 0)),
        (false, true)
    );
    assert_eq!(
        classify_seat_change((true, 1, 0x10), (true, 2, 0x20)),
        (true, true)
    );
    assert_eq!(
        classify_seat_change((true, 0, 0x10), (true, 0, 0x20)),
        (true, true)
    );
    assert_eq!(
        classify_seat_change((true, 1, 0), (true, 1, 0x10)),
        (true, false)
    );
    assert_eq!(
        classify_seat_change((true, 1, 0x10), (true, 1, 0x10)),
        (true, false)
    );
    assert_ne!(
        caps_log_tag(Route::Absent, ERROR_DEVICE_NOT_CONNECTED),
        caps_log_tag(Route::Real(0), 0)
    );
    assert_ne!(
        caps_log_tag(Route::Real(0), 0),
        caps_log_tag(Route::Real(1), 0)
    );
    assert_ne!(
        caps_log_tag(Route::Real(0), 0),
        caps_log_tag(Route::Virtual, 0)
    );
    assert_ne!(
        caps_log_tag(Route::Virtual, 0),
        caps_log_tag(Route::Standby, 0)
    );
}

#[test]
fn route_standby_transitions_and_ig_anchor_selection() {
    let mut standby_snap = InputSnapshot {
        mode: InputMode::Virtual,
        flags: peerparty_protocol::input_shm::INPUT_FLAG_PAD_STANDBY,
        ..Default::default()
    };
    assert_eq!(route_with(0, &standby_snap, 0), Route::Standby);
    assert_eq!(
        route_with(1, &standby_snap, 0),
        Route::Absent,
        "Standby only anchors port 0"
    );

    // Transition Standby -> Real XInput slot 1.
    standby_snap.pad = VirtualPad {
        connected: true,
        xinput_slot: Some(1),
        ..Default::default()
    };
    assert_eq!(route_with(0, &standby_snap, 0), Route::Real(1));

    // Transition Standby -> Native HID controller yields XInput once own_hid matches.
    standby_snap.pad = VirtualPad {
        connected: true,
        xinput_slot: None,
        hid_key: 0x1234,
        ..Default::default()
    };
    assert_eq!(route_with(0, &standby_snap, 0), Route::Virtual);
    assert_eq!(route_with(0, &standby_snap, 0x1234), Route::Absent);

    // Without standby flag, unseated port 0 is Absent.
    let plain = InputSnapshot {
        mode: InputMode::Virtual,
        ..Default::default()
    };
    assert_eq!(route_with(0, &plain, 0), Route::Absent);

    // Anchor selection prefers `&IG_00` over `&IG_01` and unindexed `&IG_`.
    assert_eq!(
        pick_standby_ig_anchor(&[(0x20, Some(1)), (0x10, Some(0)), (0x30, None)]),
        Some(0x10)
    );
    assert_eq!(
        pick_standby_ig_anchor(&[(0x30, None), (0x20, Some(2))]),
        Some(0x20)
    );
    assert_eq!(pick_standby_ig_anchor(&[]), None);
}

#[test]
fn wgi_installs_with_a_pad() {
    load("Windows.Gaming.Input.dll");
    wgi::install();
    // Its hooks go in on another thread: up to 1.5 s for both, no longer than needed.
    let until = std::time::Instant::now() + std::time::Duration::from_millis(1500);
    while wgi::hooked() < 2 && std::time::Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    eprintln!("Windows.Gaming.Input: {} hooked", wgi::hooked());
}

#[test]
fn overlay_hotkey_mask_suppresses_claimed_shift_chords_only() {
    let _turn = crate::overlay::test_turn();
    set_overlay_hotkeys(&[0x09, 0x72]); // VK_TAB, VK_F3
    assert!(suppress_key_state_hotkey(0x09, || true));
    assert!(suppress_key_state_hotkey(0x72, || true));
    assert!(
        !suppress_key_state_hotkey(0x09, || false),
        "plain Tab passes"
    );
    assert!(
        !suppress_key_state_hotkey(0x10, || panic!(
            "shift probe must not run for unclaimed key"
        )),
        "Shift itself passes"
    );
    assert!(
        !suppress_key_state_hotkey(0x41, || panic!(
            "shift probe must not run for unclaimed key"
        )),
        "unclaimed Shift+A passes"
    );

    // Raw Input: press with Shift down is dropped, matching release is dropped even if
    // Shift was released first, and a subsequent plain Tab press/release passes.
    assert!(suppress_raw_keyboard_hotkey(0x09, false, || true));
    assert!(suppress_raw_keyboard_hotkey(0x09, true, || panic!(
        "shift probe must not run on key release"
    )));
    assert!(!suppress_raw_keyboard_hotkey(0x09, true, || panic!(
        "shift probe must not run on key release"
    )));
    assert!(!suppress_raw_keyboard_hotkey(0x09, false, || false));
    assert!(!suppress_raw_keyboard_hotkey(0x41, false, || panic!(
        "shift probe must not run for unclaimed key"
    )));

    // Clearing hotkeys restores pass-through immediately without probing Shift.
    set_overlay_hotkeys(&[]);
    assert!(!suppress_key_state_hotkey(0x09, || panic!(
        "shift probe must not run when hotkeys are empty"
    )));
    assert!(!suppress_raw_keyboard_hotkey(0x09, false, || panic!(
        "shift probe must not run when hotkeys are empty"
    )));
}

#[test]
fn note_seat_snap_preserves_standby_flag_for_block_all() {
    let _turn = crate::overlay::test_turn();
    let standby_snap = InputSnapshot {
        mode: InputMode::Virtual,
        flags: peerparty_protocol::input_shm::INPUT_FLAG_PAD_STANDBY,
        ..Default::default()
    };
    note_seat_snap(&standby_snap, standby_snap.flags);
    assert_eq!(
        SEAT.flags.load(Ordering::Relaxed),
        peerparty_protocol::input_shm::INPUT_FLAG_PAD_STANDBY
    );

    let active_snap = InputSnapshot {
        mode: InputMode::Virtual,
        flags: 0,
        pad: VirtualPad {
            connected: true,
            xinput_slot: None,
            hid_key: 0,
            ..Default::default()
        },
        ..Default::default()
    };
    note_seat_snap(&active_snap, active_snap.flags);
    assert_eq!(SEAT.flags.load(Ordering::Relaxed), 0);
}

#[test]
fn typed_state_structs_track_and_drain_diagnostics() {
    let _turn = crate::overlay::test_turn();
    let usage = state::InputApiUsage::new();
    assert!(!usage.xinput.load(Ordering::Relaxed));
    assert!(!usage.steam_input.load(Ordering::Relaxed));
    usage.xinput.store(true, Ordering::Relaxed);
    assert!(usage.xinput.load(Ordering::Relaxed));
    assert!(!usage.raw_hid.load(Ordering::Relaxed));

    let xi = state::XInputRuntimeState::new();
    xi.calls.store(10, Ordering::Relaxed);
    xi.ok.store(7, Ordering::Relaxed);
    xi.err.store(1, Ordering::Relaxed);
    xi.active.store(3, Ordering::Relaxed);
    xi.absent.store(2, Ordering::Relaxed);
    xi.standby.store(4, Ordering::Relaxed);
    xi.reentrant.store(1, Ordering::Relaxed);
    xi.absent_by_pad[2].store(5, Ordering::Relaxed);
    let diag = xi.take_diagnostics();
    assert_eq!(
        (
            diag.calls,
            diag.ok,
            diag.err,
            diag.active,
            diag.absent,
            diag.standby,
            diag.reentrant,
            diag.absent_by_pad,
        ),
        (10, 7, 1, 3, 2, 4, 1, [0, 0, 5, 0])
    );
    let after = xi.take_diagnostics();
    assert_eq!(after.calls, 0);
    assert_eq!(after.absent_by_pad, [0, 0, 0, 0]);

    let raw = state::RawCounters::new();
    raw.raw_hid_kept.store(6, Ordering::Relaxed);
    raw.raw_hid_dropped.store(2, Ordering::Relaxed);
    raw.raw_list_probes.store(3, Ordering::Relaxed);
    raw.winmm_probes.store(4, Ordering::Relaxed);
    raw.standby_raw_handle.store(0x1234, Ordering::Relaxed);
    assert_eq!(raw.take_diagnostics(), (6, 2, 3, 4));
    assert_eq!(raw.take_diagnostics(), (0, 0, 0, 0));
    assert_eq!(raw.clear_standby_handle(), 0x1234);
    assert_eq!(raw.clear_standby_handle(), 0);
}

#[test]
fn reset_transient_state_clears_all_overlay_and_session_latches() {
    let _turn = crate::overlay::test_turn();
    let _gi_turn = GAMEINPUT_TESTS.lock();

    // Populate overlay hold/reached counters & edge detectors.
    GLOBALS.overlay_hold.held_xinput.store(3, Ordering::Relaxed);
    GLOBALS.overlay_hold.held_raw.store(4, Ordering::Relaxed);
    GLOBALS
        .overlay_hold
        .held_raw_keys
        .store(5, Ordering::Relaxed);
    GLOBALS
        .overlay_hold
        .held_raw_mouse
        .store(6, Ordering::Relaxed);
    GLOBALS
        .overlay_hold
        .reached_raw_keys
        .store(7, Ordering::Relaxed);
    GLOBALS
        .overlay_hold
        .reached_raw_mouse
        .store(8, Ordering::Relaxed);
    GLOBALS
        .overlay_hold
        .reached_keys
        .store(9, Ordering::Relaxed);
    GLOBALS
        .overlay_hold
        .reached_cursor
        .store(10, Ordering::Relaxed);
    GLOBALS.overlay_hold.key_seen_up[0][0x41].store(true, Ordering::Relaxed);
    GLOBALS
        .overlay_hold
        .reached_cursor_at
        .store(0x0001_0002, Ordering::Relaxed);

    // Populate overlay hotkey config + suppression latches.
    set_overlay_hotkeys(&[0x09]);
    assert!(suppress_raw_keyboard_hotkey(0x09, false, || true));
    assert!(GLOBALS.overlay_hotkeys.suppress_msg(0x0100, 0x09, || true));

    // Populate virtual KBM down/toggle and last cursor state.
    kbm::KBM_STATE.async_down[0x57].store(true, Ordering::Relaxed);
    kbm::KBM_STATE.state_down[0x57].store(true, Ordering::Relaxed);
    kbm::KBM_STATE.toggled[0x57].store(true, Ordering::Relaxed);
    remember_cursor(120, 240);

    // Populate seat transient state.
    SEAT.shm_pad_held.store(true, Ordering::Relaxed);
    SEAT.opening.store(0x1000, Ordering::Relaxed);
    SEAT.opening_first_ms.store(99, Ordering::Relaxed);
    SEAT.opening_reads.store(2, Ordering::Relaxed);

    // Populate XInput fallback/standby latches & Raw standby handle.
    GLOBALS.xinput.use_shm[0].store(true, Ordering::Relaxed);
    GLOBALS.xinput.phys_use_shm[1].store(true, Ordering::Relaxed);
    GLOBALS.xinput.shm_pkt_offset[0].store(42, Ordering::Relaxed);
    GLOBALS.xinput.dead_since_ms[0].store(1234, Ordering::Relaxed);
    GLOBALS.xinput.was_standby.store(true, Ordering::Relaxed);
    GLOBALS.xinput.last_pkt[0].store(77, Ordering::Relaxed);
    GLOBALS
        .xinput
        .rumble_active
        .store(0b0101, Ordering::Relaxed);
    GLOBALS
        .raw_counters
        .standby_raw_handle
        .store(0x5555, Ordering::Relaxed);
    device::set_standby_anchor(Some(device::Hid {
        vid: 0x045e,
        pid: 0x028e,
        key: 0,
        inst: 0x1001,
        controller: true,
    }));

    // Single centralized reset boundary.
    let epoch_before = GLOBALS.session.reset_epoch();
    reset_transient_state();
    assert_eq!(GLOBALS.session.reset_epoch(), epoch_before + 1);

    assert_eq!(GLOBALS.overlay_hold.take_held(), (0, 0, 0, 0));
    assert_eq!(GLOBALS.overlay_hold.take_reached(), (0, 0, 0, 0));
    assert!(!GLOBALS.overlay_hold.key_seen_up[0][0x41].load(Ordering::Relaxed));
    assert_eq!(
        GLOBALS
            .overlay_hold
            .reached_cursor_at
            .load(Ordering::Relaxed),
        u64::MAX
    );

    // Configured hotkeys stay claimed, while key-down suppression latches are cleared.
    assert!(is_overlay_hotkey(0x09));
    assert!(!suppress_raw_keyboard_hotkey(0x09, true, || false));
    assert!(!GLOBALS.overlay_hotkeys.suppress_msg(0x0101, 0x09, || false));
    set_overlay_hotkeys(&[]);

    assert!(!kbm::KBM_STATE.async_down[0x57].load(Ordering::Relaxed));
    assert!(!kbm::KBM_STATE.state_down[0x57].load(Ordering::Relaxed));
    assert!(!kbm::KBM_STATE.toggled[0x57].load(Ordering::Relaxed));
    assert_eq!(kbm::KBM_STATE.last_cursor.load(Ordering::Relaxed), u64::MAX);

    assert!(!SEAT.shm_pad_held.load(Ordering::Relaxed));
    assert_eq!(SEAT.opening.load(Ordering::Relaxed), 0);
    assert_eq!(SEAT.opening_first_ms.load(Ordering::Relaxed), 0);
    assert_eq!(SEAT.opening_reads.load(Ordering::Relaxed), 0);

    assert!(!GLOBALS.xinput.use_shm[0].load(Ordering::Relaxed));
    assert!(!GLOBALS.xinput.phys_use_shm[1].load(Ordering::Relaxed));
    assert_eq!(GLOBALS.xinput.shm_pkt_offset[0].load(Ordering::Relaxed), 0);
    assert_eq!(GLOBALS.xinput.dead_since_ms[0].load(Ordering::Relaxed), 0);
    assert!(!GLOBALS.xinput.was_standby.load(Ordering::Relaxed));
    assert_eq!(GLOBALS.xinput.last_pkt[0].load(Ordering::Relaxed), 0);
    assert_eq!(GLOBALS.xinput.rumble_active.load(Ordering::Relaxed), 0);
    assert_eq!(
        GLOBALS
            .raw_counters
            .standby_raw_handle
            .load(Ordering::Relaxed),
        0
    );
    assert!(device::standby_anchor().is_none());
}

#[test]
fn session_lifecycle_only_resets_transient_state_on_new_generation_or_detach() {
    let lifecycle = SessionLifecycle::new();
    let kbm = kbm::KbmState::new();
    let mut reset = 0u32;
    let mut installed = 0u32;

    assert!(!lifecycle.is_active());
    assert_eq!(lifecycle.shm_generation(), 0);
    assert_eq!(lifecycle.reset_epoch(), 0);

    // Failed attach must not activate, reset, or install.
    assert!(!lifecycle.on_attach(shm::AttachOutcome::Failed, || reset += 1, || installed += 1,));
    assert!(!lifecycle.is_active());
    assert_eq!((reset, installed), (0, 0));

    // Initial attach (0 -> 1) resets transient state once and installs hooks.
    assert!(lifecycle.on_attach(
        shm::AttachOutcome::AttachedNew { generation: 1 },
        || {
            kbm.reset_transient();
            reset += 1;
        },
        || installed += 1,
    ));
    assert!(lifecycle.is_active());
    assert_eq!(lifecycle.shm_generation(), 1);
    assert_eq!(lifecycle.reset_epoch(), 1);
    assert_eq!((reset, installed), (1, 1));

    // Simulate live KBM cursor & held key state during generation 1.
    kbm.async_down[0x57].store(true, Ordering::Relaxed);
    kbm.last_cursor.store(0x00F0_0078, Ordering::Relaxed);

    // Idempotent re-attach of generation 1 (e.g. HostMsg::InputShm matching PEERPARTY_INPUT_SHM
    // or IPC reconnect) must still ensure hooks are installed without wiping live KBM state.
    assert!(!lifecycle.on_attach(
        shm::AttachOutcome::AlreadyAttached { generation: 1 },
        || {
            kbm.reset_transient();
            reset += 1;
        },
        || installed += 1,
    ));
    assert_eq!(lifecycle.shm_generation(), 1);
    assert_eq!(lifecycle.reset_epoch(), 1);
    assert_eq!((reset, installed), (1, 2));
    assert!(kbm.async_down[0x57].load(Ordering::Relaxed));
    assert_eq!(kbm.last_cursor.load(Ordering::Relaxed), 0x00F0_0078);

    // Attaching a genuinely new SHM generation (1 -> 2) deterministically wipes transient state.
    assert!(lifecycle.on_attach(
        shm::AttachOutcome::AttachedNew { generation: 2 },
        || {
            kbm.reset_transient();
            reset += 1;
        },
        || installed += 1,
    ));
    assert_eq!(lifecycle.shm_generation(), 2);
    assert_eq!(lifecycle.reset_epoch(), 2);
    assert_eq!((reset, installed), (2, 3));
    assert!(!kbm.async_down[0x57].load(Ordering::Relaxed));
    assert_eq!(kbm.last_cursor.load(Ordering::Relaxed), u64::MAX);

    // Explicit detach (1 -> 0) resets transient state once; repeated detach is a no-op.
    kbm.async_down[0x41].store(true, Ordering::Relaxed);
    assert!(lifecycle.on_detach(|| {
        kbm.reset_transient();
        reset += 1;
    }));
    assert!(!lifecycle.is_active());
    assert_eq!(lifecycle.shm_generation(), 0);
    assert_eq!(lifecycle.reset_epoch(), 3);
    assert_eq!(reset, 3);
    assert!(!kbm.async_down[0x41].load(Ordering::Relaxed));

    assert!(!lifecycle.on_detach(|| reset += 1));
    assert_eq!(reset, 3);
}

#[test]
fn session_lifecycle_handles_concurrent_already_attached_and_stale_generation() {
    let lifecycle = SessionLifecycle::new();
    let mut reset = 0u32;
    let mut installed = 0u32;

    // Race at startup: an idempotent AlreadyAttached(1) reaching on_attach before
    // AttachedNew(1) must not advance shm_generation and suppress the initial reset.
    assert!(!lifecycle.on_attach(
        shm::AttachOutcome::AlreadyAttached { generation: 1 },
        || reset += 1,
        || installed += 1,
    ));
    assert_eq!(lifecycle.shm_generation(), 0);
    assert_eq!((reset, installed), (0, 1));

    assert!(lifecycle.on_attach(
        shm::AttachOutcome::AttachedNew { generation: 1 },
        || reset += 1,
        || installed += 1,
    ));
    assert_eq!(lifecycle.shm_generation(), 1);
    assert_eq!(lifecycle.reset_epoch(), 1);
    assert_eq!((reset, installed), (1, 2));

    // Out-of-order AttachedNew(3) followed by stale AttachedNew(2) must stay monotonic
    // at generation 3 and must not trigger a stale reset.
    assert!(lifecycle.on_attach(
        shm::AttachOutcome::AttachedNew { generation: 3 },
        || reset += 1,
        || installed += 1,
    ));
    assert_eq!(lifecycle.shm_generation(), 3);
    assert_eq!(lifecycle.reset_epoch(), 2);
    assert_eq!((reset, installed), (2, 3));

    assert!(!lifecycle.on_attach(
        shm::AttachOutcome::AttachedNew { generation: 2 },
        || reset += 1,
        || installed += 1,
    ));
    assert_eq!(lifecycle.shm_generation(), 3);
    assert_eq!(lifecycle.reset_epoch(), 2);
    assert_eq!((reset, installed), (2, 4));
}

#[test]
fn detour_slot_and_slots_unarmed_fallbacks_never_panic() {
    type DummyFn = unsafe extern "system" fn(u32) -> i32;
    unsafe extern "system" fn dummy(_: u32) -> i32 {
        1
    }

    let slot: DetourSlot<DummyFn> = DetourSlot::new();
    assert!(!slot.is_armed());
    assert!(slot.get().is_none());
    assert_eq!(slot.call_or(-7, |_| 1), -7);
    assert_eq!(slot.call_or_default(|_| 42), 0);
    // Null target address is safely rejected by `try_arm_at` without arming.
    assert_eq!(arm_detour(&slot, 0, dummy as DummyFn, "test::null"), 0);
    assert!(!slot.is_armed());

    let slots: Slots<DummyFn, 2> = Slots::new();
    assert!(
        slots
            .hooks
            .iter()
            .all(|h| !h.is_armed() && h.get().is_none())
    );
}

#[cfg(debug_assertions)]
#[test]
fn lock_state_tracks_video_input_level_and_releases_on_drop() {
    let m = Mutex::new("input.test.m", 123u32);
    assert!(!crate::sys::lock_order::is_held(LockLevel::Input));
    {
        let mut g = lock_state(&m, "test::state");
        assert!(crate::sys::lock_order::is_held(LockLevel::Input));
        *g = 456;
    }
    assert!(!crate::sys::lock_order::is_held(LockLevel::Input));
    assert_eq!(*m.lock(), 456);
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "lock reentrancy")]
fn lock_state_rejects_same_level_reentrancy() {
    let a = Mutex::new("input.test.a", 1u32);
    let b = Mutex::new("input.test.b", 2u32);
    let _ga = lock_state(&a, "test::outer");
    let _gb = lock_state(&b, "test::inner");
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "callout under lock")]
fn lock_state_rejects_callout_under_lock() {
    let m = Mutex::new("input.test.m", 1u32);
    let _g = lock_state(&m, "test::held");
    crate::sys::lock_order::assert_no_locks_held("test::callout");
}

#[cfg(windows)]
#[test]
fn last_error_guard_preserves_thread_last_error() {
    use windows_sys::Win32::Foundation::{GetLastError, SetLastError};

    // SAFETY: `SetLastError` and `GetLastError` only read/write the calling thread's TLS error slot.
    unsafe { SetLastError(0x1337) };
    {
        let guard = crate::sys::win::LastErrorGuard::new();
        assert_eq!(guard.saved(), 0x1337);
        // SAFETY: `SetLastError` only writes the calling thread's TLS error slot.
        unsafe { SetLastError(0xBEEF) };
    }
    // SAFETY: `GetLastError` only reads the calling thread's TLS error slot.
    assert_eq!(unsafe { GetLastError() }, 0x1337);
}

#[test]
fn block_all_packet_number_bumps_once_and_avoids_return_collision() {
    use std::sync::atomic::AtomicU8;

    let last_pkt = AtomicU32::new(41);
    let bump = AtomicU8::new(0);
    let offset = AtomicU32::new(0);

    // First blocked poll advances dwPacketNumber so packet-gated games read rest state.
    let rest_pkt = block_all_packet_number(&last_pkt, &bump, None);
    assert_eq!(rest_pkt, 42);
    // Subsequent blocked polls keep the latched packet number stable.
    assert_eq!(block_all_packet_number(&last_pkt, &bump, None), 42);

    // Leaving BlockAll advances the port offset past the bumped rest packet so neither
    // a held button (raw=41) nor the very next press (raw=42) collides with rest_pkt (42).
    leave_block_all(&bump, &offset);
    assert_eq!(offset.load(Ordering::Relaxed), 2);
    assert_ne!(41u32.wrapping_add(offset.load(Ordering::Relaxed)), rest_pkt);
    assert_ne!(42u32.wrapping_add(offset.load(Ordering::Relaxed)), rest_pkt);
    // Repeated leave_block_all while inactive is a no-op.
    leave_block_all(&bump, &offset);
    assert_eq!(offset.load(Ordering::Relaxed), 2);

    // u32::MAX wraparound skips 0 (rest_pkt == 1) and leaves an offset of +3 so
    // raw=u32::MAX -> 2 and raw=0 -> 3 both stay distinct from rest_pkt (1).
    let wrap_pkt = AtomicU32::new(u32::MAX);
    let wrap_bump = AtomicU8::new(0);
    let wrap_offset = AtomicU32::new(0);
    assert_eq!(block_all_packet_number(&wrap_pkt, &wrap_bump, None), 1);
    leave_block_all(&wrap_bump, &wrap_offset);
    assert_eq!(wrap_offset.load(Ordering::Relaxed), 3);
    assert_eq!(
        u32::MAX.wrapping_add(wrap_offset.load(Ordering::Relaxed)),
        2
    );
    assert_eq!(0u32.wrapping_add(wrap_offset.load(Ordering::Relaxed)), 3);

    // Cold PassThrough entry (last_pkt == 0) uses the real pad's current packet number.
    let cold_pkt = AtomicU32::new(0);
    let cold_bump = AtomicU8::new(0);
    let cold_offset = AtomicU32::new(0);
    assert_eq!(block_all_packet_number(&cold_pkt, &cold_bump, Some(7)), 8);
    assert_eq!(block_all_packet_number(&cold_pkt, &cold_bump, Some(7)), 8);
    leave_block_all(&cold_bump, &cold_offset);
    assert_eq!(8u32.wrapping_add(cold_offset.load(Ordering::Relaxed)), 10);
}

#[test]
fn xinput_unowned_rumble_mask_tracks_seat_swaps_and_disconnects() {
    use xinput::{owned_xinput_mask, unowned_rumble_mask};

    let pad = |slot: Option<u8>, connected: bool| VirtualPad {
        connected,
        xinput_slot: slot,
        ..Default::default()
    };

    // Single pad on slot 1: only slot 1 is owned.
    let mut snap = InputSnapshot {
        pad: pad(Some(1), true),
        ..Default::default()
    };
    let owned = owned_xinput_mask(Some(&snap));
    assert_eq!(owned, 0b0010);
    // Active rumble on slot 1 stays untouched; active rumble on old slot 0 is stopped.
    assert_eq!(unowned_rumble_mask(0b0010, owned), 0);
    assert_eq!(unowned_rumble_mask(0b0011, owned), 0b0001);

    // Seat swap from slot 1 to slot 2: old slot 1 must be stopped.
    snap.pad = pad(Some(2), true);
    let swapped = owned_xinput_mask(Some(&snap));
    assert_eq!(swapped, 0b0100);
    assert_eq!(unowned_rumble_mask(0b0010, swapped), 0b0010);

    // Unseat / disconnect (Standby or KBM): every active physical slot is stopped.
    snap.pad = pad(Some(2), false);
    assert_eq!(owned_xinput_mask(Some(&snap)), 0);
    assert_eq!(unowned_rumble_mask(0b0101, 0), 0b0101);
    assert_eq!(owned_xinput_mask(None), 0);

    // Multi-pad: ports 0 and 1 on slots 0 and 3; removing port 1 stops only slot 3.
    let mut multi = InputSnapshot {
        pad_count: 2,
        ..Default::default()
    };
    multi.pads[0] = pad(Some(0), true);
    multi.pads[1] = pad(Some(3), true);
    assert_eq!(owned_xinput_mask(Some(&multi)), 0b1001);
    multi.pads[1] = pad(Some(3), false);
    assert_eq!(
        unowned_rumble_mask(0b1001, owned_xinput_mask(Some(&multi))),
        0b1000
    );

    // Multi-pad beyond 4 ports: an XInput slot on port >= 4 still counts as owned.
    let mut five = InputSnapshot {
        pad_count: 5,
        ..Default::default()
    };
    five.pads[0] = pad(None, true);
    five.pads[4] = pad(Some(2), true);
    assert_eq!(owned_xinput_mask(Some(&five)), 0b0100);
    assert_eq!(
        unowned_rumble_mask(0b0100, owned_xinput_mask(Some(&five))),
        0
    );

    // Out-of-range upper bits in active_mask are masked to slots 0..4.
    assert_eq!(unowned_rumble_mask(0xFF, 0b0011), 0b1100);
}
