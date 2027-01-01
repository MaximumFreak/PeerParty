use super::state::*;

impl ExtUdp {
    /// Returns a bidirectional loopback alias for a connected `VlanBound` UDP socket so
    /// `connect(external_ip:port)` + `send()`/`recv()`/`getpeername()` work natively.
    pub(super) fn connect_alias(&self, dest: SocketAddrV4) -> Option<SocketAddrV4> {
        let (asock, alocal, already_connected) =
            get_or_alloc_ext_alias(&self.aliases, &self.by_local, dest, self.slot, true)?;
        if !already_connected {
            let _bypass = BypassGuard::enter();
            let started = (|| -> Option<()> {
                let tx_ext = self.sock.try_clone().ok()?;
                let rx_local = asock.try_clone().ok()?;
                let _ = rx_local.set_read_timeout(Some(Duration::from_millis(100)));
                let dead = self.dead.clone();
                std::thread::Builder::new()
                    .name("peerparty-vlan-ext-tx".into())
                    .spawn(move || {
                        let _bypass = BypassGuard::enter();
                        let mut buf = vec![0u8; 65536];
                        while !dead.load(Ordering::Relaxed) {
                            match rx_local.recv(&mut buf) {
                                Ok(n) => {
                                    let _ = tx_ext.send_to(buf.get(..n).unwrap_or(&buf), dest);
                                }
                                Err(e) if is_transient_recv_err(e.kind()) => {
                                    if !matches!(
                                        e.kind(),
                                        std::io::ErrorKind::WouldBlock
                                            | std::io::ErrorKind::TimedOut
                                    ) {
                                        std::thread::sleep(Duration::from_millis(1));
                                    }
                                    continue;
                                }
                                Err(e) => {
                                    crate::log_throttled!(4, |n| {
                                        log!(
                                            "vlan: external UDP TX relay exiting after fatal recv error: {e} (n={n})"
                                        );
                                    });
                                    break;
                                }
                            }
                        }
                    })
                    .ok()?;
                Some(())
            })();
            if started.is_none() {
                if let Some(entry) = crate::sys::lock(&self.aliases).get_mut(&dest) {
                    entry.connected = false;
                }
                return None;
            }
        }
        Some(alocal)
    }
}

/// Finds, allocates, or reuses (LRU after `EXT_ALIAS_REUSE_IDLE`) a loopback alias socket
/// for an external sender `from`, updating `by_local` and `EXT_BY_LOCAL` atomically.
pub(super) fn get_or_alloc_ext_alias(
    aliases: &traced::Mutex<HashMap<SocketAddrV4, ExtAlias>>,
    by_local: &traced::Mutex<HashMap<SocketAddrV4, SocketAddrV4>>,
    from: SocketAddrV4,
    slot: u32,
    pin_connected: bool,
) -> Option<(Arc<UdpSocket>, SocketAddrV4, bool)> {
    let now = Instant::now();
    let mut a = crate::sys::lock(aliases);
    if let Some(e) = a.get(&from) {
        if pin_connected && !e.connected {
            let connected_count = a.values().filter(|x| x.connected).count();
            if connected_count >= MAX_CONNECTED_EXT_ALIASES_PER_SOCK {
                crate::log_throttled!(4, |n| {
                    log!(
                        "vlan: connected external UDP alias limit ({MAX_CONNECTED_EXT_ALIASES_PER_SOCK}) reached on slot {slot}, refusing connect (n={n})"
                    );
                });
                return None;
            }
        }
        if let Some(e) = a.get_mut(&from) {
            e.last_used = now;
            let was_connected = e.connected;
            if pin_connected {
                e.connected = true;
            }
            return Some((e.sock.clone(), e.local, was_connected));
        }
    }

    if pin_connected
        && a.values().filter(|x| x.connected).count() >= MAX_CONNECTED_EXT_ALIASES_PER_SOCK
    {
        crate::log_throttled!(4, |n| {
            log!(
                "vlan: connected external UDP alias limit ({MAX_CONNECTED_EXT_ALIASES_PER_SOCK}) reached on slot {slot}, refusing connect (n={n})"
            );
        });
        return None;
    }

    // Reuse the least-recently-used idle alias once we hit `MAX_EXT_ALIASES_PER_SOCK` so
    // large server browsers scanning hundreds of servers never starve or leak ports.
    if a.len() >= MAX_EXT_ALIASES_PER_SOCK
        && let Some((old_remote, old_ts)) = a
            .iter()
            .filter(|(_, e)| !e.connected)
            .min_by_key(|(_, e)| e.last_used)
            .map(|(&k, e)| (k, e.last_used))
        && now.duration_since(old_ts) >= EXT_ALIAS_REUSE_IDLE
        && let Some(mut entry) = a.remove(&old_remote)
    {
        entry.last_used = now;
        entry.connected = pin_connected;
        let sock = entry.sock.clone();
        let local = entry.local;
        crate::sys::lock(by_local).insert(local, from);
        {
            let mut global = crate::sys::lock(&RUNTIME.ext_by_local);
            global.insert(local, from);
            RUNTIME
                .ext_by_local_count
                .store(global.len(), Ordering::Release);
        }
        a.insert(from, entry);
        crate::log_throttled!(2, |n| {
            log!(
                "vlan: reused idle external UDP alias on slot {slot} (active={}, n={n})",
                a.len()
            );
        });
        return Some((sock, local, false));
    }

    if a.len() >= HARD_MAX_EXT_ALIASES_PER_SOCK {
        crate::log_throttled!(4, |n| {
            log!(
                "vlan: external UDP alias table full ({HARD_MAX_EXT_ALIASES_PER_SOCK}) on slot {slot}, dropping reply (n={n})"
            );
        });
        return None;
    }

    let _bypass = BypassGuard::enter();
    let asock = match UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)) {
        Ok(s) => s,
        Err(e) => {
            crate::log_throttled!(4, |n| {
                log!("vlan: failed to bind external UDP alias on slot {slot}: {e} (n={n})");
            });
            return None;
        }
    };
    let SocketAddr::V4(alocal) = asock.local_addr().ok()? else {
        return None;
    };
    let sock = Arc::new(asock);
    let own = peerparty_core::own::udp(alocal.port());
    a.insert(
        from,
        ExtAlias {
            sock: sock.clone(),
            local: alocal,
            _own: own,
            last_used: now,
            connected: pin_connected,
        },
    );
    crate::sys::lock(by_local).insert(alocal, from);
    {
        let mut global = crate::sys::lock(&RUNTIME.ext_by_local);
        global.insert(alocal, from);
        RUNTIME
            .ext_by_local_count
            .store(global.len(), Ordering::Release);
    }
    Some((sock, alocal, false))
}

