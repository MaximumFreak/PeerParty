//! Unit tests for `device`.

use super::*;
use peerparty_protocol::input_shm::{InputMode, VirtualPad};

static PATHS_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn device_paths_are_told_without_copying() {
    let w = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let hid = w(r"\\?\HID#VID_054C&PID_0CE6#7&1&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}");
    let pad = w(r"\\.\hid#vid_045e&pid_028e&IG_00#8&2&0#{4d1e55b2}");
    for (p, is_hid, is_pad) in [
        (&hid, true, false),
        (&pad, true, true),
        (&w(r"C:\Games\x\data.pak"), false, false),
        (&w(r"\\?\hi"), false, false),
    ] {
        assert_eq!(hid_prefix(p.as_ptr().cast(), true), is_hid, "{p:?}");
        assert_eq!(is_hid_path(p), is_hid);
        assert_eq!(is_xinput_path(p), is_pad);
    }
    assert!(hid_prefix(c"\\\\.\\HID#x".as_ptr().cast(), false));
    assert!(!hid_prefix(c"\\\\.\\".as_ptr().cast(), false));
}

#[test]
fn only_the_copys_own_device_is_its_own() {
    let snap = |connected, hid_key| InputSnapshot {
        mode: InputMode::Virtual,
        pad: VirtualPad {
            connected,
            hid_key,
            ..Default::default()
        },
        ..Default::default()
    };
    let pad = |key| Hid {
        vid: 1,
        pid: 2,
        key,
        inst: 0,
        controller: true,
    };
    assert!(is_own(&pad(7), &snap(true, 7)));
    assert!(!is_own(&pad(8), &snap(true, 7)), "another player's");
    assert!(!is_own(&pad(0), &snap(true, 0)), "no key is nobody's");
    assert!(!is_own(&pad(7), &snap(false, 7)), "its controller is gone");
    // Without a serial number: by where it's plugged in.
    let unnamed = |inst| Hid {
        vid: 1,
        pid: 2,
        key: 0,
        inst,
        controller: true,
    };
    assert!(is_own(&unnamed(0x55), &snap(true, 0x55)));
    assert!(
        !is_own(&unnamed(0x56), &snap(true, 0x55)),
        "an identical pad in another port"
    );
    assert!(!unnamed(0).placed() && unnamed(0x55).placed() && pad(7).placed());
    assert_eq!(of_path(&[0]), None);
    assert_eq!(
        of_path(
            &"\\\\?\\nothing-here"
                .encode_utf16()
                .chain(Some(0))
                .collect::<Vec<_>>()
        ),
        None
    );
    assert_eq!(of_raw(0x7777_0000), None, "no such Raw Input device");
    assert!(is_others(&pad(8), &snap(true, 7)));
    assert!(!is_others(&pad(7), &snap(true, 7)));
    assert!(
        is_others(&pad(7), &snap(false, 0)),
        "a keyboard player's copy has no controller"
    );
    assert!(
        !is_others(
            &Hid {
                controller: false,
                ..pad(8)
            },
            &snap(true, 7)
        ),
        "not a controller: left alone"
    );
    // An empty seat (`!connected`) always allows unplugging even an unplaceable handle.
    assert!(may_unplug_for(0xdead, &unnamed(0), &snap(false, 0)));
}

#[test]
fn vendor_and_product_come_from_a_path() {
    assert_eq!(
        ids_in_path("\\\\?\\HID#VID_054C&PID_0CE6&MI_03#8&1&0&0000#{4d1e55b2}"),
        Some((0x054c, 0x0ce6))
    );
    assert_eq!(
        ids_in_path(
            "\\\\?\\HID#{00001124-0000-1000-8000-00805f9b34fb}_VID&0002054c_PID&0ce6#9&2&0&0000#{4d1e55b2}"
        ),
        Some((0x054c, 0x0ce6))
    );
    assert_eq!(
        ids_in_path(
            "\\\\?\\HID#{00001812-0000-1000-8000-00805f9b34fb}_Dev_VID&02045e_PID&0b13&REV&0509#9&2&0&0000#{4d1e55b2}"
        ),
        Some((0x045e, 0x0b13))
    );
    assert_eq!(
        ids_in_path("\\\\?\\HID#VID_054&PID_0CE6#8&1&0&0000#{4d1e55b2}"),
        None
    );
    assert_eq!(ids_in_path("\\\\?\\HID#Nothing"), None);
}

