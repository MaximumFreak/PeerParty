use super::*;
use crate::steam::obj::{call_real, unwrap};
use crate::sys::vtable::vmethod;
use std::sync::atomic::{AtomicBool, Ordering};

/// A host in a Steam lobby, or with a rich presence `connect`, is joined that way;
/// one with only a game server through the server.
#[test]
fn a_lobby_or_connect_in_presence_is_joined_before_a_server() {
    let kv = |v: &[(&str, &str)]| {
        v.iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect::<Vec<_>>()
    };
    assert!(joined_by_lobby_or_connect(&kv(&[
        ("peerparty:gs", "1"),
        (KEY_STEAM_LOBBY, "109775241000000001")
    ])));
    assert!(joined_by_lobby_or_connect(&kv(&[(
        "connect",
        "+connect_lobby 1"
    )])));
    assert!(!joined_by_lobby_or_connect(&kv(&[
        ("peerparty:gs", "1"),
        ("peerparty:gsport", "8766")
    ])));
    assert!(!joined_by_lobby_or_connect(&kv(&[("connect", "")])));
}

#[test]
fn reads_the_id_in_a_steam_appid_txt() {
    assert_eq!(appid_in("480\n"), Some(480));
    assert_eq!(appid_in("\u{feff} 1245620 \r\n"), Some(1245620));
    assert_eq!(appid_in("0"), None);
    assert_eq!(appid_in("abc"), None);
}

#[test]
fn second_copy_maps_steam_api_id_without_adopting_first_copy_saves() {
    let lan_id = lan_steam_id(PeerId([9; 16]));
    let real_id = 0x0110_0001_0000_56BA;
    // First copy with own_id on: gets LAN ID, maps steam_api's ID, adopts saves.
    assert_eq!(
        resolve_steam_id(true, false, true, lan_id, Some(real_id)),
        (lan_id, Some(real_id), true)
    );
    // First copy keeping steam_api's ID: no mapping, no adoption.
    assert_eq!(
        resolve_steam_id(true, false, false, lan_id, Some(real_id)),
        (real_id, None, false)
    );
    // Second+ copy always gets its LAN ID and maps steam_api's ID (even when own_id is off),
    // without adopting the first copy's saves.
    assert_eq!(
        resolve_steam_id(false, false, true, lan_id, Some(real_id)),
        (lan_id, Some(real_id), false)
    );
    assert_eq!(
        resolve_steam_id(false, false, false, lan_id, Some(real_id)),
        (lan_id, Some(real_id), false)
    );
    // Second+ copy when ISteamUser hasn't been seen yet: still gets LAN ID, no mapping yet.
    assert_eq!(
        resolve_steam_id(false, false, true, lan_id, None),
        (lan_id, None, false)
    );
    // Dedicated/companion server gets its LAN ID and maps steam_api's ID when it uses
    // Steam's client API (ISteamUser), without adopting player saves; pure game servers
    // (real = None) set no mapping.
    assert_eq!(
        resolve_steam_id(false, true, true, lan_id, Some(real_id)),
        (lan_id, Some(real_id), false)
    );
    assert_eq!(
        resolve_steam_id(false, true, true, lan_id, None),
        (lan_id, None, false)
    );
}

#[test]
fn only_individual_accounts_count_as_a_real_steam_id() {
    assert!(plausible_steam_id(0x0110_0001_0BED_6549));
    assert!(plausible_steam_id(lan_steam_id(PeerId([7; 16]))));
    // What a build with another return convention hands back: small numbers, pointers.
    assert!(!plausible_steam_id(7));
    assert!(!plausible_steam_id(0x7FF8_0A73_1FE0));
    assert!(!plausible_steam_id(0x0110_0001_0000_0000));
    // A lobby (chat account type 8) isn't a player.
    assert!(!plausible_steam_id(0x0186_0000_0000_1234));
}

// A fake older ISteamFriends: its RequestUserInformation notes the SteamID it got;
// every other slot (SetRichPresence among them) notes that it was reached instead.
// All take RequestUserInformation's arguments, so a wrong slot can't unbalance an
// x86 thiscall's stack.
static GOT: AtomicU64 = AtomicU64::new(0);
static WRONG: AtomicBool = AtomicBool::new(false);
vmethod! { fn fake_request_user_information(_this: usize, id: u64, _name_only: bool) -> bool { GOT.store(id, Ordering::SeqCst); true } }
vmethod! { fn fake_other(_this: usize, _id: u64, _name_only: bool) -> bool { WRONG.store(true, Ordering::SeqCst); false } }

