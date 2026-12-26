use std::sync::atomic::AtomicU64;

use super::*;

/// A snapshot with every field set from `i`, its signed ones negative, so a mix of
/// two shows.
fn snapshot(i: u32) -> InputSnapshot {
    let n = i as i32;
    let mut keyboard = VirtualKeyboard {
        active: true,
        keys: [i; KEY_WORDS],
        device_key: 0,
    };
    keyboard.set(0xff, true);
    InputSnapshot {
        seq: 0,
        mode: InputMode::Virtual,
        flags: i,
        pad: VirtualPad {
            connected: true,
            buttons: i,
            left_trigger: i as u8,
            right_trigger: !i as u8,
            thumb_lx: (i as i16).wrapping_neg(),
            thumb_ly: i as i16,
            thumb_rx: i16::MIN,
            thumb_ry: i16::MAX,
            packet_number: i,
            xinput_slot: Some((i % 4) as u8),
            non_xinput_slot: Some((i % 8) as u8),
            hid_key: u64::from(i) << 32 | 0x1234,
            wgi_id: 0,
        },
        pads: [VirtualPad::default(); MAX_PADS_PER_INSTANCE],
        pad_count: 0,
        pad_claim_mask: 0,
        mouse: VirtualMouse {
            active: true,
            cursor_x: n.wrapping_neg(),
            cursor_y: n,
            delta_x: n.wrapping_mul(3),
            delta_y: n.wrapping_neg(),
            wheel_delta: n.wrapping_mul(120),
            buttons: MOUSE_LEFT | MOUSE_X2,
            device_key: 0,
            virtual_cursor: false,
        },
        keyboard,
        wheel: VirtualWheel {
            connected: true,
            steer: n.wrapping_neg(),
            throttle: i as u16,
            brake: u16::MAX,
            clutch: !i as u16,
            buttons: i,
        },
        pane: PaneProjection {
            dest_x: n.wrapping_neg(),
            dest_y: n,
            dest_w: 960,
            dest_h: 1080,
            uv_bits: PaneProjection::uv_to_bits([0.1, 0.0, 0.9, 1.0]),
            compositor_hwnd: u64::from(i) << 16 | 0x42,
            flags: POINTER_LIVE_OS | POINTER_COMPOSITOR_FRONT,
        },
    }
}

#[test]
fn the_layout_is_the_one_both_sides_use() {
    assert_eq!(std::mem::size_of::<InputHeader>(), INPUT_BLOCK_SIZE);
    let h = InputHeader::new();
    let base = &h as *const InputHeader as usize;
    let at = |p: &AtomicU32| p as *const AtomicU32 as usize - base;
    assert_eq!(
        [at(&h.magic), at(&h.seq), at(&h.mode), at(&h.flags)],
        [0, 4, 8, 12]
    );
    let p = &h.pad;
    assert_eq!(
        [
            at(&p.connected),
            at(&p.buttons),
            at(&p.left_trigger),
            at(&p.right_trigger),
            at(&p.thumb_lx),
            at(&p.thumb_ly),
            at(&p.thumb_rx),
            at(&p.thumb_ry),
            at(&p.packet_number)
        ],
        [16, 20, 24, 28, 32, 36, 40, 44, 48]
    );
    assert_eq!(
        [at(&p.xinput_slot), at(&p.hid_key_lo), at(&p.hid_key_hi)],
        [52, 56, 60]
    );
    let m = &h.mouse;
    assert_eq!(
        [
            at(&m.active),
            at(&m.cursor_x),
            at(&m.cursor_y),
            at(&m.delta_x),
            at(&m.delta_y),
            at(&m.wheel_delta),
            at(&m.buttons)
        ],
        [64, 68, 72, 76, 80, 84, 88]
    );
    assert_eq!(
        [
            at(&h.keyboard.active),
            at(&h.keyboard.keys[0]),
            at(&h.keyboard.keys[7])
        ],
        [96, 100, 128]
    );
    let w = &h.wheel;
    assert_eq!(
        [
            at(&w.connected),
            at(&w.steer),
            at(&w.throttle),
            at(&w.brake),
            at(&w.clutch),
            at(&w.buttons)
        ],
        [144, 148, 152, 156, 160, 164]
    );
    assert_eq!([at(&h.pane.dest_x), at(&h.pane.flags)], [176, 216]);
    assert_eq!(
        [
            at(&h.reserved[0]),
            at(&h.reserved[7]),
            at(&h.pad_non_xinput_slot)
        ],
        [220, 248, 252]
    );
    assert_eq!(INPUT_MAGIC.to_le_bytes(), *b"PPIN");
    for m in [
        InputMode::PassThrough,
        InputMode::BlockAll,
        InputMode::Virtual,
    ] {
        assert_eq!(InputMode::from_u32(m.as_u32()), Some(m));
    }
    assert_eq!(
        [
            InputMode::PassThrough.as_u32(),
            InputMode::BlockAll.as_u32(),
            InputMode::Virtual.as_u32()
        ],
        [0, 1, 2]
    );
    assert_eq!(InputMode::from_u32(3), None);
}

