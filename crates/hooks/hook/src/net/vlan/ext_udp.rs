use super::*;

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
    if let Some(e) = a.get_mut(&from) {
        e.last_used = now;
        let was_connected = e.connected;
        if pin_connected {
            e.connected = true;
        }
        return Some((e.sock.clone(), e.local, was_connected));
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
        crate::sys::lock(&RUNTIME.ext_by_local).insert(local, from);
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
    crate::sys::lock(&RUNTIME.ext_by_local).insert(alocal, from);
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

pub(super) fn get_or_create_ext_udp(
    s: usize,
    slot: u32,
    target: SocketAddrV4,
) -> Option<Arc<ExtUdp>> {
    if let Some(e) = crate::sys::lock(&RUNTIME.ext_udp).get(&s) {
        return Some(e.clone());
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
                            let _ = asock.send_to(&buf[..n], target);
                        }
                    }
                    Ok(_) => continue,
                    Err(e) if is_transient_recv_err(e.kind()) => continue,
                    Err(e) => {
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
        if let Some(prev) = map.get(&s) {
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
    use super::is_transient_recv_err;
    use std::io::ErrorKind;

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
}
