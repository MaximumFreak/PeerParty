use super::*;
use peerparty_protocol::input_shm::{INPUT_BLOCK_SIZE, VirtualPad};
use peerparty_protocol::transport::{FileShm, ShmBacking};

#[test]
fn file_input_block_maps_and_reads_snapshots() {
    let path = FileShm::path_in(
        &std::env::temp_dir(),
        std::process::id(),
        &[0x44, 0x22, 0x99, 0x01],
    );
    let _ = std::fs::remove_file(&path);
    let shm = FileShm::create(&path, INPUT_BLOCK_SIZE as u64).unwrap();
    let writer = InputHeader::new();
    writer.init();
    let want = InputSnapshot {
        mode: InputMode::Virtual,
        pad: VirtualPad {
            connected: true,
            buttons: 0x1000,
            left_trigger: 128,
            right_trigger: 255,
            thumb_lx: 12345,
            thumb_ly: -23456,
            thumb_rx: 500,
            thumb_ry: -500,
            packet_number: 7,
            ..Default::default()
        },
        ..Default::default()
    };
    writer.publish(&want);
    let bytes: Vec<u8> = (0..INPUT_BLOCK_SIZE / 4)
        // SAFETY: `writer` is a live `InputHeader` covering `INPUT_BLOCK_SIZE` bytes of aligned `u32` words.
        .flat_map(|i| unsafe {
            (*(&writer as *const InputHeader as *const u32).add(i)).to_le_bytes()
        })
        .collect();
    {
        use std::io::Write;
        (&shm.file).write_all(&bytes).unwrap();
    }
    let backing = ShmBacking::FileMmap {
        path: path.display().to_string(),
    }
    .to_env_string();
    let (base, size, _writable) = open(&backing).expect("file input block maps");
    assert_eq!(size, INPUT_BLOCK_SIZE);
    // SAFETY: `open` returned a valid mapped `InputHeader` of `INPUT_BLOCK_SIZE` bytes.
    let reader = unsafe { InputHeader::from_raw(base as *const u8, size) }.unwrap();
    let got = read_from(reader).unwrap();
    assert_eq!(got.mode, InputMode::Virtual);
    assert_eq!(got.pad, want.pad);
    // SAFETY: `base` was mapped by `open` above and is no longer referenced.
    unsafe {
        windows_sys::Win32::System::Memory::UnmapViewOfFile(
            windows_sys::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS {
                Value: base as *mut _,
            },
        );
    }
    shm.remove().unwrap();
}

