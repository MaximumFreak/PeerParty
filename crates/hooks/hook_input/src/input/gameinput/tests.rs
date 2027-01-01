#![cfg(test)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use peerparty_base::sync::{Condvar, traced::Mutex};
use peerparty_protocol::input_shm::{InputSnapshot, VirtualPad};

use super::super::{Policy, module, proc_addr, release};
use super::abi::{
    Api, Callback, CallbackV0, Current, DEVICE_CONNECTED, DeviceCallback, GAMEPAD, GamepadState,
    IID_DEVICE_V0, IID_LATER, IID_READING_V0, IID_UNKNOWN, Initialize, KEYBOARD, MOUSE, Register,
    RegisterDevice, Unregister, query,
};
use super::callbacks::{device_relay, unregistered};
use super::device::{
    OWN_DISAGREES, device_is_controller, device_of, gamepad_matches, gamepad_state, is_own_device,
    learn_own, own_for_seat, pad_active, verify_own,
};
use super::devices_changed;
use super::hooks::{call_create, hook_found, versions};
use super::reading::{has_previous, relay, relay_v0};
use super::state::{
    DETOURS, DeviceRelay, HeldReadings, ProbeWake, STATE, held_kind, note_reached, relay_for,
    take_reached,
};

#[test]
fn keyboard_and_mouse_readings_go_through() {
    assert!(!held_kind(KEYBOARD) && !held_kind(MOUSE) && !held_kind(KEYBOARD | MOUSE));
    for kind in [0, 0x4, 0x40000, 0x40000 | KEYBOARD] {
        assert!(held_kind(kind), "{kind:#x}");
    }
}

/// Keyboard and mouse relays that go through while the overlay shows are counted under
/// their kind, nothing while it is hidden; `take_reached` resets.
#[test]
fn relays_count_what_reaches_the_game() {
    let _turn = crate::overlay::test_turn();
    let _turn = super::super::tests::GAMEINPUT_TESTS.lock();
    STATE.reset();
    unsafe extern "system" fn game(_: u64, _: usize, _: usize) {}
    unsafe extern "system" fn game_v0(_: u64, _: usize, _: usize, _: bool) {}
    let kb = relay_for(game as Callback as usize, 0, KEYBOARD);
    let mouse = relay_for(game as Callback as usize, 0, MOUSE);
    let kb_v0 = relay_for(game_v0 as CallbackV0 as usize, 0, KEYBOARD);
    let pad = relay_for(game as Callback as usize, 0, GAMEPAD);
    take_reached();
    // SAFETY: `kb`, `mouse`, and `kb_v0` are live relays pointing to valid test callbacks.
    unsafe {
        relay(1, kb, 0);
        relay(1, mouse, 0);
        relay_v0(1, kb_v0, 0, false);
    }
    assert_eq!(take_reached(), [0, 0, 0], "hidden: nothing counted");
    crate::overlay::set_visible_for_test(true);
    // SAFETY: `kb`, `mouse`, `kb_v0`, and `pad` are live relays pointing to valid test callbacks.
    unsafe {
        relay(1, kb, 0);
        relay(1, kb, 0);
        relay(1, mouse, 0);
        relay_v0(1, kb_v0, 0, false);
        relay(1, pad, 0);
    }
    crate::overlay::set_visible_for_test(false);
    assert_eq!(
        take_reached(),
        [3, 1, 0],
        "the held controller relay reaches nobody"
    );
    assert_eq!(take_reached(), [0, 0, 0], "reset");
}

/// `current` is polled every frame: one reading handed out again is not new input.
/// (A reading held under `BlockAll` is never counted: it is not what the device reads.)
#[test]
fn a_reading_polled_again_counts_once() {
    let _turn = crate::overlay::test_turn();
    let _turn = super::super::tests::GAMEINPUT_TESTS.lock();
    STATE.reset();
    take_reached();
    crate::overlay::set_visible_for_test(true);
    for r in [0x1000, 0x1000, 0x1000, 0x2000] {
        note_reached(KEYBOARD, r, true);
    }
    note_reached(MOUSE, 0x3000, true);
    note_reached(MOUSE, 0x3000, true);
    // `next` hands out each reading it finds.
    note_reached(KEYBOARD, 0x2000, false);
    note_reached(KEYBOARD, 0x2000, false);
    crate::overlay::set_visible_for_test(false);
    note_reached(KEYBOARD, 0x5000, true);
    assert_eq!(take_reached(), [4, 1, 0]);
}