#[test]
fn snapshots_publish_and_come_back() {
    let h = InputHeader::new();
    assert!(!h.valid_magic());
    h.init();
    assert!(h.valid_magic());
    assert_eq!(
        h.mode(),
        InputMode::PassThrough,
        "a new block passes through"
    );
    assert_eq!(h.read_stable(), Some(InputSnapshot::default()));
    for i in [1, 0x8000, 0xdead_beef, u32::MAX] {
        let s = snapshot(i);
        h.publish(&InputSnapshot { seq: 12345, ..s });
        let got = h.read_stable().unwrap();
        assert_eq!(got, InputSnapshot { seq: got.seq, ..s }, "{i:#x}");
        assert_eq!(got.seq & 1, 0);
    }
    assert_eq!(
        h.read_stable().unwrap().seq,
        8,
        "two per publish, whatever the snapshot said"
    );
    assert_eq!(h.mode(), InputMode::Virtual);
    // The words as the hook reads them: signed values as their bits.
    assert_eq!(
        h.pad.thumb_rx.load(Ordering::Relaxed),
        i32::from(i16::MIN) as u32
    );
    assert_eq!(h.mouse.buttons.load(Ordering::Relaxed), 0b1_0001);
    // A mode from a newer hub passes through.
    h.mode.store(7, Ordering::Relaxed);
    assert_eq!(h.mode(), InputMode::PassThrough);
    assert_eq!(h.read_stable().unwrap().mode, InputMode::PassThrough);
    // Back to nothing.
    h.publish(&InputSnapshot {
        mode: InputMode::BlockAll,
        ..Default::default()
    });
    let s = h.read_stable().unwrap();
    assert_eq!(
        InputSnapshot { seq: 0, ..s },
        InputSnapshot {
            mode: InputMode::BlockAll,
            ..Default::default()
        }
    );
}

#[test]
fn a_snapshot_written_during_its_copy_is_not_taken() {
    let h = InputHeader::new();
    h.init();
    h.publish(&snapshot(1));
    assert!(h.read_stable().is_some());
    // The writer is halfway through when the reader looks.
    let odd = h.begin_write();
    assert_eq!(odd & 1, 1);
    h.set_words(&snapshot(2));
    assert_eq!(h.read_stable(), None);
    h.end_write(odd);
    assert_eq!(h.read_stable().map(|s| s.pad.buttons), Some(2));
    // Or finishes one between the reader's two looks.
    let copy = h.read();
    assert!(h.unchanged_since(&copy));
    h.publish(&snapshot(3));
    assert!(!h.unchanged_since(&copy), "a copy taken across a publish");
    // Or starts one between them.
    let copy = h.read();
    let odd = h.begin_write();
    assert!(!h.unchanged_since(&copy));
    h.end_write(odd);
    assert!(!h.unchanged_since(&copy), "and finishes it");
    // A writer that died mid-write leaves the sequence odd: the next one still ends even.
    h.seq.store(41, Ordering::Relaxed);
    assert_eq!(h.read_stable(), None);
    h.publish(&snapshot(4));
    assert_eq!(h.read_stable().map(|s| s.seq), Some(44));
    // The sequence wraps without ever reading as complete mid-write.
    for start in [u32::MAX - 1, u32::MAX] {
        h.seq.store(start, Ordering::Relaxed);
        let odd = h.begin_write();
        assert_eq!(odd & 1, 1, "{start}");
        assert_eq!(h.read_stable(), None);
        h.end_write(odd);
        assert_eq!(h.read_stable().map(|s| s.seq & 1), Some(0), "{start}");
    }
}

