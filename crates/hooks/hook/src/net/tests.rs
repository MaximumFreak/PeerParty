use std::sync::OnceLock;

use super::{
    Front, Said, ServerExe, VERSION_LINES, VERSION_PEERS, dedicated_early_from, dedicated_for,
    key_for, note_version, says_version, server_exe, version_numbers,
};

/// Each front end is the catalog's, under the name the overlay's state gives it, and
/// the catalog has no front end the hook lacks.
#[test]
fn front_ends_are_the_catalogs() {
    for f in Front::ALL {
        assert_eq!(f.name(), format!("{f:?}"));
        assert!(!f.label().is_empty());
    }
    assert_eq!(peerparty_protocol::catalog::FRONTS.len(), Front::ALL.len());
    assert_eq!(Front::Party.label(), "PlayFab Party");
    let carriers: Vec<Front> = Front::ALL
        .into_iter()
        .filter(|f| f.carries_invites())
        .collect();
    assert_eq!(
        carriers,
        [
            Front::Eos,
            Front::Steam,
            Front::PfLobby,
            Front::Galaxy,
            Front::Ubisoft,
            Front::Discord
        ]
    );
}

#[test]
fn share_overlay_disables_networking_and_official_servers() {
    let mut cfg = crate::config::HookConfig::default();
    assert!(!super::enabled_for(&cfg));
    assert!(!super::official_servers_for(&cfg));

    cfg.process.active = true;
    assert!(super::enabled_for(&cfg));
    assert!(!super::official_servers_for(&cfg));

    cfg.net.official = true;
    assert!(super::official_servers_for(&cfg));

    cfg.process.share_overlay = true;
    assert!(!super::enabled_for(&cfg));
    assert!(!super::official_servers_for(&cfg));
}

/// Versions as copies say them, with their commit after.
#[test]
fn version_numbers_are_read_from_the_start() {
    assert_eq!(version_numbers("0.4.7 (abc1234)"), Some((0, 4, 7)));
    assert_eq!(version_numbers("0.4.10"), Some((0, 4, 10)));
    assert_eq!(version_numbers("1.2"), Some((1, 2, 0)));
    assert!(version_numbers("0.4.6").unwrap() < (0, 4, 7));
    assert_eq!(version_numbers("dev"), None);
}

/// Two waiters on one queue: each takes its own answer and leaves the other's.
#[test]
fn a_shared_queue_keeps_the_other_waiters_answers() {
    use peerparty_core::{Event, JoinResult, PeerId};
    use std::collections::VecDeque;
    let search = |n: u64| Event::SearchDone {
        search: n,
        results: Vec::new(),
    };
    let join = |l: &str| Event::JoinDone {
        lobby: l.into(),
        result: JoinResult::Ok,
    };
    let others = |e: &Event| matches!(e, Event::SearchDone { .. } | Event::JoinDone { .. });
    let mut q: VecDeque<Event> = VecDeque::from([
        search(1),
        Event::PresenceChanged(PeerId([1; 16])),
        join("x"),
        search(2),
    ]);
    let mine = super::pick(
        &mut q,
        |e| matches!(e, Event::SearchDone { search: 2, .. }),
        others,
    );
    assert!(matches!(mine, Some(Event::SearchDone { search: 2, .. })));
    assert_eq!(
        q.len(),
        2,
        "the other search's answer and the join's stay; the rest goes"
    );
    let theirs = super::pick(
        &mut q,
        |e| matches!(e, Event::JoinDone { lobby, .. } if lobby == "x"),
        others,
    );
    assert!(theirs.is_some());
    assert!(super::pick(&mut q, |e| matches!(e, Event::JoinDone { .. }), others).is_none());
    // Answers nobody takes don't pile up.
    for n in 0..1000 {
        q.push_back(search(100 + n));
    }
    assert!(super::pick(&mut q, |_| false, others).is_none());
    assert_eq!(q.len(), super::SHARED_KEEP);
    assert!(matches!(
        q.back(),
        Some(Event::SearchDone { search: 1099, .. })
    ));
}

