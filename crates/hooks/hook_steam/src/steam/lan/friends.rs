use std::ffi::c_char;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use peerparty_core::PeerId;
use peerparty_core::sync::traced::Mutex;

use super::{
    FRIEND_FLAG_IMMEDIATE, FriendGameInfo, GAME_OVERLAY_ACTIVATED, KEY_PREFIX, KEY_STEAM_LOBBY,
    KEY_TICKETS, PERSONA_ONLINE, RELATIONSHIP_FRIEND, STATE, app_id, bytes, c_str, ids_in_text,
    lan_friends, lan_peer, method_of, my_connect, my_steam_id, real, real_steam_client, steam_id,
};
use crate::log;
use crate::net;
use crate::steam::abi::{call_flat_id, call_real, unwrap};
use crate::sys::vtable::vmethod;

/// The real ISteamFriends's friend `index`: the flat function where there is one, else
/// the C++ method, which returns the CSteamID through a hidden pointer after `this`.
pub(super) fn real_friend_by_index(this: usize, index: i32, flags: i32) -> u64 {
    if let Some(f) = real("SteamAPI_ISteamFriends_GetFriendByIndex") {
        return call_flat_id!(f, unwrap(this), index => i32, flags => i32);
    }
    let mut out = 0u64;
    let _ = call_real!(
        this,
        "GetFriendByIndex",
        fn(*mut u64, i32, i32) -> *mut u64,
        std::ptr::null_mut(),
        &mut out,
        index,
        flags
    );
    out
}

fn extra_friends_count(this: usize, n: i32) -> usize {
    let real = real_friends_with_count(this, n);
    lan_friends()
        .into_iter()
        .filter(|(p, _)| !real.contains(&steam_id(*p)))
        .count()
}

fn extra_friend_at(this: usize, idx: usize) -> u64 {
    let real = real_friends(this);
    lan_friends()
        .into_iter()
        .filter(|(p, _)| !real.contains(&steam_id(*p)))
        .nth(idx)
        .map_or(0, |(p, _)| steam_id(p))
}

type RealFriendsCache = (usize, Instant, Arc<[u64]>);

/// The real friend list (immediate friends), read through GetFriendByIndex and kept for
/// a moment: games ask for the count every frame. Not HasFriend: some steam_api builds
/// answer it yes for every SteamID, and one build's crashes on any call.
pub(super) fn real_friends(this: usize) -> Arc<[u64]> {
    let n = real_call!(
        "SteamAPI_ISteamFriends_GetFriendCount",
        fn(usize, i32) -> i32,
        0,
        this,
        FRIEND_FLAG_IMMEDIATE
    );
    real_friends_with_count(this, n)
}

/// Like [`real_friends`], reusing an already-fetched immediate friend count so
/// `get_friend_count` does not call `GetFriendCount` twice.
pub(super) fn real_friends_with_count(this: usize, n: i32) -> Arc<[u64]> {
    static CACHE: Mutex<Option<RealFriendsCache>> = Mutex::new("steam.lan.friends.cache", None);
    let n = n.max(0);
    {
        let cache = crate::steam::lock_sdk(&CACHE, "steam.lan.friends.cache");
        if let Some((at, when, ids)) = cache.as_ref()
            && *at == this
            && ids.len() == n as usize
            && when.elapsed() < Duration::from_secs(2)
        {
            return Arc::clone(ids);
        }
    }
    let ids: Arc<[u64]> = (0..n)
        .map(|i| real_friend_by_index(this, i, FRIEND_FLAG_IMMEDIATE))
        .collect();
    *crate::steam::lock_sdk(&CACHE, "steam.lan.friends.cache") =
        Some((this, Instant::now(), Arc::clone(&ids)));
    ids
}

// ---- ISteamFriends ----

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn get_friend_count(this: usize, flags: i32) -> i32 {
        let real = real_call!(
            "SteamAPI_ISteamFriends_GetFriendCount",
            fn(usize, i32) -> i32,
            0,
            this,
            flags
        );
        if flags & FRIEND_FLAG_IMMEDIATE != 0 {
            real.max(0).saturating_add(i32::try_from(extra_friends_count(this, real)).unwrap_or(i32::MAX))
        } else {
            real
        }
    }
}

