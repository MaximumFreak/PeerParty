use std::sync::atomic::{AtomicBool, Ordering};
use crate::steam::obj::{call_real, unwrap};
use crate::sys::vtable::vmethod;
use super::*;

/// A host in a Steam lobby, or with a rich presence `connect`, is joined that way;
/// one with only a game server through the server.
#[test]
fn a_lobby_or_connect_in_presence_is_joined_before_a_server() {
    let kv = |v: &[(&str, &str)]| v.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<Vec<_>>();
    assert!(joined_by_lobby_or_connect(&kv(&[("peerparty:gs", "1"), (KEY_STEAM_LOBBY, "109775241000000001")])));
    assert!(joined_by_lobby_or_connect(&kv(&[("connect", "+connect_lobby 1")])));
    assert!(!joined_by_lobby_or_connect(&kv(&[("peerparty:gs", "1"), ("peerparty:gsport", "8766")])));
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
    assert_eq!(resolve_steam_id(true, false, true, lan_id, Some(real_id)), (lan_id, Some(real_id), true));
    // First copy keeping steam_api's ID: no mapping, no adoption.
    assert_eq!(resolve_steam_id(true, false, false, lan_id, Some(real_id)), (real_id, None, false));
    // Second+ copy always gets its LAN ID and maps steam_api's ID (even when own_id is off),
    // without adopting the first copy's saves.
    assert_eq!(resolve_steam_id(false, false, true, lan_id, Some(real_id)), (lan_id, Some(real_id), false));
    assert_eq!(resolve_steam_id(false, false, false, lan_id, Some(real_id)), (lan_id, Some(real_id), false));
    // Second+ copy when ISteamUser hasn't been seen yet: still gets LAN ID, no mapping yet.
    assert_eq!(resolve_steam_id(false, false, true, lan_id, None), (lan_id, None, false));
    // Dedicated/companion server gets its LAN ID and maps steam_api's ID when it uses
    // Steam's client API (ISteamUser), without adopting player saves; pure game servers
    // (real = None) set no mapping.
    assert_eq!(resolve_steam_id(false, true, true, lan_id, Some(real_id)), (lan_id, Some(real_id), false));
    assert_eq!(resolve_steam_id(false, true, true, lan_id, None), (lan_id, None, false));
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

/// Steam Input reads pass through, and come back at rest while the overlay shows.
#[test]
fn steam_input_reads_rest_while_the_overlay_shows() {
    let _turn = crate::overlay::test_turn();
    unsafe extern "C" fn fake_digital(_: usize, _: u64, _: u64) -> u16 {
        0x0101 // pressed, active
    }
    unsafe extern "C" fn fake_analog(out: *mut u8, _: usize, _: u64, _: u64) -> *mut u8 {
        let v: [u8; 16] = [3, 0, 0, 0, 0, 0, 0x80, 0x3F, 0, 0, 0x80, 0xBF, 1, 0, 0, 0];
        unsafe { std::ptr::copy_nonoverlapping(v.as_ptr(), out, 16) };
        out
    }
    {
        let mut r = REAL.write();
        r.insert("SteamAPI_ISteamInput_GetDigitalActionData".into(), fake_digital as *const () as usize);
        r.insert("SteamAPI_ISteamInput_GetAnalogActionData".into(), fake_analog as *const () as usize);
    }
    let read = || {
        let mut a = [0u8; 16];
        let d = unsafe { input_digital(1, 2, 3) };
        unsafe { input_analog(a.as_mut_ptr(), 1, 2, 3) };
        (d, a)
    };
    let (d, a) = read();
    assert_eq!(d, 0x0101);
    assert_eq!(&a[4..12], &[0, 0, 0x80, 0x3F, 0, 0, 0x80, 0xBF]);
    crate::overlay::set_visible_for_test(true);
    let (d, a) = read();
    crate::overlay::set_visible_for_test(false);
    assert_eq!(d, 0x0100, "released, still active");
    assert_eq!((a[0], &a[4..12], a[12]), (3, &[0u8; 8][..], 1), "stick centred, mode and active kept");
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
    let vt = unsafe { *(obj as *const *const usize) };
    #[cfg(target_arch = "x86")]
    let f: unsafe extern "thiscall" fn(usize, u64, bool) -> bool = unsafe { std::mem::transmute(*vt.add(i)) };
    #[cfg(not(target_arch = "x86"))]
    let f: unsafe extern "C" fn(usize, u64, bool) -> bool = unsafe { std::mem::transmute(*vt.add(i)) };
    unsafe { f(obj, id, name_only) }
}

/// A game that fetched an older ISteamFriends through the old `SteamFriends()`
/// accessor holds an object whose slots aren't the flat API's: PeerParty's calls on
/// to the real object go to that version's own method, never through steam_api's
/// flat function (which landed on SetRichPresence with the SteamID for its strings,
/// and the game crashed opening its multiplayer menu).
#[test]
fn calls_on_to_an_older_interface_use_its_own_slots() {
    unsafe { std::env::set_var("PEERPARTY_ACTIVE", "1") };
    crate::config::reload();
    let v = "SteamFriends014";
    let at = crate::steam::obj::slot(v, "RequestUserInformation").unwrap();
    // The case this guards: the flat API's slot is another method in this version.
    let flat_slot = crate::steam::obj::slot("SteamFriends015", "RequestUserInformation").unwrap();
    assert_ne!(at, flat_slot);
    assert_eq!(crate::steam::obj::slot(v, "SetRichPresence"), Some(flat_slot));

    let mut vt = vec![fake_other as *const () as usize; crate::steam::obj::layout(v).unwrap().1.len()];
    vt[at] = fake_request_user_information as *const () as usize;
    let real = Box::leak(Box::new(vt.as_ptr() as usize)) as *const usize as usize;
    let proxy = crate::steam::obj::wrap(real, v);
    assert_ne!(proxy, real, "ISteamFriends is a stand-in");
    REAL.write()
        .insert("SteamAPI_ISteamFriends_RequestUserInformation".into(), flat_for_015 as *const () as usize);

    let id = 0x0110_0001_0BED_6549;
    let ok = real_call!(
        "SteamAPI_ISteamFriends_RequestUserInformation",
        fn(usize, u64, bool) -> bool,
        false,
        proxy,
        id,
        false
    );
    assert!(!WRONG.load(Ordering::SeqCst), "another method of the older version was called");
    assert!(ok);
    assert_eq!(GOT.load(Ordering::SeqCst), id, "the older version's own RequestUserInformation got the SteamID");
    std::mem::forget(vt);
}

/// Once the game uses Demonware, Steam's encrypted app ticket is PeerParty's: the
/// request completes with k_EResultOK and the ticket carries the game's data.
#[test]
fn steams_encrypted_ticket_is_peerpartys_once_demonware_is_in_use() {
    crate::demonware::set_active();
    let mut included = vec![0x31u8; 24];
    included.extend_from_slice(b"Player\0");
    let call = encrypted_ticket_requested(included.as_ptr(), included.len() as i32).unwrap();
    assert_ne!(call, 0);
    assert!(crate::steam::injected().iter().any(|(id, _, data)| *id == 154 && data[..] == 1u32.to_le_bytes()));
    let mut buf = [0u8; 0x200];
    let mut len = 0u32;
    assert_eq!(unsafe { encrypted_ticket(buf.as_mut_ptr(), buf.len() as i32, &mut len) }, Some(true));
    let p = crate::demonware::auth::read_app_ticket(&buf[..len as usize]);
    assert_eq!(p.key, vec![0x31u8; 24]);
    assert_eq!(p.name, "Player");
    // Too small a buffer is refused, not overrun.
    assert_eq!(unsafe { encrypted_ticket(buf.as_mut_ptr(), 8, &mut len) }, Some(false));
}

#[test]
fn lan_steam_ids_are_valid_individuals_and_map_back() {
    let p = PeerId([0xab; 16]);
    let id = steam_id(p);
    assert_eq!(id, lan_steam_id(p));
    assert_eq!(id >> 56, 1, "public universe");
    assert_eq!((id >> 52) & 0xf, 1, "individual");
    assert_eq!((id >> 32) & 0xfffff, 1, "instance: the desktop one, which games accept");
    assert!(id as u32 >= 0x8000_0000, "account above every real one");
    assert_eq!(lan_peer(id), Some(p));
    assert_eq!(size_of::<JoinRequested>(), 264);
    assert_eq!(size_of::<FriendGameInfo>(), 24);
    assert_eq!(size_of::<PersonaStateChange>(), 16);
}