#[test]
fn version_lines_are_bounded() {
    use std::collections::VecDeque;
    let mut seen: VecDeque<Said> = VecDeque::new();
    let p = peerparty_core::PeerId([1; 16]);
    let v = |s: &str| Some(s.to_string());
    assert!(note_version(&mut seen, p, &v("1")));
    assert!(
        !note_version(&mut seen, p, &v("1")),
        "the same again says nothing new"
    );
    assert!(note_version(&mut seen, p, &v("2")));
    // A peer that keeps changing it stops being logged, and takes no more room.
    let logged = (0..1000)
        .filter(|i| note_version(&mut seen, p, &v(&format!("x{i}"))))
        .count();
    assert_eq!(logged as u32, VERSION_LINES - 2);
    assert_eq!(seen.len(), 1);
    // Many peers: the oldest are forgotten in FIFO order.
    for i in 0..(VERSION_PEERS as u32 + 10) {
        let mut id = [2u8; 16];
        id[..4].copy_from_slice(&i.to_le_bytes());
        note_version(&mut seen, peerparty_core::PeerId(id), &None);
    }
    assert_eq!(seen.len(), VERSION_PEERS);
    assert!(seen.iter().all(|s| s.peer != p));
    let mut first_kept = [2u8; 16];
    first_kept[..4].copy_from_slice(&10u32.to_le_bytes());
    let mut last_kept = [2u8; 16];
    last_kept[..4].copy_from_slice(&(VERSION_PEERS as u32 + 9).to_le_bytes());
    assert_eq!(
        seen.front().map(|s| s.peer),
        Some(peerparty_core::PeerId(first_kept))
    );
    assert_eq!(
        seen.back().map(|s| s.peer),
        Some(peerparty_core::PeerId(last_kept))
    );
}

#[test]
fn a_dedicated_servers_exe_meets_its_clients() {
    assert_eq!(key_for("mygame_server", None), "exe:mygame");
    assert_eq!(key_for("MyGame", None), "exe:mygame");
    assert_eq!(key_for("OtherGameServer", None), "exe:othergame");
    assert_eq!(key_for("MyGame-Server", None), "exe:mygame");
    assert_eq!(key_for("Game_DedicatedServer", None), "exe:game");
    // Too little left to be a client's name: kept whole.
    assert_eq!(key_for("server", None), "exe:server");
    assert_eq!(key_for("xserver", None), "exe:xserver");
    assert_eq!(key_for("SomeLongGameName", None), "exe:somelonggamename");
    // A build tail stays on the client's name, so Unreal and 64-bit builds meet.
    assert_eq!(
        key_for("HammerfallServer-Win64-Shipping", None),
        "exe:hammerfall-win64-shipping"
    );
    assert_eq!(
        key_for("Hammerfall-Win64-Shipping", None),
        "exe:hammerfall-win64-shipping"
    );
    assert_eq!(key_for("DuskvaleServer_x64", None), "exe:duskvale_x64");
    assert_eq!(key_for("orbit3server_x64", None), "exe:orbit3_x64");
    assert_eq!(
        key_for("ForgeServer-Win64-Shipping-Cmd", None),
        "exe:forge-win64-shipping"
    );
    // A game's own build tail with no server word is left alone.
    assert_eq!(
        key_for("Game-Win64-Shipping", None),
        "exe:game-win64-shipping"
    );
    // PEERPARTY_GAME wins, as before; blank is unset.
    assert_eq!(key_for("mygame_server", Some("MyGame.exe")), "exe:mygame");
    assert_eq!(key_for("mygame_server", Some("other ")), "exe:other");
    assert_eq!(key_for("mygame_server", Some("  ")), "exe:mygame");
}