#[test]
fn gamepad_matching_covers_buttons_and_axes() {
    let rest = GamepadState::default();
    assert!(!pad_active(&rest));
    assert!(!gamepad_matches(&rest, &rest), "at rest never matches");

    let a_down = GamepadState {
        buttons: 0x4,
        ..rest
    };
    assert!(pad_active(&a_down));
    assert!(gamepad_matches(&a_down, &a_down));
    assert!(!gamepad_matches(
        &a_down,
        &GamepadState {
            buttons: 0x8,
            ..rest
        }
    ));

    let stick_up = GamepadState { ly: 0.9, ..rest };
    assert!(pad_active(&stick_up));
    assert!(
        gamepad_matches(&stick_up, &GamepadState { ly: 0.85, ..rest }),
        "within analog tolerance"
    );
    assert!(
        !gamepad_matches(&stick_up, &GamepadState { ly: -0.9, ..rest }),
        "opposite stick rejected"
    );
    assert!(!gamepad_matches(&stick_up, &rest), "idle pad rejected");
    assert!(
        !gamepad_matches(
            &stick_up,
            &GamepadState {
                ly: 0.9,
                rx: 0.5,
                ..rest
            }
        ),
        "mismatched other axis rejected"
    );

    let trigger = GamepadState { rt: 0.8, ..rest };
    assert!(gamepad_matches(
        &trigger,
        &GamepadState { rt: 0.75, ..rest }
    ));
    assert!(!gamepad_matches(
        &trigger,
        &GamepadState { lt: 0.8, ..rest }
    ));
}

#[test]
fn state_reset_clears_own_devices_and_counters() {
    let _turn = crate::overlay::test_turn();
    let _turn = super::super::tests::GAMEINPUT_TESTS.lock();
    STATE.reset();
    let stamp = super::super::seat_stamp();
    {
        let mut own = STATE.own.lock();
        own.primary = Some((stamp, 0x1111, 2));
        STATE.own_primary.write(stamp, 0x1111);
        own.sync_extra_stamp(stamp);
        own.extra.push((1, 0x2222, 0));
    }
    assert!(is_own_device(0x1111));
    assert!(is_own_device(0x2222));
    assert!(!is_own_device(0x3333));

    STATE.reset();
    assert_eq!(own_for_seat(), None);
    assert!(!is_own_device(0x1111));
    assert!(!is_own_device(0x2222));
    assert_eq!(take_reached(), [0, 0, 0]);
}

/// Minimal fake COM controller object for testing `device_relay`, `replay_device_callbacks`,
/// and seat swaps without requiring physical controllers plugged in.
#[repr(C)]
struct FakeDevice {
    vt: *const [usize; 11],
    refs: std::sync::atomic::AtomicU32,
    info: [u8; 112],
}

fn fake_vt() -> *const [usize; 11] {
    static VT: std::sync::OnceLock<[usize; 11]> = std::sync::OnceLock::new();
    VT.get_or_init(|| {
        [
            fake_qi as *const () as usize,
            fake_addref as *const () as usize,
            fake_release as *const () as usize,
            fake_get_info as *const () as usize,
            0,
            0,
            0,
            0,
            0,
            0,
            fake_rumble as *const () as usize,
        ]
    })
}

unsafe extern "system" fn fake_qi(this: usize, iid: *const [u8; 16], out: *mut usize) -> i32 {
    // SAFETY: `iid` is a valid pointer to a 16-byte IID provided by the caller.
    let id = unsafe { *iid };
    if id == IID_UNKNOWN || id == IID_DEVICE_V0 {
        // SAFETY: `this` is a valid `FakeDevice` pointer.
        unsafe { fake_addref(this) };
        // SAFETY: `out` is a valid writable out-pointer provided by the caller.
        unsafe { *out = this };
        0
    } else {
        // SAFETY: `out` is a valid writable out-pointer provided by the caller.
        unsafe { *out = 0 };
        0x8000_4002_u32 as i32
    }
}

unsafe extern "system" fn fake_addref(this: usize) -> u32 {
    // SAFETY: `this` is a valid `FakeDevice` pointer.
    let d = unsafe { &*(this as *const FakeDevice) };
    d.refs.fetch_add(1, Ordering::SeqCst) + 1
}

unsafe extern "system" fn fake_release(this: usize) -> u32 {
    // SAFETY: `this` is a valid `FakeDevice` pointer.
    let d = unsafe { &*(this as *const FakeDevice) };
    d.refs.fetch_sub(1, Ordering::SeqCst).saturating_sub(1)
}

