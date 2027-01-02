use super::*;

#[test]
fn evdev_key_and_mouse_translations_cover_common_inputs() {
    assert_eq!(evdev_key_to_vk(1), Some(0x1B)); // Esc
    assert_eq!(evdev_key_to_vk(15), Some(0x09)); // Tab
    assert_eq!(evdev_key_to_vk(17), Some(b'W'));
    assert_eq!(evdev_key_to_vk(30), Some(b'A'));
    assert_eq!(evdev_key_to_vk(31), Some(b'S'));
    assert_eq!(evdev_key_to_vk(32), Some(b'D'));
    assert_eq!(evdev_key_to_vk(2), Some(b'1'));
    assert_eq!(evdev_key_to_vk(11), Some(b'0'));
    assert_eq!(evdev_key_to_vk(42), Some(0xA0)); // LShift
    assert_eq!(evdev_key_to_vk(54), Some(0xA1)); // RShift
    assert_eq!(evdev_key_to_vk(29), Some(0xA2)); // LCtrl
    assert_eq!(evdev_key_to_vk(97), Some(0xA3)); // RCtrl
    assert_eq!(evdev_key_to_vk(56), Some(0xA4)); // LAlt
    assert_eq!(evdev_key_to_vk(100), Some(0xA5)); // RAlt
    assert_eq!(evdev_key_to_vk(59), Some(0x70)); // F1
    assert_eq!(evdev_key_to_vk(88), Some(0x7B)); // F12
    assert_eq!(evdev_key_to_vk(103), Some(0x26)); // Up
    assert_eq!(evdev_key_to_vk(108), Some(0x28)); // Down
    assert_eq!(evdev_key_to_vk(105), Some(0x25)); // Left
    assert_eq!(evdev_key_to_vk(106), Some(0x27)); // Right
    assert_eq!(evdev_key_to_vk(999), None);

    assert_eq!(evdev_mouse_button(0x110), Some(MOUSE_LEFT));
    assert_eq!(evdev_mouse_button(0x111), Some(MOUSE_RIGHT));
    assert_eq!(evdev_mouse_button(0x112), Some(MOUSE_MIDDLE));
    assert_eq!(evdev_mouse_button(0x113), Some(MOUSE_X1));
    assert_eq!(evdev_mouse_button(0x114), Some(MOUSE_X2));
    assert_eq!(evdev_mouse_button(0x130), None);

    // Steam Input virtual Desktop-Config keyboards/mice and Steam Deck lizard-mode HID
    // devices are filtered out, while real USB/Bluetooth/laptop keyboards pass through.
    assert!(is_steam_virtual_kbm(
        0x03,
        0x28de,
        0x1205,
        "Valve Software Steam Deck"
    ));
    assert!(is_steam_virtual_kbm(
        0x06,
        0x28de,
        0x11ff,
        "Steam Virtual Gamepad"
    ));
    assert!(is_steam_virtual_kbm(
        0x06,
        0x0000,
        0x0000,
        "Steam Virtual Keyboard"
    ));
    assert!(is_steam_virtual_kbm(0x06, 0x0000, 0x0000, ""));
    assert!(!is_steam_virtual_kbm(
        0x03,
        0x046d,
        0xc31c,
        "Logitech USB Keyboard"
    ));
    assert!(!is_steam_virtual_kbm(0x05, 0x05ac, 0x024f, "Keychron K2"));
    assert!(!is_steam_virtual_kbm(
        0x11,
        0x0001,
        0x0001,
        "AT Translated Set 2 keyboard"
    ));
}

