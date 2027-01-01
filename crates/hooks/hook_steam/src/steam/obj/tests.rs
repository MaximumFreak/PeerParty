use super::exports::*;
use super::flat::*;
use super::netutils::*;
use super::*;

/// A steam_api whose flat functions are its objects' methods: each method name gets
/// an address, and a version's vtable holds those in its order.
fn flat_for(family_iface: &str, versions: &[&str]) -> HashMap<String, usize> {
    let mut flat = HashMap::new();
    for v in versions {
        for n in layout(v).unwrap().1 {
            let method = n.split('~').next().unwrap();
            let next = 0x1000 + flat.len() * 16;
            flat.entry(format!("SteamAPI_{family_iface}_{method}"))
                .or_insert(next);
        }
    }
    flat
}

fn vtable_of(version: &str, iface: &str, flat: &HashMap<String, usize>) -> Vec<usize> {
    layout(version)
        .unwrap()
        .1
        .iter()
        .map(|n| flat[&format!("SteamAPI_{iface}_{}", n.split('~').next().unwrap())])
        .collect()
}

#[test]
fn an_unnamed_version_is_told_from_the_vtable() {
    let all: Vec<&str> = tables()
        .map(|(v, _)| v)
        .filter(|v| family(v) == "SteamMatchMaking")
        .collect();
    let flat = flat_for("ISteamMatchmaking", &all);
    for v in [
        "SteamMatchMaking009",
        "SteamMatchMaking008",
        "SteamMatchMaking006",
    ] {
        let vt = vtable_of(v, "ISteamMatchmaking", &flat);
        assert_eq!(
            version_from_vtable("SteamMatchMaking", &flat, |i| vt.get(i).copied()),
            Some(v),
            "{v}"
        );
    }
    let users: Vec<&str> = tables()
        .map(|(v, _)| v)
        .filter(|v| family(v) == "SteamUser")
        .collect();
    let flat = flat_for("ISteamUser", &users);
    let vt = vtable_of("SteamUser019", "ISteamUser", &flat);
    let got = version_from_vtable("SteamUser", &flat, |i| vt.get(i).copied()).unwrap();
    // Versions that differ only in a changed signature look alike; the oldest is
    // taken, so the changed method is forwarded rather than served.
    assert_eq!(
        layout(got).unwrap().1.len(),
        layout("SteamUser019").unwrap().1.len()
    );
    assert!(got <= "SteamUser019");
}

#[test]
fn a_class_name_says_its_version() {
    assert_eq!(
        version_of_class(".?AVSteamMatchmaking9@@"),
        Some("SteamMatchMaking009")
    );
    assert_eq!(
        version_of_class(".?AVISteamFriends015@@"),
        Some("SteamFriends015")
    );
    assert_eq!(
        version_of_class(".?AVSteamUserStats11@@"),
        Some("STEAMUSERSTATS_INTERFACE_VERSION011")
    );
    assert_eq!(
        version_of_class(".?AVSteamApps5@@"),
        Some("STEAMAPPS_INTERFACE_VERSION005")
    );
    assert_eq!(
        version_of_class(".?AVCSteamUser16@ns@@"),
        Some("SteamUser016")
    );
    // Steam's own classes carry no version; a version PeerParty has no layout for
    // isn't one; other classes aren't Steam's.
    assert_eq!(version_of_class(".?AVCSteamMatchmaking@@"), None);
    assert_eq!(version_of_class(".?AVSteamUser99@@"), None);
    assert_eq!(version_of_class(".?AVPlayer2@@"), None);
    assert_eq!(version_of_class("SteamUser16"), None);
}

#[test]
fn a_vtable_of_other_functions_is_left_alone() {
    let flat = flat_for("ISteamMatchmaking", &["SteamMatchMaking009"]);
    // Steam's own objects: the flat functions only call into them.
    assert_eq!(
        version_from_vtable("SteamMatchMaking", &flat, |i| Some(0x9000_0000 + i * 8)),
        None
    );
    assert_eq!(
        version_from_vtable("SteamMatchMaking", &flat, |_| None),
        None
    );
    assert_eq!(version_from_vtable("SteamUnknown", &flat, |_| None), None);
}