unsafe extern "system" fn fake_get_info(this: usize) -> *const u8 {
    // SAFETY: `this` is a valid `FakeDevice` pointer.
    let d = unsafe { &*(this as *const FakeDevice) };
    d.info.as_ptr()
}

unsafe extern "system" fn fake_rumble(_this: usize, _params: *const u8) {}

fn make_fake_device(supported: u32) -> Box<FakeDevice> {
    let mut info = [0u8; 112];
    info[0..2].copy_from_slice(&112u16.to_le_bytes());
    info[104..108].copy_from_slice(&supported.to_le_bytes());
    Box::new(FakeDevice {
        vt: fake_vt(),
        refs: std::sync::atomic::AtomicU32::new(1),
        info,
    })
}

#[test]
fn device_relay_filters_and_replays_own_controller_only() {
    let _turn = crate::overlay::test_turn();
    let _turn = super::super::tests::GAMEINPUT_TESTS.lock();
    STATE.reset();
    let pad_a = make_fake_device(GAMEPAD);
    let pad_b = make_fake_device(GAMEPAD);
    let kb = make_fake_device(KEYBOARD);
    let a_ptr = (&*pad_a as *const FakeDevice) as usize;
    let b_ptr = (&*pad_b as *const FakeDevice) as usize;
    let kb_ptr = (&*kb as *const FakeDevice) as usize;
    assert!(device_is_controller(a_ptr));
    assert!(!device_is_controller(kb_ptr));

    static EVENTS: Mutex<Vec<(usize, u32, u32)>> =
        Mutex::new("input.gameinput.test_events", Vec::new());
    EVENTS.lock().clear();
    unsafe extern "system" fn on_device(_: u64, _: usize, dev: usize, _: u64, cur: u32, prev: u32) {
        EVENTS.lock().push((dev, cur, prev));
    }

    let snap = InputSnapshot {
        mode: peerparty_protocol::input_shm::InputMode::Virtual,
        pad: VirtualPad {
            connected: true,
            ..Default::default()
        },
        ..Default::default()
    };
    *super::super::test_policy().lock() = Some(Policy::Virtual(snap));

    let arc = Arc::new(DeviceRelay {
        gi: 0,
        callback: on_device as DeviceCallback as usize,
        context: 0,
        kind: 0,
        status_filter: DEVICE_CONNECTED,
        is_v4: false,
        token: AtomicU64::new(0x99),
        stopped: AtomicBool::new(false),
        in_flight: Mutex::new("input.gameinput.test_in_flight", Vec::new()),
        in_flight_cv: Condvar::new(),
        announced: Mutex::new("input.gameinput.test_announced", Vec::new()),
    });
    let raw = Arc::into_raw(arc.clone()) as usize;
    STATE.device_relays.lock().push((raw, arc.clone()));

    // Keyboard passes through immediately; both gamepads are held while OWN is unknown.
    // SAFETY: `raw` is a live `DeviceRelay` Arc pointer and `kb_ptr`/`a_ptr`/`b_ptr` are valid `FakeDevice` pointers.
    unsafe { device_relay(0x99, raw, kb_ptr, 1, DEVICE_CONNECTED, 0) };
    // SAFETY: Same live `raw` relay and valid `FakeDevice` pointer `a_ptr`.
    unsafe { device_relay(0x99, raw, a_ptr, 2, DEVICE_CONNECTED, 0) };
    // SAFETY: Same live `raw` relay and valid `FakeDevice` pointer `b_ptr`.
    unsafe { device_relay(0x99, raw, b_ptr, 3, DEVICE_CONNECTED, 0) };
    assert_eq!(*EVENTS.lock(), vec![(kb_ptr, DEVICE_CONNECTED, 0)]);

    // Learning pad B as this copy's own announces B alone (never A).
    learn_own(b_ptr, "test");
    assert_eq!(
        *EVENTS.lock(),
        vec![(kb_ptr, DEVICE_CONNECTED, 0), (b_ptr, DEVICE_CONNECTED, 0)]
    );

    // Seat swap: clearing OWN and learning pad A disconnects B and connects A.
    devices_changed();
    learn_own(a_ptr, "test swap");
    assert_eq!(
        *EVENTS.lock(),
        vec![
            (kb_ptr, DEVICE_CONNECTED, 0),
            (b_ptr, DEVICE_CONNECTED, 0),
            (b_ptr, 0, DEVICE_CONNECTED),
            (a_ptr, DEVICE_CONNECTED, 0),
        ]
    );

    // Persistent disagrees forget OWN so a simultaneous button press self-corrects.
    let want = GamepadState {
        buttons: 0x4,
        ..Default::default()
    };
    let wrong = GamepadState {
        buttons: 0x8,
        ..Default::default()
    };
    for _ in 0..OWN_DISAGREES - 1 {
        assert!(verify_own(a_ptr, &want, &wrong));
    }
    assert!(!verify_own(a_ptr, &want, &wrong));
    assert_eq!(own_for_seat(), None, "forgotten after persistent disagrees");

    // Unregistering frees the relay cleanly and stops further replays.
    unregistered(0x99, true);
    assert!(STATE.device_relays.lock().is_empty());
    STATE.reset();
    *super::super::test_policy().lock() = None;
}