#[test]
fn keys_buttons_and_motion() {
    let mut k = VirtualKeyboard::default();
    for vk in 0..=255u8 {
        assert!(!k.is_down(vk));
    }
    for vk in [0u8, 1, 31, 32, 0x41, 0xa0, 0xff] {
        k.set(vk, true);
        assert!(k.is_down(vk), "{vk:#x}");
    }
    assert_eq!(k.keys[0], 1 | 2 | 1 << 31);
    assert_eq!(k.keys[1], 1);
    assert_eq!(k.keys[2], 1 << 1, "0x41 is A");
    assert_eq!(k.keys[5], 1, "0xa0 is left shift");
    assert_eq!(k.keys[7], 1 << 31);
    assert_eq!((0..=255u8).filter(|vk| k.is_down(*vk)).count(), 7);
    k.set(0x41, false);
    k.set(0x41, false);
    assert!(!k.is_down(0x41));
    assert!(k.is_down(0xa0), "the others stay");
    k.set(0xff, true);
    assert_eq!(k.keys[7], 1 << 31, "setting twice is once");

    let pad = VirtualPad {
        buttons: 0x0004_1000,
        ..Default::default()
    };
    assert_eq!((pad.xinput_buttons(), pad.extra_buttons()), (0x1000, 4));
    // A device's key is the same whoever computes it, its serial's case aside.
    assert_eq!(
        hid_key(0x054c, 0x09cc, "AB:CD"),
        hid_key(0x054c, 0x09cc, " ab:cd ")
    );
    assert_ne!(
        hid_key(0x054c, 0x09cc, "ab:cd"),
        hid_key(0x054c, 0x09cc, "ab:ce")
    );
    assert_ne!(hid_key(0x054c, 0x09cc, ""), 0);
    // Where it's plugged in: one key for every collection of one device, whoever
    // reads its path (any case, with or without the interface's GUID).
    let col1 = r"\\?\HID#VID_054C&PID_0CE6&MI_03&Col01#8&3a1b2c&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
    let col2 = r"\\?\hid#vid_054c&pid_0ce6&mi_03&col02#8&3a1b2c&0&0001#{884b96c3-56ef-11d1-bc8c-00a0c91405dd}";
    let other_port = r"\\?\HID#VID_054C&PID_0CE6&MI_03&Col01#8&99ffee&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
    assert_eq!(
        hid_instance(col1).as_deref(),
        Some("vid_054c&pid_0ce6&mi_03#8&3a1b2c&0")
    );
    assert_eq!(
        hid_instance_key(0x054c, 0x0ce6, col1),
        hid_instance_key(0x054c, 0x0ce6, col2)
    );
    assert_ne!(
        hid_instance_key(0x054c, 0x0ce6, col1),
        hid_instance_key(0x054c, 0x0ce6, other_port),
        "an identical pad elsewhere"
    );
    assert_ne!(
        hid_instance_key(0x054c, 0x0ce6, col1),
        Some(hid_key(0x054c, 0x0ce6, ""))
    );
    let bluetooth = r"\\?\HID#{00001124-0000-1000-8000-00805f9b34fb}_VID&0002054c_PID&0ce6#9&2b3c4d&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
    assert!(hid_instance(bluetooth).is_some());
    assert_eq!(
        hid_instance(r"\\?\USB#VID_045E&PID_028E#123#{x}"),
        None,
        "not a HID path"
    );
    assert_eq!(hid_instance(r"C:\saves\slot1.dat"), None);

    let earlier = VirtualMouse {
        delta_x: i32::MAX - 1,
        delta_y: 10,
        wheel_delta: -120,
        ..Default::default()
    };
    let now = VirtualMouse {
        delta_x: i32::MIN + 2,
        delta_y: 4,
        wheel_delta: 120,
        buttons: MOUSE_RIGHT | MOUSE_MIDDLE,
        ..Default::default()
    };
    assert_eq!(
        now.motion_since(&earlier),
        (4, -6, 240),
        "running totals wrap"
    );
    assert!(now.is_down(MOUSE_RIGHT) && now.is_down(MOUSE_MIDDLE));
    assert!(!now.is_down(MOUSE_LEFT) && !now.is_down(MOUSE_X1) && !now.is_down(MOUSE_X2));
}

#[test]
fn a_block_over_raw_memory() {
    let words: Vec<AtomicU32> = (0..INPUT_BLOCK_SIZE / 4 + 1)
        .map(|_| AtomicU32::new(0))
        .collect();
    let base = words.as_ptr() as *const u8;
    // SAFETY: the vector lives through the test, and only atomics touch it.
    let h = unsafe { InputHeader::from_raw(base, words.len() * 4) }.unwrap();
    h.init();
    h.publish(&snapshot(5));
    assert_eq!(words[0].load(Ordering::Acquire), INPUT_MAGIC);
    assert_eq!(words[1].load(Ordering::Acquire), 2, "the sequence at 4");
    assert_eq!(
        words[2].load(Ordering::Acquire),
        InputMode::Virtual.as_u32(),
        "the mode at 8"
    );
    assert_eq!(
        words[5].load(Ordering::Acquire),
        5,
        "the pad's buttons at 20"
    );
    assert_eq!(
        words[64].load(Ordering::Acquire),
        0,
        "nothing past the block"
    );
    assert!(
        // SAFETY: `words` lives for the test and contains only `AtomicU32`.
        unsafe { InputHeader::from_raw(base, INPUT_BLOCK_SIZE) }.is_some(),
        "exactly the block"
    );
    assert!(
        // SAFETY: `from_raw` rejects buffers shorter than `INPUT_BLOCK_SIZE`.
        unsafe { InputHeader::from_raw(base, INPUT_BLOCK_SIZE - 1) }.is_none(),
        "too short"
    );
    assert!(
        // SAFETY: `from_raw` rejects misaligned pointers before dereferencing.
        unsafe { InputHeader::from_raw(base.wrapping_add(2), 512) }.is_none(),
        "misaligned"
    );
    // SAFETY: `from_raw` rejects null pointers before dereferencing.
    assert!(unsafe { InputHeader::from_raw(std::ptr::null(), 512) }.is_none());
}

/// A writer and readers on their own threads: a reader only ever takes snapshots from
/// one publish, and their sequences never go back.
#[test]
fn readers_only_take_whole_snapshots() {
    const WRITES: u32 = if cfg!(miri) { 64 } else { 50_000 };
    let shared = std::sync::Arc::new(InputHeader::new());
    shared.init();
    let w = shared.clone();
    let writer = std::thread::spawn(move || {
        for i in 1..=WRITES {
            w.publish(&snapshot(i));
        }
    });
    let readers: Vec<_> = (0..3)
        .map(|_| {
            let h = shared.clone();
            std::thread::spawn(move || {
                let (mut last_seq, mut taken) = (0u32, 0u32);
                loop {
                    let done = h.seq.load(Ordering::Acquire) == WRITES * 2;
                    if let Some(s) = h.read_stable() {
                        assert_eq!(s.seq & 1, 0);
                        assert!(s.seq >= last_seq, "{} after {last_seq}", s.seq);
                        last_seq = s.seq;
                        if s.seq != 0 {
                            let i = s.seq / 2;
                            assert_eq!(
                                s,
                                InputSnapshot {
                                    seq: s.seq,
                                    ..snapshot(i)
                                },
                                "a snapshot from one publish"
                            );
                            taken += 1;
                        }
                    }
                    if done {
                        return taken;
                    }
                }
            })
        })
        .collect();
    writer.join().unwrap();
    for r in readers {
        assert!(r.join().unwrap() > 0);
    }
    assert_eq!(
        shared.read_stable(),
        Some(InputSnapshot {
            seq: WRITES * 2,
            ..snapshot(WRITES)
        })
    );
}