#[test]
fn evdev_packet_coalesces_motion_prefers_hires_wheel_and_handles_drop() {
    let mut pkt = EvdevPacket::default();
    let kb = Some(100);
    let ms = Some(200);
    // Autorepeat (value == 2) is ignored; key down + motion + hi-res + lo-res wheel emit once.
    assert!(matches!(
        pkt.push(
            Event {
                kind: EV_KEY,
                code: 17,
                value: 1
            },
            kb,
            ms
        ),
        PacketStep::Pending
    ));
    assert!(matches!(
        pkt.push(
            Event {
                kind: EV_KEY,
                code: 17,
                value: 2
            },
            kb,
            ms
        ),
        PacketStep::Pending
    ));
    assert!(matches!(
        pkt.push(
            Event {
                kind: EV_REL,
                code: REL_X,
                value: 12
            },
            kb,
            ms
        ),
        PacketStep::Pending
    ));
    assert!(matches!(
        pkt.push(
            Event {
                kind: EV_REL,
                code: REL_Y,
                value: -5
            },
            kb,
            ms
        ),
        PacketStep::Pending
    ));
    assert!(matches!(
        pkt.push(
            Event {
                kind: EV_REL,
                code: REL_WHEEL,
                value: 1
            },
            kb,
            ms
        ),
        PacketStep::Pending
    ));
    assert!(matches!(
        pkt.push(
            Event {
                kind: EV_REL,
                code: REL_WHEEL_HI_RES,
                value: 60
            },
            kb,
            ms
        ),
        PacketStep::Pending
    ));
    assert!(matches!(
        pkt.push(
            Event {
                kind: EV_KEY,
                code: 0x110,
                value: 1
            },
            kb,
            ms
        ),
        PacketStep::Pending
    ));
    let PacketStep::Emit(evs) = pkt.push(
        Event {
            kind: EV_SYN,
            code: SYN_REPORT,
            value: 0,
        },
        kb,
        ms,
    ) else {
        panic!("expected Emit on SYN_REPORT");
    };
    assert_eq!(
        evs,
        vec![
            RawEvent::Key {
                device: 100,
                vk: b'W',
                down: true
            },
            RawEvent::Motion {
                device: 200,
                dx: 12,
                dy: -5
            },
            RawEvent::Buttons {
                device: 200,
                down: MOUSE_LEFT,
                up: 0
            },
            RawEvent::Wheel {
                device: 200,
                delta: 60
            },
        ]
    );

    // Low-res wheel alone scales by Win32 WHEEL_DELTA (120).
    assert!(matches!(
        pkt.push(
            Event {
                kind: EV_REL,
                code: REL_WHEEL,
                value: -2
            },
            kb,
            ms
        ),
        PacketStep::Pending
    ));
    let PacketStep::Emit(evs2) = pkt.push(
        Event {
            kind: EV_SYN,
            code: SYN_REPORT,
            value: 0,
        },
        kb,
        ms,
    ) else {
        panic!("expected Emit on low-res wheel");
    };
    assert_eq!(
        evs2,
        vec![RawEvent::Wheel {
            device: 200,
            delta: -240
        }]
    );

    // SYN_DROPPED clears buffered state and ignores events until next SYN_REPORT.
    assert!(matches!(
        pkt.push(
            Event {
                kind: EV_KEY,
                code: 30,
                value: 1
            },
            kb,
            ms
        ),
        PacketStep::Pending
    ));
    assert!(matches!(
        pkt.push(
            Event {
                kind: EV_SYN,
                code: SYN_DROPPED,
                value: 0
            },
            kb,
            ms
        ),
        PacketStep::Dropped
    ));
    assert!(matches!(
        pkt.push(
            Event {
                kind: EV_KEY,
                code: 31,
                value: 1
            },
            kb,
            ms
        ),
        PacketStep::Pending
    ));
    assert!(matches!(
        pkt.push(
            Event {
                kind: EV_SYN,
                code: SYN_REPORT,
                value: 0
            },
            kb,
            ms
        ),
        PacketStep::Pending
    ));
}

#[test]
fn kbm_device_keys_separates_combo_keyboard_and_mouse() {
    let (kb_only, ms_none) = kbm_device_keys("usb-0000:00:14.0-1/input0", true, false);
    assert!(kb_only.is_some_and(|k| k != 0) && ms_none.is_none());

    let (kb_none, ms_only) = kbm_device_keys("usb-0000:00:14.0-2/input0", false, true);
    assert!(kb_none.is_none() && ms_only.is_some_and(|k| k != 0));

    let (kb_combo, ms_combo) = kbm_device_keys("usb-0000:00:14.0-3/input0", true, true);
    assert!(kb_combo.is_some() && ms_combo.is_some());
    assert_ne!(kb_combo, ms_combo);
}

#[cfg(unix)]
static RUNTIME_TEST_LOCK: peerparty_base::sync::Mutex<()> = peerparty_base::sync::Mutex::new(());