crate::sys::ffi::ffi_fn! {
    /// Older flat API (`flat_returns_class()`): hidden CSteamID return pointer before `this`.
    pub(super) unsafe extern "C" fn get_friend_by_index_old(
        out: *mut u64,
        this: usize,
        index: i32,
        flags: i32,
    ) -> *mut u64 {
        // SAFETY: Forwards the caller's interface pointer and indices to `get_friend_by_index`.
        let id = unsafe { get_friend_by_index(this, index, flags) };
        if !out.is_null() {
            // SAFETY: Non-null `out` is the caller's hidden `CSteamID` return slot.
            unsafe { out.write_unaligned(id) };
        }
        out
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn get_friend_by_index(this: usize, index: i32, flags: i32) -> u64 {
        if index < 0 {
            return 0;
        }
        let n_real = real_call!(
            "SteamAPI_ISteamFriends_GetFriendCount",
            fn(usize, i32) -> i32,
            0,
            this,
            flags
        )
        .max(0);
        if index < n_real {
            return real_friend_by_index(this, index, flags);
        }
        if flags & FRIEND_FLAG_IMMEDIATE == 0 {
            return 0;
        }
        extra_friend_at(this, (index - n_real) as usize)
    }
}

crate::sys::ffi::ffi_fn! {
    /// Reports online while PeerParty's LAN is up, matching `ISteamUser::BLoggedOn` so
    /// Steam's offline mode doesn't hide online/SHiFT multiplayer menus.
    pub(super) unsafe extern "C" fn get_persona_state(this: usize) -> i32 {
        if net::lan().is_some() {
            return PERSONA_ONLINE;
        }
        real_call!(
            "SteamAPI_ISteamFriends_GetPersonaState",
            fn(usize) -> i32,
            PERSONA_ONLINE,
            this
        )
    }
}

crate::sys::ffi::ffi_fn! {
    /// Our name is PeerParty's in every copy, the first included: LAN players see the same
    /// name in every service (the launcher's Settings).
    pub(super) unsafe extern "C" fn get_persona_name(this: usize) -> *const c_char {
        if let Some(l) = net::lan() {
            return c_str(l.name());
        }
        real_call!(
            "SteamAPI_ISteamFriends_GetPersonaName",
            fn(usize) -> *const c_char,
            c_str(""),
            this
        )
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn get_friend_persona_name(this: usize, id: u64) -> *const c_char {
        if id != 0
            && id == my_steam_id()
            && let Some(l) = net::lan()
        {
            return c_str(l.name());
        }
        match lan_peer(id) {
            Some(p) => c_str(
                &net::lan()
                    .and_then(|l| l.peer_name(p))
                    .unwrap_or_else(|| "LAN player".into()),
            ),
            None => real_call!(
                "SteamAPI_ISteamFriends_GetFriendPersonaName",
                fn(usize, u64) -> *const c_char,
                c_str(""),
                this,
                crate::steam::own::to_steam(id)
            ),
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn get_friend_persona_state(this: usize, id: u64) -> i32 {
        match lan_peer(id) {
            Some(_) => PERSONA_ONLINE,
            None => real_call!(
                "SteamAPI_ISteamFriends_GetFriendPersonaState",
                fn(usize, u64) -> i32,
                0,
                this,
                crate::steam::own::to_steam(id)
            ),
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn get_friend_relationship(this: usize, id: u64) -> i32 {
        match lan_peer(id) {
            Some(_) => RELATIONSHIP_FRIEND,
            None => real_call!(
                "SteamAPI_ISteamFriends_GetFriendRelationship",
                fn(usize, u64) -> i32,
                0,
                this,
                crate::steam::own::to_steam(id)
            ),
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn has_friend(this: usize, id: u64, flags: i32) -> bool {
        match lan_peer(id) {
            Some(_) => true,
            None => real_call!(
                "SteamAPI_ISteamFriends_HasFriend",
                fn(usize, u64, i32) -> bool,
                false,
                this,
                crate::steam::own::to_steam(id),
                flags
            ),
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn get_friend_game_played(
        this: usize,
        id: u64,
        out: *mut FriendGameInfo,
    ) -> bool {
        let Some(p) = lan_peer(id) else {
            return real_call!(
                "SteamAPI_ISteamFriends_GetFriendGamePlayed",
                fn(usize, u64, *mut FriendGameInfo) -> bool,
                false,
                this,
                crate::steam::own::to_steam(id),
                out
            );
        };
        if !out.is_null() {
            let peer_lobby = |lan: &peerparty_core::Lan, p: PeerId| {
                lan.presence_value(p, KEY_STEAM_LOBBY)?
                    .parse::<u64>()
                    .ok()
            };
            let lobby = net::lan()
                .and_then(|lan| {
                    peer_lobby(lan, p).or_else(|| {
                        net::companions_of(p)
                            .into_iter()
                            .find_map(|c| peer_lobby(lan, c))
                    })
                })
                .unwrap_or(0);
            // SAFETY: Non-null `out` points to a caller-provided writable `FriendGameInfo_t`.
            unsafe {
                out.write(FriendGameInfo {
                    game_id: app_id() as u64,
                    game_ip: 0,
                    game_port: 0,
                    query_port: 0,
                    lobby,
                });
            };
        }
        true
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn get_friend_rich_presence(
        this: usize,
        id: u64,
        key: *const c_char,
    ) -> *const c_char {
        match lan_peer(id) {
            Some(peer) => {
                let k = crate::sys::read::cstr(key as usize).unwrap_or_default();
                let v = net::lan()
                    .and_then(|l| {
                        if !k.starts_with(KEY_PREFIX)
                            && let Some(exact) = l.presence_value(peer, &k)
                        {
                            return Some(ids_in_text(peer, exact));
                        }
                        l.presence(peer)
                            .into_iter()
                            .find(|(x, _)| !x.starts_with(KEY_PREFIX) && x.eq_ignore_ascii_case(&k))
                            .map(|(_, v)| ids_in_text(peer, v))
                    })
                    .unwrap_or_default();
                c_str(&v)
            }
            None => real_call!(
                "SteamAPI_ISteamFriends_GetFriendRichPresence",
                fn(usize, u64, *const c_char) -> *const c_char,
                c_str(""),
                this,
                crate::steam::own::to_steam(id),
                key
            ),
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn rich_presence_key_count(this: usize, id: u64) -> i32 {
        match lan_peer(id) {
            Some(peer) => net::lan()
                .map(|l| {
                    l.presence(peer)
                        .into_iter()
                        .filter(|(k, _)| !k.starts_with(KEY_PREFIX))
                        .count() as i32
                })
                .unwrap_or(0),
            None => real_call!(
                "SteamAPI_ISteamFriends_GetFriendRichPresenceKeyCount",
                fn(usize, u64) -> i32,
                0,
                this,
                crate::steam::own::to_steam(id)
            ),
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn rich_presence_key_by_index(this: usize, id: u64, index: i32) -> *const c_char {
        match lan_peer(id) {
            Some(peer) => {
                let k = usize::try_from(index)
                    .ok()
                    .and_then(|i| {
                        net::lan()?
                            .presence(peer)
                            .into_iter()
                            .filter(|(k, _)| !k.starts_with(KEY_PREFIX))
                            .nth(i)
                            .map(|(k, _)| k)
                    })
                    .unwrap_or_default();
                c_str(&k)
            }
            None => real_call!(
                "SteamAPI_ISteamFriends_GetFriendRichPresenceKeyByIndex",
                fn(usize, u64, i32) -> *const c_char,
                c_str(""),
                this,
                crate::steam::own::to_steam(id),
                index
            ),
        }
    }
}

/// Tells the LAN our rich presence, our SteamID and the Steam lobby we're in.
pub fn publish_presence() {
    STATE.needs_publish.store(false, Ordering::Release);
    let mut kv: Vec<(String, String)> =
        crate::steam::lock_sdk(&STATE.my_presence, "steam.lan.my_presence")
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
    {
        let mut b = crate::sys::lock(&STATE.book);
        b.mine = STATE.me.load(Ordering::Relaxed);
        kv.extend(b.presence());
    }
    if let Some(lobby) = crate::steam::mm::own_lobby_id() {
        kv.push((KEY_STEAM_LOBBY.into(), lobby.to_string()));
    }
    if !real_steam_client() {
        kv.push((KEY_TICKETS.into(), "1".into()));
    }
    net::set_presence("steam", kv);
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn set_rich_presence(
        this: usize,
        key: *const c_char,
        value: *const c_char,
    ) -> bool {
        if let Some(k) = crate::sys::read::cstr(key as usize) {
            let v = crate::sys::read::cstr(value as usize).unwrap_or_default();
            log!("steam-lan rich presence {k} = {v}");
            {
                let mut p = crate::steam::lock_sdk(&STATE.my_presence, "steam.lan.my_presence");
                if v.is_empty() {
                    p.remove(&k);
                } else {
                    p.insert(k, v);
                }
            }
            publish_presence();
        }
        real_call!(
            "SteamAPI_ISteamFriends_SetRichPresence",
            fn(usize, *const c_char, *const c_char) -> bool,
            true,
            this,
            key,
            value
        )
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn clear_rich_presence(this: usize) {
        crate::steam::lock_sdk(&STATE.my_presence, "steam.lan.my_presence").clear();
        publish_presence();
        real_call!(
            "SteamAPI_ISteamFriends_ClearRichPresence",
            fn(usize) -> (),
            (),
            this
        );
    }
}

crate::sys::ffi::ffi_fn! {
    /// The overlay's "invite friends" dialog: PeerParty's overlay opens on its invite page
    /// (inviting to this connect string); without an overlay every LAN friend is invited.
    pub(super) unsafe extern "C" fn invite_dialog(_this: usize, connect: *const c_char) {
        let connect = crate::sys::read::cstr(connect as usize).unwrap_or_default();
        if crate::overlay::invite_dialog(&connect, None) {
            log!("steam-lan the game's invite dialog (connect {connect:?}): PeerParty's overlay opens on its invite page");
            return;
        }
        log!("steam-lan the game's invite dialog (connect {connect:?}): no overlay, so every LAN friend is invited");
        crate::invite::send(None, &connect);
    }
}

crate::sys::ffi::ffi_fn! {
    /// The overlay's "invite friends to this lobby" dialog: PeerParty's overlay opens on its
    /// invite page; without an overlay every LAN friend is invited.
    pub(super) unsafe extern "C" fn invite_dialog_lobby(_this: usize, lobby: u64) {
        match crate::steam::mm::lobby_for(lobby) {
            Some(l) => {
                if crate::overlay::invite_dialog(&my_connect(), Some(l.clone())) {
                    log!("steam-lan the game's invite dialog for lobby {lobby}: PeerParty's overlay opens on its invite page");
                    return;
                }
                log!("steam-lan the game's invite dialog for lobby {lobby}: no overlay, so every LAN friend is invited");
                crate::invite::send_lobby(None, l);
            }
            None => log!("steam-lan invite dialog for lobby {lobby}, which isn't a LAN lobby"),
        }
    }
}

crate::sys::ffi::ffi_fn! {
    /// `ActivateGameOverlay("Friends" / "Players" / "Settings" / ...)`: PeerParty's overlay
    /// opens on that page; without one, Steam's (if there is one) gets the call.
    pub(super) unsafe extern "C" fn activate_overlay(this: usize, dialog: *const c_char) {
        let d = crate::sys::read::cstr(dialog as usize).unwrap_or_default();
        if crate::overlay::steam_dialog(&d, None) {
            log!("steam-lan ActivateGameOverlay({d:?}): PeerParty's overlay opens");
            return;
        }
        log!("steam-lan ActivateGameOverlay({d:?}): no PeerParty overlay, so Steam's gets it");
        real_call!("SteamAPI_ISteamFriends_ActivateGameOverlay", fn(usize, *const c_char) -> (), (), this, dialog);
    }
}

crate::sys::ffi::ffi_fn! {
    /// `ActivateGameOverlayToUser("steamid" / "chat" / ..., player)`: a LAN player's page
    /// in PeerParty's overlay; anyone else goes to Steam's.
    pub(super) unsafe extern "C" fn activate_overlay_to_user(this: usize, dialog: *const c_char, id: u64) {
        let d = crate::sys::read::cstr(dialog as usize).unwrap_or_default();
        if let Some(p) = lan_peer(id)
            && crate::overlay::steam_dialog(&d, Some(p))
        {
            return;
        }
        real_call!(
            "SteamAPI_ISteamFriends_ActivateGameOverlayToUser",
            fn(usize, *const c_char, u64) -> (),
            (),
            this,
            dialog,
            crate::steam::own::to_steam(id)
        );
    }
}

/// The game hears PeerParty's overlay open and close as Steam's (`GameOverlayActivated_t`),
/// so it pauses or frees the cursor the way it does for Steam's.
pub fn overlay_activated(active: bool) {
    if !STATE.on.load(Ordering::Relaxed) {
        return;
    }
    #[repr(C)]
    struct GameOverlayActivated {
        active: u8,
        user_initiated: u8,
        app_id: u32,
        overlay_pid: u32,
    }
    crate::steam::inject(
        GAME_OVERLAY_ACTIVATED,
        bytes(&GameOverlayActivated {
            active: u8::from(active),
            user_initiated: 1,
            app_id: app_id(),
            overlay_pid: std::process::id(),
        }),
    );
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn invite_user_to_game(this: usize, id: u64, connect: *const c_char) -> bool {
        match lan_peer(id) {
            Some(p) => {
                let c = crate::sys::read::cstr(connect as usize).unwrap_or_default();
                crate::invite::send(Some(p), &c) > 0
            }
            None => real_call!(
                "SteamAPI_ISteamFriends_InviteUserToGame",
                fn(usize, u64, *const c_char) -> bool,
                false,
                this,
                crate::steam::own::to_steam(id),
                connect
            ),
        }
    }
}

crate::sys::ffi::ffi_fn! {
    /// LAN friends' details are already here: no download to wait for.
    pub(super) unsafe extern "C" fn request_user_information(this: usize, id: u64, name_only: bool) -> bool {
        match lan_peer(id) {
            Some(_) => false,
            None => real_call!(
                "SteamAPI_ISteamFriends_RequestUserInformation",
                fn(usize, u64, bool) -> bool,
                false,
                this,
                crate::steam::own::to_steam(id),
                name_only
            ),
        }
    }
}

macro_rules! lan_or_real_friend {
    ($( $fn:ident -> $ret:ty = $default:expr => $export:literal; )*) => {
        $(
            crate::sys::ffi::ffi_fn! {
                pub(super) unsafe extern "C" fn $fn(this: usize, id: u64) -> $ret {
                    match lan_peer(id) {
                        Some(_) => $default,
                        None => real_call!(
                            $export,
                            fn(usize, u64) -> $ret,
                            $default,
                            this,
                            crate::steam::own::to_steam(id)
                        ),
                    }
                }
            }
        )*
    };
}

lan_or_real_friend! {
    avatar_small -> i32 = 0 => "SteamAPI_ISteamFriends_GetSmallFriendAvatar";
    avatar_medium -> i32 = 0 => "SteamAPI_ISteamFriends_GetMediumFriendAvatar";
    avatar_large -> i32 = 0 => "SteamAPI_ISteamFriends_GetLargeFriendAvatar";
    get_player_nickname -> *const c_char = std::ptr::null() => "SteamAPI_ISteamFriends_GetPlayerNickname";
    get_friend_steam_level -> i32 = 0 => "SteamAPI_ISteamFriends_GetFriendSteamLevel";
}

// ---- the same methods for C++ callers (`steam/obj`) ----

pub fn friends() -> Vec<(&'static str, usize)> {
    vec![
        ("GetPersonaName", v_get_persona_name as *const () as usize),
        ("GetPersonaState", v_get_persona_state as *const () as usize),
        ("GetFriendCount", v_get_friend_count as *const () as usize),
        (
            "GetFriendByIndex",
            v_get_friend_by_index as *const () as usize,
        ),
        (
            "GetFriendRelationship",
            v_get_friend_relationship as *const () as usize,
        ),
        (
            "GetFriendPersonaState",
            v_get_friend_persona_state as *const () as usize,
        ),
        (
            "GetFriendPersonaName",
            v_get_friend_persona_name as *const () as usize,
        ),
        (
            "GetFriendGamePlayed",
            v_get_friend_game_played as *const () as usize,
        ),
        (
            "GetFriendSteamLevel",
            v_get_friend_steam_level as *const () as usize,
        ),
        (
            "GetPlayerNickname",
            v_get_player_nickname as *const () as usize,
        ),
        ("HasFriend", v_has_friend as *const () as usize),
        // SteamFriends005-008: the same calls, the flags spelled EFriendFlags
        // (steamobj::SAME_CALL).
        ("GetFriendCount~1", v_get_friend_count as *const () as usize),
        ("HasFriend~2", v_has_friend as *const () as usize),
        (
            "ActivateGameOverlayInviteDialog",
            v_invite_dialog_lobby as *const () as usize,
        ),
        (
            "ActivateGameOverlayInviteDialogConnectString",
            v_invite_dialog as *const () as usize,
        ),
        ("GetSmallFriendAvatar", v_avatar_small as *const () as usize),
        (
            "GetMediumFriendAvatar",
            v_avatar_medium as *const () as usize,
        ),
        ("GetLargeFriendAvatar", v_avatar_large as *const () as usize),
        (
            "RequestUserInformation",
            v_request_user_information as *const () as usize,
        ),
        ("SetRichPresence", v_set_rich_presence as *const () as usize),
        (
            "ClearRichPresence",
            v_clear_rich_presence as *const () as usize,
        ),
        (
            "GetFriendRichPresence",
            v_get_friend_rich_presence as *const () as usize,
        ),
        (
            "GetFriendRichPresenceKeyCount",
            v_rich_presence_key_count as *const () as usize,
        ),
        (
            "GetFriendRichPresenceKeyByIndex",
            v_rich_presence_key_by_index as *const () as usize,
        ),
        (
            "InviteUserToGame",
            v_invite_user_to_game as *const () as usize,
        ),
        (
            "ActivateGameOverlay",
            v_activate_overlay as *const () as usize,
        ),
        (
            "ActivateGameOverlayToUser",
            v_activate_overlay_to_user as *const () as usize,
        ),
    ]
}

vmethod! { fn v_get_persona_name(this: usize) -> *const c_char {
    // SAFETY: forwards to `get_persona_name` with the same `this` pointer from the C++ caller.
    unsafe { get_persona_name(this) }
} }
vmethod! { fn v_get_persona_state(this: usize) -> i32 {
    // SAFETY: forwards to `get_persona_state` with the same `this` pointer from the C++ caller.
    unsafe { get_persona_state(this) }
} }
vmethod! { fn v_get_friend_count(this: usize, flags: i32) -> i32 {
    // SAFETY: forwards to `get_friend_count` with the same `this` pointer and flags.
    unsafe { get_friend_count(this, flags) }
} }
vmethod! {
    /// Returns a CSteamID: through the hidden pointer MSVC passes after `this`.
    fn v_get_friend_by_index(this: usize, ret: *mut u64, index: i32, flags: i32) -> *mut u64 {
        // SAFETY: forwards to `get_friend_by_index` with the same `this` pointer and arguments.
        let id = unsafe { get_friend_by_index(this, index, flags) };
        if !ret.is_null() {
            // SAFETY: caller provides a writable MSVC hidden sret pointer for CSteamID when non-null.
            unsafe { ret.write_unaligned(id) };
        }
        ret
    }
}
vmethod! { fn v_get_friend_relationship(this: usize, id: u64) -> i32 {
    // SAFETY: forwards to `get_friend_relationship` with the same `this` pointer and SteamID.
    unsafe { get_friend_relationship(this, id) }
} }
vmethod! { fn v_get_friend_persona_state(this: usize, id: u64) -> i32 {
    // SAFETY: forwards to `get_friend_persona_state` with the same `this` pointer and SteamID.
    unsafe { get_friend_persona_state(this, id) }
} }
vmethod! { fn v_get_friend_persona_name(this: usize, id: u64) -> *const c_char {
    // SAFETY: forwards to `get_friend_persona_name` with the same `this` pointer and SteamID.
    unsafe { get_friend_persona_name(this, id) }
} }
vmethod! {
    fn v_get_friend_game_played(this: usize, id: u64, out: *mut FriendGameInfo) -> bool {
        // SAFETY: caller guarantees `out` is null or writable for `FriendGameInfo`.
        unsafe { get_friend_game_played(this, id, out) }
    }
}
vmethod! { fn v_get_friend_steam_level(this: usize, id: u64) -> i32 {
    // SAFETY: forwards to `get_friend_steam_level` with the same `this` pointer and SteamID.
    unsafe { get_friend_steam_level(this, id) }
} }
vmethod! { fn v_get_player_nickname(this: usize, id: u64) -> *const c_char {
    // SAFETY: forwards to `get_player_nickname` with the same `this` pointer and SteamID.
    unsafe { get_player_nickname(this, id) }
} }
vmethod! { fn v_has_friend(this: usize, id: u64, flags: i32) -> bool {
    // SAFETY: forwards to `has_friend` with the same `this` pointer, SteamID, and flags.
    unsafe { has_friend(this, id, flags) }
} }
vmethod! { fn v_invite_dialog_lobby(this: usize, lobby: u64) {
    // SAFETY: forwards to `invite_dialog_lobby` with the same `this` pointer and lobby ID.
    unsafe { invite_dialog_lobby(this, lobby) }
} }
vmethod! { fn v_invite_dialog(this: usize, connect: *const c_char) {
    // SAFETY: forwards to `invite_dialog` with caller-supplied C string pointer.
    unsafe { invite_dialog(this, connect) }
} }
vmethod! { fn v_activate_overlay(this: usize, dialog: *const c_char) {
    // SAFETY: forwards to `activate_overlay` with caller-supplied C string pointer.
    unsafe { activate_overlay(this, dialog) }
} }
vmethod! {
    fn v_activate_overlay_to_user(this: usize, dialog: *const c_char, id: u64) {
        // SAFETY: forwards to `activate_overlay_to_user` with caller-supplied C string pointer.
        unsafe { activate_overlay_to_user(this, dialog, id) }
    }
}
vmethod! { fn v_avatar_small(this: usize, id: u64) -> i32 {
    // SAFETY: forwards to `avatar_small` with the same `this` pointer and SteamID.
    unsafe { avatar_small(this, id) }
} }
vmethod! { fn v_avatar_medium(this: usize, id: u64) -> i32 {
    // SAFETY: forwards to `avatar_medium` with the same `this` pointer and SteamID.
    unsafe { avatar_medium(this, id) }
} }
vmethod! { fn v_avatar_large(this: usize, id: u64) -> i32 {
    // SAFETY: forwards to `avatar_large` with the same `this` pointer and SteamID.
    unsafe { avatar_large(this, id) }
} }
vmethod! {
    fn v_request_user_information(this: usize, id: u64, name_only: bool) -> bool {
        // SAFETY: forwards to `request_user_information` with the same `this` pointer and args.
        unsafe { request_user_information(this, id, name_only) }
    }
}
vmethod! {
    fn v_set_rich_presence(this: usize, key: *const c_char, value: *const c_char) -> bool {
        // SAFETY: forwards to `set_rich_presence` with caller-supplied C string pointers.
        unsafe { set_rich_presence(this, key, value) }
    }
}
vmethod! { fn v_clear_rich_presence(this: usize) {
    // SAFETY: forwards to `clear_rich_presence` with the same `this` pointer.
    unsafe { clear_rich_presence(this) }
} }
vmethod! {
    fn v_get_friend_rich_presence(this: usize, id: u64, key: *const c_char) -> *const c_char {
        // SAFETY: forwards to `get_friend_rich_presence` with caller-supplied C string pointer.
        unsafe { get_friend_rich_presence(this, id, key) }
    }
}
vmethod! { fn v_rich_presence_key_count(this: usize, id: u64) -> i32 {
    // SAFETY: forwards to `rich_presence_key_count` with the same `this` pointer and SteamID.
    unsafe { rich_presence_key_count(this, id) }
} }
vmethod! {
    fn v_rich_presence_key_by_index(this: usize, id: u64, index: i32) -> *const c_char {
        // SAFETY: forwards to `rich_presence_key_by_index` with the same `this` pointer and args.
        unsafe { rich_presence_key_by_index(this, id, index) }
    }
}
vmethod! {
    fn v_invite_user_to_game(this: usize, id: u64, connect: *const c_char) -> bool {
        // SAFETY: forwards to `invite_user_to_game` with caller-supplied C string pointer.
        unsafe { invite_user_to_game(this, id, connect) }
    }
}

/// Test helper exposing `v_get_friend_by_index`.
///
/// # Safety
/// `ret` must be null or point to writable memory for a `u64` SteamID.
#[cfg(test)]
pub(super) unsafe fn test_v_get_friend_by_index(
    this: usize,
    ret: *mut u64,
    index: i32,
    flags: i32,
) -> *mut u64 {
    // SAFETY: caller guarantees `ret` is null or writable for `u64`.
    unsafe { v_get_friend_by_index(this, ret, index, flags) }
}