#[test]
fn hid_paths_are_told_apart() {
    let w = |s: &str| s.encode_utf16().collect::<Vec<_>>();
    assert!(is_hid_path(&w(
        "\\\\?\\HID#VID_054C&PID_0DF2#7&1&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}"
    )));
    assert!(is_hid_path(&w(
        "\\\\?\\hid#{00001124-0000-1000-8000-00805f9b34fb}_vid&0002054c"
    )));
    assert!(!is_hid_path(&w("C:\\Games\\save.dat")));
    assert!(!is_hid_path(&w("\\\\?\\USB#VID_045E&PID_028E")));
    assert!(!is_hid_path(&w("\\\\?\\hi")));
    assert!(is_xinput_path(&w(
        "\\\\?\\HID#VID_045E&PID_028E&IG_00#4&fb85800&0&0000#{4d1e55b2}"
    )));
    assert!(!is_xinput_path(&w(
        "\\\\?\\HID#VID_054C&PID_0DF2#7&1&0000#{4d1e55b2}"
    )));
    assert!(is_controller_usage(1, 5) && is_controller_usage(1, 4) && is_controller_usage(1, 8));
    assert!(
        is_controller_usage(2, 1) && is_controller_usage(2, 2),
        "flight stick and racing wheel"
    );
    assert!(!is_controller_usage(1, 6), "a keyboard");
    assert!(!is_controller_usage(0x0c, 5), "consumer controls");
    assert_eq!(
        xinput_ig_index(&w(
            "\\\\?\\HID#VID_045E&PID_028E&IG_00#4&fb85800&0&0000#{4d1e55b2}"
        )),
        Some(Some(0))
    );
    assert_eq!(
        xinput_ig_index(&w(
            "\\\\?\\HID#VID_045E&PID_028E&IG_02#4&fb85800&0&0000#{4d1e55b2}"
        )),
        Some(Some(2))
    );
    assert_eq!(
        xinput_ig_index(&w("\\\\?\\HID#VID_054C&PID_0DF2#7&1&0000#{4d1e55b2}")),
        None
    );
}

#[test]
fn record_path_populates_cached_path_for() {
    let _guard = PATHS_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let p: Vec<u16> = "\\\\?\\HID#VID_045E&PID_028E&IG_00#test_raw_cache#{4d1e55b2}\0"
        .encode_utf16()
        .collect();
    let h = Hid {
        vid: 0x045e,
        pid: 0x028e,
        key: 0,
        inst: 0x9988_7766,
        controller: true,
    };
    record_path(p.clone(), Some(h));
    assert_eq!(cached_path_for(0x9988_7766), Some(p));
}

