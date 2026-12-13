#[allow(unused_imports)]
use super::friends::*;
#[allow(unused_imports)]
use super::matchmaking::*;
#[allow(unused_imports)]
use super::networking::*;
#[allow(unused_imports)]
use super::user::*;
use super::*;

#[test]
fn unread_packets_are_held_within_the_lans_limits() {
    let (mut q, mut bytes) = (HashMap::new(), 0usize);
    let big = P2P_HELD_BYTES / 4;
    for _ in 0..4 {
        assert_eq!(hold_packet(&mut q, &mut bytes, 1, 7, vec![0; big]), 0);
    }
    assert_eq!(bytes, P2P_HELD_BYTES);
    assert_eq!(
        hold_packet(&mut q, &mut bytes, 1, 7, vec![1; 10]),
        1,
        "the oldest goes"
    );
    assert_eq!(bytes, P2P_HELD_BYTES - big + 10);
    assert_eq!(q[&1].len(), 4);
    // Another channel's packet still gets in while that one is full of others'.
    assert_eq!(hold_packet(&mut q, &mut bytes, 2, 7, vec![2; 10]), 0);
    // One that doesn't fit makes room from the other channels: the limit is for all.
    assert!(hold_packet(&mut q, &mut bytes, 3, 7, vec![3; big]) >= 1);
    assert!(bytes <= P2P_HELD_BYTES);
}

/// A player's GalaxyID comes from its peer id, whatever it publishes.
#[test]
fn a_published_galaxy_id_is_not_taken() {
    let (a, b) = (PeerId([1; 16]), PeerId([2; 16]));
    assert_eq!(id_of(a, None), lan_id(a));
    assert_eq!(id_of(a, Some(lan_id(a))), lan_id(a));
    assert_eq!(id_of(a, Some(lan_id(b))), lan_id(a), "another player's id");
    assert_eq!(id_of(a, Some(12345)), lan_id(a));
    assert_ne!(lan_id(a), lan_id(b));
}

/// FCM and STAR lobbies close with their owner; the others move on.
#[test]
fn lobby_topology_decides_host_migration() {
    assert!(migrates(TOPOLOGY_HOST_MIGRATION));
    assert!(!migrates(1), "FCM");
    assert!(!migrates(2), "STAR");
    assert!(migrates(3), "CONNECTIONLESS");
    assert!(migrates(4), "FCM_OWNERSHIP_TRANSITION");
}

/// The layouts the SDK's headers give a version, by class.
fn layouts_of(v: (u32, u32, u32)) -> Vec<Names> {
    let r = row_for(v).unwrap();
    [
        Iface::Registrar,
        Iface::User,
        Iface::Friends,
        Iface::Matchmaking,
        Iface::Networking,
    ]
    .iter()
    .enumerate()
    .map(|(i, c)| c.layout_at(vt::VERSIONS[r].1[i] as usize))
    .collect()
}

#[test]
fn layouts_match_the_dlls() {
    // Slot counts as the DLLs' own vtables have them (RTTI, 1.148.3 to 1.152.10).
    for (v, user) in [
        ((1, 148, 3), 31),
        ((1, 150, 0), 33),
        ((1, 152, 6), 38),
        ((1, 152, 10), 38),
    ] {
        let l = layouts_of(v);
        assert_eq!(l[1].len(), user, "IUser {v:?}");
        assert_eq!(l[2].len(), 41, "IFriends {v:?}");
        assert_eq!(l[3].len(), 34, "IMatchmaking {v:?}");
        assert_eq!(l[4].len(), 10, "INetworking {v:?}");
        assert_eq!(
            l[3].iter().position(|n| *n == "JoinLobby"),
            Some(8),
            "IMatchmaking::JoinLobby is slot 8"
        );
    }
    // 1.148.3 still had SignInUWP where SignInXbox came later.
    assert!(
        layouts_of((1, 148, 3))[1]
            .iter()
            .any(|n| n.starts_with("SignInUWP"))
    );
    // A version between two known ones takes the older one's layout.
    assert_eq!(row_for((1, 152, 10)), row_for((1, 152, 9)));
    assert_eq!(row_for((1, 56, 0)), None);
}