/// The shapes Windows dedicated servers' exes are named in (made-up games): a
/// "server" or "dedicated" word before any build tail, launchers and their -Cmd
/// builds, Valve's servers; and clients that must not read as servers.
#[test]
fn dedicated_server_exe_shapes_read_as_servers() {
    let servers = [
        "mygame_server",
        "ember_server",
        "hollow_server",
        "trucker_server",
        "trucker2_server",
        "SkyGameServer",
        "SkyAscendedServer",
        "NightfallServer",
        "9DaysServer",
        "TerraformServer",
        "CaveServer",
        "VoidServer",
        "EchoServer",
        "OutpostServer",
        "QRXServer",
        "FjordServer",
        "TeamGameServer",
        "PostwarServer",
        "OrbitReforgerServer",
        "XYZGameServer",
        "orbit3server",
        "orbit3server_x64",
        "DuskvaleServer_x64",
        "IronDedicated",
        "StarEngineersDedicated",
        "CastleEngineersDedicated",
        "EmpireDedicated",
        "TheGroveDedicatedServer",
        "shipyard_DedicatedServer",
        "dontsleep_dedicated_server_nullrenderer_x64",
        "PalaceServer",
        "PalaceServer-Win64-Shipping-Cmd",
        "PalaceServer-Win64-Test-Cmd",
        "SandboxServer-Win64-Shipping",
        "ForgeServer-Win64-Shipping-Cmd",
        "AstralServer-Win64-Shipping",
        "MinesServer-Win64-Shipping",
        "HammerfallServer-Win64-Shipping",
        "SiegeServer-Win64-Shipping",
        "LabFactorServer-Win64-Shipping",
        "WingsServer-Win64-Shipping",
        "IsleServer-Win64-Shipping",
        "TinylandServer-Win64-Shipping",
        "FogServer-Win64-Shipping",
        "FieldOpsServer-Win64-Shipping",
        "PathOfBeastsServer-Win64-Shipping",
        "srcds",
        "srcds_win64",
        "srcds_x64",
        "hlds",
        "DedicatedServer",
        "Server",
    ];
    for s in servers {
        assert_ne!(server_exe(&s.to_ascii_lowercase()), ServerExe::No, "{s}");
    }
    let clients = [
        "mygame",
        "SkyGame",
        "IronClient",
        "Palace-Win64-Shipping",
        "ForgeGame-Win64-Shipping",
        "game2",
        "hlgame",
        "game_win64",
        "Wanderer",
        "Duskvale_x64",
        "orbit3_x64",
        "Observer",
        "xserver",
        "StarEngineers",
        "Game-Win64-Test",
        "LateShift",
    ];
    for c in clients {
        assert_eq!(server_exe(&c.to_ascii_lowercase()), ServerExe::No, "{c}");
    }
}

#[test]
fn a_dedicated_server_is_told_by_steam_its_exe_or_the_variable() {
    assert!(dedicated_for("mygame_server", None, false).0);
    assert!(!dedicated_for("mygame", None, false).0);
    // A Steam game server with no Steam client: a server, whatever the exe's name.
    assert!(dedicated_for("Wanderer", None, true).0);
    assert!(dedicated_for("game2", None, true).0);
    // PEERPARTY_DEDICATED says either way; anything else leaves it to the rest.
    assert!(dedicated_for("srv", Some("1"), false).0);
    assert!(!dedicated_for("mygame_server", Some(" 0 "), true).0);
    assert!(dedicated_for("mygame_server", Some("yes"), false).0);
}

#[test]
fn dedicated_by_process_does_not_latch_dedicated_state() {
    let cell: OnceLock<bool> = OnceLock::new();
    assert!(!dedicated_early_from(&cell, "Wanderer", None));
    assert!(cell.get().is_none());
    assert!(dedicated_early_from(&cell, "mygame_server", None));
    assert!(cell.get().is_none());
    assert!(dedicated_early_from(&cell, "Wanderer", Some("1")));
    assert!(cell.get().is_none());
    // Once dedicated() later latches `true` (e.g., SteamGameServer_Init without
    // SteamAPI_Init), early lookups observe the latched value.
    let _ = cell.set(true);
    assert!(dedicated_early_from(&cell, "Wanderer", None));
}

#[test]
fn a_peer_leaving_isnt_an_old_version() {
    // Leaving clears presence: no version, but not connected either.
    assert!(!says_version(false, None));
    // Connected and silent: a genuinely older copy.
    assert!(says_version(true, None));
    assert!(says_version(true, Some("0.1.0.8")));
    assert!(says_version(false, Some("0.1.0.8")));
}

#[test]
fn poll_guard_serializes_and_releases_on_drop_and_panic() {
    use std::sync::atomic::AtomicBool;

    let flag = AtomicBool::new(false);
    let guard = super::PollGuard::try_acquire(&flag);
    assert!(guard.is_some());
    assert!(super::PollGuard::try_acquire(&flag).is_none());
    drop(guard);

    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = super::PollGuard::try_acquire(&flag).expect("re-acquired");
        panic!("simulated panic during poll");
    }));
    assert!(panicked.is_err());
    assert!(super::PollGuard::try_acquire(&flag).is_some());
}

