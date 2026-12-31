use super::*;
use std::sync::atomic::{AtomicU64, Ordering};

/// Unique per-test temporary directory removed on drop so parallel tests never collide.
struct TestDir(PathBuf);

impl TestDir {
    fn new(label: &str) -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let n = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("peerparty-id-{label}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        Self(dir)
    }
}

impl std::ops::Deref for TestDir {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<Path> for TestDir {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A player's key is made once, and is the one its claim then uses.
#[test]
fn a_players_id_is_known_before_it_plays() {
    let dir = TestDir::new("ensure-slot");
    assert_eq!(Identity::slot_id(&dir, 2), None);
    let made = Identity::ensure_slot(&dir, 2).unwrap();
    assert_eq!(Identity::ensure_slot(&dir, 2), Some(made), "made once");
    assert_eq!(Identity::slot_id(&dir, 2), Some(made));
    assert_eq!(Identity::ensure_slot(&dir, SLOTS), None);
}

/// The second player's name goes to copy 2 only; copy 1 keeps the player's name, and
/// with none set, copy 2 is "name (2)" as before. The third and fourth are the first
/// player's name numbered, not the second player's.
#[test]
fn the_second_players_name_is_for_the_second_copy_only() {
    assert_eq!(copy_name("Kim", 0, Some("Sam".into())), "Kim");
    assert_eq!(copy_name("Kim", 1, Some("Sam".into())), "Sam");
    assert_eq!(copy_name("Kim", 2, Some("Sam".into())), "Kim (3)");
    assert_eq!(copy_name("Kim", 3, None), "Kim (4)");
    assert_eq!(copy_name("Kim", 1, None), "Kim (2)");
}

/// Slots are held per game: the player is the same in two games at once, and a
/// second copy of one game is another player.
#[test]
fn slots_are_held_per_game() {
    let dir = TestDir::new("game-test");
    let a = Identity::claim_for(&dir, "steam:480");
    let other_game = Identity::claim_for(&dir, "eos:abc");
    assert_eq!((a.slot, other_game.slot), (0, 0));
    assert_eq!(a.id, other_game.id, "one player in both games");
    let second = Identity::claim_for(&dir, "steam:480");
    assert_eq!(second.slot, 1);
    assert_ne!(second.id, a.id);
    assert_ne!(game_tag("steam:480"), game_tag("eos:abc"));
}

/// A session's copy takes the slot it was given, whichever copy claims first; one
/// already taken falls back to the first free slot.
#[test]
fn a_sessions_copy_takes_its_own_slot() {
    let dir = TestDir::new("want");
    let claim = |slot: u32| Identity::claim_as(&dir, false, Some("exe:game"), Some(slot));
    let third = claim(2);
    let first = claim(0);
    let again = claim(2);
    assert_eq!((third.slot, first.slot, again.slot), (2, 0, 1));
}

#[test]
fn hex_round_trips_and_rejects_junk() {
    let id = PeerId::random();
    assert_eq!(PeerId::from_hex(&id.hex()), Some(id));
    assert_eq!(id.hex().len(), 32);
    assert_eq!(PeerId::from_hex("xyz"), None);
    assert_ne!(PeerId::random(), PeerId::random());
}

#[test]
fn two_claims_in_one_folder_get_two_slots() {
    let dir = TestDir::new("two-claims");
    let a = Identity::claim(&dir);
    let b = Identity::claim(&dir);
    assert_ne!(a.slot, b.slot);
    assert_ne!(a.id, b.id);
    let a_id = a.id;
    let a_slot = a.slot;
    drop(a);
    let again = Identity::claim(&dir);
    assert_eq!(
        (again.slot, again.id),
        (a_slot, a_id),
        "a freed slot keeps its id"
    );
    assert_eq!(
        again.id,
        PeerId::of_key(&again.key.public()),
        "which is its key's"
    );
    assert_ne!(PeerId::of_key(&[1; 32]), PeerId::of_key(&[2; 32]));
}

/// A slot's holder says who it is; a holder that is this very process, or no longer
/// runs, or is another program, or still has its window, isn't waited for.
#[test]
fn a_slot_is_waited_for_only_while_an_earlier_run_quits() {
    let dir = TestDir::new("owner");
    let me = Identity::claim(&dir);
    let owner = dir.join("slot-0.owner");
    let text = fs::read_to_string(&owner).unwrap();
    assert_eq!(
        text.lines().next(),
        Some(std::process::id().to_string().as_str())
    );
    assert!(!leaving(&owner), "this process isn't an earlier run");
    // Another process of another program (this PC's System process can't be opened;
    // explorer or anything else runs under its own program).
    fs::write(&owner, format!("4\r\n{}\r\n", own_exe().unwrap())).unwrap();
    assert!(!leaving(&owner), "not the same program");
    fs::write(
        &owner,
        format!("{}\r\nC:\\elsewhere\\game.exe\r\n", u32::MAX - 3),
    )
    .unwrap();
    assert!(!leaving(&owner), "no such process");
    fs::write(&owner, "junk").unwrap();
    assert!(!leaving(&owner));
    let t = Instant::now();
    let second = Identity::claim(&dir);
    assert_eq!(second.slot, 1);
    assert!(
        t.elapsed() < Duration::from_secs(2),
        "a running copy isn't waited for"
    );
    drop((me, second));
}

/// A slot held by the starter this game took it over from is waited for; one held
/// by any other process, or a pid now another program's, isn't.
#[cfg(windows)]
#[test]
fn a_slot_held_by_the_games_starter_is_waited_for() {
    use std::os::windows::process::CommandExt;
    let dir = TestDir::new("starter");
    fs::create_dir_all(&dir).unwrap();
    let mut other = std::process::Command::new("cmd")
        .args(["/c", "ping -n 4 127.0.0.1 >nul"])
        .stdout(std::process::Stdio::null())
        .creation_flags(0x0800_0000)
        .spawn()
        .unwrap();
    let pid = other.id();
    let exe = process_exe(pid).unwrap();
    let owner = dir.join("slot-0.owner");
    fs::write(&owner, format!("{pid}\r\n{exe}\r\n")).unwrap();
    assert!(!held_by_starter(&owner), "no starter named yet");
    take_slot_from(pid);
    assert!(held_by_starter(&owner));
    assert!(!leaving(&owner), "another program, so only as the starter");
    fs::write(&owner, format!("{pid}\r\nC:\\elsewhere\\game.exe\r\n")).unwrap();
    assert!(!held_by_starter(&owner), "the pid is another program's now");
    take_slot_from(0);
    let _ = other.kill();
    let _ = other.wait();
}

/// Run by the next test in a process of its own: holds slot 0 a moment, windowless,
/// as a game that is quitting does.
#[test]
#[ignore]
fn slot_holder() {
    let Some(dir) = std::env::var_os("PPTEST_HOLD_SLOT") else {
        return;
    };
    let me = Identity::claim(Path::new(&dir));
    assert_eq!(me.slot, 0);
    std::thread::sleep(Duration::from_millis(1500));
    drop(me);
}

/// An earlier run of the same program still holding the slot while it quits is
/// waited for: the new run is the same player, not the next slot's.
#[cfg(windows)]
#[test]
fn a_quitting_earlier_run_is_waited_for() {
    use std::os::windows::process::CommandExt;
    let dir = TestDir::new("quitting");
    fs::create_dir_all(&dir).unwrap();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "id::tests::slot_holder",
            "--test-threads",
            "1",
        ])
        .env("PPTEST_HOLD_SLOT", &*dir)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(0x0800_0000)
        .spawn()
        .unwrap();
    let owner = dir.join("slot-0.owner");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !fs::read_to_string(&owner).is_ok_and(|t| t.starts_with(&child.id().to_string())) {
        assert!(Instant::now() < deadline, "the holder never took the slot");
        std::thread::sleep(Duration::from_millis(20));
    }
    let t = Instant::now();
    let me = Identity::claim(&dir);
    assert_eq!(me.slot, 0, "waited for the quitting run");
    assert!(
        t.elapsed() >= Duration::from_millis(500),
        "{:?}",
        t.elapsed()
    );
    assert!(child.wait().unwrap().success());
}

