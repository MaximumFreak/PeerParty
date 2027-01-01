use std::net::{Ipv4Addr, SocketAddrV4};

use peerparty_core::sync::traced::{Mutex, MutexGuard};

use super::addr::{AF_INET, AF_INET6, parse, parse_addr, rewritten, rewritten_addr, tcp_target};
use super::pending::{
    MAX_PENDING, OV_EVENT, PENDING, Pending, STATUS_PENDING, event_bit, event_bit_index,
    nt_status_ok, ov_event, should_wrap_io,
};
use super::state::STATE;
use super::wait::signalled;
use super::ws2::{ConnectPlan, WsaBuf, gather_wsabufs, plan_connect_with, wsabufs_total_len};

unsafe extern "system" fn routine(_: u32, _: u32, _: *mut u8, _: u32) {}

/// The tests that use `PENDING` or `STATE` take turns so shared state stays isolated.
static SERIAL: Mutex<()> = Mutex::new("net.ipfwd.test.serial", ());

fn reset_globals() {
    PENDING.reset();
    STATE.reset();
}

/// RAII guard that serializes tests mutating process-global `ipfwd` state,
/// resets `PENDING` and `STATE` on entry and drop (including across panics),
/// and clears any tracked `vlan` own-socket registrations on drop.
#[must_use = "dropping the guard releases ipfwd test serialization and resets global state"]
struct IpfwdTestGuard {
    own_sockets: Vec<usize>,
    _turn: MutexGuard<'static, ()>,
}

impl IpfwdTestGuard {
    fn new() -> Self {
        let turn = crate::sys::lock(&SERIAL);
        reset_globals();
        Self {
            own_sockets: Vec::new(),
            _turn: turn,
        }
    }

    /// Registers a synthetic socket handle to be cleared from `vlan`'s own-socket
    /// table on drop (and clears any stale entry immediately).
    fn track_own_socket(&mut self, sock: usize) {
        crate::net::vlan::clear_own_socket(sock);
        if !self.own_sockets.contains(&sock) {
            self.own_sockets.push(sock);
        }
    }
}

impl Drop for IpfwdTestGuard {
    fn drop(&mut self) {
        for sock in self.own_sockets.drain(..) {
            crate::net::vlan::clear_own_socket(sock);
        }
        reset_globals();
    }
}

/// Acquires [`IpfwdTestGuard`] for a test that mutates process-global `ipfwd` state.
fn scoped_ipfwd_test() -> IpfwdTestGuard {
    IpfwdTestGuard::new()
}

#[test]
fn overlapped_receives_are_tracked_until_collected() {
    let _guard = scoped_ipfwd_test();
    let plain = Pending {
        socket: 5,
        from: 0x1000,
        cap: 16,
        routine: None,
        event: 0,
    };
    let with_routine = Pending {
        socket: 5,
        from: 0x2000,
        cap: 16,
        routine: Some(routine),
        event: 0,
    };
    PENDING.note_pending(1, plain);
    PENDING.note_pending(2, with_routine);
    assert!(PENDING.any_pending());
    // Collected once; a second completion of the same OVERLAPPED isn't ours.
    assert_eq!(PENDING.completed(1, false).map(|p| p.from), Some(0x1000));
    assert!(PENDING.completed(1, true).is_none());
    // Overflowing forgets the plain ones, never one whose routine we stand in for.
    for ov in 100..100 + MAX_PENDING {
        PENDING.note_pending(ov, plain);
    }
    PENDING.note_pending(9, plain);
    assert!(PENDING.take_pending(2).is_some_and(|p| p.routine.is_some()));
    assert!(PENDING.take_pending(100).is_none());
    assert!(PENDING.take_pending(9).is_some());
    assert!(PENDING.take_pending(100 + MAX_PENDING - 1).is_some());
    PENDING.reset();

    // Left behind (collected unseen), then the OVERLAPPED reused: forgotten, unless
    // a routine of ours still has to run.
    PENDING.note_pending(3, plain);
    PENDING.note_pending(4, with_routine);
    PENDING.overlapped_reused(3);
    PENDING.overlapped_reused(4);
    assert!(PENDING.take_pending(3).is_none());
    assert!(PENDING.take_pending(4).is_some());
    // A completion naming another socket isn't this receive's.
    PENDING.note_pending(6, plain);
    assert!(PENDING.completed_on(7, 6, true).is_none());
    assert!(PENDING.completed_on(5, 6, false).is_some());
    // A sender buffer no longer there isn't read (address 0x1000 is never mapped).
    PENDING.note_pending(8, plain);
    assert!(PENDING.completed(8, true).is_some());
}

