use std::sync::atomic::Ordering;

use peerparty_protocol::input_shm::VirtualPad;

use super::super::{module, proc_addr, release, slot};
use super::abi::{
    CreateString, DeleteString, Factory, GamepadReading, IID_GAMEPAD_STATICS, IID_NAV_STATICS,
    PutVibration, Vibration, first_of,
};
use super::gamepad::{nav_buttons, pack_wgi_gamepad};
use super::hooks::{
    MAX_RETRY_ATTEMPTS, RetryAction, RetryMachine, STATICS_SETTLE_ATTEMPTS, install,
    should_spawn_install,
};
use super::raw_controller::hid_key_from_non_roamable;
use super::state::{
    LEARNER_DISAGREES, Learner, MultiGamepadEntry, PollState, RawMeta, RawMetaCache, Rest, STATE,
    WgiState, assign_multi_gamepad_in, both, held_axis, stamp, the_one,
};

#[test]
fn ui_navigation_reads_the_pad() {
    assert_eq!(
        nav_buttons(0x1000 | 0x0001 | 0x0010),
        (4 | 16 | 1, 0),
        "A, up, Start: Accept, Up, Menu"
    );
    assert_eq!(
        nav_buttons(0x4000 | 0x0200),
        (0, 1 | 32),
        "X, RB: Context1, PageDown"
    );
    assert_eq!(size_of::<Vibration>(), 32);
}

/// The first controller of `class` (its statics `iid`), AddRef'd; None without one.
fn first(class: &str, iid: &[u8; 16]) -> Option<usize> {
    let combase = module("combase.dll")?;
    let get = |n: &std::ffi::CStr| proc_addr(combase, n.as_ptr().cast());
    // SAFETY: `RoInitialize` in `combase.dll` matches this `extern "system"` signature.
    let init: unsafe extern "system" fn(i32) -> i32 =
        unsafe { std::mem::transmute(get(c"RoInitialize")?) };
    // SAFETY: `WindowsCreateString` in `combase.dll` matches `CreateString`.
    let create_string: CreateString = unsafe { std::mem::transmute(get(c"WindowsCreateString")?) };
    // SAFETY: `WindowsDeleteString` in `combase.dll` matches `DeleteString`.
    let delete_string: DeleteString = unsafe { std::mem::transmute(get(c"WindowsDeleteString")?) };
    // SAFETY: `RoGetActivationFactory` in `combase.dll` matches `Factory`.
    let factory: Factory = unsafe { std::mem::transmute(get(c"RoGetActivationFactory")?) };
    // SAFETY: Initializes WinRT as multithreaded (RO_INIT_MULTITHREADED = 1) on the test thread.
    unsafe { init(1) };
    let wide: Vec<u16> = class.encode_utf16().collect();
    let mut hs = 0usize;
    // SAFETY: `wide` is valid UTF-16 for `wide.len()` code units and `hs` is a valid out-pointer.
    if unsafe { create_string(wide.as_ptr(), wide.len() as u32, &mut hs) } < 0 {
        return None;
    }
    let mut s = 0usize;
    // SAFETY: `hs` is a valid HSTRING, `iid` is a valid 16-byte IID, and `s` is a valid out-pointer.
    let hr = unsafe { factory(hs, iid, &mut s) };
    // SAFETY: `hs` was created by `WindowsCreateString` above and is not used after this call.
    unsafe { delete_string(hs) };
    if hr < 0 {
        return None;
    }
    // SAFETY: `s` is a valid WinRT statics interface returned by `RoGetActivationFactory`.
    let c = unsafe { first_of(s, 10) };
    // SAFETY: `s` is a live WinRT statics object returned by `RoGetActivationFactory`.
    unsafe { release(s) };
    c
}

