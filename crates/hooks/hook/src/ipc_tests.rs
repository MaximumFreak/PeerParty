use super::*;

#[test]
fn the_host_pid_comes_from_the_pipe_name() {
    assert_eq!(
        host_pid(r"\\.\pipe\peerparty-4242-0011aabbccddeeff"),
        Some(4242)
    );
    assert_eq!(host_pid(r"\\.\pipe\something-else"), None);
    let mut r = std::io::Cursor::new(b"{\"t\":\"note\"}\nxxxxxxxxxx\n".to_vec());
    let mut line = Vec::new();
    assert!(read_line_capped(&mut r, &mut line, 16));
    assert_eq!(line, b"{\"t\":\"note\"}");
    assert!(!read_line_capped(&mut r, &mut line, 4));
}

/// Over TCP: the hook proves the token, its socket's port is ours (the forwarder
/// won't deliver to it) until both of its ends are gone, and the writer's end says
/// so to the host.
#[test]
fn a_tcp_connection_is_held_as_ours_while_it_lives() {
    use peerparty_protocol::transport::TcpIpcServer;
    use std::io::BufRead;
    use std::sync::Barrier;
    let token = "00112233445566778899aabbccddeeff";
    let server = TcpIpcServer::bind(token).unwrap();
    let addr = server.local_addr().unwrap();
    let ready = Arc::new(Barrier::new(2));
    let ready_server = Arc::clone(&ready);
    let launcher = std::thread::spawn(move || {
        ready_server.wait();
        let IpcStreams { read, .. } = server.accept().unwrap();
        read.set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut r = BufReader::new(read);
        let mut line = String::new();
        r.read_line(&mut line).unwrap();
        assert_eq!(HookMsg::from_line(line.trim_end()), Some(HookMsg::Close));
        // The hook's writer ended: the host reads the end.
        line.clear();
        assert_eq!(r.read_line(&mut line).unwrap(), 0);
    });
    ready.wait();
    let IpcStreams { read, write } =
        TcpIpcClient::connect(addr, token, Duration::from_secs(10)).unwrap();
    let port = read.local_addr().unwrap().port();
    let held = Arc::new(peerparty_core::own::tcp(port));
    let mut up = Up::Tcp {
        stream: write,
        _held: held.clone(),
    };
    assert!(peerparty_core::own::is_held(true, port));
    up.write_all(format!("{}\n", HookMsg::Close.to_line()).as_bytes())
        .unwrap();
    drop(held);
    assert!(
        peerparty_core::own::is_held(true, port),
        "the writer's end still lives"
    );
    drop(up);
    assert!(!peerparty_core::own::is_held(true, port));
    launcher.join().unwrap();
    drop(read);
}

/// What the host sends comes in typed, ids exact.
#[test]
fn commands_are_typed() {
    assert_eq!(
        HostMsg::from_line(r#"{"t":"accept","id":18446744073709551615}"#),
        Some(HostMsg::Accept { id: u64::MAX })
    );
    assert_eq!(
        HostMsg::from_line(r#"{"t":"mute","peer":"00aa","on":true}"#),
        Some(HostMsg::Mute {
            peer: "00aa".into(),
            on: true
        })
    );
    assert_eq!(PeerId::from_hex("not hex"), None);
}

/// Steam's overlay DLL loaded without Steam's overlay env (a game started outside
/// Steam) isn't an active overlay, and split screen never yields keys to one.
#[test]
fn foreign_overlays_need_an_active_overlay() {
    assert_eq!(
        detect_foreign_overlays(false, false, true, false, false),
        Vec::<&str>::new()
    );
    assert_eq!(
        detect_foreign_overlays(false, true, true, false, false),
        vec!["steam"]
    );
    assert_eq!(
        detect_foreign_overlays(false, false, true, true, true),
        vec!["epic", "ea"]
    );
    assert_eq!(
        detect_foreign_overlays(true, true, true, true, true),
        Vec::<&str>::new()
    );
    assert!(!steam_overlay_env_active(None));
    assert!(!steam_overlay_env_active(Some(std::ffi::OsStr::new(""))));
    assert!(!steam_overlay_env_active(Some(std::ffi::OsStr::new("0"))));
    assert!(steam_overlay_env_active(Some(std::ffi::OsStr::new(
        "48000"
    ))));
}

/// Split-screen skips all overlay DLL probes (avoiding the PEB loader lock), and
/// Steam's overlay DLLs are only probed when `SteamOverlayGameId` is active.
#[test]
fn foreign_overlay_probes_short_circuit() {
    let mut probed = Vec::new();
    assert_eq!(
        probe_foreign_overlays(true, true, |dll| {
            probed.push(dll.to_string());
            true
        }),
        Vec::<&str>::new()
    );
    assert!(probed.is_empty());

    probed.clear();
    assert_eq!(
        probe_foreign_overlays(false, false, |dll| {
            probed.push(dll.to_string());
            false
        }),
        Vec::<&str>::new()
    );
    assert!(
        !probed
            .iter()
            .any(|dll| dll.starts_with("GameOverlayRenderer"))
    );
    assert_eq!(probed.len(), 4);

    probed.clear();
    assert_eq!(
        probe_foreign_overlays(false, true, |dll| {
            probed.push(dll.to_string());
            dll == "GameOverlayRenderer64.dll"
        }),
        vec!["steam"]
    );
    assert!(probed.iter().any(|dll| dll == "GameOverlayRenderer64.dll"));
    assert!(!probed.iter().any(|dll| dll == "GameOverlayRenderer.dll"));
}

#[test]
fn seen_on_pc_drops_lock_and_bounds_cache() {
    let cache = peerparty_core::sync::traced::Mutex::new("test.seen_on_pc", Vec::new());
    let peer = PeerId::random();

    // First lookup misses, runs without holding `cache`, and inserts.
    let mut looked_up = false;
    assert!(seen_on_pc_cached(&cache, peer, || {
        looked_up = true;
        // Re-acquiring on the same thread proves the mutex guard was dropped before lookup.
        assert!(crate::sys::lock(&cache).is_empty());
        true
    }));
    assert!(looked_up);

    // Second lookup hits the cache without running `lookup`.
    assert!(seen_on_pc_cached(&cache, peer, || {
        panic!("cached peer should not invoke lookup")
    }));

    // If another thread inserts the same peer while `lookup` runs, the cached entry wins.
    let raced = PeerId::random();
    assert!(!seen_on_pc_cached(&cache, raced, || {
        crate::sys::lock(&cache).push((raced, false));
        true
    }));
    assert_eq!(
        crate::sys::lock(&cache)
            .iter()
            .filter(|(p, _)| *p == raced)
            .count(),
        1
    );

    // Exceeding 256 entries clears the cache before pushing the new entry.
    {
        let mut g = crate::sys::lock(&cache);
        g.clear();
        for _ in 0..257 {
            g.push((PeerId::random(), false));
        }
    }
    let fresh = PeerId::random();
    assert!(seen_on_pc_cached(&cache, fresh, || true));
    assert_eq!(crate::sys::lock(&cache).as_slice(), &[(fresh, true)]);
}