#[test]
fn routine_overflow_never_evicts_in_flight_routines() {
    let _guard = scoped_ipfwd_test();
    let with_routine = Pending {
        socket: 5,
        from: 0x2000,
        cap: 16,
        routine: Some(routine),
        event: 0,
    };
    let plain = Pending {
        socket: 5,
        from: 0x1000,
        cap: 16,
        routine: None,
        event: 0,
    };
    // Fill both tables to MAX_PENDING with routine-bearing entries.
    for ov in 1..=MAX_PENDING {
        PENDING.note_pending(ov, with_routine);
        PENDING.insert_routine(ov, routine);
    }
    assert_eq!(PENDING.routines_len(), MAX_PENDING);
    // Overflowing note_pending must keep every existing routine-bearing entry and routine.
    PENDING.note_pending(MAX_PENDING + 1, plain);
    assert!(!PENDING.contains(MAX_PENDING + 1));
    assert!(PENDING.contains(1));
    assert_eq!(PENDING.routines_len(), MAX_PENDING);
    // Overflowing insert_routine must retain all existing routines and also store the new one.
    PENDING.insert_routine(MAX_PENDING + 2, routine);
    assert_eq!(PENDING.routines_len(), MAX_PENDING + 1);
    assert!(PENDING.take_routine(1).is_some());
    assert!(PENDING.take_routine(MAX_PENDING + 2).is_some());
}

/// A receive the game collects by waiting on its OVERLAPPED's event is taken once the
/// wait says that event is set and the OVERLAPPED says it finished.
#[test]
fn a_receive_waited_for_by_its_event_is_collected() {
    let _guard = scoped_ipfwd_test();
    let mut ov = vec![0usize; 8];
    ov[0] = STATUS_PENDING;
    ov[OV_EVENT / size_of::<usize>()] = 0x1234;
    let at = ov.as_mut_ptr() as usize;
    // SAFETY: `ov` is a valid zeroed OVERLAPPED buffer with `event` populated.
    assert_eq!(unsafe { ov_event(at as *mut u8) }, 0x1234);
    let from = [0u8; 16];
    PENDING.note_pending(
        at,
        Pending {
            socket: 5,
            from: from.as_ptr() as usize,
            cap: 16,
            routine: None,
            event: 0x1234,
        },
    );
    assert_eq!(PENDING.event_pending_count(), 1);
    PENDING.completed_by_events(&[0x1234]);
    assert!(PENDING.contains(at), "still running");
    ov[0] = 0;
    PENDING.completed_by_events(&[0x9999]);
    assert!(PENDING.contains(at), "another event");
    PENDING.completed_by_events(&[0x1234]);
    assert!(!PENDING.contains(at), "finished and waited for");
    let hs = [7usize, 8, 9];
    // SAFETY: `hs` holds 3 valid usize entries matching `count = 3`.
    assert_eq!(unsafe { signalled(1, 3, hs.as_ptr(), false) }, [8]);
    // SAFETY: `hs` holds 3 valid usize entries matching `count = 3`.
    assert_eq!(unsafe { signalled(0, 3, hs.as_ptr(), true) }, [7, 8, 9]);
    assert!(
        // SAFETY: `hs` holds 3 valid usize entries matching `count = 3`.
        unsafe { signalled(258, 3, hs.as_ptr(), false) }.is_empty(),
        "WAIT_TIMEOUT"
    );
    assert_eq!(PENDING.event_pending_count(), 0, "counted out again");
}