/// With a gamepad connected, the hooks sit where Windows' metadata puts the methods:
/// a gamepad's and its UI navigation controller's readings, and a vibration (a
/// struct passed by value, which x86 and x64 pass differently), all go through them
/// to the real ones.
#[test]
fn hooks_sit_where_the_metadata_says() {
    let wide: Vec<u16> = "Windows.Gaming.Input.dll"
        .encode_utf16()
        .chain(Some(0))
        .collect();
    // SAFETY: `wide` is a NUL-terminated UTF-16 DLL name.
    unsafe { windows_sys::Win32::System::LibraryLoader::LoadLibraryW(wide.as_ptr()) };
    install();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
    // Both reads hooked, and the pass that hooked them done: it goes on to the UI
    // navigation controller after them.
    while (!both() || STATE.counters.poll.is_busy()) && std::time::Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    let Some(pad) = first("Windows.Gaming.Input.Gamepad", &IID_GAMEPAD_STATICS) else {
        crate::skip("no gamepad connected");
        return;
    };
    assert!(
        STATE.detours.gamepad.is_armed() && STATE.detours.vibration.is_armed(),
        "gamepad reading and vibration hooked"
    );
    // SAFETY: `pad` is a live `IGamepad` whose vtable slot 8 matches `GamepadReading`.
    let read: GamepadReading = unsafe { std::mem::transmute(slot(pad, 8)) };
    let mut r = [0u8; 64];
    // SAFETY: `pad` is live and `r` is a valid 64-byte writable reading buffer.
    assert!(unsafe { read(pad, r.as_mut_ptr()) } >= 0);
    // SAFETY: `pad` is a live `IGamepad` whose vtable slot 7 matches `PutVibration`.
    let vibrate: PutVibration = unsafe { std::mem::transmute(slot(pad, 7)) };
    assert!(
        // SAFETY: `pad` is live and `Vibration::default()` is passed by value as expected.
        unsafe { vibrate(pad, Vibration::default()) } >= 0,
        "no vibration, through the hook"
    );
    // get_Vibration (slot 6) reads back what was put.
    // SAFETY: `pad` is a live `IGamepad` whose vtable slot 6 matches this signature.
    let get: unsafe extern "system" fn(usize, *mut Vibration) -> i32 =
        unsafe { std::mem::transmute(slot(pad, 6)) };
    let mut v = Vibration {
        left: 9.0,
        ..Default::default()
    };
    // SAFETY: `pad` is live and `&mut v` is a valid writable `Vibration` out-pointer.
    assert!(unsafe { get(pad, &mut v) } >= 0);
    assert_eq!(v.left, 0.0);
    // SAFETY: `pad` is a live `IGamepad` returned by `first`.
    unsafe { release(pad) };
    if let Some(nav) = first(
        "Windows.Gaming.Input.UINavigationController",
        &IID_NAV_STATICS,
    ) {
        assert!(STATE.detours.nav.is_armed(), "UI navigation hooked");
        // SAFETY: `nav` is a live `IUINavigationController` whose vtable slot 6 matches `GamepadReading`.
        let read: GamepadReading = unsafe { std::mem::transmute(slot(nav, 6)) };
        let mut r = [0u8; 16];
        // SAFETY: `nav` is live and `r` is a valid 16-byte writable reading buffer.
        assert!(unsafe { read(nav, r.as_mut_ptr()) } >= 0);
        // SAFETY: `nav` is a live `IUINavigationController` returned by `first`.
        unsafe { release(nav) };
    }
}

#[test]
fn a_learnt_controller_is_the_copys_until_its_seat_changes() {
    let l = Learner::new("test");
    assert_eq!(l.is(0xA), None, "none learnt");
    l.learn(0xA, 4, 8);
    assert_eq!(l.is(0xA), None, "other buttons");
    l.learn(0xA, 4, 4);
    assert_eq!((l.is(0xA), l.is(0xB)), (Some(true), Some(false)));
    // Persistent disagreements forget the wrongly learnt object so the real one can take over.
    for _ in 0..LEARNER_DISAGREES {
        l.learn(0xA, 0, 8);
    }
    assert_eq!(l.is(0xA), None, "forgotten after persistent disagrees");
    l.learn(0xB, 8, 8);
    assert_eq!((l.is(0xA), l.is(0xB)), (Some(false), Some(true)));
    l.forget();
    assert_eq!(l.is(0xA), None);
}

#[test]
fn a_raw_axis_held_back_reads_its_rest() {
    let mut stick = Rest::default();
    let mut trigger = Rest::default();
    for i in 0..200 {
        stick.saw(if i % 10 == 0 { 0.9 } else { 0.5 });
        trigger.saw(0.0);
    }
    assert_eq!(stick.rest(), Some(0.5));
    assert_eq!(trigger.rest(), Some(0.0));
    assert_eq!(Rest::default().rest(), None, "not seen enough");
    assert_eq!(
        held_axis(Some(0.5), 0.0),
        0.5,
        "a stick held hard left at opening"
    );
    assert_eq!(held_axis(None, 0.58), 0.5);
    assert_eq!(held_axis(None, 1.0), 1.0);
    let mut busy = Rest::default();
    for _ in 0..70_000 {
        busy.saw(0.25);
    }
    assert_eq!(busy.rest(), Some(0.25), "counts halve rather than overflow");
}

