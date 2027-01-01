//! What core asks of the operating system, one module per OS family with the same
//! functions in each:
//!
//! - where PeerParty keeps its files (`data_dir`) and the player's account name
//! - an exclusive lock on a file that lasts as long as its `File` (identity slots), and
//!   the same-PC peer board's files, which say while their copy runs
//! - whether a process still runs and what program it is (`process_exe`)
//! - this PC's IPv4 networks, its default gateway, and the sockets a process has open
//! - TCP keepalive timings and a UDP port every copy on this PC can share
//!
//! `procfs` reads the text of Linux's `/proc` files; it is built everywhere for its
//! tests.

use std::path::PathBuf;

/// Socket readiness events to watch in [`poll_tcp_pair`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PollInterest {
    /// Watch for readability (incoming data, EOF, or error).
    pub read: bool,
    /// Watch for writability (send buffer space or error).
    pub write: bool,
}

/// Socket readiness events reported by [`poll_tcp_pair`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PollReady {
    /// Socket is readable (or hit EOF/error while watching reads).
    pub read: bool,
    /// Socket is writable (or hit error while watching writes).
    pub write: bool,
}

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::poll_tcp_pair;
#[cfg(windows)]
pub(crate) use windows::{
    default_gateway, has_visible_window, ipv4_networks, keepalive, lock_exclusive, open_board,
    os_data_dir, process_exe, recv_batch_nonblocking, recv_batch_nonblocking_with_headroom,
    remove_if_unheld, send_batch, shared_udp_socket, sockets_of, udp_buffers, user_name,
    wait_listener_readable,
};

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::poll_tcp_pair;
#[cfg(unix)]
pub(crate) use unix::{
    default_gateway, has_visible_window, ipv4_networks, keepalive, lock_exclusive, open_board,
    os_data_dir, process_exe, recv_batch_nonblocking, recv_batch_nonblocking_with_headroom,
    remove_if_unheld, send_batch, shared_udp_socket, sockets_of, udp_buffers, user_name,
    wait_listener_readable,
};

#[cfg(any(unix, test))]
mod procfs;

/// PeerParty's folder: `PEERPARTY_DATA_DIR` when it names one (tests: a folder per run),
/// else the OS's place for it (`os_data_dir`).
pub(crate) fn data_dir() -> Option<PathBuf> {
    data_dir_override().or_else(os_data_dir)
}

/// Fallback sequential UDP send loop shared by Windows and non-Linux Unix targets.
#[cfg(any(windows, not(target_os = "linux")))]
fn send_batch_seq(sock: &std::net::UdpSocket, pkts: &[(&[u8], std::net::SocketAddr)]) -> usize {
    let mut sent = 0usize;
    for &(data, dst) in pkts {
        match sock.send_to(data, dst) {
            Ok(_) => sent += 1,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(_) => {}
        }
    }
    sent
}

