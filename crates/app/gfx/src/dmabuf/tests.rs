use super::wire::MsgReader;
use super::*;
use crate::ring::RingBlock;
use peerparty_protocol::frame_ring::{COLOR_SPACE_SRGB, FLAG_DMABUF_ACTIVE, SLOTS};
use peerparty_vk_proto::dmabuf::{
    DRM_FORMAT_MOD_LINEAR, DmabufFrame, DmabufHello, DmabufMsg, DmabufPlane, DmabufRelease,
    DmabufSurface, DmabufSurfaceReject, MAX_PLANES,
};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

#[path = "tests/epoch_tests.rs"]
mod epoch_tests;

pub(super) fn make_pipe_fd() -> OwnedFd {
    let mut fds = [-1i32; 2];
    // SAFETY: `fds` points to a 2-element `c_int` array populated by `pipe(2)`.
    assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
    // SAFETY: Both descriptors returned by `pipe(2)` are valid, open, and exclusively owned here.
    unsafe {
        let _ = OwnedFd::from_raw_fd(fds[1]);
        OwnedFd::from_raw_fd(fds[0])
    }
}

pub(super) fn sample_surface() -> DmabufSurface {
    let mut planes = [DmabufPlane::default(); MAX_PLANES];
    planes[0] = DmabufPlane {
        offset: 0,
        stride: 1280 * 4,
    };
    DmabufSurface {
        generation: 1,
        width: 1280,
        height: 720,
        vk_format: 44,
        dxgi_format: 87,
        color_space: COLOR_SPACE_SRGB,
        drm_modifier: DRM_FORMAT_MOD_LINEAR,
        plane_count: 1,
        slot_count: SLOTS as u8,
        planes,
        y_flip: false,
    }
}

#[test]
fn scm_rights_round_trips_surface_and_frame() {
    let (a, b) = UnixStream::pair().expect("socketpair");

    let surface = DmabufMsg::Surface(sample_surface());
    let pipes = [make_pipe_fd(), make_pipe_fd(), make_pipe_fd()];
    let raw_fds: Vec<RawFd> = pipes.iter().map(AsRawFd::as_raw_fd).collect();
    send_msg_with_fds(a.as_raw_fd(), &surface.encode(), &raw_fds).expect("send surface");

    let (payload, rx_fds) = recv_msg_with_fds(b.as_raw_fd(), SLOTS)
        .expect("recv surface")
        .expect("some surface");
    assert_eq!(DmabufMsg::decode(&payload), Some(surface));
    assert_eq!(rx_fds.len(), SLOTS);

    let frame = DmabufMsg::Frame(DmabufFrame {
        generation: 1,
        slot: 2,
        has_sync_fd: true,
        seq: 42,
    });
    let sync = make_pipe_fd();
    send_msg_with_fds(a.as_raw_fd(), &frame.encode(), &[sync.as_raw_fd()]).expect("send frame");

    let (payload, rx_sync) = recv_msg_with_fds(b.as_raw_fd(), SLOTS)
        .expect("recv frame")
        .expect("some frame");
    assert_eq!(DmabufMsg::decode(&payload), Some(frame));
    assert_eq!(rx_sync.len(), 1);
}