#[test]
fn pane_projection_round_trips_and_maps_clip() {
    let p = PaneProjection {
        dest_x: 960,
        dest_y: 0,
        dest_w: 960,
        dest_h: 1080,
        uv_bits: PaneProjection::uv_to_bits([0.25, 0.0, 0.75, 1.0]),
        compositor_hwnd: 0x1234,
        flags: POINTER_LIVE_OS | POINTER_COMPOSITOR_FRONT,
    };
    assert!(p.live_os() && p.compositor_front());
    // Middle of pane maps to middle of client (even with Fill UV crop).
    assert_eq!(
        p.project_to_client(960 + 480, 540, 1920, 1080),
        Some((960, 540))
    );
    assert_eq!(
        p.unproject_from_client(960, 540, 1920, 1080),
        Some((960 + 480, 540))
    );
    // Left edge of pane maps to u=0.25 of client (x=480), and unprojects back to pane left.
    assert_eq!(p.project_to_client(960, 0, 1920, 1080), Some((480, 0)));
    assert_eq!(p.unproject_from_client(480, 0, 1920, 1080), Some((960, 0)));
    // Outside pane clamps cleanly to the crop edges.
    assert_eq!(p.project_to_client(100, -50, 1920, 1080), Some((480, 0)));
    assert_eq!(
        p.project_to_client(2500, 2000, 1920, 1080),
        Some((1440, 1079))
    );
    // Full client clip maps to full pane dest; sub-rect inside crop maps proportionally.
    assert_eq!(
        p.project_clip_rect([0.0, 0.0, 1.0, 1.0]),
        Some([960, 0, 1920, 1080])
    );
    assert_eq!(
        p.project_clip_rect([0.25, 0.25, 0.75, 0.75]),
        Some([960, 270, 1920, 810])
    );
}

#[test]
fn cursor_channel_coalesces_moves_and_publishes_feedback() {
    let words: Vec<AtomicU32> = (0..(CURSOR_CHANNEL_OFFSET + CURSOR_CHANNEL_SIZE) / 4)
        .map(|_| AtomicU32::new(0))
        .collect();
    let base = words.as_ptr() as *const u8;
    assert!(
        // SAFETY: `from_mapping` rejects mappings too small for `CursorChannel`.
        unsafe { CursorChannel::from_mapping(base, INPUT_BLOCK_SIZE) }.is_none(),
        "256-byte block has no channel"
    );
    // SAFETY: `words` covers the full channel with atomic-only access for this test.
    let ch = unsafe { CursorChannel::from_mapping(base, words.len() * 4) }.unwrap();
    assert!(!ch.coalescing_active());
    assert_eq!(ch.read_feedback(), None);

    // Host posts move 1 -> in flight until hook acks.
    let s1 = ch.record_move(1, 10, 20);
    assert_eq!(s1, 1);
    assert!(!ch.is_move_acked(s1));
    assert_eq!(ch.latest_move_xy(), (10, 20));
    // Host records move 2 while move 1 is still in flight.
    let s2 = ch.record_move(1, 30, 40);
    assert_eq!(s2, 2);
    assert!(!ch.is_move_acked(s1));
    // Hook handles move 1 and acks the latest seq (2): s1 and s2 are both acked.
    assert_eq!(ch.ack_latest_move(), 2);
    assert!(ch.coalescing_active());
    assert!(ch.is_move_acked(s1));
    assert!(ch.is_move_acked(s2));

    // Feedback seqlock round-trip.
    let fb = CursorFeedback {
        seq: 0,
        handle: 0x0001_0003,
        flags: CURSOR_HAS_SHAPE | CURSOR_CLIPPED | CURSOR_HAS_CLIP_RECT,
        clip_bits: [
            0.0f32.to_bits(),
            0.25f32.to_bits(),
            1.0f32.to_bits(),
            0.75f32.to_bits(),
        ],
    };
    ch.publish_feedback(&fb, 7);
    let (got, shape_gen) = ch.read_feedback().unwrap();
    assert_eq!(shape_gen, 7);
    assert_eq!(got.handle, 0x0001_0003);
    assert!(got.has_shape() && got.clipped() && got.coalescing() && !got.hidden_shape());
    assert_eq!(got.clip_norm(), Some([0.0, 0.25, 1.0, 0.75]));
}