#[test]
fn versions_and_callbacks() {
    let _turn = crate::overlay::test_turn();
    let _turn = super::super::tests::GAMEINPUT_TESTS.lock();
    STATE.reset();
    for dll in ["GameInput.dll", "GameInputRedist.dll"] {
        let wide: Vec<u16> = dll.encode_utf16().chain(Some(0)).collect();
        // SAFETY: `wide` is a NUL-terminated UTF-16 DLL name.
        unsafe { windows_sys::Win32::System::LibraryLoader::LoadLibraryW(wide.as_ptr()) };
    }
    let found = versions();
    eprintln!(
        "GameInput: {} interface versions ({} v0)",
        found.len(),
        found.iter().filter(|f| f.api == Api::V0).count()
    );
    if found.is_empty() {
        return;
    }
    hook_found(&found);
    let hooked8 = |a: &Mutex<[usize; 8]>| a.lock().iter().filter(|a| **a != 0).count();
    if found.iter().any(|f| f.api != Api::V0) {
        assert!(
            hooked8(&DETOURS.register.addrs) > 0,
            "v1+ RegisterReadingCallback hooked"
        );
    }
    assert!(
        hooked8(&DETOURS.register_device.addrs) > 0,
        "RegisterDeviceCallback hooked"
    );
    assert!(
        hooked8(&DETOURS.stop_callback.addrs) > 0,
        "StopCallback hooked"
    );

    static CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    unsafe extern "system" fn game(_: u64, context: usize, _: usize) {
        assert_eq!(context, 0x1234);
        CALLS.fetch_add(1, Ordering::SeqCst);
    }
    let r = relay_for(game as Callback as usize, 0x1234, 0x40000);
    let keys = relay_for(game as Callback as usize, 0x1234, KEYBOARD | MOUSE);
    take_reached();
    crate::overlay::set_visible_for_test(true);
    // SAFETY: `r` is a live relay created by `relay_for`.
    unsafe { relay(1, r, 0) };
    assert_eq!(
        CALLS.load(Ordering::SeqCst),
        0,
        "held back while the overlay shows"
    );
    // SAFETY: `keys` is a live relay created by `relay_for`.
    unsafe { relay(1, keys, 0) };
    assert_eq!(
        CALLS.load(Ordering::SeqCst),
        1,
        "keyboard and mouse go through"
    );
    assert_eq!(
        take_reached(),
        [1, 1, 0],
        "and are counted as reaching the game, the held controller relay not"
    );
    crate::overlay::set_visible_for_test(false);
    // SAFETY: `r` is a live relay created by `relay_for`.
    unsafe { relay(1, r, 0) };
    assert_eq!(CALLS.load(Ordering::SeqCst), 2);

    if found.iter().any(|f| f.api == Api::V1To3) {
        let m = module("gameinputredist.dll").unwrap();
        // SAFETY: `GameInputInitialize` in `gameinputredist.dll` matches the `Initialize` signature.
        let init: Initialize = unsafe {
            std::mem::transmute(proc_addr(m, c"GameInputInitialize".as_ptr().cast()).unwrap())
        };
        let mut gi = 0usize;
        // SAFETY: `IID_LATER[2]` is a valid 16-byte IID and `gi` is a valid out-pointer.
        if unsafe { init(&IID_LATER[2], &mut gi) } >= 0 && gi != 0 {
            // SAFETY: `gi` is a valid COM interface pointer returned by `GameInputInitialize`.
            let vt = unsafe { *(gi as *const *const usize) };
            // SAFETY: Vtable slot 7 on `IGameInput` v1..v3 matches `Register`.
            let reg: Register = unsafe { std::mem::transmute(*vt.add(7)) };
            // SAFETY: Vtable slot 8 on `IGameInput` v1..v3 matches `RegisterDevice`.
            let reg_dev: RegisterDevice = unsafe { std::mem::transmute(*vt.add(8)) };
            // SAFETY: Vtable slot 12 on `IGameInput` v1..v3 matches `Unregister`.
            let unreg: Unregister = unsafe { std::mem::transmute(*vt.add(12)) };
            let mut token = 0u64;
            // SAFETY: `gi` is live, `game` matches `Callback`, and `token` is a valid out-pointer.
            let hr = unsafe { reg(gi, 0, 0x10, 0x1234, game as Callback as usize, &mut token) };
            eprintln!("RegisterReadingCallback: {hr:#x}, token {token:#x}");
            assert!(hr >= 0 && token != 0);
            assert!(
                STATE.relays.lock().iter().any(|(t, _)| *t == token),
                "its relay kept by its token"
            );
            // SAFETY: `gi` is live and `token` was returned by `RegisterReadingCallback`.
            assert!(unsafe { unreg(gi, token) });
            assert!(
                !STATE.relays.lock().iter().any(|(t, _)| *t == token),
                "freed once unregistered"
            );

            unsafe extern "system" fn dev_cb(_: u64, _: usize, _: usize, _: u64, _: u32, _: u32) {}
            let mut dtoken = 0u64;
            // SAFETY: `gi` is live, `dev_cb` matches `DeviceCallback`, and `dtoken` is a valid out-pointer.
            let hr = unsafe {
                reg_dev(
                    gi,
                    0,
                    GAMEPAD,
                    DEVICE_CONNECTED,
                    0,
                    0,
                    dev_cb as DeviceCallback as usize,
                    &mut dtoken,
                )
            };
            assert!(
                hr >= 0 && dtoken != 0,
                "RegisterDeviceCallback works through hook: {hr:#x}"
            );
            assert!(
                STATE
                    .device_relays
                    .lock()
                    .iter()
                    .any(|(_, a)| a.token.load(Ordering::Acquire) == dtoken)
            );
            // SAFETY: `gi` is live and `dtoken` was returned by `RegisterDeviceCallback`.
            assert!(unsafe { unreg(gi, dtoken) });
            assert!(
                !STATE
                    .device_relays
                    .lock()
                    .iter()
                    .any(|(_, a)| a.token.load(Ordering::Acquire) == dtoken)
            );
            assert!(
                has_previous(gi),
                "v1..v3 recorded in prev_vtables for GetPreviousReading"
            );
            // SAFETY: `gi` is a live `IGameInput` returned by `GameInputCreate`.
            unsafe { release(gi) };
        }
    }
}