/// `PEERPARTY_DATA_DIR`, when it's set to an absolute path.
pub(crate) fn data_dir_override() -> Option<PathBuf> {
    std::env::var_os(crate::env::DATA_DIR)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

/// PeerParty's folder (`data_dir`), else one in the temp folder.
pub(crate) fn data_dir_or_temp() -> PathBuf {
    data_dir().unwrap_or_else(|| std::env::temp_dir().join("peerparty"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
    use std::time::{Duration, Instant};

    #[test]
    fn wait_listener_readable_times_out_when_idle() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let t0 = Instant::now();
        assert!(!wait_listener_readable(&listener, Duration::from_millis(25)).unwrap());
        assert!(t0.elapsed() >= Duration::from_millis(15));
    }

    #[test]
    fn wait_listener_readable_wakes_immediately_on_connect() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let client = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            TcpStream::connect(addr).unwrap()
        });
        let t0 = Instant::now();
        assert!(wait_listener_readable(&listener, Duration::from_secs(5)).unwrap());
        assert!(t0.elapsed() < Duration::from_secs(3));
        let (_accepted, _) = listener.accept().unwrap();
        let _client_stream = client.join().unwrap();
    }

    #[test]
    fn wait_listener_readable_zero_timeout_polls_without_blocking() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        assert!(!wait_listener_readable(&listener, Duration::ZERO).unwrap());
        let _client = TcpStream::connect(addr).unwrap();
        assert!(wait_listener_readable(&listener, Duration::from_secs(5)).unwrap());
        assert!(wait_listener_readable(&listener, Duration::ZERO).unwrap());
    }

    #[test]
    fn poll_tcp_pair_wakes_on_read_write_and_times_out_idle() {
        use std::io::Write;
        let l1 = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let l2 = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let mut p1 = TcpStream::connect(l1.local_addr().unwrap()).unwrap();
        let (a, _) = l1.accept().unwrap();
        let _p2 = TcpStream::connect(l2.local_addr().unwrap()).unwrap();
        let (b, _) = l2.accept().unwrap();

        // Empty interests return immediately.
        let none = PollInterest::default();
        assert_eq!(
            poll_tcp_pair(&a, none, &b, none, Some(Duration::from_secs(5))).unwrap(),
            (PollReady::default(), PollReady::default())
        );

        // Idle read-only poll times out.
        let read_only = PollInterest {
            read: true,
            write: false,
        };
        let t0 = Instant::now();
        assert_eq!(
            poll_tcp_pair(
                &a,
                read_only,
                &b,
                read_only,
                Some(Duration::from_millis(25))
            )
            .unwrap(),
            (PollReady::default(), PollReady::default())
        );
        assert!(t0.elapsed() >= Duration::from_millis(15));

        // Data arriving on `a` wakes immediately with `a` readable.
        let sender = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(15));
            p1.write_all(b"hi").unwrap();
            p1
        });
        let t1 = Instant::now();
        let (ra, rb) =
            poll_tcp_pair(&a, read_only, &b, read_only, Some(Duration::from_secs(5))).unwrap();
        assert!(t1.elapsed() < Duration::from_secs(3));
        assert!(ra.read);
        assert!(!rb.read);
        let _p1 = sender.join().unwrap();

        // Writability on `b` reports immediately.
        let write_only = PollInterest {
            read: false,
            write: true,
        };
        let (_, rb) =
            poll_tcp_pair(&a, none, &b, write_only, Some(Duration::from_secs(5))).unwrap();
        assert!(rb.write);
    }

    #[test]
    fn send_batch_handles_empty_single_multi_and_over_cap_ipv4() {
        let rx1 = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let rx2 = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let tx = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        udp_buffers(&rx1, 1 << 20);
        udp_buffers(&rx2, 1 << 20);
        rx1.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        rx2.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let dst1 = rx1.local_addr().unwrap();
        let dst2 = rx2.local_addr().unwrap();
        let src = tx.local_addr().unwrap();

        // Empty batch.
        assert_eq!(send_batch(&tx, &[]), 0);

        // Single packet.
        assert_eq!(send_batch(&tx, &[(b"solo", dst1)]), 1);
        let mut buf = [0u8; 64];
        let (n, from) = rx1.recv_from(&mut buf).unwrap();
        assert_eq!((&buf[..n], from), (&b"solo"[..], src));

        // Multi-packet batch across two destinations in one call.
        let multi: Vec<(Vec<u8>, SocketAddr)> = (0u8..12)
            .map(|i| {
                (
                    vec![i, i.wrapping_add(1), i.wrapping_add(2)],
                    if i % 2 == 0 { dst1 } else { dst2 },
                )
            })
            .collect();
        let refs: Vec<(&[u8], SocketAddr)> =
            multi.iter().map(|(b, a)| (b.as_slice(), *a)).collect();
        assert_eq!(send_batch(&tx, &refs), multi.len());
        for i in (0u8..12).step_by(2) {
            let (n, from) = rx1.recv_from(&mut buf).unwrap();
            assert_eq!(
                (&buf[..n], from),
                (&[i, i.wrapping_add(1), i.wrapping_add(2)][..], src)
            );
        }
        for i in (1u8..12).step_by(2) {
            let (n, from) = rx2.recv_from(&mut buf).unwrap();
            assert_eq!(
                (&buf[..n], from),
                (&[i, i.wrapping_add(1), i.wrapping_add(2)][..], src)
            );
        }

        // Over-batch-cap (> 64) burst preserves exact count and ordering across chunks.
        let total = 80usize;
        let payloads: Vec<[u8; 8]> = (0..total).map(|i| (i as u64).to_le_bytes()).collect();
        let refs: Vec<(&[u8], SocketAddr)> = payloads.iter().map(|p| (&p[..], dst1)).collect();
        assert_eq!(send_batch(&tx, &refs), total);
        for expected in 0..total {
            let (n, from) = rx1.recv_from(&mut buf).unwrap();
            assert_eq!(from, src);
            assert_eq!(n, 8);
            assert_eq!(
                u64::from_le_bytes(buf[..8].try_into().unwrap()) as usize,
                expected
            );
        }
    }

    #[test]
    fn send_batch_ipv6_loopback_preserves_order() {
        let Ok(rx) = UdpSocket::bind((Ipv6Addr::LOCALHOST, 0)) else {
            return;
        };
        let Ok(tx) = UdpSocket::bind((Ipv6Addr::LOCALHOST, 0)) else {
            return;
        };
        udp_buffers(&rx, 1 << 20);
        rx.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let dst = rx.local_addr().unwrap();
        let src = tx.local_addr().unwrap();

        let total = 16usize;
        let payloads: Vec<[u8; 4]> = (0..total).map(|i| (i as u32).to_le_bytes()).collect();
        let refs: Vec<(&[u8], SocketAddr)> = payloads.iter().map(|p| (&p[..], dst)).collect();
        assert_eq!(send_batch(&tx, &refs), total);

        let mut buf = [0u8; 64];
        for expected in 0..total {
            let (n, from) = rx.recv_from(&mut buf).unwrap();
            assert_eq!(from, src);
            assert_eq!(n, 4);
            assert_eq!(
                u32::from_le_bytes(buf[..4].try_into().unwrap()) as usize,
                expected
            );
        }
    }
}