#[test]
fn pane_projection_handles_extreme_coords_and_nan_uvs() {
    let huge = PaneProjection {
        dest_x: 0,
        dest_y: 0,
        dest_w: u32::MAX,
        dest_h: u32::MAX,
        ..Default::default()
    };
    assert!(huge.project_clip_rect([0.0, 0.0, 1.0, 1.0]).is_some());
    let edge = PaneProjection {
        dest_x: i32::MAX,
        dest_y: 0,
        dest_w: 1,
        dest_h: 10,
        ..Default::default()
    };
    assert_eq!(edge.project_clip_rect([0.0, 0.0, 1.0, 1.0]), None);
    let nan_uv = PaneProjection {
        dest_w: 960,
        dest_h: 1080,
        uv_bits: PaneProjection::uv_to_bits([f32::NAN, 0.0, 1.0, 1.0]),
        ..Default::default()
    };
    assert_eq!(nan_uv.project_to_client(10, 10, 1920, 1080), None);
    assert_eq!(nan_uv.unproject_from_client(10, 10, 1920, 1080), None);
    assert_eq!(nan_uv.project_clip_rect([0.0, 0.0, 1.0, 1.0]), None);
}

#[test]
fn hid_instance_keeps_trailing_segment_for_single_collection_devices() {
    // Multi-collection HID device: Col01 and Col02 collapse to one physical device key.
    let col1 = r"\\?\HID#VID_054C&PID_0CE6&MI_03&Col01#8&3a1b2c&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
    let col2 = r"\\?\HID#VID_054C&PID_0CE6&MI_03&Col02#8&3a1b2c&0&0001#{4d1e55b2-f16f-11cf-88cb-001111000030}";
    assert_eq!(
        hid_instance_key(0x054c, 0x0ce6, col1),
        hid_instance_key(0x054c, 0x0ce6, col2)
    );
    // Single-collection XInput &IG_ controllers on a shared hub/bus whose trailing
    // instance segment differs MUST stay distinct (never collide in unique_keys).
    let ig_a = r"\\?\HID#VID_045E&PID_028E&IG_00#00&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
    let ig_b = r"\\?\HID#VID_045E&PID_028E&IG_00#00&0001#{4d1e55b2-f16f-11cf-88cb-001111000030}";
    assert_eq!(
        hid_instance(ig_a).as_deref(),
        Some("vid_045e&pid_028e&ig_00#00&0000")
    );
    assert_eq!(
        hid_instance(ig_b).as_deref(),
        Some("vid_045e&pid_028e&ig_00#00&0001")
    );
    assert_ne!(
        hid_instance_key(0x045e, 0x028e, ig_a),
        hid_instance_key(0x045e, 0x028e, ig_b)
    );
    // Wireless receiver pads differing in &IG_00 vs &IG_01 stay distinct.
    let rx0 =
        r"\\?\HID#VID_045E&PID_02A1&IG_00#8&1a2b3c&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
    let rx1 =
        r"\\?\HID#VID_045E&PID_02A1&IG_01#8&1a2b3c&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
    assert_ne!(
        hid_instance_key(0x045e, 0x02a1, rx0),
        hid_instance_key(0x045e, 0x02a1, rx1)
    );
}

#[test]
fn wgi_stable_id_matches_non_roamable_and_falls_back_to_ordinal() {
    let a = wgi_stable_id("HID\\VID_045E&PID_028E\\1", 0x045e, 0x028e, 0);
    let b = wgi_stable_id("  HID\\VID_045E&PID_028E\\1 ", 0x045e, 0x028e, 3);
    let c = wgi_stable_id("HID\\VID_045E&PID_028E\\2", 0x045e, 0x028e, 0);
    assert_ne!(a, 0);
    assert_eq!(a, b);
    assert_ne!(a, c);
    let ord0 = wgi_stable_id("", 0x045e, 0x028e, 0);
    let ord1 = wgi_stable_id("", 0x045e, 0x028e, 1);
    assert_ne!(ord0, 0);
    assert_ne!(ord0, ord1);
}

#[test]
fn cursor_bitmap_slot_round_trips_and_clears() {
    let words: Vec<AtomicU32> = (0..INPUT_SHM_SIZE / 4).map(|_| AtomicU32::new(0)).collect();
    let base = words.as_ptr() as *const u8;
    assert!(
        // SAFETY: `from_mapping` rejects mappings too small for `CursorBitmapSlot`.
        unsafe { CursorBitmapSlot::from_mapping(base, 4096) }.is_none(),
        "4 KiB mapping has no bitmap slot"
    );
    // SAFETY: `words` covers `INPUT_SHM_SIZE` with atomic-only access for this test.
    let slot = unsafe { CursorBitmapSlot::from_mapping(base, INPUT_SHM_SIZE) }.unwrap();
    let mut out = Vec::new();
    assert_eq!(slot.read_into(&mut out), None);
    let pixels: Vec<u8> = (0..(4 * 4 * 4) as u8).collect();
    slot.publish(5, 4, 4, 1, 2, &pixels);
    assert_eq!(slot.current_shape_gen(), 5);
    let meta = slot.read_into(&mut out).unwrap();
    assert_eq!(
        meta,
        CursorBitmapMeta {
            shape_gen: 5,
            width: 4,
            height: 4,
            hotspot_x: 1,
            hotspot_y: 2,
            flags: CURSOR_BMP_VALID
        }
    );
    assert_eq!(out, pixels);
    slot.clear(6);
    assert_eq!(slot.current_shape_gen(), 6);
    assert_eq!(slot.read_into(&mut out), None);
}

