use super::*;
use crate::dmabuf::wire::SendQueue;

#[test]
fn early_connect_receives_prepopulated_and_updated_host_caps() {
    let dir = std::env::temp_dir().join(format!(
        "peerparty-dmabuf-early-caps-test-{}",
        std::process::id()
    ));
    let _ = std::fs::create_dir_all(&dir);
    let rx = DmabufReceiver::create(&dir, 781, 0).expect("receiver");
    let initial_caps = DmabufHostCaps {
        device_uuid: [0x11; 16],
        driver_uuid: [0x22; 16],
        supports_modifiers: true,
        formats: vec![peerparty_vk_proto::dmabuf::DmabufFormatModifiers {
            vk_format: 44,
            modifiers: vec![0x0100_0000_0000_0004, DRM_FORMAT_MOD_LINEAR],
        }],
    };
    // Pre-populate host caps before any client connects (simulating pre-spawn probe).
    rx.set_host_caps(Some(initial_caps.clone()));

    let client = UnixStream::connect(rx.sock_path()).expect("connect");
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("read timeout");
    let hello = DmabufMsg::Hello(DmabufHello { pid: 781, slot: 0 });
    send_msg_with_fds(client.as_raw_fd(), &hello.encode(), &[]).expect("send hello");

    let (caps_bytes, caps_fds) = recv_msg_with_fds(client.as_raw_fd(), 4)
        .expect("recv initial host caps")
        .expect("initial host caps msg");
    assert!(caps_fds.is_empty());
    assert_eq!(
        DmabufMsg::decode(&caps_bytes),
        Some(DmabufMsg::HostCaps(initial_caps.clone()))
    );

    // Setting identical caps again must be a no-op (no duplicate sent).
    rx.set_host_caps(Some(initial_caps));

    // Updating to authoritative compositor caps pushes immediately to the connected peer.
    let updated_caps = DmabufHostCaps {
        device_uuid: [0x33; 16],
        driver_uuid: [0x44; 16],
        supports_modifiers: true,
        formats: vec![peerparty_vk_proto::dmabuf::DmabufFormatModifiers {
            vk_format: 44,
            modifiers: vec![0x0200_0000_0000_0001, DRM_FORMAT_MOD_LINEAR],
        }],
    };
    rx.set_host_caps(Some(updated_caps.clone()));
    let (upd_bytes, upd_fds) = recv_msg_with_fds(client.as_raw_fd(), 4)
        .expect("recv updated host caps")
        .expect("updated host caps msg");
    assert!(upd_fds.is_empty());
    assert_eq!(
        DmabufMsg::decode(&upd_bytes),
        Some(DmabufMsg::HostCaps(updated_caps))
    );

    drop(client);
    drop(rx);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn early_connect_before_host_caps_receives_push_when_caps_arrive() {
    let dir = std::env::temp_dir().join(format!(
        "peerparty-dmabuf-late-caps-test-{}",
        std::process::id()
    ));
    let _ = std::fs::create_dir_all(&dir);
    let rx = DmabufReceiver::create(&dir, 782, 1).expect("receiver");

    // Client connects and sends Hello before host caps are available.
    let client = UnixStream::connect(rx.sock_path()).expect("connect");
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("read timeout");
    let hello = DmabufMsg::Hello(DmabufHello { pid: 782, slot: 1 });
    send_msg_with_fds(client.as_raw_fd(), &hello.encode(), &[]).expect("send hello");

    // Wait until listener has accepted the peer before setting host caps.
    let deadline = Instant::now() + Duration::from_secs(2);
    while !rx.has_peer() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(rx.has_peer(), "peer should be accepted");

    let caps = DmabufHostCaps {
        device_uuid: [0x55; 16],
        driver_uuid: [0x66; 16],
        supports_modifiers: true,
        formats: vec![peerparty_vk_proto::dmabuf::DmabufFormatModifiers {
            vk_format: 44,
            modifiers: vec![0x0100_0000_0000_0004, DRM_FORMAT_MOD_LINEAR],
        }],
    };
    rx.set_host_caps(Some(caps.clone()));

    let (caps_bytes, caps_fds) = recv_msg_with_fds(client.as_raw_fd(), 4)
        .expect("recv late host caps")
        .expect("late host caps msg");
    assert!(caps_fds.is_empty());
    assert_eq!(
        DmabufMsg::decode(&caps_bytes),
        Some(DmabufMsg::HostCaps(caps))
    );

    drop(client);
    drop(rx);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn send_queue_preserves_framing_across_wouldblock() {
    use std::io::Read;

    let (tx, mut rx) = UnixStream::pair().expect("socketpair");
    let sndbuf: libc::c_int = 4096;
    // SAFETY: `tx` is an open socket fd and `sndbuf` is a valid `c_int` buffer matching `size_of::<libc::c_int>()`.
    unsafe {
        libc::setsockopt(
            tx.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_SNDBUF,
            (&sndbuf as *const libc::c_int).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        );
    }

    let mut queue = SendQueue::new();
    queue.set_active_peer(1);
    let mut accepted = Vec::new();
    let mut hit_wouldblock = false;
    for generation in 1..=4096u32 {
        let msg = DmabufMsg::Release(DmabufRelease {
            generation,
            slot: (generation % 3) as u8,
        });
        match queue.send_msg(1, tx.as_raw_fd(), &msg, &[]) {
            Ok(()) => accepted.push(generation),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                hit_wouldblock = true;
                break;
            }
            Err(e) => panic!("unexpected send error: {e}"),
        }
    }
    assert!(hit_wouldblock, "expected WouldBlock when send buffer fills");

    rx.set_nonblocking(true).expect("rx nonblocking");
    let mut raw = Vec::new();
    let mut tmp = [0u8; 4096];
    loop {
        match rx.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => raw.extend_from_slice(&tmp[..n]),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            Err(e) => panic!("rx read error: {e}"),
        }
    }

    let final_gen = 9999u32;
    queue
        .send_msg(
            1,
            tx.as_raw_fd(),
            &DmabufMsg::Release(DmabufRelease {
                generation: final_gen,
                slot: 1,
            }),
            &[],
        )
        .expect("send after drain");
    accepted.push(final_gen);

    loop {
        match rx.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => raw.extend_from_slice(&tmp[..n]),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            Err(e) => panic!("rx read error: {e}"),
        }
    }

    let mut off = 0usize;
    let mut decoded = Vec::new();
    while off < raw.len() {
        let len = u32::from_le_bytes(raw[off..off + 4].try_into().unwrap()) as usize;
        let payload = &raw[off + 4..off + 4 + len];
        match DmabufMsg::decode(payload) {
            Some(DmabufMsg::Release(r)) => decoded.push(r.generation),
            other => panic!("unexpected or corrupt message: {other:?}"),
        }
        off += 4 + len;
    }
    assert_eq!(decoded, accepted);
}