#[test]
fn one_gamepad_carries_the_controller() {
    let t0 = std::time::Instant::now();
    let later = |ms| t0 + std::time::Duration::from_millis(ms);
    *STATE.one.lock() = None;
    assert!(the_one(0xA0, t0), "the first read takes it");
    assert!(!the_one(0xB0, later(10)), "another pad: at rest");
    assert!(the_one(0xA0, later(20)));
    assert!(!the_one(0xB0, later(1500)));
    assert!(the_one(0xB0, later(3600)), "the first one let go");
    assert!(!the_one(0xA0, later(3610)));
}

/// A reading gets a new timestamp whenever what it says changes, whatever the real
/// pad underneath does.
#[test]
fn a_changed_reading_gets_a_new_timestamp() {
    let pad = |lx| VirtualPad {
        connected: true,
        thumb_lx: lx,
        ..Default::default()
    };
    assert_eq!(stamp(0x51, &pad(0), 100), 100, "the first: the real one");
    assert_eq!(stamp(0x51, &pad(0), 100), 100, "unchanged");
    assert_eq!(
        stamp(0x51, &pad(9000), 100),
        101,
        "the stick moved, the real pad didn't"
    );
    assert_eq!(stamp(0x51, &pad(0), 100), 102, "and back");
    assert_eq!(
        stamp(0x51, &pad(0), 500),
        102,
        "the real pad moved, the reading didn't"
    );
    assert_eq!(
        stamp(0x51, &pad(5), 500),
        500,
        "a later real timestamp is kept"
    );
    assert_eq!(stamp(0x52, &pad(5), 7), 7, "each gamepad on its own");
}

#[test]
fn wgi_gamepad_packs_virtual_pad() {
    let pad = VirtualPad {
        connected: true,
        buttons: 0x1000 | 0x0010, // A + Start
        left_trigger: 255,
        right_trigger: 0,
        thumb_lx: 32767,
        thumb_ly: -32767,
        thumb_rx: 0,
        thumb_ry: 0,
        packet_number: 1,
        ..Default::default()
    };
    let mut buf = [0u8; 64];
    buf[0..8].copy_from_slice(&0x1234_5678u64.to_le_bytes());
    pack_wgi_gamepad(&pad, &mut buf);
    assert_eq!(
        u64::from_le_bytes(buf[0..8].try_into().unwrap()),
        0x1234_5678,
        "timestamp preserved"
    );
    assert_eq!(
        u32::from_le_bytes(buf[8..12].try_into().unwrap()),
        0x0001 | 0x0004,
        "Menu | A"
    );
    assert!((f64::from_le_bytes(buf[16..24].try_into().unwrap()) - 1.0).abs() < 1e-6);
    assert!((f64::from_le_bytes(buf[32..40].try_into().unwrap()) - 1.0).abs() < 1e-6);
    assert!((f64::from_le_bytes(buf[40..48].try_into().unwrap()) + 1.0).abs() < 1e-6);
}

#[test]
fn non_roamable_id_maps_to_same_hid_instance_key() {
    let path =
        r"\\?\HID#VID_045E&PID_028E&IG_00#7&12345678&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
    let want = peerparty_protocol::input_shm::hid_instance_key(0x045e, 0x028e, path).unwrap();
    assert_eq!(hid_key_from_non_roamable(0x045e, 0x028e, path), want);
    assert_eq!(
        hid_key_from_non_roamable(
            0x045e,
            0x028e,
            r"HID\VID_045E&PID_028E&IG_00\7&12345678&0&0000"
        ),
        want
    );
    assert_eq!(
        hid_key_from_non_roamable(0x045e, 0x028e, r"USB\VID_045E&PID_028E\1234"),
        0
    );
}