#[test]
fn fast_mouse_keyboard_and_multi_pads_round_trip() {
    let mut backing: Vec<AtomicU64> = (0..INPUT_SHM_SIZE / 8).map(|_| AtomicU64::new(0)).collect();
    let base = backing.as_mut_ptr() as *const u8;
    // SAFETY: `backing` is 8-byte aligned, `INPUT_SHM_SIZE` bytes, and atomic-only for this test.
    let fm = unsafe { FastMouseBlock::from_mapping(base, INPUT_SHM_SIZE) }.unwrap();
    // SAFETY: Same `backing` invariant as `fm` above; blocks occupy disjoint offsets.
    let fk = unsafe { FastKeyboardBlock::from_mapping(base, INPUT_SHM_SIZE) }.unwrap();
    // SAFETY: Same `backing` invariant as `fm` above; blocks occupy disjoint offsets.
    let mp = unsafe { MultiPadsBlock::from_mapping(base, INPUT_SHM_SIZE) }.unwrap();
    assert_eq!(fm.read(), None);
    assert_eq!(fk.read(), None);
    assert_eq!(mp.read_stable(), None);

    let k_key = kbm_device_key(
        r"\\?\HID#VID_046D&PID_C52B#7&1234&0&0000#{884b96c3-56ef-11d1-bc8c-00a0c91405dd}",
    );
    let m_key = kbm_device_key(
        r"\\?\HID#VID_046D&PID_C08B#7&5678&0&0000#{378de44c-56ef-11d1-bc8c-00a0c91405dd}",
    );
    assert_ne!(k_key, 0);
    assert_ne!(m_key, 0);
    assert_ne!(k_key, m_key);
    assert_eq!(
        k_key,
        kbm_device_key(
            r"\\.\hid#vid_046d&pid_c52b#7&1234&0&0000#{00000000-0000-0000-0000-000000000000}"
        )
    );

    fm.write(&VirtualMouse {
        active: true,
        cursor_x: -12,
        cursor_y: 420,
        delta_x: 10,
        delta_y: -5,
        wheel_delta: 120,
        buttons: MOUSE_LEFT,
        device_key: m_key,
        virtual_cursor: true,
    });
    fm.record_motion(3, -2, 100, 200);
    fm.record_buttons(MOUSE_RIGHT, MOUSE_LEFT);
    fm.record_wheel(-120);
    let got_m = fm.read().unwrap();
    assert_eq!((got_m.cursor_x, got_m.cursor_y), (100, 200));
    assert_eq!(
        (got_m.delta_x, got_m.delta_y, got_m.wheel_delta),
        (13, -7, 0)
    );
    assert_eq!(got_m.buttons, MOUSE_RIGHT);
    assert_eq!(got_m.device_key, m_key);
    assert!(got_m.active && got_m.virtual_cursor && fm.is_virtual_cursor());

    let mut kb = VirtualKeyboard {
        active: true,
        device_key: k_key,
        ..Default::default()
    };
    kb.set(0x57, true); // W
    fk.write(&kb);
    fk.set_key(0x41, true); // A
    fk.set_key(0x57, false);
    let got_k = fk.read().unwrap();
    assert!(got_k.active && got_k.is_down(0x41) && !got_k.is_down(0x57));
    assert_eq!(got_k.device_key, k_key);

    // Multi-pad: 2 controllers in one copy, including an Xbox #5 WGI overflow pad (`xinput_slot: None, wgi_id != 0`).
    let p0 = VirtualPad {
        connected: true,
        buttons: 0x1000,
        xinput_slot: Some(0),
        hid_key: 0xaa,
        wgi_id: 0x1111,
        ..Default::default()
    };
    let p1 = VirtualPad {
        connected: true,
        buttons: 0x2000,
        xinput_slot: None,
        non_xinput_slot: Some(0),
        hid_key: 0,
        wgi_id: 0x5555,
        ..Default::default()
    };
    mp.publish(&[p0, p1], 0b10);
    let (_seq, count, pads, claim_mask) = mp.read_stable().unwrap();
    assert_eq!((count, claim_mask), (2, 0b10));
    assert_eq!(pads[0], p0);
    assert_eq!(pads[1], p1);
    let snap = InputSnapshot::default().with_pads(&[p0, p1]);
    assert_eq!(snap.effective_pad_count(), 2);
    assert_eq!(snap.port_for_hid(0xaa), Some(0));
    assert_eq!(snap.port_for_wgi(0x5555), Some(1));
    assert_eq!(snap.port_for_xinput(0), Some(0));
}

#[test]
fn fast_mouse_block_is_tear_free_under_concurrent_high_rate_updates() {
    let mut backing = vec![0u64; INPUT_SHM_SIZE / 8];
    let base_addr = backing.as_mut_ptr() as usize;
    // SAFETY: `backing` lives across the joined writer thread and is accessed only via atomics.
    let fm =
        unsafe { FastMouseBlock::from_mapping(base_addr as *const u8, INPUT_SHM_SIZE) }.unwrap();
    fm.write(&VirtualMouse {
        active: true,
        cursor_x: 0,
        cursor_y: 0,
        virtual_cursor: true,
        ..Default::default()
    });
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let done_w = done.clone();
    const UPDATES: i32 = if cfg!(miri) { 64 } else { 20_000 };
    let writer = std::thread::spawn(move || {
        // SAFETY: `backing` stays alive until `writer.join()` completes; accesses are atomic.
        let fm = unsafe { FastMouseBlock::from_mapping(base_addr as *const u8, INPUT_SHM_SIZE) }
            .unwrap();
        for i in 1..=UPDATES {
            // Keep x == y so any torn 32-bit half would immediately break `cx == cy`.
            fm.record_motion(1, 2, i, i);
        }
        done_w.store(true, std::sync::atomic::Ordering::Release);
    });
    while !done.load(std::sync::atomic::Ordering::Acquire) {
        let (cx, cy) = fm.cursor_xy();
        assert_eq!(cx, cy, "cursor_packed must never tear between x and y");
    }
    writer.join().unwrap();
    let got = fm.read().unwrap();
    assert_eq!(
        (got.cursor_x, got.cursor_y, got.delta_x, got.delta_y),
        (UPDATES, UPDATES, UPDATES, UPDATES * 2)
    );
}