/// While the session is writing (or keeps rewriting) a copy's input, a read is the
/// last whole snapshot or controllers held still, never a Virtual one read torn: a
/// half-written pad reads as unplugged, and the game would drop its player.
#[test]
fn contention_never_reads_a_torn_unplugged_pad() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let whole = |s: &InputSnapshot| {
        s.mode == InputMode::BlockAll || (s.mode == InputMode::Virtual && s.pad.connected)
    };
    // Stuck mid-write: the session's writer stopped between its two sequence bumps.
    let stuck = InputHeader::new();
    stuck.init();
    stuck.publish(&InputSnapshot {
        mode: InputMode::Virtual,
        pad: VirtualPad {
            connected: true,
            ..Default::default()
        },
        ..Default::default()
    });
    stuck.seq.fetch_add(1, Ordering::AcqRel);
    for _ in 0..8 {
        let got = read_from(&stuck).unwrap();
        assert!(whole(&got), "stuck writer: {got:?}");
    }
    // A torn read on a different block never inherits `LAST` from an earlier block.
    let other = InputHeader::new();
    other.init();
    other.publish(&InputSnapshot {
        mode: InputMode::Virtual,
        pad: VirtualPad {
            connected: true,
            buttons: 0xBEEF,
            ..Default::default()
        },
        ..Default::default()
    });
    assert_eq!(read_from(&other).unwrap().pad.buttons, 0xBEEF);
    let fresh_stuck = InputHeader::new();
    fresh_stuck.init();
    fresh_stuck.publish(&InputSnapshot {
        mode: InputMode::Virtual,
        pad: VirtualPad {
            connected: true,
            ..Default::default()
        },
        ..Default::default()
    });
    fresh_stuck.seq.fetch_add(1, Ordering::AcqRel);
    assert_eq!(read_from(&fresh_stuck).unwrap().mode, InputMode::BlockAll);
    // A writer that never stops: every read is whole.
    let busy: &'static InputHeader = Box::leak(Box::new(InputHeader::new()));
    busy.init();
    busy.publish(&InputSnapshot {
        mode: InputMode::Virtual,
        pad: VirtualPad {
            connected: true,
            ..Default::default()
        },
        ..Default::default()
    });
    let stop: &'static AtomicBool = Box::leak(Box::new(AtomicBool::new(false)));
    let writer = std::thread::spawn(move || {
        let mut n = 0u32;
        while !stop.load(Ordering::Relaxed) {
            n = n.wrapping_add(1);
            busy.publish(&InputSnapshot {
                mode: InputMode::Virtual,
                pad: VirtualPad {
                    connected: true,
                    buttons: n,
                    packet_number: n,
                    ..Default::default()
                },
                ..Default::default()
            });
        }
    });
    let until = std::time::Instant::now() + std::time::Duration::from_millis(300);
    let mut reads = 0;
    while std::time::Instant::now() < until {
        let got = read_from(busy).unwrap();
        assert!(whole(&got), "busy writer: {got:?}");
        reads += 1;
    }
    stop.store(true, Ordering::Relaxed);
    writer.join().unwrap();
    assert!(reads > 0);
}

#[test]
fn block_all_read_preserves_standby_flag() {
    let header = InputHeader::new();
    header.init();
    header.publish(&InputSnapshot {
        mode: InputMode::BlockAll,
        flags: peerparty_protocol::input_shm::INPUT_FLAG_PAD_STANDBY,
        ..Default::default()
    });
    let got = read_from(&header).unwrap();
    assert_eq!(got.mode, InputMode::BlockAll);
    assert!(
        got.is_pad_standby(),
        "BlockAll must preserve INPUT_FLAG_PAD_STANDBY for startup cloaked standby"
    );
}

#[test]
fn shm_state_generation_advances_on_new_mapping_and_preserves_on_reattach() {
    let shm = ShmState::new();
    assert_eq!(shm.generation(), 0);

    // Failed attach leaves generation untouched.
    assert_eq!(shm.attach_with("block-a", |_| None), AttachOutcome::Failed);
    assert_eq!(shm.generation(), 0);

    // First successful attach stamps generation 1.
    assert_eq!(
        shm.attach_with("block-a", |_| Some((0x1000, INPUT_BLOCK_SIZE, true))),
        AttachOutcome::AttachedNew { generation: 1 }
    );
    assert_eq!(shm.generation(), 1);

    // Seed cached snapshot/mode/pads; idempotent re-attach must preserve them & generation.
    *crate::sys::lock(&shm.last) = Some((0x1000, InputSnapshot::default()));
    shm.last_mode
        .store(InputMode::Virtual.as_u32(), Ordering::Relaxed);
    let mut opens = 0u32;
    assert_eq!(
        shm.attach_with("block-a", |_| {
            opens += 1;
            Some((0x9999, INPUT_BLOCK_SIZE, true))
        }),
        AttachOutcome::AlreadyAttached { generation: 1 }
    );
    assert_eq!(opens, 0, "idempotent re-attach must not re-open SHM");
    assert_eq!(shm.generation(), 1);
    assert!(crate::sys::lock(&shm.last).is_some());
    assert_eq!(
        shm.last_mode.load(Ordering::Relaxed),
        InputMode::Virtual.as_u32()
    );

    // Switching to a different SHM block advances generation to 2 and clears caches.
    assert_eq!(
        shm.attach_with("block-b", |_| Some((0x2000, INPUT_BLOCK_SIZE, true))),
        AttachOutcome::AttachedNew { generation: 2 }
    );
    assert_eq!(shm.generation(), 2);
    assert!(crate::sys::lock(&shm.last).is_none());
    assert!(shm.last_pads.lock().is_none());
    assert_eq!(shm.last_mode.load(Ordering::Relaxed), u32::MAX);

    // Reclaim leaked test View allocations.
    let v = shm.view.swap(std::ptr::null_mut(), Ordering::AcqRel);
    if !v.is_null() {
        // SAFETY: `v` was allocated via `Box::into_raw(Box::new(View { .. }))` inside `attach_with`.
        let _ = unsafe { Box::from_raw(v) };
    }
}