fn is_transient_recv_err(kind: std::io::ErrorKind) -> bool {
    matches!(
        kind,
        std::io::ErrorKind::WouldBlock
            | std::io::ErrorKind::TimedOut
            | std::io::ErrorKind::Interrupted
            | std::io::ErrorKind::ConnectionReset
    )
}

fn live_ext_udp(map: &traced::Mutex<HashMap<usize, Arc<ExtUdp>>>, s: usize) -> Option<Arc<ExtUdp>> {
    let mut map = crate::sys::lock(map);
    if let Some(e) = map.get(&s) {
        if !e.dead.load(Ordering::Acquire) {
            return Some(e.clone());
        }
        map.remove(&s);
    }
    None
}

fn remove_if_same_ext_udp(
    map: &traced::Mutex<HashMap<usize, Arc<ExtUdp>>>,
    s: usize,
    dead: &Arc<AtomicBool>,
) -> bool {
    let mut map = crate::sys::lock(map);
    if map
        .get(&s)
        .is_some_and(|entry| Arc::ptr_eq(&entry.dead, dead))
    {
        map.remove(&s);
        true
    } else {
        false
    }
}

pub(super) fn get_or_create_ext_udp(
    s: usize,
    slot: u32,
    target: SocketAddrV4,
) -> Option<Arc<ExtUdp>> {
    if let Some(e) = live_ext_udp(&RUNTIME.ext_udp, s) {
        return Some(e);
    }
    let _bypass = BypassGuard::enter();
    let sock = match UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)) {
        Ok(s) => s,
        Err(e) => {
            crate::log_throttled!(4, |n| {
                log!("vlan: failed to bind external UDP companion on slot {slot}: {e} (n={n})");
            });
            return None;
        }
    };
    let own_port = sock.local_addr().ok()?.port();
    // Generous recv buffer + suppress Windows ICMP Port Unreachable WSAECONNRESET so
    // bursts of server-browser replies never drop or stall the reader loop.
    // SAFETY: `raw` is a live UDP socket owned by `sock`; option buffers match their declared byte lengths.
    unsafe {
        let raw = sock.as_raw_socket() as usize;
        setsockopt(
            raw,
            SOL_SOCKET,
            SO_RCVBUF,
            (&EXT_UDP_RCVBUF_BYTES as *const i32).cast(),
            4,
        );
        let mut off: u32 = 0;
        let mut bytes: u32 = 0;
        WSAIoctl(
            raw,
            SIO_UDP_CONNRESET,
            (&mut off as *mut u32).cast(),
            size_of::<u32>() as u32,
            std::ptr::null_mut(),
            0,
            &mut bytes,
            std::ptr::null_mut(),
            None,
        );
    }
    let _ = sock.set_read_timeout(Some(Duration::from_millis(100)));
    let sock_reader = sock.try_clone().ok()?;
    let dead = Arc::new(AtomicBool::new(false));
    let aliases: Arc<traced::Mutex<HashMap<SocketAddrV4, ExtAlias>>> =
        Arc::new(traced::Mutex::new("vlan.ext_udp.aliases", HashMap::new()));
    let by_local: Arc<traced::Mutex<HashMap<SocketAddrV4, SocketAddrV4>>> =
        Arc::new(traced::Mutex::new("vlan.ext_udp.by_local", HashMap::new()));
    let ext = Arc::new(ExtUdp {
        slot,
        sock,
        dead: dead.clone(),
        aliases: aliases.clone(),
        by_local: by_local.clone(),
    });
    if let Err(e) = std::thread::Builder::new()
        .name("peerparty-vlan-ext".into())
        .spawn(move || {
            let _bypass = BypassGuard::enter();
            let _own = peerparty_core::own::udp(own_port);
            let mut buf = vec![0u8; 65536];
            while !dead.load(Ordering::Relaxed) {
                match sock_reader.recv_from(&mut buf) {
                    Ok((n, SocketAddr::V4(from))) => {
                        if let Some((asock, _, _)) =
                            get_or_alloc_ext_alias(&aliases, &by_local, from, slot, false)
                        {
                            let _ = asock.send_to(buf.get(..n).unwrap_or(&buf), target);
                        }
                    }
                    Ok(_) => continue,
                    Err(e) if is_transient_recv_err(e.kind()) => continue,
                    Err(e) => {
                        dead.store(true, Ordering::Release);
                        remove_if_same_ext_udp(&RUNTIME.ext_udp, s, &dead);
                        crate::log_throttled!(4, |n| {
                            log!(
                                "vlan: external UDP reader on slot {slot} exiting after fatal recv error: {e} (n={n})"
                            );
                        });
                        break;
                    }
                }
            }
            let locals: Vec<SocketAddrV4> = crate::sys::lock(&by_local).keys().copied().collect();
            let mut global = crate::sys::lock(&RUNTIME.ext_by_local);
            for l in locals {
                global.remove(&l);
            }
            RUNTIME
                .ext_by_local_count
                .store(global.len(), Ordering::Release);
            drop(global);
            crate::sys::lock(&aliases).clear();
        })
    {
        crate::log_throttled!(4, |n| {
            log!("vlan: failed to spawn external UDP reader on slot {slot}: {e} (n={n})");
        });
        return None;
    }
    let existing = {
        let mut map = crate::sys::lock(&RUNTIME.ext_udp);
        if let Some(prev) = map.get(&s)
            && !prev.dead.load(Ordering::Acquire)
        {
            Some(prev.clone())
        } else {
            map.insert(s, ext.clone());
            None
        }
    };
    if let Some(prev) = existing {
        ext.dead.store(true, Ordering::Relaxed);
        drop(ext);
        return Some(prev);
    }
    crate::log::throttled_key(("vlan ext udp", target.port()), 2, |n| {
        log!(
            "vlan: external UDP companion for slot {slot} port {} -> ext_port {own_port} (n={n})",
            target.port()
        );
    });
    Some(ext)
}