#[test]
fn addresses_parse_and_rewrite_in_their_own_family() {
    let mut v4 = [0u8; 16];
    v4[0..2].copy_from_slice(&AF_INET.to_le_bytes());
    v4[2..4].copy_from_slice(&7777u16.to_be_bytes());
    v4[4..8].copy_from_slice(&[198, 18, 3, 4]);
    // SAFETY: `v4` is a valid 16-byte sockaddr_in buffer.
    let (a, v6) = unsafe { parse(v4.as_ptr(), 16) }.unwrap();
    assert_eq!(
        (a, v6),
        (SocketAddrV4::new(Ipv4Addr::new(198, 18, 3, 4), 7777), false)
    );
    let to = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 50000);
    // SAFETY: `v4` is a valid 16-byte sockaddr_in buffer.
    let b = unsafe { rewritten(v4.as_ptr(), 16, to, false) };
    // SAFETY: `b` is a valid 16-byte sockaddr_in buffer returned by `rewritten`.
    assert_eq!(unsafe { parse(b.as_ptr(), 16) }, Some((to, false)));

    let mut v6 = [0u8; 28];
    v6[0..2].copy_from_slice(&AF_INET6.to_le_bytes());
    v6[2..4].copy_from_slice(&7777u16.to_be_bytes());
    v6[8..24].copy_from_slice(&Ipv4Addr::new(198, 19, 1, 2).to_ipv6_mapped().octets());
    assert_eq!(
        // SAFETY: `v6` is a valid 28-byte sockaddr_in6 buffer.
        unsafe { parse(v6.as_ptr(), 28) },
        Some((SocketAddrV4::new(Ipv4Addr::new(198, 19, 1, 2), 7777), true))
    );
    // SAFETY: `v6` is a valid 28-byte sockaddr_in6 buffer.
    let b = unsafe { rewritten(v6.as_ptr(), 28, to, true) };
    // SAFETY: `b` is a valid 28-byte sockaddr_in6 buffer returned by `rewritten`.
    assert_eq!(unsafe { parse(b.as_ptr(), 28) }, Some((to, true)));
    assert_eq!(&b[0..2], &AF_INET6.to_le_bytes());

    // A real IPv6 address, a short buffer and null are left alone.
    let mut real6 = v6;
    real6[8..24].copy_from_slice(&std::net::Ipv6Addr::LOCALHOST.octets());
    // SAFETY: `real6` is a valid 28-byte sockaddr_in6 buffer.
    assert_eq!(unsafe { parse(real6.as_ptr(), 28) }, None);
    // SAFETY: `v4` has at least 8 readable bytes.
    assert_eq!(unsafe { parse(v4.as_ptr(), 8) }, None);
    // SAFETY: `parse` explicitly handles null pointers by returning `None`.
    assert_eq!(unsafe { parse(std::ptr::null(), 16) }, None);
}

#[test]
fn parse_addr_and_rewritten_addr_handle_ipv6_loopback() {
    let mut v6 = [0u8; 28];
    v6[0..2].copy_from_slice(&AF_INET6.to_le_bytes());
    v6[2..4].copy_from_slice(&4567u16.to_be_bytes());
    v6[8..24].copy_from_slice(&std::net::Ipv6Addr::LOCALHOST.octets());
    // SAFETY: `v6` is a valid 28-byte sockaddr_in6 buffer.
    let parsed = unsafe { parse_addr(v6.as_ptr(), 28) };
    assert_eq!(
        parsed,
        Some((
            std::net::SocketAddr::V6(std::net::SocketAddrV6::new(
                std::net::Ipv6Addr::LOCALHOST,
                4567,
                0,
                0
            )),
            true
        ))
    );
    let target = std::net::SocketAddr::V6(std::net::SocketAddrV6::new(
        std::net::Ipv6Addr::LOCALHOST,
        54321,
        0,
        0,
    ));
    // SAFETY: `v6` is a valid 28-byte sockaddr_in6 buffer.
    let out = unsafe { rewritten_addr(v6.as_ptr(), 28, target, true) }.unwrap();
    assert_eq!(
        // SAFETY: `out` is a valid 28-byte sockaddr_in6 buffer returned by `rewritten_addr`.
        unsafe { parse_addr(out.as_ptr(), 28) },
        Some((target, true))
    );
}