/// A reading of the keyboard (always there) says its device through the v0 reading
/// interface, whichever version made it: what a split-screen copy tells devices by.
#[test]
fn readings_say_their_device() {
    let _turn = crate::overlay::test_turn();
    let _turn = super::super::tests::GAMEINPUT_TESTS.lock();
    for dll in ["GameInput.dll", "GameInputRedist.dll"] {
        let wide: Vec<u16> = dll.encode_utf16().chain(Some(0)).collect();
        // SAFETY: `wide` is a NUL-terminated UTF-16 DLL name.
        unsafe { windows_sys::Win32::System::LibraryLoader::LoadLibraryW(wide.as_ptr()) };
    }
    let Some(m) = module("gameinput.dll") else {
        return;
    };
    let mut gi = 0usize;
    if call_create(
        proc_addr(m, c"GameInputCreate".as_ptr().cast()).unwrap(),
        &mut gi,
    ) < 0
        || gi == 0
    {
        return;
    }
    // SAFETY: `gi` is a valid COM interface pointer returned by `GameInputCreate`.
    let vt = unsafe { *(gi as *const *const usize) };
    // SAFETY: Vtable slot 4 on `IGameInput` v0 matches `Current`.
    let current: Current = unsafe { std::mem::transmute(*vt.add(4)) };
    let mut r = 0usize;
    // The hook's own detour isn't in the way: no policy but PassThrough here.
    // SAFETY: `gi` is live and `r` is a valid out-pointer.
    let hr = unsafe { current(gi, KEYBOARD, 0, &mut r) };
    eprintln!("GameInput keyboard reading: {hr:#x}");
    if hr >= 0 && r != 0 {
        let dev = device_of(r);
        eprintln!("its device: {dev:?}, gamepad state: {:?}", gamepad_state(r));
        assert!(dev.is_some(), "a reading answers the v0 reading interface");
        assert_eq!(gamepad_state(r), None, "a keyboard's isn't a gamepad's");
        // Also verify `device_is_controller` identifies the keyboard as non-controller.
        // SAFETY: `r` is a live COM reading interface pointer.
        if let Some(rv0) = unsafe { query(r, &IID_READING_V0) } {
            // SAFETY: `rv0` is a live `IGameInputReading` v0 interface whose vtable slot 6 is `GetDevice`.
            let get: unsafe extern "system" fn(usize, *mut usize) =
                unsafe { std::mem::transmute(*(*(rv0 as *const *const usize)).add(6)) };
            let mut raw_dev = 0usize;
            // SAFETY: `rv0` is live and `raw_dev` is a valid out-pointer.
            unsafe { get(rv0, &mut raw_dev) };
            // SAFETY: `rv0` is a live `IGameInputReading` v0 returned by `query`.
            unsafe { release(rv0) };
            if raw_dev != 0 {
                assert!(
                    !device_is_controller(raw_dev),
                    "keyboard device isn't classified as a controller"
                );
                // SAFETY: `raw_dev` is a live `IGameInputDevice` returned by `GetDevice`.
                unsafe { release(raw_dev) };
            }
        }
        // SAFETY: `r` is a live `IGameInputReading` returned by `GetCurrentReading`.
        unsafe { release(r) };
    }
    // SAFETY: `gi` is a live `IGameInput` returned by `GameInputCreate`.
    unsafe { release(gi) };
}