#[test]
fn raw_meta_cache_detects_pointer_reuse_via_weak_ref() {
    use std::cell::RefCell;
    use std::collections::HashMap;

    struct MockWeak {
        refs: usize,
        alive: bool,
    }

    let weaks: RefCell<HashMap<usize, MockWeak>> = RefCell::new(HashMap::new());
    let next_wr = RefCell::new(100usize);
    let queries = RefCell::new(0usize);
    let current_meta = RefCell::new(Some(RawMeta {
        vid: 0x045e,
        pid: 0x028e,
        wgi_id: 111,
        hid_inst: 1,
    }));
    let cache = RawMetaCache::new();

    let lookup = |raw: usize, give_weak: bool| {
        cache.get_or_query(
            raw,
            |wr| weaks.borrow_mut().get_mut(&wr).unwrap().refs += 1,
            |wr| weaks.borrow().get(&wr).is_some_and(|w| w.alive),
            |wr| {
                let mut map = weaks.borrow_mut();
                let w = map.get_mut(&wr).unwrap();
                assert!(w.refs > 0, "double release of weak ref {wr}");
                w.refs -= 1;
            },
            |_| {
                if !give_weak {
                    return 0;
                }
                let id = *next_wr.borrow();
                *next_wr.borrow_mut() += 1;
                weaks.borrow_mut().insert(
                    id,
                    MockWeak {
                        refs: 1,
                        alive: true,
                    },
                );
                id
            },
            |_| {
                *queries.borrow_mut() += 1;
                *current_meta.borrow()
            },
        )
    };

    // 1. Initial lookup queries once and caches while alive.
    assert_eq!(
        lookup(0x1000, true),
        Some(RawMeta {
            vid: 0x045e,
            pid: 0x028e,
            wgi_id: 111,
            hid_inst: 1
        })
    );
    assert_eq!(
        lookup(0x1000, true),
        Some(RawMeta {
            vid: 0x045e,
            pid: 0x028e,
            wgi_id: 111,
            hid_inst: 1
        })
    );
    assert_eq!(*queries.borrow(), 1);
    assert_eq!(weaks.borrow()[&100].refs, 1);

    // 2. Original COM object dies and a new controller (same VID/PID, different wgi_id)
    //    is allocated at the exact same address 0x1000 (ABA reuse).
    weaks.borrow_mut().get_mut(&100).unwrap().alive = false;
    *current_meta.borrow_mut() = Some(RawMeta {
        vid: 0x045e,
        pid: 0x028e,
        wgi_id: 222,
        hid_inst: 2,
    });
    assert_eq!(
        lookup(0x1000, true),
        Some(RawMeta {
            vid: 0x045e,
            pid: 0x028e,
            wgi_id: 222,
            hid_inst: 2
        })
    );
    assert_eq!(*queries.borrow(), 2);
    assert_eq!(
        weaks.borrow()[&100].refs,
        0,
        "stale weak ref must be released"
    );
    assert_eq!(weaks.borrow()[&101].refs, 1);

    // 3. Object without IWeakReferenceSource returns metadata without poisoning the cache.
    assert_eq!(
        lookup(0x2000, false),
        Some(RawMeta {
            vid: 0x045e,
            pid: 0x028e,
            wgi_id: 222,
            hid_inst: 2
        })
    );
    assert_eq!(
        lookup(0x2000, false),
        Some(RawMeta {
            vid: 0x045e,
            pid: 0x028e,
            wgi_id: 222,
            hid_inst: 2
        })
    );
    assert_eq!(*queries.borrow(), 4);

    // 4. Failed query (None) is cached while alive (avoiding repeated 1000Hz COM queries)
    //    and re-queried once the original object dies.
    *current_meta.borrow_mut() = None;
    assert_eq!(lookup(0x3000, true), None);
    assert_eq!(lookup(0x3000, true), None);
    assert_eq!(*queries.borrow(), 5);
    weaks.borrow_mut().get_mut(&102).unwrap().alive = false;
    *current_meta.borrow_mut() = Some(RawMeta {
        vid: 0x054c,
        pid: 0x0ce6,
        wgi_id: 333,
        hid_inst: 3,
    });
    assert_eq!(
        lookup(0x3000, true),
        Some(RawMeta {
            vid: 0x054c,
            pid: 0x0ce6,
            wgi_id: 333,
            hid_inst: 3
        })
    );
    assert_eq!(*queries.borrow(), 6);
    assert_eq!(
        weaks.borrow()[&102].refs,
        0,
        "stale negative-cache weak ref released"
    );

    // 5. Capacity eviction at 32 entries releases the oldest weak ref cleanly.
    for i in 0..34usize {
        assert!(lookup(0x4000 + i * 8, true).is_some());
    }
    assert_eq!(
        weaks.borrow()[&101].refs,
        0,
        "oldest entry evicted and weak ref released"
    );

    // 6. Clearing releases all remaining held weak refs.
    cache.clear(|wr| {
        let mut map = weaks.borrow_mut();
        let w = map.get_mut(&wr).unwrap();
        assert!(w.refs > 0);
        w.refs -= 1;
    });
    assert!(
        weaks.borrow().values().all(|w| w.refs == 0),
        "all weak refs released on clear"
    );
}