/// A steam_api whose flat functions call the slot of the version the flat API was
/// built for (SteamFriends015), as one 32-bit build's do whatever object they get.
unsafe extern "C" fn flat_for_015(obj: usize, id: u64, name_only: bool) -> bool {
    let i = crate::steam::obj::slot("SteamFriends015", "RequestUserInformation").unwrap();
    // SAFETY: Caller passes a valid fake `ISteamFriends` object with a readable vtable pointer.
    let vt = unsafe { *(obj as *const *const usize) };
    #[cfg(target_arch = "x86")]
    // SAFETY: `vt.add(i)` holds the matching `thiscall` test stub.
    let f: unsafe extern "thiscall" fn(usize, u64, bool) -> bool =
        unsafe { std::mem::transmute(*vt.add(i)) };
    #[cfg(not(target_arch = "x86"))]
    // SAFETY: `vt.add(i)` holds the matching `extern "C"` test stub.
    let f: unsafe extern "C" fn(usize, u64, bool) -> bool =
        unsafe { std::mem::transmute(*vt.add(i)) };
    // SAFETY: Forwards the fake object and arguments to the resolved stub.
    unsafe { f(obj, id, name_only) }
}

/// A game that fetched an older ISteamFriends through the old `SteamFriends()`
/// accessor holds an object whose slots aren't the flat API's: PeerParty's calls on
/// to the real object go to that version's own method, never through steam_api's
/// flat function (which landed on SetRichPresence with the SteamID for its strings,
/// and the game crashed opening its multiplayer menu).
#[test]
fn calls_on_to_an_older_interface_use_its_own_slots() {
    let v = "SteamFriends014";
    let at = crate::steam::obj::slot(v, "RequestUserInformation").unwrap();
    // The case this guards: the flat API's slot is another method in this version.
    let flat_slot = crate::steam::obj::slot("SteamFriends015", "RequestUserInformation").unwrap();
    assert_ne!(at, flat_slot);
    assert_eq!(
        crate::steam::obj::slot(v, "SetRichPresence"),
        Some(flat_slot)
    );

    let mut vt =
        vec![fake_other as *const () as usize; crate::steam::obj::layout(v).unwrap().1.len()];
    vt[at] = fake_request_user_information as *const () as usize;
    let real = Box::leak(Box::new(vt.as_ptr() as usize)) as *const usize as usize;
    let proxy = crate::steam::obj::wrap_for_test(real, v);
    assert_ne!(proxy, real, "ISteamFriends is a stand-in");
    REAL.write().insert(
        "SteamAPI_ISteamFriends_RequestUserInformation".into(),
        flat_for_015 as *const () as usize,
    );

    let id = 0x0110_0001_0BED_6549;
    let ok = real_call!(
        "SteamAPI_ISteamFriends_RequestUserInformation",
        fn(usize, u64, bool) -> bool,
        false,
        proxy,
        id,
        false
    );
    assert!(
        !WRONG.load(Ordering::SeqCst),
        "another method of the older version was called"
    );
    assert!(ok);
    assert_eq!(
        GOT.load(Ordering::SeqCst),
        id,
        "the older version's own RequestUserInformation got the SteamID"
    );
    std::mem::forget(vt);
}

#[test]
fn lan_steam_ids_are_valid_individuals_and_map_back() {
    let p = PeerId([0xab; 16]);
    let id = steam_id(p);
    assert_eq!(id, lan_steam_id(p));
    assert_eq!(id >> 56, 1, "public universe");
    assert_eq!((id >> 52) & 0xf, 1, "individual");
    assert_eq!(
        (id >> 32) & 0xfffff,
        1,
        "instance: the desktop one, which games accept"
    );
    let acc = id as u32;
    assert!(
        (0x7800_0000..=0x7fff_ffff).contains(&acc),
        "account above real ones while staying positive signed i32"
    );
    assert_eq!(lan_peer(id), Some(p));
    assert_eq!(size_of::<JoinRequested>(), 264);
    assert_eq!(size_of::<FriendGameInfo>(), 24);
    assert_eq!(align_of::<FriendGameInfo>(), 4);
    assert_eq!(std::mem::offset_of!(FriendGameInfo, game_ip), 8);
    assert_eq!(std::mem::offset_of!(FriendGameInfo, lobby), 16);
    assert_eq!(size_of::<RichPresenceUpdate>(), 12);
    assert_eq!(align_of::<RichPresenceUpdate>(), 4);
    assert_eq!(std::mem::offset_of!(RichPresenceUpdate, app_id), 8);
    assert_eq!(size_of::<PersonaStateChange>(), 16);
}