#[test]
fn parse_addr_and_put_rewrite_ipv4_mapped_loopback_and_clear_scope() {
    let mut v6 = [0u8; 28];
    v6[0..2].copy_from_slice(&AF_INET6.to_le_bytes());
    v6[2..4].copy_from_slice(&55435u16.to_be_bytes());
    v6[8..24].copy_from_slice(&Ipv4Addr::LOCALHOST.to_ipv6_mapped().octets());
    // Seed a non-zero sin6_scope_id to ensure `put` clears it.
    v6[24..28].copy_from_slice(&7u32.to_ne_bytes());

    // SAFETY: `v6` is a valid 28-byte sockaddr_in6 buffer.
    let parsed = unsafe { parse_addr(v6.as_ptr(), 28) };
    assert_eq!(
        parsed,
        Some((
            std::net::SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 55435)),
            true
        ))
    );

    let shown = SocketAddrV4::new(Ipv4Addr::new(198, 18, 12, 34), 55435);
    // SAFETY: `v6` is a valid 28-byte writable sockaddr_in6 buffer.
    unsafe { super::addr::put(v6.as_mut_ptr(), shown, true, 28) };
    assert_eq!(&v6[0..2], &AF_INET6.to_le_bytes());
    assert_eq!(u16::from_be_bytes([v6[2], v6[3]]), 55435);
    assert_eq!(
        &v6[8..24],
        &Ipv4Addr::new(198, 18, 12, 34).to_ipv6_mapped().octets()
    );
    assert_eq!(&v6[24..28], &0u32.to_ne_bytes());
}

#[test]
fn gather_wsabufs_combines_slices_and_enforces_limit() {
    let a = b"hello ";
    let b = b"world";
    let bufs = [
        WsaBuf {
            len: a.len() as u32,
            buf: a.as_ptr(),
        },
        WsaBuf {
            len: 0,
            buf: std::ptr::null(),
        },
        WsaBuf {
            len: b.len() as u32,
            buf: b.as_ptr(),
        },
    ];
    // SAFETY: `bufs` holds 3 valid `WsaBuf` descriptors pointing to live slices or null with len 0.
    let got = unsafe { gather_wsabufs(bufs.as_ptr().cast(), 3, 64) };
    assert_eq!(got.as_deref(), Some(&b"hello world"[..]));
    // SAFETY: `bufs` holds 3 valid `WsaBuf` descriptors.
    assert!(unsafe { gather_wsabufs(bufs.as_ptr().cast(), 3, 5) }.is_none());
    // SAFETY: `bufs` holds 3 valid `WsaBuf` descriptors.
    assert_eq!(unsafe { wsabufs_total_len(bufs.as_ptr().cast(), 3) }, 11);
    // SAFETY: `wsabufs_total_len` explicitly checks for null and returns 0.
    assert_eq!(unsafe { wsabufs_total_len(std::ptr::null(), 3) }, 0);
    // SAFETY: `count` is 0, so no elements are dereferenced.
    assert_eq!(unsafe { wsabufs_total_len(bufs.as_ptr().cast(), 0) }, 0);

    // Total length does not cap at broadcast payload limits and saturates on overflow.
    let large = [
        WsaBuf {
            len: 32_000,
            buf: std::ptr::null(),
        },
        WsaBuf {
            len: 33_507,
            buf: std::ptr::null(),
        },
    ];
    assert_eq!(
        // SAFETY: `large` holds 2 valid `WsaBuf` structs; `wsabufs_total_len` only reads `len`.
        unsafe { wsabufs_total_len(large.as_ptr().cast(), 2) },
        65_507
    );
    let overflow = [
        WsaBuf {
            len: u32::MAX - 4,
            buf: std::ptr::null(),
        },
        WsaBuf {
            len: 10,
            buf: std::ptr::null(),
        },
    ];
    assert_eq!(
        // SAFETY: `overflow` holds 2 valid `WsaBuf` structs; `wsabufs_total_len` only reads `len`.
        unsafe { wsabufs_total_len(overflow.as_ptr().cast(), 2) },
        u32::MAX
    );
}