#[test]
fn probe_wake_does_not_lose_concurrent_notify() {
    let pw = ProbeWake::new();
    let before = pw.seq();
    pw.notify();
    assert_eq!(pw.seq(), before.wrapping_add(1));
    assert!(
        !pw.wait_if_unchanged(before),
        "notify between seq capture and wait must not block"
    );
}

#[test]
fn device_relay_record_announced_deduplicates_atomically() {
    #[repr(C)]
    struct FakeObj {
        _vtable: *const [usize; 3],
        refs: AtomicU64,
    }
    unsafe extern "system" fn qi(_: usize, _: *const [u8; 16], _: *mut usize) -> i32 {
        -1
    }
    unsafe extern "system" fn add_ref_fn(this: usize) -> u32 {
        // SAFETY: `this` is a valid `FakeObj` pointer.
        let o = unsafe { &*(this as *const FakeObj) };
        (o.refs.fetch_add(1, Ordering::Relaxed) + 1) as u32
    }
    unsafe extern "system" fn release_fn(this: usize) -> u32 {
        // SAFETY: `this` is a valid `FakeObj` pointer.
        let o = unsafe { &*(this as *const FakeObj) };
        (o.refs.fetch_sub(1, Ordering::Relaxed) - 1) as u32
    }
    let vtable: [usize; 3] = [
        qi as *const () as usize,
        add_ref_fn as *const () as usize,
        release_fn as *const () as usize,
    ];
    let obj = FakeObj {
        _vtable: &vtable,
        refs: AtomicU64::new(1),
    };
    let ptr = std::ptr::from_ref(&obj) as usize;
    let relay = DeviceRelay {
        gi: 0,
        callback: 0,
        context: 0,
        kind: GAMEPAD,
        status_filter: DEVICE_CONNECTED,
        is_v4: false,
        token: AtomicU64::new(1),
        stopped: AtomicBool::new(false),
        in_flight: Mutex::new("test.in_flight", Vec::new()),
        in_flight_cv: Condvar::new(),
        announced: Mutex::new("test.announced", Vec::new()),
    };
    assert!(relay.record_announced(0xDEAD, ptr, DEVICE_CONNECTED));
    assert_eq!(obj.refs.load(Ordering::Relaxed), 2);
    assert!(
        !relay.record_announced(0xDEAD, ptr, DEVICE_CONNECTED | 1),
        "second record for same dev_id must report already-announced without extra AddRef"
    );
    assert_eq!(obj.refs.load(Ordering::Relaxed), 2);
    drop(relay);
    assert_eq!(obj.refs.load(Ordering::Relaxed), 1);
}