#[test]
fn receiver_handles_surface_frame_and_ring_flag() {
    let dir = std::env::temp_dir().join(format!("peerparty-dmabuf-test-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let ring = RingBlock::create_file(&dir, 777).expect("ring");
    let rx = DmabufReceiver::create(&dir, 777, 0).expect("receiver");
    rx.bind_ring(Some(ring.clone()));
    assert_eq!(
        ring.header().flags.load(Ordering::Acquire) & FLAG_DMABUF_ACTIVE,
        0
    );

    let client = UnixStream::connect(rx.sock_path()).expect("connect");
    let hello = DmabufMsg::Hello(DmabufHello { pid: 777, slot: 0 });
    send_msg_with_fds(client.as_raw_fd(), &hello.encode(), &[]).expect("send hello");

    let surf = sample_surface();
    let pipes = [make_pipe_fd(), make_pipe_fd(), make_pipe_fd()];
    let raw_fds: Vec<RawFd> = pipes.iter().map(AsRawFd::as_raw_fd).collect();
    send_msg_with_fds(
        client.as_raw_fd(),
        &DmabufMsg::Surface(surf).encode(),
        &raw_fds,
    )
    .expect("send surface");

    let sync = make_pipe_fd();
    let frame = DmabufFrame {
        generation: 1,
        slot: 1,
        has_sync_fd: true,
        seq: 7,
    };
    send_msg_with_fds(
        client.as_raw_fd(),
        &DmabufMsg::Frame(frame).encode(),
        &[sync.as_raw_fd()],
    )
    .expect("send frame");

    let deadline = Instant::now() + Duration::from_secs(2);
    while rx.latest_seq() == 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(rx.latest_seq(), 1);
    let got_surf = rx.surface().expect("surface stored");
    assert_eq!(got_surf.surface, surf);
    assert_eq!(got_surf.fds.len(), SLOTS);

    let (got_frame, got_sync) = rx.take_frame().expect("frame stored");
    assert_eq!(got_frame, frame);
    assert!(got_sync.is_some());

    // FLAG_DMABUF_ACTIVE stays clear until vkblit confirms import.
    assert_eq!(
        ring.header().flags.load(Ordering::Acquire) & FLAG_DMABUF_ACTIVE,
        0
    );
    rx.set_imported(true);
    assert_ne!(
        ring.header().flags.load(Ordering::Acquire) & FLAG_DMABUF_ACTIVE,
        0
    );

    // Host -> layer PaceRing fd arrives on Hello when a RingBlock is bound.
    let (pace_bytes, pace_fds) = recv_msg_with_fds(client.as_raw_fd(), 1)
        .expect("recv pace ring")
        .expect("some pace ring");
    assert_eq!(DmabufMsg::decode(&pace_bytes), Some(DmabufMsg::PaceRing));
    assert_eq!(pace_fds.len(), 1);

    // Host -> layer release message arrives cleanly.
    rx.send_release(1, 1);
    let (rel_bytes, rel_fds) = recv_msg_with_fds(client.as_raw_fd(), 1)
        .expect("recv release")
        .expect("some release");
    assert_eq!(
        DmabufMsg::decode(&rel_bytes),
        Some(DmabufMsg::Release(DmabufRelease {
            generation: 1,
            slot: 1
        }))
    );
    assert!(rel_fds.is_empty());

    // Disconnect clears FLAG_DMABUF_ACTIVE and surface state.
    drop(client);
    let deadline = Instant::now() + Duration::from_secs(2);
    while (ring.header().flags.load(Ordering::Acquire) & FLAG_DMABUF_ACTIVE) != 0
        && Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        ring.header().flags.load(Ordering::Acquire) & FLAG_DMABUF_ACTIVE,
        0
    );
    assert!(rx.surface().is_none());

    let sock_path = rx.sock_path().to_string();
    drop(rx);
    assert!(!Path::new(&sock_path).exists(), "socket removed on drop");
    drop(ring);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn listener_releases_overwritten_and_surface_replaced_frames() {
    let dir =
        std::env::temp_dir().join(format!("peerparty-dmabuf-rel-test-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let rx = DmabufReceiver::create(&dir, 778, 0).expect("receiver");

    let client = UnixStream::connect(rx.sock_path()).expect("connect");
    let hello = DmabufMsg::Hello(DmabufHello { pid: 778, slot: 0 });
    send_msg_with_fds(client.as_raw_fd(), &hello.encode(), &[]).expect("send hello");

    let surf1 = sample_surface();
    let pipes = [make_pipe_fd(), make_pipe_fd(), make_pipe_fd()];
    let raw_fds: Vec<RawFd> = pipes.iter().map(AsRawFd::as_raw_fd).collect();
    send_msg_with_fds(
        client.as_raw_fd(),
        &DmabufMsg::Surface(surf1).encode(),
        &raw_fds,
    )
    .expect("send surface 1");

    // Frame 0 on slot 0 is overwritten by Frame 1 on slot 1 before take_frame().
    let f0 = DmabufFrame {
        generation: 1,
        slot: 0,
        has_sync_fd: false,
        seq: 1,
    };
    send_msg_with_fds(client.as_raw_fd(), &DmabufMsg::Frame(f0).encode(), &[]).expect("send f0");
    let deadline = Instant::now() + Duration::from_secs(2);
    while rx.latest_seq() < 1 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(rx.latest_seq(), 1);

    let f1 = DmabufFrame {
        generation: 1,
        slot: 1,
        has_sync_fd: false,
        seq: 2,
    };
    send_msg_with_fds(client.as_raw_fd(), &DmabufMsg::Frame(f1).encode(), &[]).expect("send f1");
    let deadline = Instant::now() + Duration::from_secs(2);
    while rx.latest_seq() < 2 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(rx.latest_seq(), 2);

    let (rel_bytes, _) = recv_msg_with_fds(client.as_raw_fd(), 1)
        .expect("recv release for overwritten frame")
        .expect("some release");
    assert_eq!(
        DmabufMsg::decode(&rel_bytes),
        Some(DmabufMsg::Release(DmabufRelease {
            generation: 1,
            slot: 0
        }))
    );

    // Replacing active surface while f1 (slot 1) is unconsumed must also release slot 1.
    let mut surf2 = sample_surface();
    surf2.generation = 2;
    let pipes2 = [make_pipe_fd(), make_pipe_fd(), make_pipe_fd()];
    let raw_fds2: Vec<RawFd> = pipes2.iter().map(AsRawFd::as_raw_fd).collect();
    send_msg_with_fds(
        client.as_raw_fd(),
        &DmabufMsg::Surface(surf2).encode(),
        &raw_fds2,
    )
    .expect("send surface 2");

    let (rel_bytes2, _) = recv_msg_with_fds(client.as_raw_fd(), 1)
        .expect("recv release for surface-replaced frame")
        .expect("some release");
    assert_eq!(
        DmabufMsg::decode(&rel_bytes2),
        Some(DmabufMsg::Release(DmabufRelease {
            generation: 1,
            slot: 1
        }))
    );
    assert!(rx.take_frame().is_none());

    drop(client);
    drop(rx);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn listener_sends_host_caps_on_hello_and_forwards_surface_reject() {
    let dir =
        std::env::temp_dir().join(format!("peerparty-dmabuf-caps-test-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let rx = DmabufReceiver::create(&dir, 779, 0).expect("receiver");
    let caps = DmabufHostCaps {
        device_uuid: [0x42; 16],
        driver_uuid: [0x24; 16],
        supports_modifiers: true,
        formats: vec![peerparty_vk_proto::dmabuf::DmabufFormatModifiers {
            vk_format: 44,
            modifiers: vec![0x0200_0000_0000_0001, DRM_FORMAT_MOD_LINEAR],
        }],
    };
    rx.set_host_caps(Some(caps.clone()));

    let client = UnixStream::connect(rx.sock_path()).expect("connect");
    let hello = DmabufMsg::Hello(DmabufHello { pid: 779, slot: 0 });
    send_msg_with_fds(client.as_raw_fd(), &hello.encode(), &[]).expect("send hello");

    let (caps_bytes, _) = recv_msg_with_fds(client.as_raw_fd(), 1)
        .expect("recv host caps")
        .expect("some host caps");
    assert_eq!(
        DmabufMsg::decode(&caps_bytes),
        Some(DmabufMsg::HostCaps(caps))
    );

    rx.send_surface_reject(5, true);
    let (rej_bytes, _) = recv_msg_with_fds(client.as_raw_fd(), 1)
        .expect("recv surface reject")
        .expect("some reject");
    assert_eq!(
        DmabufMsg::decode(&rej_bytes),
        Some(DmabufMsg::SurfaceReject(DmabufSurfaceReject {
            generation: 5,
            force_linear: true
        }))
    );

    drop(client);
    drop(rx);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn recv_msg_with_fds_fails_closed_on_mid_frame_timeout() {
    use std::io::Write;

    let (mut writer, reader) = UnixStream::pair().expect("socketpair");
    reader
        .set_read_timeout(Some(Duration::from_millis(20)))
        .expect("timeout");

    // Write a 4-byte length prefix claiming 16 bytes, plus only 2 payload bytes.
    writer.write_all(&16u32.to_le_bytes()).expect("write len");
    writer
        .write_all(&[0xaa, 0xbb])
        .expect("write partial payload");

    let err = recv_msg_with_fds(reader.as_raw_fd(), 1).expect_err("mid-frame timeout must fail");
    assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
}

#[test]
fn concurrent_host_sends_preserve_message_framing() {
    let dir =
        std::env::temp_dir().join(format!("peerparty-dmabuf-conc-test-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let rx = DmabufReceiver::create(&dir, 780, 0).expect("receiver");

    let client = UnixStream::connect(rx.sock_path()).expect("connect");
    let hello = DmabufMsg::Hello(DmabufHello { pid: 780, slot: 0 });
    send_msg_with_fds(client.as_raw_fd(), &hello.encode(), &[]).expect("send hello");

    // Wait until the listener has accepted and stored the peer stream.
    let deadline = Instant::now() + Duration::from_secs(2);
    while !rx.has_peer() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(rx.has_peer());

    let rx1 = rx.clone();
    let rx2 = rx.clone();
    let t1 = std::thread::spawn(move || {
        for g in 1..=50u32 {
            rx1.send_release(g, (g % 3) as u8);
        }
    });
    let t2 = std::thread::spawn(move || {
        for g in 101..=150u32 {
            rx2.send_surface_reject(g, true);
        }
    });
    t1.join().unwrap();
    t2.join().unwrap();

    let mut releases = 0usize;
    let mut rejects = 0usize;
    for _ in 0..100 {
        let (bytes, fds) = recv_msg_with_fds(client.as_raw_fd(), 1)
            .expect("recv concurrent msg")
            .expect("some msg");
        assert!(fds.is_empty());
        match DmabufMsg::decode(&bytes) {
            Some(DmabufMsg::Release(_)) => releases += 1,
            Some(DmabufMsg::SurfaceReject(_)) => rejects += 1,
            other => panic!("unexpected or corrupt message: {other:?}"),
        }
    }
    assert_eq!((releases, rejects), (50, 50));

    drop(client);
    drop(rx);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn msg_reader_handles_coalesced_frames_with_and_without_fds_and_mid_frame_timeout() {
    use std::io::Write;

    let (mut a, b) = UnixStream::pair().expect("socketpair");
    b.set_read_timeout(Some(Duration::from_millis(20)))
        .expect("timeout");
    let mut reader = MsgReader::new();

    // Send three back-to-back messages before reading: Frame with sync_fd, Frame
    // without sync_fd, and Surface with 3 fds.
    let f1 = DmabufFrame {
        generation: 1,
        slot: 0,
        has_sync_fd: true,
        seq: 10,
    };
    let sync = make_pipe_fd();
    send_msg_with_fds(
        a.as_raw_fd(),
        &DmabufMsg::Frame(f1).encode(),
        &[sync.as_raw_fd()],
    )
    .expect("send f1");

    let f2 = DmabufFrame {
        generation: 1,
        slot: 1,
        has_sync_fd: false,
        seq: 11,
    };
    send_msg_with_fds(a.as_raw_fd(), &DmabufMsg::Frame(f2).encode(), &[]).expect("send f2");

    let surf = sample_surface();
    let pipes = [make_pipe_fd(), make_pipe_fd(), make_pipe_fd()];
    let raw_fds: Vec<RawFd> = pipes.iter().map(AsRawFd::as_raw_fd).collect();
    send_msg_with_fds(a.as_raw_fd(), &DmabufMsg::Surface(surf).encode(), &raw_fds)
        .expect("send surface");

    let (m1, fds1) = reader
        .recv_next(b.as_raw_fd())
        .expect("recv f1")
        .expect("some f1");
    assert_eq!(m1, DmabufMsg::Frame(f1));
    assert!(fds1.into_one().is_some());

    let (m2, fds2) = reader
        .recv_next(b.as_raw_fd())
        .expect("recv f2")
        .expect("some f2");
    assert_eq!(m2, DmabufMsg::Frame(f2));
    assert!(fds2.into_one().is_none());

    let (m3, fds3) = reader
        .recv_next(b.as_raw_fd())
        .expect("recv surf")
        .expect("some surf");
    assert_eq!(m3, DmabufMsg::Surface(surf));
    assert_eq!(fds3.into_vec().len(), SLOTS);

    // Clean boundary timeout returns WouldBlock/TimedOut; mid-frame timeout returns BrokenPipe.
    let idle_err = reader.recv_next(b.as_raw_fd()).expect_err("idle timeout");
    assert!(matches!(
        idle_err.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    ));

    a.write_all(&20u32.to_le_bytes()).expect("partial len");
    a.write_all(&[1, 2, 3]).expect("partial payload");
    let mid_err = reader
        .recv_next(b.as_raw_fd())
        .expect_err("mid-frame timeout must fail closed");
    assert_eq!(mid_err.kind(), io::ErrorKind::BrokenPipe);
}

#[test]
fn msg_reader_rejects_excess_fds_instead_of_shifting() {
    let (a, b) = UnixStream::pair().expect("socketpair");
    b.set_read_timeout(Some(Duration::from_millis(50)))
        .expect("timeout");
    let mut reader = MsgReader::new();

    // Send a 0-fd Frame message with an unexpected attached fd.
    let bad = DmabufFrame {
        generation: 1,
        slot: 0,
        has_sync_fd: false,
        seq: 1,
    };
    let stray = make_pipe_fd();
    send_msg_with_fds(
        a.as_raw_fd(),
        &DmabufMsg::Frame(bad).encode(),
        &[stray.as_raw_fd()],
    )
    .expect("send bad frame");

    let err = reader
        .recv_next(b.as_raw_fd())
        .expect_err("excess fd must fail closed");
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
}

#[test]
fn token_and_base_hex_match_lowercase_byte_format() {
    let sample: [u8; 8] = [0x00, 0x0f, 0x10, 0x9a, 0xab, 0xcd, 0xef, 0xff];
    assert_eq!(peerparty_base::hex(&sample), "000f109aabcdefff");
    assert_eq!(peerparty_base::hex(&sample).len(), 16);
    assert_eq!(peerparty_base::hex(&sample).capacity(), 16);

    for chunk in 0u8..32 {
        let base = chunk * 8;
        let bytes: [u8; 8] = std::array::from_fn(|i| base + i as u8);
        let expected: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let actual = peerparty_base::hex(&bytes);
        assert_eq!(actual, expected);
        assert_eq!(actual.len(), 16);
        assert_eq!(actual.capacity(), 16);
    }

    let tok = super::imp::token();
    assert_eq!(tok.len(), 16);
    assert_eq!(tok.capacity(), 16);
    assert!(
        tok.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    );
}