#[test]
fn nt_status_ok_matches_nt_success_range() {
    assert!(nt_status_ok(0));
    assert!(nt_status_ok(0x4000_0001));
    assert!(nt_status_ok(0x7FFF_FFFF));
    assert!(!nt_status_ok(0x8000_0000));
    assert!(!nt_status_ok(0xC000_0120));
}

#[test]
fn peerparty_connect_in_vlan_mode_still_reaches_ipfwd_target() {
    let mut guard = scoped_ipfwd_test();
    let fake_sock = 0x7FFF_0099usize;
    guard.track_own_socket(fake_sock);
    let mut stand_in = [0u8; 16];
    stand_in[0..2].copy_from_slice(&AF_INET.to_le_bytes());
    stand_in[2..4].copy_from_slice(&9093u16.to_be_bytes());
    stand_in[4..8].copy_from_slice(&[198, 19, 1, 2]);
    let fwd_listener = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 54321);
    // SAFETY: `stand_in` is a valid 16-byte sockaddr_in buffer.
    let expected = unsafe { rewritten(stand_in.as_ptr(), 16, fwd_listener, false) };

    // In split-screen (vlan active), a PeerParty caller dialing a 198.18/15 stand-in
    // (such as Photon's wss:// proxy) must still mark the socket as own AND reach the
    // ipfwd target resolver instead of returning early before connect_target/tcp_target.
    // SAFETY: `stand_in` is a valid 16-byte sockaddr_in buffer.
    let plan = unsafe {
        plan_connect_with(fake_sock, stand_in.as_ptr(), 16, true, true, true, |_| {
            Some(expected)
        })
    };
    assert_eq!(plan, ConnectPlan::Rewrite(expected));
    assert!(crate::net::vlan::is_own_socket(fake_sock));

    // PeerParty's own non-stand-in TCP connections (LAN/loopback/internet) pass through
    // untouched because tcp_target returns None for non-routable addresses.
    let mut lan = [0u8; 16];
    lan[0..2].copy_from_slice(&AF_INET.to_le_bytes());
    lan[2..4].copy_from_slice(&9093u16.to_be_bytes());
    lan[4..8].copy_from_slice(&[192, 168, 1, 50]);
    // SAFETY: `lan` is a valid 16-byte sockaddr_in buffer.
    let pass = unsafe {
        plan_connect_with(fake_sock, lan.as_ptr(), 16, true, true, true, |_| {
            tcp_target(lan.as_ptr(), 16)
        })
    };
    assert_eq!(pass, ConnectPlan::Pass);
}

#[test]
fn io_completion_wrapping_engages_for_vlan_only_mode() {
    let mut probed = false;
    assert!(!should_wrap_io(0, true, || {
        probed = true;
        true
    }));
    assert!(!should_wrap_io(0x1234, false, || {
        probed = true;
        true
    }));
    assert!(
        !probed,
        "should not probe handle type when callback is null or inactive"
    );

    assert!(should_wrap_io(0x1234, true, || true));
    assert!(!should_wrap_io(0x1234, true, || false));
}

#[test]
fn completed_invokes_fixer_even_without_forwarder() {
    let _guard = scoped_ipfwd_test();
    assert!(STATE.fwd().is_none());

    let mut from = [0u8; 16];
    from[0..2].copy_from_slice(&AF_INET.to_le_bytes());
    from[2..4].copy_from_slice(&7777u16.to_be_bytes());
    from[4..8].copy_from_slice(&[127, 0, 0, 1]);

    let mut fixed = None;
    PENDING.note_pending(
        11,
        Pending {
            socket: 42,
            from: from.as_mut_ptr() as usize,
            cap: 16,
            routine: None,
            event: 0,
        },
    );
    assert!(
        PENDING
            .completed_with(11, true, |s, ptr, len| {
                // SAFETY: `completed_with` supplies a valid pointer to the pending entry's length.
                fixed = Some((s, ptr as usize, unsafe { *len }));
            })
            .is_some()
    );
    assert_eq!(fixed, Some((42, from.as_ptr() as usize, 16)));

    let mut fixed_on_err = false;
    PENDING.note_pending(
        12,
        Pending {
            socket: 42,
            from: from.as_mut_ptr() as usize,
            cap: 16,
            routine: None,
            event: 0,
        },
    );
    assert!(
        PENDING
            .completed_with(12, false, |_, _, _| {
                fixed_on_err = true;
            })
            .is_some()
    );
    assert!(!fixed_on_err);

    // Calling completed() directly when FWD is None leaves the address untouched and does not panic.
    PENDING.note_pending(
        13,
        Pending {
            socket: 42,
            from: from.as_mut_ptr() as usize,
            cap: 16,
            routine: None,
            event: 0,
        },
    );
    assert!(PENDING.completed(13, true).is_some());
}