#[test]
fn held_readings_rejects_stale_insert_after_hidden_bump() {
    #[repr(C)]
    struct FakeReading {
        _vtable: *const [usize; 3],
        refs: AtomicU64,
    }
    unsafe extern "system" fn qi(_: usize, _: *const [u8; 16], _: *mut usize) -> i32 {
        -1
    }
    unsafe extern "system" fn add_ref_fn(this: usize) -> u32 {
        // SAFETY: `this` is a valid `FakeReading` pointer.
        let o = unsafe { &*(this as *const FakeReading) };
        (o.refs.fetch_add(1, Ordering::Relaxed) + 1) as u32
    }
    unsafe extern "system" fn release_fn(this: usize) -> u32 {
        // SAFETY: `this` is a valid `FakeReading` pointer.
        let o = unsafe { &*(this as *const FakeReading) };
        (o.refs.fetch_sub(1, Ordering::Relaxed) - 1) as u32
    }
    let vtable: [usize; 3] = [
        qi as *const () as usize,
        add_ref_fn as *const () as usize,
        release_fn as *const () as usize,
    ];
    let reading = FakeReading {
        _vtable: &vtable,
        refs: AtomicU64::new(1),
    };
    let ptr = std::ptr::from_ref(&reading) as usize;

    let mut held = HeldReadings::new();
    let seen_epoch = held.epoch;
    // Simulate `hidden()` running while `GetCurrentReading` is in flight.
    let drained = held.drain_and_bump();
    assert!(drained.is_empty());
    assert_ne!(held.epoch, seen_epoch);

    // Stale insert with pre-hidden epoch must be rejected without calling AddRef.
    assert!(!held.insert_if_epoch(seen_epoch, GAMEPAD, 0, ptr));
    assert_eq!(reading.refs.load(Ordering::Relaxed), 1);
    assert!(held.find(GAMEPAD, 0).is_none());

    // Insert with current epoch succeeds, AddRefs once, and deduplicates.
    let current_epoch = held.epoch;
    assert!(held.insert_if_epoch(current_epoch, GAMEPAD, 0, ptr));
    assert_eq!(reading.refs.load(Ordering::Relaxed), 2);
    assert_eq!(held.find(GAMEPAD, 0), Some(ptr));
    assert!(!held.insert_if_epoch(current_epoch, GAMEPAD, 0, ptr));
    assert_eq!(reading.refs.load(Ordering::Relaxed), 2);

    // Next `hidden()` drains the cached reading for release outside the lock.
    let drained = held.drain_and_bump();
    assert_eq!(drained, vec![(GAMEPAD, 0, ptr)]);
    assert!(held.find(GAMEPAD, 0).is_none());
    // SAFETY: `ptr` is a live fake COM reading owned by this test.
    unsafe { release(ptr) };
    assert_eq!(reading.refs.load(Ordering::Relaxed), 1);
}

#[test]
fn v4_device_pnp_key_and_kbm_filter() {
    use super::abi::IID_DEVICE_V4;
    use super::device::{device_is_controller, device_pnp_key, own_kbm_device};
    use peerparty_protocol::input_shm::kbm_device_key;

    const PATH: &[u8] = br"\\?\HID#VID_046D&PID_C31C#7&1234#{884b96c3-56ef-11d1-bc8c-00a0c91405dd}";

    #[repr(C)]
    struct FakeV4Device {
        vtable: *const [usize; 20],
        supported: u32,
    }
    unsafe extern "system" fn qi(this: usize, iid: *const [u8; 16], out: *mut usize) -> i32 {
        // SAFETY: `iid` is a valid 16-byte IID pointer provided by the caller.
        if unsafe { *iid == IID_DEVICE_V4 } {
            // SAFETY: `out` is a valid writable out-pointer provided by the caller.
            unsafe { *out = this };
            0
        } else {
            // SAFETY: `out` is a valid writable out-pointer provided by the caller.
            unsafe { *out = 0 };
            -1
        }
    }
    unsafe extern "system" fn noop_ref(_: usize) -> u32 {
        1
    }
    unsafe extern "system" fn get_supported(this: usize) -> u32 {
        // SAFETY: `this` is a valid `FakeV4Device` pointer.
        unsafe { (*(this as *const FakeV4Device)).supported }
    }
    unsafe extern "system" fn get_pnp(_: usize, cap: u32, buf: *mut u8) -> u32 {
        let n = (cap as usize).min(PATH.len());
        // SAFETY: `buf` is a caller-provided writable buffer of at least `cap` bytes.
        unsafe { std::ptr::copy_nonoverlapping(PATH.as_ptr(), buf, n) };
        n as u32
    }

    let mut vt = [0usize; 20];
    vt[0] = qi as *const () as usize;
    vt[1] = noop_ref as *const () as usize;
    vt[2] = noop_ref as *const () as usize;
    vt[12] = get_supported as *const () as usize;
    vt[19] = get_pnp as *const () as usize;

    let dev = FakeV4Device {
        vtable: &vt,
        supported: KEYBOARD,
    };
    let ptr = std::ptr::from_ref(&dev) as usize;
    let expected = kbm_device_key(std::str::from_utf8(PATH).unwrap());

    assert!(!device_is_controller(ptr));
    assert_eq!(device_pnp_key(ptr), Some(expected));

    let mut snap = InputSnapshot::default();
    snap.keyboard.active = true;
    // Shared KBM (device_key == 0) always passes.
    assert!(own_kbm_device(ptr, KEYBOARD, &snap));
    // Matching pinned physical keyboard passes.
    snap.keyboard.device_key = expected;
    assert!(own_kbm_device(ptr, KEYBOARD, &snap));
    // Another player's pinned physical keyboard is rejected.
    snap.keyboard.device_key = expected ^ 1;
    assert!(!own_kbm_device(ptr, KEYBOARD, &snap));

    // Composite KEYBOARD | MOUSE device matches when either the seat's keyboard OR mouse
    // key matches (separate pinned keyboard & mouse keys must not reject each other).
    let composite = FakeV4Device {
        vtable: &vt,
        supported: KEYBOARD | MOUSE,
    };
    let comp_ptr = std::ptr::from_ref(&composite) as usize;
    snap.keyboard.device_key = expected;
    snap.mouse.device_key = expected ^ 0x55;
    assert!(own_kbm_device(comp_ptr, KEYBOARD | MOUSE, &snap));
    snap.keyboard.device_key = expected ^ 0x11;
    assert!(!own_kbm_device(comp_ptr, KEYBOARD | MOUSE, &snap));
}