#[test]
fn layouts_have_the_lobby_and_p2p_methods_where_steam_puts_them() {
    assert_eq!(slot("SteamMatchMaking009", "CreateLobby"), Some(13));
    assert_eq!(slot("SteamMatchMaking009", "GetLobbyOwner"), Some(35));
    assert_eq!(slot("SteamNetworking005", "SendP2PPacket"), Some(0));
    assert_eq!(slot("SteamNetworking005", "ReadP2PPacket"), Some(2));
    assert_eq!(slot("SteamUser019", "GetSteamID"), Some(2));
    assert_eq!(slot("SteamClient017", "GetISteamMatchmaking"), Some(10));
    assert_eq!(
        slot("SteamFriends015", "ActivateGameOverlayInviteDialog"),
        Some(33)
    );
    assert_eq!(slot("SteamNetworkingSockets013", "ConnectP2P"), Some(3));
    assert_eq!(
        slot("SteamNetworkingMessages002", "SendMessageToUser"),
        Some(0)
    );
    assert!(slot("SteamNetworkingUtils004", "SetConfigValue").is_some());
    // A changed signature is left alone, or taken by its older shape's name.
    assert_eq!(slot("SteamUser019", "GetAuthSessionTicket"), None);
    assert!(slot("SteamNetworkingSockets008", "SendMessages~3").is_some());
    // ISteamUtils's call results: slots 11-13 until GetCSERIPPort went in 011.
    assert_eq!(slot("SteamUtils005", "IsAPICallCompleted"), Some(11));
    assert_eq!(slot("SteamUtils005", "GetAPICallResult"), Some(13));
    assert_eq!(slot("SteamUtils010", "GetAPICallFailureReason"), Some(12));
    assert_eq!(slot("SteamUtils011", "IsAPICallCompleted"), Some(10));
    assert_eq!(slot("SteamClient010", "GetISteamUtils"), Some(9));
    assert!(slot("SteamNetworkingSockets004", "ConnectP2P~2").is_some());
    assert!(tables().all(|(_, n)| n.len() <= vtable::MAX_SLOTS));
    // The C++ interfaces steamown and Steam Input's gating stand in front of.
    for v in [
        "SteamInput001",
        "SteamInput006",
        "SteamController003",
        "SteamController008",
    ] {
        assert!(
            slot(v, "GetDigitalActionData").is_some() && slot(v, "GetAnalogActionData").is_some(),
            "{v}"
        );
    }
    assert!(slot("STEAMAPPS_INTERFACE_VERSION008", "GetAppOwner").is_some());
    assert!(slot("STEAMUGC_INTERFACE_VERSION016", "CreateQueryUserUGCRequest").is_some());
    // GetUserStat's two overloads: two slots of one name, told apart by `@N`.
    let a = slot("STEAMUSERSTATS_INTERFACE_VERSION012", "GetUserStat~3@0").unwrap();
    let b = slot("STEAMUSERSTATS_INTERFACE_VERSION012", "GetUserStat~3@1").unwrap();
    assert_eq!(b, a + 1);
    assert_eq!(
        slot("STEAMUSERSTATS_INTERFACE_VERSION012", "GetUserStat~3"),
        Some(a)
    );
    assert_eq!(
        slot("STEAMUSERSTATS_INTERFACE_VERSION012", "GetUserStat~3@2"),
        None
    );
    assert!(
        slot(
            "STEAMUSERSTATS_INTERFACE_VERSION012",
            "GetUserAchievementAndUnlockTime"
        )
        .is_some()
    );
}

// A fake ISteamNetworking005: each method returns the `this` it was given plus
// 100 times its slot plus its argument.
vmethod! { fn fake_slot_20(this: usize, a: u32) -> usize { this.wrapping_add(2000 + a as usize) } }
vmethod! { fn fake_slot_21(this: usize, a: u32) -> usize { this.wrapping_add(2100 + a as usize) } }

/// A game server on the game's own pipe can be handed the object the player has:
/// the server gets a stand-in of its own (its P2P sessions are the server's).
#[test]
fn one_real_object_gets_a_players_and_a_servers_stand_in() {
    let vt = vec![0usize; layout("SteamNetworking006").unwrap().1.len()];
    let real = Box::leak(Box::new(Box::leak(vt.into_boxed_slice()).as_ptr() as usize))
        as *const usize as usize;
    let player = wrap_as_if(real, "SteamNetworking006", false, true);
    let server = wrap_as_if(real, "SteamNetworking006", true, true);
    assert!(player != real && server != real && player != server);
    assert!(!is_server(player) && is_server(server));
    assert_eq!(
        wrap_as_if(real, "SteamNetworking006", true, true),
        server,
        "same server stand-in again"
    );
    assert_eq!((unwrap(player), unwrap(server)), (real, real));
    // SAFETY: `p` is a leaked `Proxy` whose first field is its vtable pointer.
    let first = |p: usize| unsafe { **(p as *const *const usize) };
    assert_eq!(
        first(player),
        networking()[0].1,
        "the player's SendP2PPacket"
    );
    assert_eq!(
        first(server),
        crate::steam::p2p::server_networking()[0].1,
        "the server's SendP2PPacket"
    );
}