#[test]
fn event_mask_bucket_refcounts_handle_collisions_and_replacements() {
    let _guard = scoped_ipfwd_test();

    let h1 = 0x100usize;
    let b1 = event_bit_index(h1);
    let mut h2 = 0usize;
    let mut h3 = 0usize;
    for cand in 0x101usize..0x2000 {
        let idx = event_bit_index(cand);
        if h2 == 0 && idx == b1 {
            h2 = cand;
        } else if h3 == 0 && idx != b1 {
            h3 = cand;
        }
        if h2 != 0 && h3 != 0 {
            break;
        }
    }
    assert_ne!(h2, 0);
    assert_ne!(h3, 0);
    assert_eq!(event_bit_index(h1), event_bit_index(h2));
    assert_ne!(event_bit_index(h1), event_bit_index(h3));

    let make = |event| Pending {
        socket: 5,
        from: 0x1000,
        cap: 16,
        routine: None,
        event,
    };

    PENDING.note_pending(1, make(h1));
    assert_eq!(PENDING.event_pending_count(), 1);
    assert_eq!(PENDING.event_mask_bits(), event_bit(h1));
    assert!(PENDING.handles_may_match(&[h1]));
    assert!(PENDING.handles_may_match(&[h2]));
    assert!(!PENDING.handles_may_match(&[h3]));

    // Second handle colliding on the same bit increments the bucket refcount.
    PENDING.note_pending(2, make(h2));
    assert_eq!(PENDING.event_pending_count(), 2);
    assert_eq!(PENDING.event_mask_bits(), event_bit(h1));
    assert_eq!(PENDING.event_bucket_count(b1), 2);

    // Distinct bit sets its own bucket.
    PENDING.note_pending(3, make(h3));
    assert_eq!(PENDING.event_pending_count(), 3);
    assert_eq!(PENDING.event_mask_bits(), event_bit(h1) | event_bit(h3));

    // Removing h1 must keep the shared bit set because h2 is still pending.
    assert!(PENDING.take_pending(1).is_some());
    assert_eq!(PENDING.event_pending_count(), 2);
    assert_eq!(PENDING.event_bucket_count(b1), 1);
    assert_eq!(PENDING.event_mask_bits(), event_bit(h1) | event_bit(h3));
    assert!(PENDING.handles_may_match(&[h2]));

    // Replacing ov=2's event from h2 -> h3 drops b1 to 0 and clears its bit.
    PENDING.note_pending(2, make(h3));
    assert_eq!(PENDING.event_pending_count(), 2);
    assert_eq!(PENDING.event_bucket_count(b1), 0);
    assert_eq!(PENDING.event_bucket_count(event_bit_index(h3)), 2);
    assert_eq!(PENDING.event_mask_bits(), event_bit(h3));
    assert!(!PENDING.handles_may_match(&[h1]));
    assert!(PENDING.handles_may_match(&[h3]));

    assert!(PENDING.take_pending(2).is_some());
    assert_eq!(PENDING.event_pending_count(), 1);
    assert_eq!(PENDING.event_mask_bits(), event_bit(h3));

    assert!(PENDING.take_pending(3).is_some());
    assert_eq!(PENDING.event_pending_count(), 0);
    assert_eq!(PENDING.event_mask_bits(), 0);
    assert!(!PENDING.any_pending());
}