#[test]
fn enqueue_routes_all_and_single_targets_in_fifo_order() {
    use peerparty_core::Event;
    use std::collections::{HashMap, VecDeque};

    let mut queues: HashMap<Front, VecDeque<Event>> = HashMap::from([
        (Front::Steam, VecDeque::new()),
        (Front::Eos, VecDeque::new()),
    ]);

    super::enqueue(
        &mut queues,
        super::Target::All,
        Event::LobbyUpdated { lobby: "l1".into() },
    );
    super::enqueue(
        &mut queues,
        super::Target::One(Front::Steam),
        Event::LobbyUpdated { lobby: "l2".into() },
    );
    super::enqueue(
        &mut queues,
        super::Target::One(Front::Galaxy),
        Event::LobbyUpdated { lobby: "l3".into() },
    );

    let lobbies = |f: Front| -> Vec<String> {
        queues
            .get(&f)
            .into_iter()
            .flatten()
            .filter_map(|ev| match ev {
                Event::LobbyUpdated { lobby } => Some(lobby.clone()),
                _ => None,
            })
            .collect()
    };
    assert_eq!(lobbies(Front::Steam), vec!["l1", "l2"]);
    assert_eq!(lobbies(Front::Eos), vec!["l1"]);
}

fn wait_test_guard() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[test]
fn wait_events_wakes_immediately_on_push() {
    use peerparty_core::Event;
    use std::time::{Duration, Instant};

    let _g = wait_test_guard();
    let front = Front::XboxLive;
    super::subscribe(front);
    {
        let mut q = crate::sys::lock(&super::STATE.queues);
        if let Some(v) = q.get_mut(&front) {
            v.clear();
        }
    }

    let (tx_ready, rx_ready) = std::sync::mpsc::channel();
    let (tx_pushed, rx_pushed) = std::sync::mpsc::channel();
    let producer = std::thread::spawn(move || {
        let _ = rx_ready.recv();
        std::thread::sleep(Duration::from_millis(5));
        let pushed_at = Instant::now();
        {
            let mut q = crate::sys::lock(&super::STATE.queues);
            super::enqueue(
                &mut q,
                super::Target::One(front),
                Event::LobbyUpdated {
                    lobby: "wake-1".into(),
                },
            );
        }
        super::STATE.wake.notify_all();
        let _ = tx_pushed.send(pushed_at);
    });

    let _ = tx_ready.send(());
    super::wait_events(front, Duration::from_millis(50));
    let woke_at = Instant::now();
    let pushed_at = rx_pushed.recv().unwrap();
    producer.join().unwrap();

    let latency = woke_at.saturating_duration_since(pushed_at);
    assert!(
        latency < Duration::from_millis(10),
        "expected immediate condvar wakeup (< 10ms), got {latency:?}"
    );
    let mut q = crate::sys::lock(&super::STATE.queues);
    let drained: Vec<_> = q
        .get_mut(&front)
        .map(|v| v.drain(..).collect())
        .unwrap_or_default();
    assert_eq!(drained.len(), 1);
}

#[test]
fn wait_events_returns_immediately_when_already_queued() {
    use peerparty_core::Event;
    use std::time::{Duration, Instant};

    let _g = wait_test_guard();
    let front = Front::Bethesda;
    super::subscribe(front);
    {
        let mut q = crate::sys::lock(&super::STATE.queues);
        if let Some(v) = q.get_mut(&front) {
            v.clear();
        }
        super::enqueue(
            &mut q,
            super::Target::One(front),
            Event::LobbyUpdated {
                lobby: "pre-queued".into(),
            },
        );
    }

    let start = Instant::now();
    super::wait_events(front, Duration::from_millis(50));
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_millis(5),
        "expected immediate return for queued event (< 5ms), got {elapsed:?}"
    );

    let mut q = crate::sys::lock(&super::STATE.queues);
    if let Some(v) = q.get_mut(&front) {
        v.clear();
    }
}

#[test]
fn wait_events_times_out_when_idle_without_spinning() {
    use std::time::{Duration, Instant};

    let _g = wait_test_guard();
    let front = Front::Nakama;
    super::subscribe(front);
    {
        let mut q = crate::sys::lock(&super::STATE.queues);
        if let Some(v) = q.get_mut(&front) {
            v.clear();
        }
    }

    let start = Instant::now();
    super::wait_events(front, Duration::from_millis(30));
    let elapsed = start.elapsed();
    assert!(
        elapsed >= Duration::from_millis(25),
        "expected idle wait to honor timeout (~30ms), got {elapsed:?}"
    );
}