#[test]
fn fast_mouse_record_delta_and_write_cursor_and_meta_do_not_clobber_each_other() {
    let mut backing = vec![0u64; INPUT_SHM_SIZE / 8];
    let base = backing.as_mut_ptr() as *const u8;
    // SAFETY: `backing` is 8-byte aligned, `INPUT_SHM_SIZE` bytes, and atomic-only for this test.
    let fm = unsafe { FastMouseBlock::from_mapping(base, INPUT_SHM_SIZE) }.unwrap();
    fm.write(&VirtualMouse {
        active: true,
        cursor_x: 320,
        cursor_y: 240,
        delta_x: 10,
        delta_y: -5,
        buttons: MOUSE_LEFT,
        wheel_delta: 120,
        ..Default::default()
    });
    let g0 = fm.generation();
    fm.record_delta(7, -3);
    assert!(fm.generation() > g0);
    // `record_delta` preserves cursor coordinates while accumulating deltas.
    let got = fm.read().unwrap();
    assert_eq!((got.cursor_x, got.cursor_y), (320, 240));
    assert_eq!((got.delta_x, got.delta_y), (17, -8));

    // `write_cursor_and_meta` updates cursor & flags without overwriting deltas/buttons/wheel.
    fm.write_cursor_and_meta(400, 300, true, false, 0);
    let got2 = fm.read().unwrap();
    assert_eq!((got2.cursor_x, got2.cursor_y), (400, 300));
    assert_eq!(
        (got2.delta_x, got2.delta_y, got2.buttons, got2.wheel_delta),
        (17, -8, MOUSE_LEFT, 120)
    );
}

#[test]
fn pad_standby_flag_round_trips_through_input_header() {
    let mut backing = vec![0u64; INPUT_SHM_SIZE / 8];
    // SAFETY: `backing` is 8-byte aligned, `INPUT_SHM_SIZE` bytes, and atomic-only for this test.
    let hdr = unsafe { InputHeader::from_raw(backing.as_mut_ptr().cast::<u8>(), INPUT_SHM_SIZE) }
        .unwrap();
    hdr.init_mode(InputMode::Virtual);
    let snap = InputSnapshot {
        mode: InputMode::Virtual,
        flags: INPUT_FLAG_PAD_STANDBY,
        ..Default::default()
    };
    assert!(snap.is_pad_standby());
    hdr.publish(&snap);
    let got = hdr.read_stable().unwrap();
    assert_eq!(got.mode, InputMode::Virtual);
    assert_eq!(got.flags, INPUT_FLAG_PAD_STANDBY);
    assert!(got.is_pad_standby());

    let cleared = InputSnapshot {
        mode: InputMode::Virtual,
        flags: 0,
        ..Default::default()
    };
    hdr.publish(&cleared);
    let got2 = hdr.read_stable().unwrap();
    assert!(!got2.is_pad_standby());
}

#[test]
fn fast_path_generation_wrap_skips_zero_and_cursor_bitmap_clears_on_none() {
    let mut backing = vec![0u64; INPUT_SHM_SIZE / 8];
    let base = backing.as_mut_ptr().cast::<u8>();
    // SAFETY: `backing` is 8-byte aligned, `INPUT_SHM_SIZE` bytes, and atomic-only for this test.
    let fm = unsafe { FastMouseBlock::from_mapping(base, INPUT_SHM_SIZE) }.unwrap();
    // SAFETY: Same `backing` invariant as `fm` above; blocks occupy disjoint offsets.
    let fk = unsafe { FastKeyboardBlock::from_mapping(base, INPUT_SHM_SIZE) }.unwrap();
    fm.generation.store(u32::MAX, Ordering::Relaxed);
    fm.record_delta(1, 2);
    assert_ne!(fm.generation(), 0);
    assert!(fm.read().is_some());

    fk.generation.store(u32::MAX, Ordering::Relaxed);
    fk.set_key(0x41, true);
    assert_ne!(fk.generation.load(Ordering::Acquire), 0);
    assert!(fk.read().is_some());

    // SAFETY: Same `backing` invariant as `fm` above; blocks occupy disjoint offsets.
    let bmp = unsafe { CursorBitmapSlot::from_mapping(base, INPUT_SHM_SIZE) }.unwrap();
    bmp.publish(1, 1, 1, 0, 0, &[1, 2, 3, 4]);
    let mut out = vec![0xAA; 8];
    // Simulate an active writer (odd bmp_seq): `read_into` must return `None` and clear `out`.
    bmp.bmp_seq.store(3, Ordering::Release);
    assert_eq!(bmp.read_into(&mut out), None);
    assert!(out.is_empty());
}