#[test]
fn a_slot_count_between_two_sdks_takes_the_nearby_layout() {
    // Galaxy 1.152.10's IStats has 1.152.11's 38 slots, not 1.152.9's 35.
    let at = vt::CLASSES.iter().position(|c| *c == "IStats").unwrap();
    let newest =
        Iface::Stats.layout_at(vt::VERSIONS[row_for((1, 152, 11)).unwrap()].1[at] as usize);
    let r = row_for((1, 152, 10)).unwrap();
    assert_ne!(
        Iface::Stats.layout_at(vt::VERSIONS[r].1[at] as usize).len(),
        newest.len()
    );
    assert_eq!(nearby_layout(r, at, vt::ISTATS, newest.len()), Some(newest));
    // No layout in the series has 99 slots.
    assert_eq!(nearby_layout(r, at, vt::ISTATS, 99), None);
}

#[test]
fn every_method_peerparty_answers_is_in_the_newest_sdk() {
    let newest = layouts_of((9, 9, 9));
    for (i, mine) in [registrar(), user(), friends(), matchmaking(), networking()]
        .iter()
        .enumerate()
    {
        for (n, _) in mine {
            assert!(newest[i].contains(n) || n.contains('~'), "{n}");
        }
    }
    let r = vt::VERSIONS.len() - 1;
    for iface in [
        Iface::User,
        Iface::Friends,
        Iface::Stats,
        Iface::Utils,
        Iface::Apps,
        Iface::Storage,
        Iface::CloudStorage,
        Iface::Telemetry,
        Iface::Chat,
        Iface::CustomNetworking,
    ] {
        let at = vt::CLASSES
            .iter()
            .position(|c| *c == iface.class())
            .unwrap();
        let names = iface.layout_at(vt::VERSIONS[r].1[at] as usize);
        let mine = overrides(iface);
        for (n, _) in &mine {
            // An older SDK's shape (`name~args`) is in that SDK's layout.
            let known = if n.contains('~') {
                (0..iface.table().len()).any(|i| iface.layout_at(i).contains(n))
            } else {
                names.contains(n)
            };
            assert!(known, "{} {n}", iface.class());
        }
        // Every slot of the newest SDK is PeerParty's, except IApps' local ones and
        // IUser's / IFriends' calls about non-LAN players.
        if !matches!(iface, Iface::Apps | Iface::User | Iface::Friends) {
            for n in names.iter().filter(|n| **n != "~") {
                assert!(
                    mine.iter().any(|(m, _)| m == n),
                    "{} {n} isn't answered",
                    iface.class()
                );
            }
        }
    }
}

#[test]
fn new_interfaces_match_galaxy_1_152_11() {
    // Slot counts in Galaxy 1.152.11's own vtables: PPTEST_GALAXY_DLL names a copy of a
    // game's 64-bit Galaxy64.dll of that version; skipped without it.
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::LibraryLoader::LoadLibraryExW;
    let path = if cfg!(target_arch = "x86") {
        String::new()
    } else {
        std::env::var("PPTEST_GALAXY_DLL").unwrap_or_default()
    };
    if path.is_empty() || !std::path::Path::new(&path).is_file() {
        return crate::skip("PPTEST_GALAXY_DLL names no Galaxy64.dll 1.152.11");
    }
    let wide: Vec<u16> = std::ffi::OsStr::new(&path)
        .encode_wide()
        .chain(Some(0))
        .collect();
    let base = unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), 0x1) } as usize;
    assert_ne!(base, 0);
    let r = row_for((1, 152, 11)).unwrap();
    for iface in [
        Iface::Stats,
        Iface::Utils,
        Iface::Apps,
        Iface::Storage,
        Iface::CloudStorage,
        Iface::Telemetry,
        Iface::Chat,
        Iface::CustomNetworking,
    ] {
        let at = vt::CLASSES
            .iter()
            .position(|c| *c == iface.class())
            .unwrap();
        let names = iface.layout_at(vt::VERSIONS[r].1[at] as usize);
        assert_eq!(
            rtti_slots(base, iface.class()),
            Some(names.len()),
            "{}",
            iface.class()
        );
    }
}