#[test]
fn send_queue_rejects_stale_peer_without_corrupting_active_pending() {
    use std::io::Read;

    let (tx1, rx1) = UnixStream::pair().expect("socketpair 1");
    drop(rx1); // Closed peer 1 would return EPIPE if written.

    let (tx2, mut rx2) = UnixStream::pair().expect("socketpair 2");
    let sndbuf: libc::c_int = 4096;
    // SAFETY: `tx2` is an open socket fd and `sndbuf` is a valid `c_int` buffer matching `size_of::<libc::c_int>()`.
    unsafe {
        libc::setsockopt(
            tx2.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_SNDBUF,
            (&sndbuf as *const libc::c_int).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        );
    }

    let mut queue = SendQueue::new();
    queue.set_active_peer(1);
    queue.clear_peer();
    let err = queue
        .send_msg(
            1,
            tx1.as_raw_fd(),
            &DmabufMsg::Release(DmabufRelease {
                generation: 1,
                slot: 0,
            }),
            &[],
        )
        .expect_err("disconnected peer must be rejected");
    assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);

    queue.set_active_peer(2);
    let mut accepted = Vec::new();
    for generation in 1..=4096u32 {
        let msg = DmabufMsg::Release(DmabufRelease {
            generation,
            slot: (generation % 3) as u8,
        });
        match queue.send_msg(2, tx2.as_raw_fd(), &msg, &[]) {
            Ok(()) => accepted.push(generation),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            Err(e) => panic!("unexpected send error on peer 2: {e}"),
        }
    }

    // A concurrent stale send from peer 1 must neither flush peer 2's pending
    // remainder onto peer 1 nor clear peer 2's pending buffer on EPIPE.
    let stale_err = queue
        .send_msg(
            1,
            tx1.as_raw_fd(),
            &DmabufMsg::Release(DmabufRelease {
                generation: 777,
                slot: 0,
            }),
            &[],
        )
        .expect_err("stale peer 1 must be rejected while peer 2 is active");
    assert_eq!(stale_err.kind(), io::ErrorKind::BrokenPipe);

    rx2.set_nonblocking(true).expect("rx2 nonblocking");
    let mut raw = Vec::new();
    let mut tmp = [0u8; 4096];
    loop {
        match rx2.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => raw.extend_from_slice(&tmp[..n]),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            Err(e) => panic!("rx2 read error: {e}"),
        }
    }

    queue
        .send_msg(
            2,
            tx2.as_raw_fd(),
            &DmabufMsg::Release(DmabufRelease {
                generation: 8888,
                slot: 2,
            }),
            &[],
        )
        .expect("peer 2 send after drain");
    accepted.push(8888);

    loop {
        match rx2.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => raw.extend_from_slice(&tmp[..n]),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            Err(e) => panic!("rx2 read error: {e}"),
        }
    }

    let mut off = 0usize;
    let mut decoded = Vec::new();
    while off < raw.len() {
        let len = u32::from_le_bytes(raw[off..off + 4].try_into().unwrap()) as usize;
        let payload = &raw[off + 4..off + 4 + len];
        match DmabufMsg::decode(payload) {
            Some(DmabufMsg::Release(r)) => decoded.push(r.generation),
            other => panic!("unexpected or corrupt message: {other:?}"),
        }
        off += 4 + len;
    }
    assert_eq!(decoded, accepted);
}