#[test]
fn friend_by_index_old_and_vmethod_handle_null_out_pointer() {
    let mut out = 99u64;
    let p: *mut u64 = &mut out;
    // SAFETY: `p` points to a writable `u64` stack local.
    assert_eq!(unsafe { get_friend_by_index_old(p, 0, 0, 0) }, p);
    assert_eq!(out, 0);
    // SAFETY: Null `out` pointer is handled without dereferencing.
    assert!(unsafe { get_friend_by_index_old(std::ptr::null_mut(), 0, 0, 0) }.is_null());
    // SAFETY: Null `ret` pointer is handled without dereferencing.
    assert!(unsafe { test_v_get_friend_by_index(0, std::ptr::null_mut(), 0, 0) }.is_null());
}

#[test]
fn get_friend_by_index_rejects_negative_index_without_forwarding() {
    static BY_INDEX_CALLED: AtomicBool = AtomicBool::new(false);
    unsafe extern "C" fn fake_count(_this: usize, _flags: i32) -> i32 {
        3
    }
    unsafe extern "C" fn fake_by_index(_this: usize, _index: i32, _flags: i32) -> u64 {
        BY_INDEX_CALLED.store(true, Ordering::SeqCst);
        0x0110_0001_0BED_6549
    }
    let prev_count = REAL.write().insert(
        "SteamAPI_ISteamFriends_GetFriendCount".into(),
        fake_count as *const () as usize,
    );
    let prev_by_index = REAL.write().insert(
        "SteamAPI_ISteamFriends_GetFriendByIndex".into(),
        fake_by_index as *const () as usize,
    );
    BY_INDEX_CALLED.store(false, Ordering::SeqCst);

    // SAFETY: Fake exports ignore `this` and never dereference it.
    let neg1 = unsafe { get_friend_by_index(0, -1, FRIEND_FLAG_IMMEDIATE) };
    // SAFETY: Fake exports ignore `this` and never dereference it.
    let min = unsafe { get_friend_by_index(0, i32::MIN, FRIEND_FLAG_IMMEDIATE) };

    if let Some(p) = prev_count {
        REAL.write()
            .insert("SteamAPI_ISteamFriends_GetFriendCount".into(), p);
    } else {
        REAL.write().remove("SteamAPI_ISteamFriends_GetFriendCount");
    }
    if let Some(p) = prev_by_index {
        REAL.write()
            .insert("SteamAPI_ISteamFriends_GetFriendByIndex".into(), p);
    } else {
        REAL.write()
            .remove("SteamAPI_ISteamFriends_GetFriendByIndex");
    }

    assert_eq!(neg1, 0);
    assert_eq!(min, 0);
    assert!(
        !BY_INDEX_CALLED.load(Ordering::SeqCst),
        "negative index must not be forwarded to real GetFriendByIndex"
    );
}

#[test]
fn steam_id_cached_is_safe_under_sdk_state_lock() {
    let _g = crate::steam::lock_sdk(&STATE.my_presence, "steam.lan.my_presence");
    let peer = PeerId([0x42; 16]);
    assert_eq!(steam_id_cached(peer), lan_steam_id(peer));
}

#[test]
fn c_str_pads_with_zero_guard_bytes() {
    for (input, expected) in [
        ("", b"".as_slice()),
        ("peerparty_guard_test", b"peerparty_guard_test".as_slice()),
        ("a\0b\0c", b"abc".as_slice()),
    ] {
        let p = c_str(input);
        // SAFETY: `c_str` always appends `1 + CSTR_GUARD_BYTES` zero bytes after the stripped payload.
        let slice = unsafe {
            std::slice::from_raw_parts(p.cast::<u8>(), expected.len() + 1 + CSTR_GUARD_BYTES)
        };
        assert_eq!(&slice[..expected.len()], expected);
        assert!(slice[expected.len()..].iter().all(|&b| b == 0));
    }
    assert_eq!(c_str("peerparty_guard_test"), c_str("peerparty_guard_test"));
}

#[test]
fn c_str_dedups_distinct_keys_with_stable_pointers() {
    let a1 = c_str("r162_key_alpha");
    let b1 = c_str("r162_key_beta");
    let a2 = c_str("r162_key_alpha");
    let b2 = c_str("r162_key_beta");
    assert_eq!(a1, a2);
    assert_eq!(b1, b2);
    assert_ne!(a1, b1);
}

#[test]
fn dump_helpers_are_noop_when_disabled() {
    // Default test environment has `PEERPARTY_STEAM_DUMP` unset / 0.
    assert_eq!(dump_max(), 0, "expected PEERPARTY_STEAM_DUMP unset or 0");
    dump("r162-test", None, b"hello");
    dump_answer("r162-test", || {
        panic!("dump_answer closure must not run when disabled")
    });
}