#[test]
fn older_shapes_are_answered() {
    // 1.100's lobbies (no listeners) and overloaded SignIn.
    let l = layouts_of((1, 100, 2));
    for n in l[3].iter().filter(|n| n.contains('~') && **n != "~") {
        assert!(old_shape(Iface::Matchmaking, n).is_some(), "{n}");
    }
    for n in l[1].iter().filter(|n| n.starts_with("SignIn")) {
        assert!(
            old_shape(Iface::User, n).is_some() || user().iter().any(|(m, _)| m == n),
            "{n}"
        );
    }
    assert!(old_shape(Iface::User, "SignInGalaxy~2@1").is_some());
    assert!(
        old_shape(Iface::Registrar, "Register~2@1").is_none(),
        "named in registrar() instead"
    );
}

#[test]
fn listener_types_follow_the_sdks_enum() {
    let newest = vt::LISTENER_TYPES[vt::VERSIONS.last().unwrap().2 as usize];
    assert_eq!(newest.iter().position(|n| *n == "AUTH"), Some(7));
    assert_eq!(newest.iter().position(|n| *n == "LOBBY_LIST"), Some(0));
    assert_eq!(
        newest
            .iter()
            .position(|n| *n == "GAME_JOIN_REQUESTED_LISTENER"),
        Some(19)
    );
}

#[test]
fn ids_are_galaxy_users_and_lobbies() {
    let p = PeerId([0x5a; 16]);
    let id = lan_id(p);
    assert_eq!(id >> 56, 2, "ID_TYPE_USER");
    assert_eq!((new_lobby_id() >> 56), 1, "ID_TYPE_LOBBY");
    assert_eq!(lobby_of(&core_id(12345)), Some(12345));
}

#[test]
fn comparisons_follow_galaxys_enum() {
    use std::cmp::Ordering::*;
    assert!(compare(Equal, 0));
    assert!(compare(Less, 1));
    assert!(compare(Greater, 2));
    assert!(compare(Equal, 3));
    assert!(compare(Less, 4));
    assert!(compare(Equal, 5));
    assert!(!compare(Greater, 5));
}

#[test]
fn finds_galaxys_own_vtables_through_rtti() {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::LibraryLoader::LoadLibraryExW;
    const DONT_RESOLVE: u32 = 0x1;
    // PPTEST_GALAXY_1152_6_DLL: a copy of a game's 64-bit Galaxy64.dll 1.152.6.
    let path = if cfg!(target_arch = "x86") {
        String::new()
    } else {
        std::env::var("PPTEST_GALAXY_1152_6_DLL").unwrap_or_default()
    };
    if path.is_empty() || !std::path::Path::new(&path).is_file() {
        return crate::skip("PPTEST_GALAXY_1152_6_DLL names no Galaxy64.dll 1.152.6");
    }
    let wide: Vec<u16> = std::ffi::OsStr::new(&path)
        .encode_wide()
        .chain(Some(0))
        .collect();
    let base =
        unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), DONT_RESOLVE) } as usize;
    assert_ne!(base, 0);
    assert_eq!(rtti_slots(base, "IMatchmaking"), Some(34));
    assert_eq!(rtti_slots(base, "IFriends"), Some(41));
    assert_eq!(rtti_slots(base, "IUser"), Some(38));
    assert_eq!(rtti_slots(base, "INetworking"), Some(10));
    assert_eq!(rtti_slots(base, "IListenerRegistrar"), Some(3));
}