#[test]
fn non_gamepad_v4_reading_detects_button_and_switch_activity() {
    use super::abi::IID_READING_V4;
    use super::device::controller_has_input;

    #[repr(C)]
    struct FakeV4Reading {
        vtable: *const [usize; 12],
        btn_pressed: bool,
        sw_pos: u32,
    }
    unsafe extern "system" fn qi(this: usize, iid: *const [u8; 16], out: *mut usize) -> i32 {
        // SAFETY: `iid` is a valid 16-byte IID pointer provided by the caller.
        if unsafe { *iid == IID_READING_V4 } {
            // SAFETY: `out` is a valid writable out-pointer provided by the caller.
            unsafe { *out = this };
            0
        } else {
            // SAFETY: `out` is a valid writable out-pointer provided by the caller.
            unsafe { *out = 0 };
            -1
        }
    }
    unsafe extern "system" fn noop_ref(_: usize) -> u32 {
        1
    }
    unsafe extern "system" fn btn_cnt(_: usize) -> u32 {
        2
    }
    unsafe extern "system" fn btn_state(this: usize, cap: u32, out: *mut bool) -> u32 {
        // SAFETY: `this` is a valid `FakeV4Reading` pointer.
        let r = unsafe { &*(this as *const FakeV4Reading) };
        if cap >= 2 {
            // SAFETY: `out` is a caller-provided writable buffer with room for at least 2 `bool`s.
            unsafe {
                *out = false;
                *out.add(1) = r.btn_pressed;
            }
            2
        } else {
            0
        }
    }
    unsafe extern "system" fn sw_cnt(_: usize) -> u32 {
        1
    }
    unsafe extern "system" fn sw_state(this: usize, cap: u32, out: *mut u32) -> u32 {
        // SAFETY: `this` is a valid `FakeV4Reading` pointer.
        let r = unsafe { &*(this as *const FakeV4Reading) };
        if cap >= 1 {
            // SAFETY: `out` is a caller-provided writable buffer with room for at least 1 `u32`.
            unsafe { *out = r.sw_pos };
            1
        } else {
            0
        }
    }

    let mut vt = [0usize; 12];
    vt[0] = qi as *const () as usize;
    vt[1] = noop_ref as *const () as usize;
    vt[2] = noop_ref as *const () as usize;
    vt[8] = btn_cnt as *const () as usize;
    vt[9] = btn_state as *const () as usize;
    vt[10] = sw_cnt as *const () as usize;
    vt[11] = sw_state as *const () as usize;

    let mut r = FakeV4Reading {
        vtable: &vt,
        btn_pressed: false,
        sw_pos: 0,
    };
    assert!(!controller_has_input(std::ptr::from_ref(&r) as usize));
    r.btn_pressed = true;
    assert!(controller_has_input(std::ptr::from_ref(&r) as usize));
    r.btn_pressed = false;
    r.sw_pos = 1;
    assert!(controller_has_input(std::ptr::from_ref(&r) as usize));
}

#[test]
fn gameinput_rumble_params_zeroed_when_blocked() {
    use super::rumble::effective_rumble_params;

    let dummy = [1u8; 16];
    let ptr = dummy.as_ptr();
    assert_eq!(effective_rumble_params(ptr, false), ptr);
    assert!(effective_rumble_params(ptr, true).is_null());
}