#[test]
fn fast_path_generation_wrap_never_exposes_zero_to_concurrent_reader() {
    let backing: Vec<std::sync::atomic::AtomicU64> = (0..INPUT_SHM_SIZE / 8)
        .map(|_| std::sync::atomic::AtomicU64::new(0))
        .collect();
    let base = backing.as_ptr().cast::<u8>();
    // SAFETY: `backing` is 8-byte aligned, `INPUT_SHM_SIZE` bytes, and holds only `AtomicU64`.
    let fm = unsafe { FastMouseBlock::from_mapping(base, INPUT_SHM_SIZE) }.unwrap();
    fm.generation.store(u32::MAX, Ordering::Release);

    let done = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|s| {
        let reader = s.spawn(|| {
            while !done.load(Ordering::Acquire) {
                assert_ne!(
                    fm.generation(),
                    0,
                    "concurrent reader must never observe 0 during u32::MAX wraparound"
                );
            }
        });
        let wraps: usize = if cfg!(miri) { 64 } else { 20_000 };
        for _ in 0..wraps {
            fm.generation.store(u32::MAX, Ordering::Release);
            fm.record_delta(1, 0);
        }
        done.store(true, Ordering::Release);
        reader.join().unwrap();
    });
    assert_eq!(fm.generation(), 1);
}

#[test]
fn pane_projection_rotation_round_trips_and_projects_clip_rects() {
    for rot in 0..4u8 {
        let proj = PaneProjection {
            dest_x: -1000,
            dest_y: 200,
            dest_w: 800,
            dest_h: 600,
            uv_bits: PaneProjection::uv_to_bits([0.0, 0.0, 1.0, 1.0]),
            compositor_hwnd: 0,
            flags: POINTER_LIVE_OS | PaneProjection::rotation_flags(rot),
        };
        assert_eq!(proj.rotation(), rot);
        assert!(proj.live_os());

        // Asymmetric point near top-left of game client (100, 50) in 1000x500.
        let (sx, sy) = proj.unproject_from_client(100, 50, 1000, 500).unwrap();
        let (gx, gy) = proj.project_to_client(sx, sy, 1000, 500).unwrap();
        assert!(
            (gx - 100).abs() <= 2 && (gy - 50).abs() <= 2,
            "rot={rot}: ({sx},{sy}) -> ({gx},{gy}) expected ~(100,50)"
        );

        // Verify corner orientation for each quarter-turn.
        // Client top-left (u=0, v=0) -> screen:
        // rot 0: (-1000, 200), rot 1 (90° CW): (-201, 200), rot 2 (180°): (-201, 799), rot 3 (270° CW): (-1000, 799)
        let (tl_x, tl_y) = proj.unproject_from_client(0, 0, 1000, 500).unwrap();
        match rot {
            0 => assert_eq!((tl_x, tl_y), (-1000, 200)),
            1 => assert_eq!((tl_x, tl_y), (-201, 200)),
            2 => assert_eq!((tl_x, tl_y), (-201, 799)),
            3 => assert_eq!((tl_x, tl_y), (-1000, 799)),
            _ => unreachable!(),
        }

        // Clip rect covering top-left quadrant [0.0..0.5, 0.0..0.25] in client space.
        let clip = proj.project_clip_rect([0.0, 0.0, 0.5, 0.25]).unwrap();
        match rot {
            0 => assert_eq!(clip, [-1000, 200, -600, 350]),
            1 => assert_eq!(clip, [-400, 200, -200, 500]),
            2 => assert_eq!(clip, [-600, 650, -200, 800]),
            3 => assert_eq!(clip, [-1000, 500, -800, 800]),
            _ => unreachable!(),
        }
    }
}

#[test]
fn kbm_device_key_matches_reference_fnv1a64() {
    let reference = |path: &str| -> u64 {
        let trimmed = path.trim_end_matches('\0').trim();
        if trimmed.is_empty() {
            return 0;
        }
        let lower = trimmed.to_ascii_lowercase();
        let rest = lower
            .strip_prefix(r"\\?\")
            .or_else(|| lower.strip_prefix(r"\\.\"))
            .unwrap_or(&lower);
        let core = match rest.rfind("#{") {
            Some(at) => &rest[..at],
            None => rest,
        };
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        for &b in b"kbm:".iter().chain(core.as_bytes()) {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        if h == 0 { 1 } else { h }
    };
    let hid90 =
        r"\\?\HID#VID_046D&PID_C52B#7&1234AB56&0&0000#{884B96C3-56EF-11D1-BC8C-00A0C91405DD}";
    for case in [
        "",
        "   \t\n\0\0",
        hid90,
        r"\\.\ACPI#PNP0303#4&1A2B3C4D&0#{884b96c3-56ef-11d1-bc8c-00a0c91405dd}",
        "Plain_Device_Path_No_Prefix_Or_Guid",
    ] {
        assert_eq!(kbm_device_key(case), reference(case), "{case:?}");
    }
    assert_eq!(kbm_device_key(""), 0);
    assert_eq!(kbm_device_key("  \0\0"), 0);
    assert_ne!(kbm_device_key(hid90), 0);
}