#[test]
fn stand_ins_forward_other_methods_to_the_real_object() {
    let n = layout("SteamNetworking005").unwrap().1.len();
    let mut vt = vec![0usize; n];
    vt[20] = fake_slot_20 as *const () as usize;
    vt[21] = fake_slot_21 as *const () as usize;
    // The real object: just a vtable pointer. Use a small address-like key for `this`.
    let real = Box::leak(Box::new(vt.as_ptr() as usize)) as *const usize as usize;
    let proxy = wrap_for_test(real, "SteamNetworking005");
    assert_ne!(proxy, real, "wrapped");
    assert_eq!(
        wrap_for_test(real, "SteamNetworking005"),
        proxy,
        "same stand-in again"
    );
    assert_eq!(unwrap(proxy), real);
    // SAFETY: `proxy` is a live `Proxy` whose first field is its vtable pointer.
    let pvt = unsafe { *(proxy as *const *const usize) };
    // Slot 0 is PeerParty's SendP2PPacket, not the real one.
    // SAFETY: slot 0 is within the built vtable.
    assert_eq!(unsafe { *pvt }, networking()[0].1);
    for slot in [20usize, 21] {
        // SAFETY: slots 20 and 21 are within `SteamNetworking005`'s layout.
        let f = unsafe { *pvt.add(slot) };
        let got = call_vmethod!(f, proxy, fn(u32) -> usize, 7);
        assert_eq!(
            got,
            real.wrapping_add(slot * 100 + 7),
            "slot {slot} reached the real method with the real this"
        );
    }
    std::mem::forget(vt);
}

/// Every ISteamUser's auth ticket goes through PeerParty, whichever shape it has:
/// one that didn't went out without PeerParty's proof, and the host refused it.
#[test]
fn every_steam_user_version_has_its_ticket_answered() {
    let mine = crate::steam::p2p::user();
    for (version, names) in tables().filter(|(v, _)| v.starts_with("SteamUser")) {
        let ticket = names.iter().find(|n| n.starts_with("GetAuthSessionTicket"));
        if let Some(ticket) = ticket {
            assert!(
                mine.iter().any(|(m, _)| m == ticket),
                "{version}'s {ticket} isn't answered"
            );
        }
    }
}

fn networking() -> Vec<(&'static str, usize)> {
    crate::steam::p2p::networking()
}

#[test]
fn the_older_flat_api_is_the_one_without_versioned_accessors() {
    let class = |names: &[&str]| returns_class_flat(names.iter().copied());
    assert!(class(&[
        "SteamAPI_Init",
        "SteamAPI_ISteamUser_GetSteamID",
        "SteamAPI_ISteamClient_GetISteamUser"
    ]));
    assert!(!class(&[
        "SteamAPI_ISteamUser_GetSteamID",
        "SteamAPI_SteamUser_v020"
    ]));
    // Any interface's accessor counts, ones PeerParty leaves alone too.
    assert!(!class(&["SteamAPI_SteamApps_v008"]));
    assert!(!class(&["SteamAPI_SteamNetworkingSockets_SteamAPI_v012"]));
    assert!(class(&["SteamAPI_SteamUser_vX", "SteamAPI_SteamUser_v"]));
}

unsafe extern "C" fn old_flat_id(out: *mut u64, this: usize, i: i32) -> *mut u64 {
    // SAFETY: test caller passes a valid writable `out` pointer.
    unsafe { *out = this as u64 * 10 + i as u64 };
    out
}

/// The C++ method a register-form flat function calls, as Valve's do: its slot 2,
/// the CSteamID through a hidden pointer after `this`.
#[cfg(target_arch = "x86")]
type IdMethod = unsafe extern "thiscall" fn(usize, *mut u64, u64, i32) -> *mut u64;
#[cfg(not(target_arch = "x86"))]
type IdMethod = unsafe extern "C" fn(usize, *mut u64, u64, i32) -> *mut u64;

#[cfg(target_arch = "x86")]
unsafe extern "thiscall" fn real_id_method(
    _this: usize,
    out: *mut u64,
    lobby: u64,
    i: i32,
) -> *mut u64 {
    // SAFETY: test caller passes a valid writable `out` pointer.
    unsafe { *out = lobby * 10 + i as u64 };
    out
}
#[cfg(not(target_arch = "x86"))]
unsafe extern "C" fn real_id_method(_this: usize, out: *mut u64, lobby: u64, i: i32) -> *mut u64 {
    // SAFETY: test caller passes a valid writable `out` pointer.
    unsafe { *out = lobby * 10 + i as u64 };
    out
}