#[test]
fn wait_events_handles_burst_across_multiple_fronts() {
    use peerparty_core::Event;
    use std::time::Duration;

    let _g = wait_test_guard();
    let fronts = [
        Front::XboxLive,
        Front::Bethesda,
        Front::Nakama,
        Front::Pragma,
    ];
    let burst = 120usize;
    {
        let mut q = crate::sys::lock(&super::STATE.queues);
        for &f in &fronts {
            q.entry(f).or_default().clear();
        }
    }

    let waiters: Vec<_> = fronts
        .iter()
        .copied()
        .map(|f| {
            std::thread::spawn(move || {
                let mut seen = 0usize;
                while seen < burst {
                    super::wait_events(f, Duration::from_millis(50));
                    let mut q = crate::sys::lock(&super::STATE.queues);
                    if let Some(v) = q.get_mut(&f) {
                        seen += v.drain(..).count();
                    }
                }
                seen
            })
        })
        .collect();

    for i in 0..burst {
        {
            let mut q = crate::sys::lock(&super::STATE.queues);
            for &f in &fronts {
                super::enqueue(
                    &mut q,
                    super::Target::One(f),
                    Event::LobbyUpdated {
                        lobby: format!("burst-{i}"),
                    },
                );
            }
        }
        super::STATE.wake.notify_all();
    }

    for w in waiters {
        assert_eq!(w.join().unwrap(), burst);
    }
}

#[test]
fn parse_host_id_matches_hex_eq_ignore_ascii_case_and_rejects_padding() {
    use peerparty_core::PeerId;

    let me = PeerId([
        0x00, 0x0f, 0x1a, 0x2b, 0x3c, 0x4d, 0x5e, 0x6f, 0x70, 0x81, 0x92, 0xa3, 0xb4, 0xc5, 0xd6,
        0xef,
    ]);
    let other = PeerId([0xaa; 16]);
    let lower = me.hex();
    let upper = lower.to_ascii_uppercase();
    let mixed: String = lower
        .chars()
        .enumerate()
        .map(|(i, c)| {
            if i % 2 == 0 {
                c.to_ascii_uppercase()
            } else {
                c
            }
        })
        .collect();
    let padded_both = format!(" {lower} ");
    let padded_left = format!(" {lower}");
    let padded_right = format!("{lower} ");
    let short = &lower[..31];
    let long = format!("{lower}0");
    let unknown = PeerId([0x55; 16]).hex();

    assert_eq!(super::parse_host_id(&lower), Some(me));
    assert_eq!(super::parse_host_id(&upper), Some(me));
    assert_eq!(super::parse_host_id(&mixed), Some(me));
    assert_eq!(super::parse_host_id(&padded_both), None);
    assert_eq!(super::parse_host_id(&padded_left), None);
    assert_eq!(super::parse_host_id(&padded_right), None);
    assert_eq!(super::parse_host_id(short), None);
    assert_eq!(super::parse_host_id(&long), None);
    assert_eq!(super::parse_host_id("not-hex"), None);
    assert_ne!(super::parse_host_id(&unknown), Some(me));
    assert_ne!(super::parse_host_id(&unknown), Some(other));
}

#[test]
fn enqueue_all_delivers_to_zero_one_and_multiple_queues() {
    use std::collections::{HashMap, VecDeque};

    use peerparty_core::{Event, PeerId};

    let ev = || Event::PresenceChanged(PeerId([0x42; 16]));

    let mut q: HashMap<Front, VecDeque<Event>> = HashMap::new();
    super::enqueue(&mut q, super::Target::All, ev());
    assert!(q.is_empty());

    q.insert(Front::Steam, VecDeque::new());
    super::enqueue(&mut q, super::Target::All, ev());
    assert_eq!(q.get(&Front::Steam).map(VecDeque::len), Some(1));

    q.insert(Front::Eos, VecDeque::new());
    super::enqueue(&mut q, super::Target::All, ev());
    assert_eq!(q.get(&Front::Steam).map(VecDeque::len), Some(2));
    assert_eq!(q.get(&Front::Eos).map(VecDeque::len), Some(1));
}