#[cfg(test)]
mod tests {
    use super::{ExtUdp, is_transient_recv_err, live_ext_udp, remove_if_same_ext_udp, traced};
    use std::collections::HashMap;
    use std::io::ErrorKind;
    use std::net::{Ipv4Addr, UdpSocket};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn make_ext_udp(slot: u32) -> Arc<ExtUdp> {
        let sock = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind loopback udp socket");
        Arc::new(ExtUdp {
            slot,
            sock,
            dead: Arc::new(AtomicBool::new(false)),
            aliases: Arc::new(traced::Mutex::new(
                "vlan.ext_udp.test.aliases",
                HashMap::new(),
            )),
            by_local: Arc::new(traced::Mutex::new(
                "vlan.ext_udp.test.by_local",
                HashMap::new(),
            )),
        })
    }

    #[test]
    fn transient_vs_fatal_recv_errors_are_classified() {
        for kind in [
            ErrorKind::WouldBlock,
            ErrorKind::TimedOut,
            ErrorKind::Interrupted,
            ErrorKind::ConnectionReset,
        ] {
            assert!(is_transient_recv_err(kind), "{kind:?} should be transient");
        }
        for kind in [
            ErrorKind::InvalidInput,
            ErrorKind::BrokenPipe,
            ErrorKind::PermissionDenied,
            ErrorKind::NotConnected,
        ] {
            assert!(!is_transient_recv_err(kind), "{kind:?} should be fatal");
        }
    }