#[test]
fn snap_stamp_ignores_stale_pads_from_previous_block() {
    let prev_seen = SEEN.with(std::cell::Cell::get);
    let prev_pads = SEEN_PADS.with(std::cell::Cell::get);

    SEEN.with(|c| c.set(Some((0x2000, 12, InputSnapshot::default()))));
    SEEN_PADS.with(|c| {
        c.set(Some((
            0x1000,
            99,
            1,
            [VirtualPad::default(); MAX_PADS_PER_INSTANCE],
            0,
        )));
    });
    assert_eq!(snap_stamp(), (0x2000, 12, 0));

    SEEN_PADS.with(|c| {
        c.set(Some((
            0x2000,
            42,
            1,
            [VirtualPad::default(); MAX_PADS_PER_INSTANCE],
            0,
        )));
    });
    assert_eq!(snap_stamp(), (0x2000, 12, 42));

    SEEN.with(|c| c.set(prev_seen));
    SEEN_PADS.with(|c| c.set(prev_pads));
}

#[test]
fn read_from_contention_falls_back_to_thread_local_seen() {
    let header = InputHeader::new();
    header.init();
    header.publish(&InputSnapshot {
        mode: InputMode::Virtual,
        pad: VirtualPad {
            connected: true,
            buttons: 0x1000,
            ..Default::default()
        },
        ..Default::default()
    });
    let first = read_from(&header).unwrap();
    assert_eq!(first.mode, InputMode::Virtual);
    assert_eq!(first.pad.buttons, 0x1000);

    // Simulate `SHM.last` missing (e.g. `try_lock` missed or cleared) while the writer
    // holds an odd seqlock sequence; thread-local `SEEN` should still stand in instead
    // of degrading to `BlockAll`.
    *crate::sys::lock(&SHM.last) = None;
    header.seq.fetch_add(1, Ordering::AcqRel);
    let fallback = read_from(&header).unwrap();
    assert_eq!(fallback.mode, InputMode::Virtual);
    assert_eq!(fallback.pad.buttons, 0x1000);
}

#[test]
fn read_flags_and_pane_reads_stable_and_skips_odd_seq() {
    let header = InputHeader::new();
    header.init();
    let pane = peerparty_protocol::input_shm::PaneProjection {
        dest_x: 120,
        dest_y: 80,
        dest_w: 1280,
        dest_h: 720,
        uv_bits: [
            0.0f32.to_bits(),
            0.25f32.to_bits(),
            1.0f32.to_bits(),
            0.75f32.to_bits(),
        ],
        compositor_hwnd: 0x0000_0001_2345_6789,
        flags: peerparty_protocol::input_shm::POINTER_LIVE_OS
            | peerparty_protocol::input_shm::POINTER_COMPOSITOR_FRONT,
    };
    let flags = peerparty_protocol::input_shm::INPUT_FLAG_PAD_HELD;
    header.publish(&InputSnapshot {
        mode: InputMode::Virtual,
        flags,
        pane,
        ..Default::default()
    });
    assert_eq!(read_flags_and_pane(&header), Some((flags, pane)));

    // Mid-write (odd sequence): must return `None` so caller falls back to `read_from`.
    header.seq.fetch_add(1, Ordering::AcqRel);
    assert_eq!(read_flags_and_pane(&header), None);
}