unsafe extern "C" fn new_flat_id(this: usize, lobby: u64, i: i32) -> u64 {
    // SAFETY: test constructs a vtable with `real_id_method` at slot 2.
    let m: IdMethod = unsafe { std::mem::transmute(*(*(this as *const *const usize)).add(2)) };
    let mut out = 0u64;
    // SAFETY: `m` matches `IdMethod` and `out` is a valid local `u64`.
    unsafe { m(this, &mut out, lobby, i) };
    out
}

unsafe extern "C" fn direct_flat_id(_this: usize) -> u64 {
    0x0110_0001_0BED_6549
}

#[test]
fn flat_ids_are_read_the_way_each_flat_api_returns_them() {
    // Register the `steam::obj::flat_id` dispatcher that `pump::attach` / `obj::wrap` install at runtime.
    crate::steam::abi::set_flat_id(flat_id);
    let old = old_flat_id as *const () as usize;
    let new = new_flat_id as *const () as usize;
    let direct = direct_flat_id as *const () as usize;
    // The hidden-pointer form is found by the first call, which gives its ID.
    forget_flat_id();
    assert_eq!(call_flat_id!(old, 7, 3 => i32), 73);
    assert!(flat_returns_class());
    assert_eq!(call_flat_id!(old, 8, 1 => i32), 81);
    // The register form takes the decoy for its object and calls the decoy's method
    // (popping the arguments on x86); the real call follows, with the real object.
    forget_flat_id();
    let vt: [usize; 3] = [0, 0, real_id_method as *const () as usize];
    let obj = [vt.as_ptr() as usize];
    let this = obj.as_ptr() as usize;
    assert_eq!(call_flat_id!(new, this, 7u64 => u64, 3 => i32), 73);
    assert!(!flat_returns_class());
    assert_eq!(call_flat_id!(new, this, 8u64 => u64, 1 => i32), 81);
    // A register-form flat function that returns a SteamID directly without touching `self`.
    forget_flat_id();
    assert_eq!(call_flat_id!(direct, this), 0x0110_0001_0BED_6549);
    assert!(!flat_returns_class());
    // Concurrent callers during the first probe must wait for the probed ABI instead of
    // falling back to a wrong export-name guess (which would call `class` on a register-ABI
    // build and pass `&mut 0` as `self`).
    forget_flat_id();
    STATE.flat.returns_class.store(true, Ordering::Relaxed);
    let probe_entered = std::sync::Arc::new(AtomicBool::new(false));
    let waiter_ready = std::sync::Arc::new(AtomicBool::new(false));
    let pe = std::sync::Arc::clone(&probe_entered);
    let wr = std::sync::Arc::clone(&waiter_ready);
    let waiter = std::thread::spawn(move || {
        while !pe.load(Ordering::Acquire) {
            std::thread::yield_now();
        }
        wr.store(true, Ordering::Release);
        flat_id(
            0,
            &|_| panic!("concurrent caller fell back to class ABI during probe"),
            &|| 0x0110_0001_0BED_6549,
        )
    });
    let got_main = flat_id(
        size_of::<u64>() + size_of::<i32>(),
        &|out| {
            // Probing must never hold an internal lock across the external `steam_api` callout.
            crate::sys::lock_order::assert_no_locks_held("probe_flat_id.callout");
            probe_entered.store(true, Ordering::Release);
            while !waiter_ready.load(Ordering::Acquire) {
                std::thread::yield_now();
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
            // SAFETY: `out` is a valid decoy pointer with vtable prepared by `probe_flat_id`.
            unsafe { new_flat_id(out as usize, 7, 3) }
        },
        &|| 0x0110_0001_0BED_6549,
    );
    let got_waiter = waiter.join().expect("waiter thread panicked");
    assert_eq!(got_main, 0x0110_0001_0BED_6549);
    assert_eq!(got_waiter, 0x0110_0001_0BED_6549);
    assert!(!flat_returns_class());
    STATE.flat.returns_class.store(false, Ordering::Relaxed);
    forget_flat_id();
    // The game's own call into the older flat API gets the ID at its pointer.
    let mut out = 99u64;
    let p: *mut u64 = &mut out;
    // SAFETY: `p` is a valid local `&mut u64` pointer.
    assert_eq!(unsafe { flat_lobby_by_index_old(p, 0, 2) }, p);
    assert_eq!(out, 0);
    // On non-x86, the decoy stub must not dereference `rdx` (it may not be an sret pointer).
    // On Win64, it must return a valid readable pointer to a zeroed `CSteamID` because MSVC
    // `steam_api64` wrappers immediately dereference `rax` (`mov rax, [rax]`).
    #[cfg(all(windows, target_arch = "x86_64"))]
    {
        let vt = decoy_vtable(0).expect("decoy vtable");
        // SAFETY: `vt` points to a leaked array of executable decoy stub addresses.
        let stub: unsafe extern "C" fn(usize, usize, usize) -> *const u64 =
            unsafe { std::mem::transmute(*(vt as *const usize)) };
        STATE.flat.decoy_called.store(0, Ordering::Relaxed);
        // Pass an unmapped sentinel in `rdx` (arg 2) and `r8` (arg 3).
        // SAFETY: the stub only sets `decoy_called` and returns `&DECOY_ZERO` without dereferencing args.
        let ret = unsafe { stub(0, 0xDEAD_BEEF, 0xDEAD_BEEF) };
        assert_eq!(ret, std::ptr::from_ref(&DECOY_ZERO).cast::<u64>());
        // SAFETY: `ret` points to the static `DECOY_ZERO` slot.
        assert_eq!(unsafe { *ret }, 0);
        assert_eq!(STATE.flat.decoy_called.swap(0, Ordering::Relaxed), 1);
        // Simulate an MSVC x64 `steam_api64` flat wrapper that dereferences the pointer
        // returned by the vtable method (`mov rax, [rax]`) during `probe_flat_id`.
        unsafe extern "C" fn sret_id_method(_this: usize, out: *mut u64) -> *mut u64 {
            // SAFETY: test caller passes a valid writable `out` pointer.
            unsafe { *out = 0x0110_0001_0BED_6549 };
            out
        }
        unsafe extern "C" fn msvc_sret_flat_get_steam_id(this: usize) -> u64 {
            type SretMethod = unsafe extern "C" fn(usize, *mut u64) -> *mut u64;
            // SAFETY: `this` is either the decoy object or `sret_obj` with vtable slot 2.
            let m: SretMethod =
                unsafe { std::mem::transmute(*(*(this as *const *const usize)).add(2)) };
            let mut out = 0u64;
            // SAFETY: `out` is a valid writable local `u64`.
            let ret = unsafe { m(this, &mut out) };
            // SAFETY: matches MSVC x64 `steam_api64` wrapper dereferencing `rax`.
            unsafe { *ret }
        }
        let sret_vt: [usize; 3] = [0, 0, sret_id_method as *const () as usize];
        let sret_obj = [sret_vt.as_ptr() as usize];
        let sret_this = sret_obj.as_ptr() as usize;
        forget_flat_id();
        assert_eq!(
            call_flat_id!(msvc_sret_flat_get_steam_id as *const () as usize, sret_this),
            0x0110_0001_0BED_6549
        );
        assert!(!flat_returns_class());
    }
    #[cfg(all(not(target_arch = "x86"), not(all(windows, target_arch = "x86_64"))))]
    {
        let vt = decoy_vtable(0).expect("decoy vtable");
        // SAFETY: `vt` points to a leaked array of executable decoy stub addresses.
        let stub: unsafe extern "C" fn(usize, usize, usize) -> usize =
            unsafe { std::mem::transmute(*(vt as *const usize)) };
        STATE.flat.decoy_called.store(0, Ordering::Relaxed);
        // Pass an unmapped sentinel in both arg 2 (Win64 rdx) and arg 3 (SysV rdx).
        // SAFETY: the stub only sets `decoy_called` and returns 0 without dereferencing args.
        let ret = unsafe { stub(0, 0xDEAD_BEEF, 0xDEAD_BEEF) };
        assert_eq!(ret, 0);
        assert_eq!(STATE.flat.decoy_called.swap(0, Ordering::Relaxed), 1);
    }
}

#[test]
fn flat_accessors_name_their_interface_version() {
    let got = |n: &str| flat_accessor(n);
    assert_eq!(
        got("SteamAPI_SteamUser_v023"),
        Some(("SteamUser023".into(), false))
    );
    assert_eq!(
        got("SteamAPI_SteamMatchmaking_v009"),
        Some(("SteamMatchMaking009".into(), false))
    );
    assert_eq!(
        got("SteamAPI_SteamNetworkingSockets_SteamAPI_v012"),
        Some(("SteamNetworkingSockets012".into(), false))
    );
    assert_eq!(
        got("SteamAPI_SteamNetworkingSockets_v008"),
        Some(("SteamNetworkingSockets008".into(), false))
    );
    assert_eq!(
        got("SteamAPI_SteamGameServer_v015"),
        Some(("SteamGameServer015".into(), true))
    );
    assert_eq!(
        got("SteamAPI_SteamGameServerNetworking_v006"),
        Some(("SteamNetworking006".into(), true))
    );
    assert_eq!(
        got("SteamAPI_SteamUtils_v010"),
        Some(("SteamUtils010".into(), false))
    );
    assert_eq!(
        got("SteamAPI_SteamGameServerUtils_v010"),
        Some(("SteamUtils010".into(), true))
    );
    assert_eq!(
        got("SteamAPI_SteamGameServerNetworkingMessages_SteamAPI_v002"),
        Some(("SteamNetworkingMessages002".into(), true))
    );
    assert_eq!(
        got("SteamAPI_SteamRemoteStorage_v016"),
        Some(("STEAMREMOTESTORAGE_INTERFACE_VERSION016".into(), false))
    );
    assert_eq!(
        got("SteamAPI_SteamApps_v009"),
        Some(("STEAMAPPS_INTERFACE_VERSION009".into(), false))
    );
    assert_eq!(
        got("SteamAPI_SteamUserStats_v013"),
        Some(("STEAMUSERSTATS_INTERFACE_VERSION013".into(), false))
    );
    assert_eq!(
        got("SteamAPI_SteamUGC_v021"),
        Some(("STEAMUGC_INTERFACE_VERSION021".into(), false))
    );
    assert_eq!(
        got("SteamAPI_SteamInput_v007"),
        Some(("SteamInput007".into(), false))
    );
    assert_eq!(
        got("SteamAPI_SteamController_v008"),
        Some(("SteamController008".into(), false))
    );
    // Not accessors, or interfaces PeerParty leaves alone.
    assert_eq!(got("SteamAPI_SteamVideo_v007"), None);
    assert_eq!(got("SteamAPI_ISteamUser_GetSteamID"), None);
    assert_eq!(got("SteamAPI_SteamUser_vX"), None);
    // Every client accessor names a version PeerParty has a layout for.
    for v in [
        "SteamUser023",
        "SteamFriends017",
        "SteamMatchMaking009",
        "SteamNetworking006",
        "SteamUtils010",
        "STEAMREMOTESTORAGE_INTERFACE_VERSION016",
        "STEAMAPPS_INTERFACE_VERSION009",
        "STEAMUSERSTATS_INTERFACE_VERSION013",
        "STEAMUGC_INTERFACE_VERSION021",
        "SteamInput007",
        "SteamController008",
    ] {
        assert!(layout(v).is_some(), "{v}");
    }
}

#[test]
fn flat_interface_and_returns_class_cover_wrapped_interfaces() {
    for (export, expected_method) in [
        ("SteamAPI_ISteamRemoteStorage_FileWrite", Some("FileWrite")),
        (
            "SteamAPI_ISteamApps_GetLaunchCommandLine",
            Some("GetLaunchCommandLine"),
        ),
        (
            "SteamAPI_ISteamUserStats_RequestUserStats",
            Some("RequestUserStats"),
        ),
        (
            "SteamAPI_ISteamUGC_CreateQueryUserUGCRequest",
            Some("CreateQueryUserUGCRequest"),
        ),
        (
            "SteamAPI_ISteamInput_GetConnectedControllers",
            Some("GetConnectedControllers"),
        ),
        ("SteamAPI_ISteamController_RunFrame", Some("RunFrame")),
        // Struct-by-value methods stay on steam_api's flat function (hidden sret ABI).
        ("SteamAPI_ISteamApps_GetAppOwner", None),
        ("SteamAPI_ISteamInput_GetDigitalActionData", None),
        ("SteamAPI_ISteamInput_GetAnalogActionData", None),
        ("SteamAPI_ISteamInput_GetMotionData", None),
        ("SteamAPI_ISteamController_GetDigitalActionData", None),
        ("SteamAPI_ISteamController_GetAnalogActionData", None),
        ("SteamAPI_ISteamController_GetMotionData", None),
    ] {
        assert_eq!(flat_method(export), expected_method, "{export}");
    }
}

#[test]
fn stand_in_slot_resolves_unique_suffixed_and_deprecated_names() {
    // Unique `~N`-suffixed fallback on older interface versions, and exact match on newer.
    assert_eq!(
        stand_in_slot("SteamNetworkingSockets012", "SendMessages"),
        slot("SteamNetworkingSockets012", "SendMessages~3")
    );
    assert_eq!(
        stand_in_slot("SteamNetworkingSockets012", "SendMessages"),
        Some(12)
    );
    assert_eq!(
        stand_in_slot("SteamNetworkingSockets012", "CreateSocketPair"),
        slot("SteamNetworkingSockets012", "CreateSocketPair~5")
    );
    assert_eq!(
        stand_in_slot("SteamNetworkingSockets012", "CreateSocketPair"),
        Some(19)
    );
    assert_eq!(
        stand_in_slot("SteamNetworkingSockets013", "SendMessages"),
        Some(12)
    );
    assert_eq!(
        stand_in_slot("SteamNetworkingSockets013", "CreateSocketPair"),
        Some(19)
    );
    // Ambiguous overloaded `~N` entries must not be mis-dispatched.
    assert_eq!(
        stand_in_slot("STEAMUSERSTATS_INTERFACE_VERSION013", "GetStat"),
        None
    );
    assert_eq!(stand_in_slot("SteamFriends001", "SendMsgToFriend"), None);
    // SAME_CALL aliases remain intact.
    assert_eq!(
        stand_in_slot("SteamFriends004", "GetFriendCount"),
        slot("SteamFriends004", "GetFriendCount")
    );
    assert!(stand_in_slot("SteamFriends004", "GetFriendCount").is_some());
    // `_DEPRECATED`-suffixed flat exports resolve to the base stand-in slot.
    assert_eq!(
        stand_in_slot(
            "SteamGameServer015",
            "SendUserConnectAndAuthenticate_DEPRECATED"
        ),
        slot("SteamGameServer015", "SendUserConnectAndAuthenticate")
    );
    assert_eq!(
        stand_in_slot("SteamGameServer015", "SendUserDisconnect_DEPRECATED"),
        slot("SteamGameServer015", "SendUserDisconnect")
    );
    assert_eq!(
        stand_in_slot("SteamUser023", "InitiateGameConnection_DEPRECATED"),
        slot("SteamUser023", "InitiateGameConnection")
    );
    assert_eq!(
        stand_in_slot("SteamUser023", "TerminateGameConnection_DEPRECATED"),
        slot("SteamUser023", "TerminateGameConnection")
    );
    // Literal `_DEPRECATED` entries in vt.rs still match directly.
    assert_eq!(
        stand_in_slot(
            "SteamGameServer015",
            "SetMasterServerHeartbeatInterval_DEPRECATED"
        ),
        slot(
            "SteamGameServer015",
            "SetMasterServerHeartbeatInterval_DEPRECATED"
        )
    );
    assert!(
        stand_in_slot(
            "SteamGameServer015",
            "SetMasterServerHeartbeatInterval_DEPRECATED"
        )
        .is_some()
    );
}

#[test]
fn finds_the_version_an_old_steam_api_was_built_with() {
    let img = b"..SteamFriends014\0..SteamFriends015\0..SteamFriends0155..SteamUser019\0";
    assert_eq!(
        newest_named(img, "SteamFriends").as_deref(),
        Some("SteamFriends015")
    );
    assert_eq!(
        newest_named(img, "SteamUser").as_deref(),
        Some("SteamUser019")
    );
    assert_eq!(newest_named(img, "SteamNetworking"), None);
    // A family name too near the end doesn't hide the versions before it.
    let img = b"..SteamUser019\0..SteamUser01";
    assert_eq!(
        newest_named(img, "SteamUser").as_deref(),
        Some("SteamUser019")
    );
    let img = b"..SteamUser019\0..SteamUser";
    assert_eq!(
        newest_named(img, "SteamUser").as_deref(),
        Some("SteamUser019")
    );
}

#[test]
fn this_modules_data_sections_hold_its_strings() {
    unsafe extern "system" {
        fn GetModuleHandleW(name: *const u16) -> usize;
    }
    // SAFETY: null requests the current executable's module handle.
    let base = unsafe { GetModuleHandleW(std::ptr::null()) };
    // SAFETY: `base` is the live module handle returned by `GetModuleHandleW`.
    let s = unsafe { data_sections(base) };
    assert!(!s.is_empty());
    let marker = std::hint::black_box("SteamFriends015\0");
    assert!(
        s.iter().any(|d| newest_named(d, "SteamFriends").is_some()),
        "{marker}"
    );
}

#[test]
fn obj_state_reset_clears_proxy_caches_and_abi_flags() {
    let state = ObjState::new();
    {
        let mut proxies = crate::sys::lock(&state.proxies);
        proxies.insert((0x1000, false), 0x2000);
        state.reals.write().insert(0x2000, 0x1000);
    }
    crate::sys::lock(&state.seen).insert("SteamUser", (0x1000, "SteamUser023"));
    crate::sys::lock(&state.seen_passes).insert((1, "GetSteamID".into()));
    state
        .slots
        .write()
        .entry(1)
        .or_default()
        .insert("GetSteamID".into(), Some(2));
    state.wrapped_any.store(true, Ordering::Relaxed);
    state.context_init_calls.store(3, Ordering::Relaxed);
    state.context_init_logged.store(true, Ordering::Relaxed);
    state.flat.returns_class.store(true, Ordering::Relaxed);
    state.flat.public_ip_struct.store(true, Ordering::Relaxed);
    state.flat.id_abi.store(ID_CLASS, Ordering::Relaxed);
    state.flat.decoy_called.store(1, Ordering::Relaxed);
    crate::sys::lock(&state.flat.decoy_tables).insert(8, 0x3000);

    state.reset();

    assert!(crate::sys::lock(&state.proxies).is_empty());
    assert!(state.reals.read().is_empty());
    assert!(crate::sys::lock(&state.seen).is_empty());
    assert!(crate::sys::lock(&state.seen_passes).is_empty());
    assert!(state.slots.read().is_empty());
    assert!(!state.wrapped_any.load(Ordering::Relaxed));
    assert_eq!(state.context_init_calls.load(Ordering::Relaxed), 0);
    assert!(!state.context_init_logged.load(Ordering::Relaxed));
    assert!(!state.flat.returns_class.load(Ordering::Relaxed));
    assert!(!state.flat.public_ip_struct.load(Ordering::Relaxed));
    assert_eq!(state.flat.id_abi.load(Ordering::Relaxed), ID_UNKNOWN);
    assert_eq!(state.flat.decoy_called.load(Ordering::Relaxed), 0);
    assert!(crate::sys::lock(&state.flat.decoy_tables).is_empty());
}

#[test]
fn client_and_legacy_tables_have_unique_entries() {
    let mut seen_client = HashSet::new();
    let client_entries = client();
    assert_eq!(client_entries.len(), 14);
    for (name, addr) in client_entries {
        assert!(seen_client.insert(name), "duplicate client getter {name}");
        assert_ne!(addr, 0);
    }

    let mut seen_legacy = HashSet::new();
    assert_eq!(LEGACY_FNS.len(), 15);
    for &(name, f) in LEGACY_FNS {
        assert!(seen_legacy.insert(name), "duplicate legacy accessor {name}");
        assert_ne!(f as usize, 0);
    }
}

#[test]
fn context_init_bypass_logs_once_when_unwrapped_and_skips_when_wrapped() {
    let state = ObjState::new();
    assert_eq!(should_log_context_init_bypass(&state, false), None);
    assert_eq!(state.context_init_calls.load(Ordering::Relaxed), 0);

    assert_eq!(should_log_context_init_bypass(&state, true), None);
    assert_eq!(should_log_context_init_bypass(&state, true), Some(2));
    assert_eq!(should_log_context_init_bypass(&state, true), None);

    let wrapped = ObjState::new();
    wrapped.wrapped_any.store(true, Ordering::Relaxed);
    assert_eq!(should_log_context_init_bypass(&wrapped, true), None);
    assert_eq!(should_log_context_init_bypass(&wrapped, true), None);
}

#[test]
fn read_context_init_header_reads_valid_struct_and_rejects_null() {
    assert_eq!(read_context_init_header(0), None);
    let header: [usize; 2] = [0x1234_5678, 7];
    let ptr = header.as_ptr() as usize;
    assert_eq!(read_context_init_header(ptr), Some((0x1234_5678, 7)));
}

#[test]
fn flat_thunk_encoders_fit_slot_and_guard_null_target() {
    let x64 = encode_flat_thunk_x64(42, 0x1122_3344_5566_7788);
    assert!(
        x64.len() <= FLAT_THUNK,
        "x64 thunk {} exceeds FLAT_THUNK {FLAT_THUNK}",
        x64.len()
    );
    assert_eq!(x64.len(), 106);
    // Tail: test rax,rax; jz +2; jmp rax; ret
    assert!(x64.ends_with(&[0x48, 0x85, 0xC0, 0x74, 0x02, 0xFF, 0xE0, 0xC3]));

    let x86 = encode_flat_thunk_x86(42, 0x1122_3344);
    assert!(
        x86.len() <= FLAT_THUNK,
        "x86 thunk {} exceeds FLAT_THUNK {FLAT_THUNK}",
        x86.len()
    );
    assert_eq!(x86.len(), 73);
    // Null guard after `call eax; add esp,12`:
    // test eax,eax; jnz +6; xor edx,edx; mov esp,ebp; pop ebp; ret
    let guard = [0x85, 0xC0, 0x75, 0x06, 0x31, 0xD2, 0x89, 0xEC, 0x5D, 0xC3];
    assert!(x86.windows(guard.len()).any(|w| w == guard));
    // Verify `jnz +6` lands on `test edx,edx; jnz +5`.
    let idx = x86
        .windows(guard.len())
        .position(|w| w == guard)
        .expect("x86 null guard");
    assert_eq!(
        &x86[idx + guard.len()..idx + guard.len() + 4],
        &[0x85, 0xD2, 0x75, 0x05]
    );
}