/// A dedicated server's slots are apart from players': a server running first leaves
/// the player the first slot, its name and its id.
#[test]
fn a_server_never_takes_a_players_slot() {
    let dir = TestDir::new("server-isolation");
    let server = Identity::claim_server(&dir);
    let player = Identity::claim(&dir);
    let second_server = Identity::claim_server(&dir);
    assert_eq!((player.slot, player.server), (0, false));
    assert!(
        !player.name.contains('('),
        "the player keeps the first slot's plain name"
    );
    assert_eq!((server.slot, server.server), (0, true));
    assert_eq!(server.name, format!("{}'s server", player.name));
    assert_eq!(
        (second_server.slot, second_server.name.clone()),
        (1, format!("{}'s server (2)", player.name))
    );
    assert_ne!(server.id, player.id);
    assert!(dir.join("server-0.ed25519").exists() && dir.join("slot-0.ed25519").exists());
    let mut here = Identity::ids_on_this_pc(&dir);
    here.sort();
    let mut want = vec![server.id, player.id, second_server.id];
    want.sort();
    assert_eq!(here, want, "every slot's id, players' and servers'");
    let server_id = server.id;
    drop(server);
    assert_eq!(
        Identity::claim_server(&dir).id,
        server_id,
        "a server keeps its id across runs"
    );
}