#[test]
fn take_pending_on_matches_only_target_socket() {
    let _guard = scoped_ipfwd_test();

    let ev = 0x4444usize;
    PENDING.note_pending(
        10,
        Pending {
            socket: 5,
            from: 0x1000,
            cap: 16,
            routine: None,
            event: ev,
        },
    );
    PENDING.note_pending(
        11,
        Pending {
            socket: 6,
            from: 0x2000,
            cap: 16,
            routine: None,
            event: 0,
        },
    );

    assert!(PENDING.take_pending_on(5, 0).is_none());
    // Mismatched socket leaves entry and event counts untouched.
    assert!(PENDING.take_pending_on(6, 10).is_none());
    assert_eq!(PENDING.event_pending_count(), 1);
    assert_eq!(PENDING.event_mask_bits(), event_bit(ev));

    // Matching socket removes entry and updates event mask in one lock.
    assert!(
        PENDING
            .take_pending_on(5, 10)
            .is_some_and(|p| p.socket == 5 && p.from == 0x1000)
    );
    assert_eq!(PENDING.event_pending_count(), 0);
    assert_eq!(PENDING.event_mask_bits(), 0);
    assert!(PENDING.any_pending());
    assert!(PENDING.take_pending_on(5, 10).is_none());

    assert!(
        PENDING
            .take_pending_on(6, 11)
            .is_some_and(|p| p.socket == 6 && p.from == 0x2000)
    );
    assert!(!PENDING.any_pending());
}

#[test]
fn state_and_pending_reset_clear_all_entries() {
    let _guard = scoped_ipfwd_test();

    PENDING.note_pending(
        50,
        Pending {
            socket: 9,
            from: 0x3000,
            cap: 16,
            routine: Some(routine),
            event: 0x5555,
        },
    );
    PENDING.insert_routine(50, routine);
    STATE.note_local_port(9, 12345);
    assert!(PENDING.any_pending());
    assert_eq!(PENDING.event_pending_count(), 1);
    assert_eq!(PENDING.routines_len(), 1);
    assert_eq!(STATE.cached_local_port(9), Some(12345));

    PENDING.reset();
    STATE.reset();
    assert!(!PENDING.any_pending());
    assert_eq!(PENDING.event_pending_count(), 0);
    assert_eq!(PENDING.event_mask_bits(), 0);
    assert_eq!(PENDING.routines_len(), 0);
    assert_eq!(STATE.cached_local_port(9), None);
}

#[test]
fn scoped_guard_resets_state_and_recovers_after_panic() {
    let fake_sock = 0x7FFF_00A0usize;
    let res = std::panic::catch_unwind(|| {
        let mut guard = scoped_ipfwd_test();
        guard.track_own_socket(fake_sock);
        PENDING.note_pending(
            77,
            Pending {
                socket: 99,
                from: 0x4000,
                cap: 16,
                routine: Some(routine),
                event: 0x6666,
            },
        );
        PENDING.insert_routine(77, routine);
        STATE.note_local_port(99, 23456);
        let mut lan = [0u8; 16];
        lan[0..2].copy_from_slice(&AF_INET.to_le_bytes());
        lan[2..4].copy_from_slice(&9093u16.to_be_bytes());
        lan[4..8].copy_from_slice(&[192, 168, 1, 50]);
        // SAFETY: `lan` is a valid 16-byte sockaddr_in buffer.
        let _ =
            unsafe { plan_connect_with(fake_sock, lan.as_ptr(), 16, true, true, true, |_| None) };
        assert!(crate::net::vlan::is_own_socket(fake_sock));
        panic!("simulated test failure");
    });
    assert!(res.is_err());

    // Lock directly without calling `reset_globals()` to verify `Drop` cleaned up
    // all global state during unwind and `SERIAL` recovered from poisoning.
    let _turn = crate::sys::lock(&SERIAL);
    assert!(!PENDING.any_pending());
    assert_eq!(PENDING.event_pending_count(), 0);
    assert_eq!(PENDING.event_mask_bits(), 0);
    assert_eq!(PENDING.routines_len(), 0);
    assert_eq!(STATE.cached_local_port(99), None);
    assert!(!crate::net::vlan::is_own_socket(fake_sock));
}