#[cfg(unix)]
#[test]
fn direct_routing_and_x11_fallback_update_shm_and_release_cleanly() {
    use crate::input_hub::{DirectKbTarget, DirectMouseTarget, DirectRouting, InputBlock};

    let _guard = RUNTIME_TEST_LOCK.lock();

    let dir = std::env::temp_dir();
    let block = InputBlock::create_file(&dir, std::process::id()).expect("shm block");
    let mapping = block.mapping();

    let kb_dev = 0x1111_2222_3333_4444u64;
    let ms_dev = 0x5555_6666_7777_8888u64;
    let mut routing = DirectRouting::default();
    routing.keyboards.insert(
        kb_dev,
        DirectKbTarget {
            instance_idx: 2,
            mapping: mapping.clone(),
            hwnd: 0,
            active: true,
        },
    );
    routing.mice.insert(
        ms_dev,
        DirectMouseTarget {
            mapping: mapping.clone(),
            hwnd: 0,
            client_w: 1280,
            client_h: 720,
            virtual_cursor: true,
            active: true,
        },
    );
    routing.shared_mouse = Some(DirectMouseTarget {
        mapping: mapping.clone(),
        hwnd: 0,
        client_w: 1280,
        client_h: 720,
        virtual_cursor: false,
        active: true,
    });
    set_routing(routing.clone());

    // Pinned keyboard + mouse write straight into lock-free SHM and record Touch-to-Identify.
    let _ = activity_for(kb_dev);
    runtime::test_dispatch_for_tests(&[
        RawEvent::Key {
            device: kb_dev,
            vk: b'W',
            down: true,
        },
        RawEvent::Motion {
            device: ms_dev,
            dx: 15,
            dy: -10,
        },
        RawEvent::Buttons {
            device: ms_dev,
            down: MOUSE_LEFT,
            up: 0,
        },
        RawEvent::Wheel {
            device: ms_dev,
            delta: 120,
        },
    ]);
    let fk = mapping.fast_keyboard().unwrap();
    let fm = mapping.fast_mouse().unwrap();
    assert!(fk.read().unwrap().is_down(b'W'));
    let ms = fm.read().unwrap();
    assert_eq!((ms.delta_x, ms.delta_y, ms.wheel_delta), (15, -10, 120));
    assert!(ms.is_down(MOUSE_LEFT));
    let (kb_act, kb_lbl) = activity_for(kb_dev);
    assert!(kb_act && kb_lbl == "W");

    // Per-keyboard Shift+Tab triggers overlay hotkey for instance 2 and releases held keys.
    runtime::test_dispatch_for_tests(&[
        RawEvent::Key {
            device: kb_dev,
            vk: 0xA0,
            down: true,
        },
        RawEvent::Key {
            device: kb_dev,
            vk: 0x09,
            down: true,
        },
    ]);
    assert_eq!(take_overlay_instance(), Some(2));
    assert!(
        !fk.read().unwrap().is_down(b'W'),
        "Shift+Tab must release previously held W"
    );
    assert!(
        !fk.read().unwrap().is_down(0xA0),
        "Shift+Tab must release Shift"
    );

    // X11 fallback feeds shared mouse SHM and releases cleanly on release_x11_fallback().
    feed_x11_key(b'E', true);
    feed_x11_button(MOUSE_RIGHT, true);
    feed_x11_motion(7, 3);
    feed_x11_wheel(-120);
    assert!(fm.read().unwrap().is_down(MOUSE_RIGHT));
    release_x11_fallback();
    assert!(
        !fm.read().unwrap().is_down(MOUSE_RIGHT),
        "release_x11_fallback clears held X11 mouse buttons"
    );

    // Clean up global routing after test.
    set_routing(DirectRouting::default());
}

#[cfg(unix)]
#[test]
fn release_device_clears_physical_kb_down_unless_held_elsewhere() {
    use crate::input_hub::DirectRouting;

    let _guard = RUNTIME_TEST_LOCK.lock();
    reset_transient_state();
    set_routing(DirectRouting::default());

    let kb1 = 0xAAAA_0000_0000_0001u64;
    let kb2 = 0xBBBB_0000_0000_0002u64;

    // Hold W only on kb1, and A on both kb1 and kb2.
    runtime::test_dispatch_for_tests(&[
        RawEvent::Key {
            device: kb1,
            vk: b'W',
            down: true,
        },
        RawEvent::Key {
            device: kb1,
            vk: b'A',
            down: true,
        },
        RawEvent::Key {
            device: kb2,
            vk: b'A',
            down: true,
        },
    ]);
    assert!(runtime::test_physical_kb_down_for_tests(b'W'));
    assert!(runtime::test_physical_kb_down_for_tests(b'A'));

    // Releasing kb1 clears W (no other keyboard holds it) but keeps A down (kb2 still holds it).
    runtime::test_release_device_for_tests(Some(kb1), None);
    assert!(
        !runtime::test_physical_kb_down_for_tests(b'W'),
        "disconnected keyboard must clear physical_kb_down for keys it uniquely held"
    );
    assert!(
        runtime::test_physical_kb_down_for_tests(b'A'),
        "key still held on another keyboard must remain marked physically down"
    );

    // Releasing kb2 clears A as well.
    runtime::test_release_device_for_tests(Some(kb2), None);
    assert!(!runtime::test_physical_kb_down_for_tests(b'A'));
}