/// A slot's id from before ids were their key's is kept on its previous list, newest
/// first, and its old file only goes once it is listed.
#[test]
fn an_old_slot_id_is_remembered_before_its_file_goes() {
    let dir = TestDir::new("previous");
    fs::create_dir_all(&dir).unwrap();
    let old = PeerId([0x10; 16]);
    fs::write(dir.join("slot-0.id"), old.hex()).unwrap();
    let me = Identity::claim(&dir);
    assert_eq!(me.slot, 0);
    assert_ne!(me.id, old);
    assert_eq!(Identity::previous_ids(&dir, 0), [old]);
    assert!(!dir.join("slot-0.id").exists(), "listed, so its file went");
    // Listed once; a later one goes first; the slot's own id is never listed.
    let older = PeerId([0x20; 16]);
    assert!(Identity::remember_previous(&dir, 0, old, me.id));
    assert!(Identity::remember_previous(&dir, 0, me.id, me.id));
    assert!(Identity::remember_previous(&dir, 0, older, me.id));
    assert_eq!(Identity::previous_ids(&dir, 0), [older, old]);
    drop(me);
    // A file that isn't an id stays where it is.
    fs::write(dir.join("slot-1.id"), "not an id").unwrap();
    let me = Identity::claim(&dir);
    assert_eq!(me.slot, 0);
    let other = Identity::claim(&dir);
    assert_eq!(other.slot, 1);
    assert!(dir.join("slot-1.id").exists());
    assert!(Identity::previous_ids(&dir, 1).is_empty());
    assert!(
        Identity::previous_ids(&dir, 7).is_empty(),
        "no list, no ids"
    );
}

#[test]
fn server_peer_id_matches_claim_server_and_differs_from_player_slot() {
    let dir = TestDir::new("server-preview");
    let preview = Identity::server_peer_id(&dir, 0);
    let player = Identity::slot_peer_id(&dir, 0);
    assert_ne!(preview, player);
    let claimed = Identity::claim_server(&dir);
    assert_eq!(claimed.slot, 0);
    assert_eq!(claimed.id, preview);
}

#[test]
fn identity_key_file_name_matches_slots_and_servers_without_allocating() {
    use std::ffi::OsStr;
    assert!(is_identity_key_file_name(OsStr::new("slot-0.ed25519")));
    assert!(is_identity_key_file_name(OsStr::new("SERVER-2.ED25519")));
    assert!(is_identity_key_file_name(OsStr::new("slot-.ed25519")));
    assert!(is_identity_key_file_name(OsStr::new("SlOt-3.Ed25519")));
    assert!(is_identity_key_file_name(OsStr::new("sErVeR-9.eD25519")));
    assert!(!is_identity_key_file_name(OsStr::new(
        "peerparty_settings.json"
    )));
    assert!(!is_identity_key_file_name(OsStr::new("slot-0.previous")));
    assert!(!is_identity_key_file_name(OsStr::new("a")));
    assert!(!is_identity_key_file_name(OsStr::new(".ed25519")));
}

#[test]
fn server_claim_honors_preferred_slot_deterministically() {
    let dir = TestDir::new("server-preferred-slot");
    let player = Identity::claim_for(&dir, "alpha");
    let second = Identity::claim_as(&dir, true, Some("alpha"), Some(1));
    let first = Identity::claim_as(&dir, true, Some("alpha"), Some(0));

    assert_eq!(second.slot, 1);
    assert_eq!(first.slot, 0);
    assert!(first.server && second.server);
    assert_ne!(first.id, second.id);
    assert_ne!(first.id, player.id);
    assert_ne!(second.id, player.id);
    assert_eq!(first.id, Identity::server_peer_id(&dir, 0));
    assert_eq!(second.id, Identity::server_peer_id(&dir, 1));

    // When preferred slot is already held, falls back to next free server slot.
    let overflow = Identity::claim_as(&dir, true, Some("alpha"), Some(0));
    assert_eq!(overflow.slot, 2);
    assert_ne!(overflow.id, first.id);
    assert_ne!(overflow.id, second.id);
}