    #[test]
    fn live_ext_udp_returns_live_and_evicts_dead_companion() {
        let map = traced::Mutex::new("vlan.ext_udp.test.map", HashMap::new());
        let sock_key = 42;
        let first = make_ext_udp(1);
        crate::sys::lock(&map).insert(sock_key, first.clone());

        let got = live_ext_udp(&map, sock_key);
        assert!(
            got.as_ref()
                .is_some_and(|e| Arc::ptr_eq(&e.dead, &first.dead))
        );

        first.dead.store(true, Ordering::Release);
        assert!(live_ext_udp(&map, sock_key).is_none());
        assert!(crate::sys::lock(&map).get(&sock_key).is_none());

        let replacement = make_ext_udp(1);
        crate::sys::lock(&map).insert(sock_key, replacement.clone());
        let got = live_ext_udp(&map, sock_key);
        assert!(
            got.as_ref()
                .is_some_and(|e| Arc::ptr_eq(&e.dead, &replacement.dead))
        );
    }

    #[test]
    fn remove_if_same_ext_udp_respects_entry_identity() {
        let map = traced::Mutex::new("vlan.ext_udp.test.map", HashMap::new());
        let sock_key = 99;
        let first = make_ext_udp(2);
        let replacement = make_ext_udp(2);
        crate::sys::lock(&map).insert(sock_key, replacement.clone());

        assert!(!remove_if_same_ext_udp(&map, sock_key, &first.dead));
        assert!(
            crate::sys::lock(&map)
                .get(&sock_key)
                .is_some_and(|e| Arc::ptr_eq(&e.dead, &replacement.dead))
        );

        assert!(remove_if_same_ext_udp(&map, sock_key, &replacement.dead));
        assert!(crate::sys::lock(&map).get(&sock_key).is_none());
    }

    #[test]
    fn get_or_alloc_ext_alias_caps_connected_aliases() {
        use super::{MAX_CONNECTED_EXT_ALIASES_PER_SOCK, SocketAddrV4, get_or_alloc_ext_alias};

        let aliases = traced::Mutex::new("vlan.ext_udp.test.cap.aliases", HashMap::new());
        let by_local = traced::Mutex::new("vlan.ext_udp.test.cap.by_local", HashMap::new());

        for i in 0..MAX_CONNECTED_EXT_ALIASES_PER_SOCK {
            let remote = SocketAddrV4::new(Ipv4Addr::new(198, 51, 100, (i + 1) as u8), 27015);
            let res = get_or_alloc_ext_alias(&aliases, &by_local, remote, 0, true);
            assert!(res.is_some(), "connected alias {i} should succeed");
            let (_, _, was_connected) = res.unwrap();
            assert!(!was_connected);
        }

        // An existing connected alias is still returned at cap.
        let existing = SocketAddrV4::new(Ipv4Addr::new(198, 51, 100, 1), 27015);
        let res = get_or_alloc_ext_alias(&aliases, &by_local, existing, 0, true);
        assert!(res.is_some_and(|(_, _, was_connected)| was_connected));

        // A new connected alias beyond the cap is rejected.
        let overflow = SocketAddrV4::new(Ipv4Addr::new(198, 51, 100, 200), 27015);
        assert!(get_or_alloc_ext_alias(&aliases, &by_local, overflow, 0, true).is_none());

        // An unconnected reply alias still succeeds, but promoting it to connected is rejected.
        assert!(get_or_alloc_ext_alias(&aliases, &by_local, overflow, 0, false).is_some());
        assert!(get_or_alloc_ext_alias(&aliases, &by_local, overflow, 0, true).is_none());

        let locals: Vec<SocketAddrV4> = crate::sys::lock(&by_local).keys().copied().collect();
        let mut global = crate::sys::lock(&super::RUNTIME.ext_by_local);
        for l in locals {
            global.remove(&l);
        }
        super::RUNTIME
            .ext_by_local_count
            .store(global.len(), Ordering::Release);
    }
}