#[test]
fn state_reset_clears_runtime_state() {
    let s = WgiState::new();
    let now = std::time::Instant::now();
    s.gamepads.learn(0x10, 4, 4);
    s.navs.learn(0x20, 4, 4);
    s.raws.learn(0x30, 4, 4);
    *s.one.lock() = Some((0x10, now));
    *s.nav_one.lock() = Some((0x20, now));
    {
        let mut g = s.multi_gamepads.lock();
        g.0 = 42;
        g.1.push((0x10, 0, now));
    }
    s.stamps.lock().push((0x10, VirtualPad::default(), 99));
    s.axes.lock().push((0x30, vec![0.5], 1));
    s.rest.lock().push((0x30, vec![Rest::default()]));
    s.counters.tried.store(7, Ordering::Relaxed);
    s.counters.reads.store(12, Ordering::Relaxed);
    let epoch = s.counters.poll.try_begin_install(|_| true).expect("begin");
    assert_eq!(s.counters.poll.try_finish_settled(epoch), Ok(()));
    s.counters.poll.mark_devices_changed();
    let epoch = s.counters.poll.try_begin_install(|_| true).expect("begin");
    assert_eq!(s.counters.poll.try_finish_settled(epoch), Ok(()));

    s.reset();

    assert_eq!(s.gamepads.is(0x10), None);
    assert_eq!(s.navs.is(0x20), None);
    assert_eq!(s.raws.is(0x30), None);
    assert!(s.one.lock().is_none());
    assert!(s.nav_one.lock().is_none());
    assert_eq!(s.multi_gamepads.lock().0, 0);
    assert!(s.multi_gamepads.lock().1.is_empty());
    assert_eq!(s.multi_gamepads.lock().2, None);
    assert!(s.stamps.lock().is_empty());
    assert!(s.axes.lock().is_empty());
    assert!(s.rest.lock().is_empty());
    assert_eq!(s.counters.tried.load(Ordering::Relaxed), 0);
    assert_eq!(s.counters.reads.load(Ordering::Relaxed), 0);
    assert!(!s.counters.poll.is_settled());
    assert_eq!(s.counters.poll.epoch(), 0);
}

#[test]
fn wgi_retry_stops_immediately_when_both_hooked() {
    let mut retry = RetryMachine::new();
    assert_eq!(retry.step(true, true), RetryAction::DoneBothHooked);
}

#[test]
fn wgi_retry_settles_after_statics_armed_without_gamepads() {
    let mut retry = RetryMachine::new();
    assert_eq!(retry.step(false, true), RetryAction::RetryAfterMs(300));
    assert_eq!(retry.step(false, true), RetryAction::RetryAfterMs(500));
    assert_eq!(retry.step(false, true), RetryAction::RetryAfterMs(500));
    assert_eq!(retry.step(false, true), RetryAction::DoneStaticsSettled);
}

#[test]
fn wgi_retry_waits_for_late_loaded_statics_and_bounds_retries() {
    // Statics never appear -> retries up to MAX_RETRY_ATTEMPTS and stops with DoneExhausted.
    let mut never = RetryMachine::new();
    for i in 1..MAX_RETRY_ATTEMPTS {
        let expected_delay = if i == 1 { 300 } else { 500 };
        assert_eq!(
            never.step(false, false),
            RetryAction::RetryAfterMs(expected_delay)
        );
    }
    assert_eq!(never.step(false, false), RetryAction::DoneExhausted);

    // Statics appear late on attempt 10 -> gets full settle window, then stops cleanly.
    let mut late = RetryMachine::new();
    for _ in 0..9 {
        assert!(matches!(
            late.step(false, false),
            RetryAction::RetryAfterMs(_)
        ));
    }
    for _ in 1..STATICS_SETTLE_ATTEMPTS {
        assert_eq!(late.step(false, true), RetryAction::RetryAfterMs(500));
    }
    assert_eq!(late.step(false, true), RetryAction::DoneStaticsSettled);
}