#[test]
fn reconnect_assigns_distinct_surface_epoch_and_fences_peer_messages() {
    let dir = std::env::temp_dir().join(format!(
        "peerparty-dmabuf-epoch-test-{}",
        std::process::id()
    ));
    let _ = std::fs::create_dir_all(&dir);
    let ring = RingBlock::create_file(&dir, 1001).expect("ring");
    let rx = DmabufReceiver::create(&dir, 1001, 0).expect("receiver");
    rx.bind_ring(Some(ring.clone()));

    // Peer 1 connects and announces generation 1.
    let c1 = UnixStream::connect(rx.sock_path()).expect("connect c1");
    let hello1 = DmabufMsg::Hello(DmabufHello { pid: 1001, slot: 0 });
    send_msg_with_fds(c1.as_raw_fd(), &hello1.encode(), &[]).expect("hello1");
    let surf = sample_surface();
    let pipes1 = [make_pipe_fd(), make_pipe_fd(), make_pipe_fd()];
    let raw1: Vec<RawFd> = pipes1.iter().map(AsRawFd::as_raw_fd).collect();
    send_msg_with_fds(c1.as_raw_fd(), &DmabufMsg::Surface(surf).encode(), &raw1).expect("surface1");

    let deadline = Instant::now() + Duration::from_secs(2);
    let s1 = loop {
        if let Some(s) = rx.surface() {
            break s;
        }
        assert!(Instant::now() < deadline, "timed out waiting for surface 1");
        std::thread::sleep(Duration::from_millis(5));
    };
    assert!(s1.surface_epoch > 0);
    assert!(s1.peer_id > 0);

    // Multi-monitor ref-counted import: two monitors acquire; dropping one keeps
    // FLAG_DMABUF_ACTIVE set until the second also releases.
    rx.acquire_import(s1.peer_id);
    rx.acquire_import(s1.peer_id);
    assert!(rx.is_imported());
    assert_ne!(
        ring.header().flags.load(Ordering::Acquire) & FLAG_DMABUF_ACTIVE,
        0
    );
    rx.release_import(s1.peer_id);
    assert!(rx.is_imported());
    assert_ne!(
        ring.header().flags.load(Ordering::Acquire) & FLAG_DMABUF_ACTIVE,
        0
    );
    rx.release_import(s1.peer_id);
    assert!(!rx.is_imported());
    assert_eq!(
        ring.header().flags.load(Ordering::Acquire) & FLAG_DMABUF_ACTIVE,
        0
    );

    // Peer 1 disconnects; Peer 2 connects and reuses generation == 1.
    drop(c1);
    let deadline = Instant::now() + Duration::from_secs(2);
    while rx.surface().is_some() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(rx.surface().is_none());

    let c2 = UnixStream::connect(rx.sock_path()).expect("connect c2");
    let hello2 = DmabufMsg::Hello(DmabufHello { pid: 1002, slot: 0 });
    send_msg_with_fds(c2.as_raw_fd(), &hello2.encode(), &[]).expect("hello2");
    let pipes2 = [make_pipe_fd(), make_pipe_fd(), make_pipe_fd()];
    let raw2: Vec<RawFd> = pipes2.iter().map(AsRawFd::as_raw_fd).collect();
    send_msg_with_fds(c2.as_raw_fd(), &DmabufMsg::Surface(surf).encode(), &raw2).expect("surface2");

    let deadline = Instant::now() + Duration::from_secs(2);
    let s2 = loop {
        if let Some(s) = rx.surface() {
            break s;
        }
        assert!(Instant::now() < deadline, "timed out waiting for surface 2");
        std::thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(s2.surface.generation, s1.surface.generation);
    assert!(s2.surface_epoch > s1.surface_epoch);
    assert_ne!(s2.peer_id, s1.peer_id);

    // Drain initial PaceRing on c2.
    let (pace_bytes, _pace_fds) = recv_msg_with_fds(c2.as_raw_fd(), 1)
        .expect("recv pace ring")
        .expect("some pace ring");
    assert_eq!(DmabufMsg::decode(&pace_bytes), Some(DmabufMsg::PaceRing));

    // Peer 2 sends a frame on reused generation == 1; a stale take_frame_for_epoch
    // for s1 must leave it intact so s2's import pass can consume it without leaking
    // the slot.
    let f2 = DmabufFrame {
        generation: 1,
        slot: 0,
        has_sync_fd: false,
        seq: 1,
    };
    let seq_before = rx.latest_seq();
    send_msg_with_fds(c2.as_raw_fd(), &DmabufMsg::Frame(f2).encode(), &[])
        .expect("send peer 2 frame");
    let deadline = Instant::now() + Duration::from_secs(2);
    while rx.latest_seq() == seq_before && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(rx.take_frame_for_epoch(s1.surface_epoch).is_none());
    let (got_f2, _) = rx
        .take_frame_for_epoch(s2.surface_epoch)
        .expect("peer 2 frame preserved for s2 epoch");
    assert_eq!(got_f2, f2);

    // Peer 2 is imported; a stale release_import / send_release_for_peer /
    // send_surface_reject_for_peer tagged with peer 1 must be ignored.
    rx.acquire_import(s2.peer_id);
    rx.release_import(s1.peer_id);
    assert!(rx.is_imported());
    rx.send_release_for_peer(s1.peer_id, 1, 0);
    rx.send_surface_reject_for_peer(s1.peer_id, 1, true);
    rx.send_release_for_peer(s2.peer_id, 1, 2);

    let (rel_bytes, _rel_fds) = recv_msg_with_fds(c2.as_raw_fd(), 1)
        .expect("recv peer 2 release")
        .expect("some peer 2 release");
    assert_eq!(
        DmabufMsg::decode(&rel_bytes),
        Some(DmabufMsg::Release(DmabufRelease {
            generation: 1,
            slot: 2
        }))
    );
    drop(c2);
    drop(rx);
    let _ = std::fs::remove_dir_all(&dir);
}