#[test]
fn take_pending_on_and_overlapped_reused_update_event_counts() {
    let _guard = scoped_ipfwd_test();
    let p_no_routine = Pending {
        socket: 10,
        from: 0x1000,
        cap: 16,
        routine: None,
        event: 0x2000,
    };
    PENDING.note_pending(101, p_no_routine);
    assert_eq!(PENDING.event_pending_count(), 1);
    assert!(PENDING.any_pending());

    // Wrong socket leaves the entry intact.
    assert!(PENDING.take_pending_on(99, 101).is_none());
    assert_eq!(PENDING.event_pending_count(), 1);

    // Matching socket removes entry and decrements event count.
    let taken = PENDING.take_pending_on(10, 101);
    assert_eq!(taken.map(|p| p.socket), Some(10));
    assert_eq!(PENDING.event_pending_count(), 0);
    assert!(!PENDING.any_pending());

    // Entry with routine is preserved by overlapped_reused; entry without routine is dropped.
    let p_with_routine = Pending {
        routine: Some(routine),
        event: 0x3000,
        ..p_no_routine
    };
    PENDING.note_pending(202, p_with_routine);
    PENDING.note_pending(203, p_no_routine);
    assert_eq!(PENDING.event_pending_count(), 2);

    PENDING.overlapped_reused(202);
    assert_eq!(PENDING.event_pending_count(), 2);

    PENDING.overlapped_reused(203);
    assert_eq!(PENDING.event_pending_count(), 1);
    assert!(PENDING.take_pending_on(10, 202).is_some());
    assert_eq!(PENDING.event_pending_count(), 0);
    assert!(!PENDING.any_pending());
}

#[test]
fn forget_socket_drops_pending_but_preserves_queued_routine() {
    let _guard = scoped_ipfwd_test();
    let ev = 0x7777usize;
    PENDING.note_pending(
        301,
        Pending {
            socket: 10,
            from: 0x1000,
            cap: 16,
            routine: Some(routine),
            event: ev,
        },
    );
    PENDING.insert_routine(301, routine);
    PENDING.note_pending(
        302,
        Pending {
            socket: 20,
            from: 0x2000,
            cap: 16,
            routine: None,
            event: 0,
        },
    );

    PENDING.forget_socket(10);
    assert!(!PENDING.contains(301));
    assert!(PENDING.contains(302));
    assert_eq!(PENDING.event_pending_count(), 0);
    assert_eq!(PENDING.event_mask_bits(), 0);
    assert_eq!(PENDING.routines_len(), 1);
    assert!(PENDING.take_routine(301).is_some());
}

#[test]
fn lan_gate_aborts_only_on_exclusive_handover_and_starts_without_share_stall() {
    use super::{LanGate, STARTER_WAIT, STARTER_WAIT_MAX, lan_gate};
    use std::time::Duration;

    // Exclusive handover (IpcPhase::HandedOver) always aborts LAN startup immediately.
    assert_eq!(lan_gate(true, false, false, Duration::ZERO), LanGate::Abort);
    assert_eq!(
        lan_gate(true, true, false, STARTER_WAIT_MAX),
        LanGate::Abort
    );

    // When Follow::Share is active, handed_over_exclusively is false and starter_pending is
    // false: wait up to STARTER_WAIT, then start promptly instead of stalling 30s.
    assert_eq!(
        lan_gate(false, false, false, Duration::from_millis(500)),
        LanGate::Wait
    );
    assert_eq!(lan_gate(false, false, false, STARTER_WAIT), LanGate::Start);

    // A genuine HandOver child keeps starter_pending true until STARTER_WAIT_MAX or SDK load.
    assert_eq!(lan_gate(false, false, true, STARTER_WAIT), LanGate::Wait);
    assert_eq!(lan_gate(false, true, true, Duration::ZERO), LanGate::Start);
    assert_eq!(
        lan_gate(false, false, true, STARTER_WAIT_MAX),
        LanGate::Start
    );
}