#[test]
fn wgi_retry_reset_settle_honors_hotplug_without_infinite_loop() {
    let mut retry = RetryMachine::new();
    // Almost settled (3 of 4), then a hot-plug resets the settle window.
    for _ in 1..STATICS_SETTLE_ATTEMPTS {
        assert!(matches!(
            retry.step(false, true),
            RetryAction::RetryAfterMs(_)
        ));
    }
    retry.reset_settle();
    // Gets another full settle window and stops early if controllers arrive.
    assert_eq!(retry.step(false, true), RetryAction::RetryAfterMs(500));
    assert_eq!(retry.step(true, true), RetryAction::DoneBothHooked);

    // Repeated hot-plug resets still cannot exceed MAX_RETRY_ATTEMPTS.
    let mut bounded = RetryMachine::new();
    for _ in 1..MAX_RETRY_ATTEMPTS {
        assert!(matches!(
            bounded.step(false, true),
            RetryAction::RetryAfterMs(_)
        ));
        bounded.reset_settle();
    }
    assert_eq!(bounded.step(false, true), RetryAction::DoneExhausted);
}

#[test]
fn wgi_should_spawn_install_gates_settled_re_polls() {
    // Module not loaded or both controller hooks active -> never spawn.
    assert!(!should_spawn_install(false, false, false, false));
    assert!(!should_spawn_install(true, true, true, false));
    assert!(!should_spawn_install(true, true, false, false));

    // Statics armed and settled (no pads connected) -> skip periodic 30 s re-poll.
    assert!(!should_spawn_install(true, false, true, true));

    // Initial startup or after devices_changed() clears settled -> spawn probe pass.
    assert!(should_spawn_install(true, false, true, false));

    // Statics not yet armed -> keep allowing retries when late-loaded WGI initializes.
    assert!(should_spawn_install(true, false, false, false));
    assert!(should_spawn_install(true, false, false, true));
}

#[test]
fn wgi_poll_state_prevents_lost_hotplug_across_settle_exit() {
    let poll = PollState::new();

    // Claiming install sets BUSY and returns initial epoch 0; concurrent install is skipped.
    let epoch = poll
        .try_begin_install(|settled| should_spawn_install(true, false, true, settled))
        .expect("initial install should start");
    assert_eq!(epoch, 0);
    assert!(poll.is_busy());
    assert!(!poll.is_settled());
    assert_eq!(
        poll.try_begin_install(|settled| should_spawn_install(true, false, true, settled)),
        None
    );

    // Concurrent devices_changed() bumps epoch while BUSY is still held;
    // try_finish_settled(0) must refuse to set SETTLED or release BUSY.
    poll.mark_devices_changed();
    assert_eq!(poll.try_finish_settled(epoch), Err(1));
    assert!(poll.is_busy());
    assert!(!poll.is_settled());

    // Once the worker finishes probing epoch 1 with no further changes,
    // try_finish_settled(1) atomically sets SETTLED and releases BUSY.
    assert_eq!(poll.try_finish_settled(1), Ok(()));
    assert!(!poll.is_busy());
    assert!(poll.is_settled());

    // Settled with statics armed suppresses periodic re-polls.
    assert_eq!(
        poll.try_begin_install(|settled| should_spawn_install(true, false, true, settled)),
        None
    );

    // Hot-plug after settle clears SETTLED and lets a fresh install claim epoch 2.
    poll.mark_devices_changed();
    assert!(!poll.is_settled());
    assert_eq!(poll.epoch(), 2);
    let epoch2 = poll
        .try_begin_install(|settled| should_spawn_install(true, false, true, settled))
        .expect("hot-plug should re-arm install");
    assert_eq!(epoch2, 2);

    // reset_session() clears SETTLED and epoch while preserving BUSY.
    poll.reset_session();
    assert!(poll.is_busy());
    assert!(!poll.is_settled());
    assert_eq!(poll.epoch(), 0);
    poll.clear_busy();
    assert!(!poll.is_busy());
}