#[test]
fn standby_anchor_allows_single_ig_pad_only_when_unseated_with_standby() {
    use peerparty_protocol::input_shm::INPUT_FLAG_PAD_STANDBY;
    assert_eq!(size_of::<HidpValueCaps>(), 72);
    assert_eq!(rest_axis_value(0, 65535, 16), 0x8000);
    assert_eq!(rest_axis_value(-32768, 32767, 16), 0);
    assert_eq!(rest_axis_value(0, 255, 8), 0x80);
    assert_eq!(rest_axis_value(0, -1, 16), 0x8000);

    let ig0: Vec<u16> = "\\\\?\\HID#VID_045E&PID_028E&IG_00#inst0#{4d1e55b2}\0"
        .encode_utf16()
        .collect();
    let ig1: Vec<u16> = "\\\\?\\HID#VID_045E&PID_028E&IG_01#inst1#{4d1e55b2}\0"
        .encode_utf16()
        .collect();
    let ds: Vec<u16> = "\\\\?\\HID#VID_054C&PID_0CE6#inst2#{4d1e55b2}\0"
        .encode_utf16()
        .collect();
    let h0 = Hid {
        vid: 0x045e,
        pid: 0x028e,
        key: 0,
        inst: 0x1001,
        controller: true,
    };
    let h1 = Hid {
        vid: 0x045e,
        pid: 0x028e,
        key: 0,
        inst: 0x1002,
        controller: true,
    };
    let hds = Hid {
        vid: 0x054c,
        pid: 0x0ce6,
        key: 0x2001,
        inst: 0x1003,
        controller: true,
    };

    let standby_snap = InputSnapshot {
        mode: InputMode::Virtual,
        flags: INPUT_FLAG_PAD_STANDBY,
        ..Default::default()
    };
    let no_standby_snap = InputSnapshot {
        mode: InputMode::Virtual,
        flags: 0,
        ..Default::default()
    };
    let connected_snap = InputSnapshot {
        mode: InputMode::Virtual,
        flags: INPUT_FLAG_PAD_STANDBY,
        pad: VirtualPad {
            connected: true,
            hid_key: 0x9999,
            ..Default::default()
        },
        ..Default::default()
    };
    let virtual_pad_snap = InputSnapshot {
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
    let uncorrelated_xinput_snap = InputSnapshot {
        mode: InputMode::Virtual,
        flags: 0,
        pad: VirtualPad {
            connected: true,
            xinput_slot: Some(2),
            hid_key: 0,
            ..Default::default()
        },
        ..Default::default()
    };

    set_standby_anchor(None);
    assert!(
        !is_standby_anchor_path(&ig0, &h0, &no_standby_snap),
        "off when standby flag is clear"
    );
    assert!(
        !is_standby_anchor_path(&ig0, &h0, &connected_snap),
        "off once a matched HID pad is connected"
    );
    assert!(
        !is_standby_anchor_path(&ds, &hds, &standby_snap),
        "never expose non-&IG_ HID pads in standby"
    );
    assert!(
        is_standby_anchor_path(&ig0, &h0, &standby_snap),
        "first &IG_ pad locks as standby anchor"
    );
    assert!(
        is_standby_anchor_path(&ig0, &h0, &standby_snap),
        "same &IG_ anchor stays allowed"
    );
    assert!(
        !is_standby_anchor_path(&ig1, &h1, &standby_snap),
        "second &IG_ pad is refused"
    );
    assert!(
        is_standby_anchor_path(&ig0, &h0, &virtual_pad_snap),
        "pure virtual SHM pad keeps single &IG_ carrier anchor"
    );
    assert!(
        !is_standby_anchor_path(&ig1, &h1, &virtual_pad_snap),
        "pure virtual SHM pad refuses second &IG_ pad"
    );
    assert!(
        is_standby_anchor_path(&ig0, &h0, &uncorrelated_xinput_snap),
        "uncorrelated XInput pad (hid_key == 0) keeps single &IG_ carrier anchor"
    );
    assert!(
        !is_standby_anchor_path(&ig1, &h1, &uncorrelated_xinput_snap),
        "uncorrelated XInput pad refuses second &IG_ pad"
    );
    set_standby_anchor(None);
}

#[test]
fn wine_steam_input_pipe_paths_parse_real_ids_and_slots() {
    let w = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let slot0 = w(r"\\.\pipe\HID#VID_045E&PID_028E&IG_00#054C&0CE6&0000#0#4321");
    let slot1 = w(r"\\.\pipe\HID#VID_045E&PID_028E&IG_00#054C&0CE6&0000#1#4321");
    let slot2 = w(r"\\.\pipe\HID#VID_045E&PID_028E&IG_00#VID_28DE&PID_11FF&REV_0100#2#9876");
    let other_pipe = w(r"\\.\pipe\peerparty_ipc_1234");

    assert!(is_hid_path(&slot0));
    assert!(hid_prefix(slot0.as_ptr().cast(), true));
    assert!(is_xinput_path(&slot0));
    assert!(!is_hid_path(&other_pipe));
    assert!(!hid_prefix(other_pipe.as_ptr().cast(), true));

    assert_eq!(xinput_ig_index(&slot0), Some(Some(0)));
    assert_eq!(xinput_ig_index(&slot1), Some(Some(1)));
    assert_eq!(xinput_ig_index(&slot2), Some(Some(2)));

    let h0 = of_path(&slot0).expect("slot 0 pipe path should synthesize Hid");
    let h1 = of_path(&slot1).expect("slot 1 pipe path should synthesize Hid");
    let h2 = of_path(&slot2).expect("slot 2 pipe path should synthesize Hid");
    assert_eq!((h0.vid, h0.pid, h0.controller), (0x054c, 0x0ce6, true));
    assert_eq!((h1.vid, h1.pid, h1.controller), (0x054c, 0x0ce6, true));
    assert_eq!((h2.vid, h2.pid, h2.controller), (0x28de, 0x11ff, true));
    assert!(h0.placed() && h1.placed() && h2.placed());
    assert_ne!(
        h0.inst, h1.inst,
        "identical controllers on distinct Steam Input slots must get distinct instance keys"
    );
    assert_eq!(of_path(&other_pipe), None);
}

#[test]
fn wine_xinput_guid_and_thread_name_match_case_insensitively() {
    let w = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    assert!(is_winexinput_path(&w(
        r"\\?\HID#VID_045E&PID_028E&IG_00#1&2&3#{6c53d5fd-6480-440f-b618-476750c5e1a6}"
    )));
    assert!(is_winexinput_path(&w(
        r"\\?\HID#VID_045E&PID_028E&IG_00#1&2&3#{6C53D5FD-6480-440F-B618-476750C5E1A6}"
    )));
    assert!(!is_winexinput_path(&w(
        r"\\?\HID#VID_045E&PID_028E&IG_00#1&2&3#{4d1e55b2-f16f-11cf-88cb-001111000030}"
    )));
    assert!(is_wine_xinput_thread_name(&w("wine_xinput_hid_update")));
    assert!(is_wine_xinput_thread_name(&w("WINE_XINPUT_HID_UPDATE")));
    assert!(!is_wine_xinput_thread_name(&w("wine_xinput_hid_update2")));
    assert!(!is_wine_xinput_thread_name(&w("game_input_thread")));
}

#[test]
fn non_ig_wine_pipe_path_is_not_reported_as_xinput_ig() {
    let w = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let non_ig = w(r"\\.\pipe\HID#VID_054C&PID_0CE6#054C&0CE6&0000#0#4321");
    assert!(!is_xinput_path(&non_ig));
    assert_eq!(xinput_ig_index(&non_ig), None);
    let hid = of_path(&non_ig).expect("non-IG pipe path still synthesizes Hid");
    assert_eq!((hid.vid, hid.pid, hid.controller), (0x054c, 0x0ce6, true));
}

#[test]
fn winexinput_handles_table_untracks_closed_handles_lock_free() {
    let handles = WinexinputHandles::new();
    assert!(!handles.contains(0));
    assert!(!handles.contains(usize::MAX));
    assert!(!handles.contains(0x120));

    handles.insert(0);
    handles.insert(usize::MAX);
    handles.insert(0x120);
    handles.insert(0x124);
    assert!(handles.contains(0x120));
    assert!(handles.contains(0x124));

    handles.remove(0x120);
    assert!(!handles.contains(0x120));
    assert!(handles.contains(0x124));

    // Duplicate inserts must not consume multiple slots.
    for _ in 0..WINEXINPUT_HANDLES_CAP {
        handles.insert(0x124);
    }
    handles.remove(0x124);
    assert!(!handles.contains(0x124));
}

#[test]
fn opened_vecdeque_evicts_oldest_fifo_at_cap() {
    let mut hs = STATE.opened.lock();
    let saved: Vec<_> = hs.iter().copied().collect();
    hs.clear();
    for i in 0..65usize {
        if hs.len() >= 64 {
            hs.pop_front();
        }
        hs.push_back((i + 1, false, i as u64));
    }
    assert_eq!(hs.len(), 64);
    assert_eq!(hs.front().copied(), Some((2, false, 1)));
    assert_eq!(hs.back().copied(), Some((65, false, 64)));
    hs.clear();
    hs.extend(saved);
}

#[test]
fn record_path_evicts_oldest_fifo_at_cap() {
    let _guard = PATHS_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    forget_devices();
    let make_path = |i: u16| vec![b'p' as u16, i + 1, 0];
    for i in 0..70u16 {
        record_path(make_path(i), None);
    }
    let paths = super::super::lock_state(&STATE.paths, "device::paths");
    assert_eq!(paths.len(), 64);
    assert_eq!(
        paths.front().map(|(p, _, _)| p.as_slice()),
        Some(make_path(6).as_slice())
    );
    assert_eq!(
        paths.back().map(|(p, _, _)| p.as_slice()),
        Some(make_path(69).as_slice())
    );
    drop(paths);
    forget_devices();
}