#[test]
fn put_vibration_helpers_block_overlay_and_guard_unlearnt_owner() {
    use super::abi::Vibration;
    use super::gamepad::{allow_unlearnt_vibration, effective_vibration};

    let active = Vibration {
        left: 0.75,
        right: 0.5,
        left_trigger: 0.25,
        right_trigger: 0.1,
    };
    let live = effective_vibration(active, false);
    assert_eq!(live.left, 0.75);
    assert_eq!(live.right, 0.5);
    assert_eq!(live.left_trigger, 0.25);
    assert_eq!(live.right_trigger, 0.1);

    let blocked = effective_vibration(active, true);
    assert_eq!(blocked.left, 0.0);
    assert_eq!(blocked.right, 0.0);
    assert_eq!(blocked.left_trigger, 0.0);
    assert_eq!(blocked.right_trigger, 0.0);

    // Unlearnt gamepad may fall back only if no other gamepad claimed `STATE.one`.
    assert!(allow_unlearnt_vibration(0x1000, None));
    assert!(allow_unlearnt_vibration(0x1000, Some(0x1000)));
    assert!(!allow_unlearnt_vibration(0x2000, Some(0x1000)));
}

#[test]
fn assign_multi_gamepad_gates_retain_with_next_expire() {
    use std::time::{Duration, Instant};

    let base = Instant::now();
    let ttl = Duration::from_secs(2);
    let mut g: (u64, Vec<MultiGamepadEntry>, Option<Instant>) = (0, Vec::new(), None);

    // Empty map assigns port 0 and sets next_expire to base + ttl.
    assert_eq!(assign_multi_gamepad_in(&mut g, 1, 0xA, 2, base), Some(0));
    assert_eq!(g.2, Some(base + ttl));

    // Second pad at base + 500ms keeps next_expire at base + ttl.
    let t_b = base + Duration::from_millis(500);
    assert_eq!(assign_multi_gamepad_in(&mut g, 1, 0xB, 2, t_b), Some(1));
    assert_eq!(g.2, Some(base + ttl));

    // Unexpired fast-path: third pad sees both slots occupied before base + ttl.
    let t_before = base + ttl - Duration::from_millis(1);
    assert_eq!(assign_multi_gamepad_in(&mut g, 1, 0xC, 2, t_before), None);
    assert_eq!(g.1.len(), 2);
    assert_eq!(g.2, Some(base + ttl));

    // Refreshing pad A (which held next_expire) advances next_expire to pad B's deadline.
    let t_refresh = base + Duration::from_millis(700);
    assert_eq!(
        assign_multi_gamepad_in(&mut g, 1, 0xA, 2, t_refresh),
        Some(0)
    );
    assert_eq!(g.2, Some(t_b + ttl));

    // Exact boundary expiry on pad B (now == t_b + ttl) sweeps B, frees port 1,
    // and advances next_expire to A's refreshed deadline.
    let t_expire_b = t_b + ttl;
    assert_eq!(
        assign_multi_gamepad_in(&mut g, 1, 0xC, 2, t_expire_b),
        Some(1)
    );
    assert_eq!(g.1.len(), 2);
    assert_eq!(g.2, Some(t_refresh + ttl));
    assert_eq!(
        g.1.iter()
            .map(|(id, port, _)| (*id, *port))
            .collect::<Vec<_>>(),
        vec![(0xA, 0), (0xC, 1)]
    );

    // Seat stamp change clears entries and resets next_expire before assigning port 0.
    let t_new_seat = t_expire_b + Duration::from_millis(100);
    assert_eq!(
        assign_multi_gamepad_in(&mut g, 2, 0xD, 2, t_new_seat),
        Some(0)
    );
    assert_eq!(g.1.len(), 1);
    assert_eq!(g.2, Some(t_new_seat + ttl));

    // Passing exact expiry for the only entry clears the map and sets next_expire to new pad.
    let t_expire_d = t_new_seat + ttl;
    assert_eq!(
        assign_multi_gamepad_in(&mut g, 2, 0xE, 2, t_expire_d),
        Some(0)
    );
    assert_eq!(g.1.len(), 1);
    assert_eq!(g.2, Some(t_expire_d + ttl));
}
