//! Steam on the LAN: other copies of the game on the LAN are Steam
//! friends, online and playing this game, with their rich presence. A Steam invite
//! (`ActivateGameOverlayInviteDialogConnectString`, `InviteUserToGame`) goes to them,
//! and an invite from one is accepted at once: the game gets Steam's own
//! `GameRichPresenceJoinRequested_t` with the connect string, as if its player had
//! clicked "Join" in the overlay.
//!
//! Steam Input (and the older ISteamController) action reads come back at rest while
//! PeerParty's overlay shows, so a game reading its controller through Steam doesn't
//! move behind it. Steam reads the pad in its own process, so padblock.rs
//! can't hold it back there; the game's `GetDigitalActionData` / `GetAnalogActionData`
//! calls are where it can be.
//!
//! The real ISteamFriends keeps answering for real friends. The flat
//! `SteamAPI_ISteamFriends_*` exports are swapped (by name, see swap.rs), which is how
//! Steamworks.NET, Facepunch and other wrappers call Steam; native games calling the
//! C++ interface get the same functions through a stand-in object (steamobj.rs).
//!
//! SteamIDs: the first copy of the game on a PC is shown a SteamID of its own for this
//! PC (`own_id_on`), unless Valve's Steam client runs the game or the "Steam player ID"
//! mode keeps the game's; steam_api's SteamID is mapped to it both ways (steamown.rs)
//! and saves keyed by SteamID start from a copy of steam_api's (saves.rs). A second
//! copy on the same PC gets a LAN one. Each copy tells the others its SteamID in a
//! `peerparty:steamid` presence key, which the game never sees. Copies that keep one
//! shared SteamID are told apart on the network (steamids.rs).

use std::collections::{BTreeMap, HashMap};
use std::ffi::c_char;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use peerparty_core::PeerId;
use peerparty_core::sync::RwLock;
use peerparty_core::sync::traced::Mutex;

use crate::log;
use crate::sys::pe::Export;

const GAME_RICH_PRESENCE_JOIN_REQUESTED: i32 = 337;
const GAME_OVERLAY_ACTIVATED: i32 = 331;
const GET_AUTH_SESSION_TICKET_RESPONSE: i32 = 163;
const GET_TICKET_FOR_WEB_API_RESPONSE: i32 = 168;
const RESULT_OK: u32 = 1;

const FRIEND_FLAG_IMMEDIATE: i32 = 0x04;
const PERSONA_ONLINE: i32 = 1;
const RELATIONSHIP_FRIEND: i32 = 3;

/// Written when steam_api loads, read on every swapped call: a read lock, so calls from
/// several game threads never wait on each other. Kept as a top-level `pub static`
/// because `peerparty_hook_steam::test_util::REAL` re-exports it for integration tests.
pub static REAL: LazyLock<RwLock<HashMap<String, usize>>> = LazyLock::new(RwLock::default);

fn init_book() -> Mutex<crate::steam::ids::Book> {
    Mutex::new("steam.lan.book", Default::default())
}

fn init_strings() -> RwLock<HashMap<String, Box<[u8]>>> {
    RwLock::new(HashMap::new())
}

/// Consolidated runtime state for Steam LAN friends, presence, ID book, and C-string interning.
///
/// # Lock ordering
/// `my_presence` (`steam.lan.my_presence`), `book` (`steam.lan.book`), `strings`
/// (`RwLock`), and top-level `REAL` (`RwLock`) are independent leaf locks;
/// never hold more than one at a time, and never hold any of them across `lan.*` calls or
/// Steam callback injection. `on`, `me`, and `own_checked` are lock-free atomics.
pub(super) struct LanState {
    pub(super) on: AtomicBool,
    pub(super) my_presence: Mutex<BTreeMap<String, String>>,
    /// What each LAN player is shown as, and whether we clash (steamids.rs).
    pub(super) book: LazyLock<Mutex<crate::steam::ids::Book>>,
    strings: LazyLock<RwLock<HashMap<String, Box<[u8]>>>>,
    /// Our SteamID once settled (0 until then).
    pub(super) me: AtomicU64,
    /// Whether `steamown` has been checked against `steam_api`'s SteamID after `me` settled.
    pub(super) own_checked: AtomicBool,
    /// Deferred presence republish requested from `steam_id_cached` while the caller held
    /// a `LockLevel::SdkState` lock.
    pub(super) needs_publish: AtomicBool,
    /// Fast-path guard: `true` when `book` has any clash, alias, or peer whose `shown`/`game`
    /// differs from `net` (or is unaware). Cleared/updated inside `Book::refresh()`.
    pub(super) needs_swap: AtomicBool,
    /// Fast-path guard: `true` until `book` is refreshed after startup, `my_steam_id()` change,
    /// or `ids_changed()`.
    pub(super) book_dirty: AtomicBool,
}

impl LanState {
    const fn new() -> Self {
        Self {
            on: AtomicBool::new(false),
            my_presence: Mutex::new("steam.lan.my_presence", BTreeMap::new()),
            book: LazyLock::new(init_book),
            strings: LazyLock::new(init_strings),
            me: AtomicU64::new(0),
            own_checked: AtomicBool::new(false),
            needs_publish: AtomicBool::new(false),
            needs_swap: AtomicBool::new(false),
            book_dirty: AtomicBool::new(true),
        }
    }
}

pub(super) static STATE: LanState = LanState::new();

/// Presence keys PeerParty keeps for itself; the game never sees them.
const KEY_PREFIX: &str = "peerparty:";
pub(crate) const KEY_STEAM_LOBBY: &str = "peerparty:steamlobby";

/// Steam's `FriendGameInfo_t`: `CGameID` and `CSteamID` are byte-packed (align 1), so
/// the struct's alignment is 4 (`uint32`), not 8, with size 24.
#[repr(C, packed(4))]
struct FriendGameInfo {
    game_id: u64,
    game_ip: u32,
    game_port: u16,
    query_port: u16,
    lobby: u64,
}

const _: () = assert!(
    size_of::<FriendGameInfo>() == 24
        && align_of::<FriendGameInfo>() == 4
        && std::mem::offset_of!(FriendGameInfo, game_ip) == 8
        && std::mem::offset_of!(FriendGameInfo, lobby) == 16
);

#[repr(C)]
struct JoinRequested {
    friend: u64,
    connect: [u8; 256],
}

/// Steam's `FriendRichPresenceUpdate_t`: `CSteamID` is byte-packed (align 1), so
/// `AppId_t` (`u32`) sets alignment to 4 and total size is 12 bytes (not 16).
#[cfg(test)]
#[repr(C, packed(4))]
struct RichPresenceUpdate {
    friend: u64,
    app_id: u32,
}

#[cfg(test)]
const _: () = assert!(
    std::mem::offset_of!(RichPresenceUpdate, app_id) == 8 && size_of::<RichPresenceUpdate>() == 12
);

#[cfg(test)]
#[repr(C)]
struct PersonaStateChange {
    steam_id: u64,
    change_flags: i32,
}

#[repr(C)]
struct TicketResponse {
    ticket: u32,
    result: u32,
}

#[repr(C)]
struct WebTicketResponse {
    ticket: u32,
    result: u32,
    len: i32,
    data: [u8; 2560],
}

/// Records `steam_api` exports that `steam::lan` stands in front of.
pub(super) fn register_exports(exports: &[Export]) {
    crate::steam::abi::set_own_hooks(sync_own_id, own_id_on);
    let mut real = REAL.write();
    for e in exports {
        if e.name.starts_with("SteamAPI_ISteamFriends_")
            || STEAM_INPUT_READS.contains(&e.name.as_str())
            || e.name == "SteamAPI_ISteamUser_GetAuthSessionTicket"
            || e.name == "SteamAPI_ISteamUser_GetAuthTicketForWebApi"
            || e.name == "SteamAPI_ISteamUser_CancelAuthTicket"
            || e.name == "SteamAPI_ISteamUser_GetSteamID"
            || e.name == "SteamAPI_ISteamUser_RequestEncryptedAppTicket"
            || e.name == "SteamAPI_ISteamUser_GetEncryptedAppTicket"
        {
            real.insert(e.name.clone(), e.addr as usize);
        }
    }
}

/// Marks the Steam LAN stand-in layer as active.
pub(super) fn mark_on() {
    crate::steam::abi::set_own_hooks(sync_own_id, own_id_on);
    STATE.on.store(true, Ordering::Relaxed);
}

/// Takes and clears the deferred presence republish flag.
pub(super) fn take_needs_publish() -> bool {
    STATE.needs_publish.swap(false, Ordering::AcqRel)
}

/// Whether PeerParty's Steam is on in this game (steam_api loaded, the layer on).
pub fn on() -> bool {
    STATE.on.load(Ordering::Relaxed)
}

/// Whether a LAN invite with a Steam connect string reaches this game through Steam.
pub fn takes_joins() -> bool {
    STATE.on.load(Ordering::Relaxed) && crate::steam::delivers(GAME_RICH_PRESENCE_JOIN_REQUESTED)
}

/// Hands the game a rich presence join from `from` (`GameRichPresenceJoinRequested_t`),
/// as Steam's friends list does with a friend's `connect`.
pub fn rich_presence_join(from: PeerId, connect: &str) {
    let mut msg = JoinRequested {
        friend: steam_id(from),
        connect: [0; 256],
    };
    crate::sys::ffi::copy_cstr_slice(&mut msg.connect, connect);
    crate::steam::inject(GAME_RICH_PRESENCE_JOIN_REQUESTED, bytes(&msg));
}

/// Whether a player's presence says they're in a Steam lobby or give a `connect` to join
/// them by: a friend joins them that way, as Steam's friends list does, before their
/// game server (gs.rs `join_server`).
pub fn joined_by_lobby_or_connect(presence: &[(String, String)]) -> bool {
    presence
        .iter()
        .any(|(k, v)| (k == KEY_STEAM_LOBBY || k == "connect") && !v.is_empty())
}

/// Our rich presence `connect`: where a friend joining us should go.
pub fn my_connect() -> String {
    crate::steam::lock_sdk(&STATE.my_presence, "steam.lan.my_presence")
        .get("connect")
        .cloned()
        .unwrap_or_default()
}

/// Steam Input's and ISteamController's action reads and connected-controller listing
/// (flat API), isolated per copy in split screen and held at rest while the overlay shows.
const STEAM_INPUT_READS: [&str; 6] = [
    "SteamAPI_ISteamInput_GetDigitalActionData",
    "SteamAPI_ISteamInput_GetAnalogActionData",
    "SteamAPI_ISteamInput_GetConnectedControllers",
    "SteamAPI_ISteamController_GetDigitalActionData",
    "SteamAPI_ISteamController_GetAnalogActionData",
    "SteamAPI_ISteamController_GetConnectedControllers",
];

pub(super) fn resolve_friend_by_index(returns_class: bool) -> Option<usize> {
    let f = if returns_class {
        get_friend_by_index_old as *const () as usize
    } else {
        get_friend_by_index as *const () as usize
    };
    log::throttled_key(
        (
            "steam-lan resolve",
            &"SteamAPI_ISteamFriends_GetFriendByIndex",
        ),
        1,
        |_| {
            log!("steam-lan SteamAPI_ISteamFriends_GetFriendByIndex: lan");
        },
    );
    Some(f)
}

pub(super) fn resolve_lan(name: &str) -> Option<usize> {
    let f: usize = match name {
        "SteamAPI_ISteamInput_GetDigitalActionData" => input_digital as *const () as usize,
        "SteamAPI_ISteamInput_GetAnalogActionData" => input_analog as *const () as usize,
        "SteamAPI_ISteamInput_GetConnectedControllers" => input_connected as *const () as usize,
        "SteamAPI_ISteamController_GetDigitalActionData" => {
            controller_digital as *const () as usize
        }
        "SteamAPI_ISteamController_GetAnalogActionData" => controller_analog as *const () as usize,
        "SteamAPI_ISteamController_GetConnectedControllers" => {
            controller_connected as *const () as usize
        }
        "SteamAPI_ISteamFriends_GetFriendCount" => get_friend_count as *const () as usize,
        "SteamAPI_ISteamFriends_GetFriendPersonaName" => {
            get_friend_persona_name as *const () as usize
        }
        "SteamAPI_ISteamFriends_GetFriendPersonaState" => {
            get_friend_persona_state as *const () as usize
        }
        "SteamAPI_ISteamFriends_GetFriendRelationship" => {
            get_friend_relationship as *const () as usize
        }
        "SteamAPI_ISteamFriends_HasFriend" => has_friend as *const () as usize,
        "SteamAPI_ISteamFriends_GetFriendGamePlayed" => {
            get_friend_game_played as *const () as usize
        }
        "SteamAPI_ISteamFriends_GetFriendRichPresence" => {
            get_friend_rich_presence as *const () as usize
        }
        "SteamAPI_ISteamFriends_GetFriendRichPresenceKeyCount" => {
            rich_presence_key_count as *const () as usize
        }
        "SteamAPI_ISteamFriends_GetFriendRichPresenceKeyByIndex" => {
            rich_presence_key_by_index as *const () as usize
        }
        "SteamAPI_ISteamFriends_SetRichPresence" => set_rich_presence as *const () as usize,
        "SteamAPI_ISteamFriends_ClearRichPresence" => clear_rich_presence as *const () as usize,
        "SteamAPI_ISteamFriends_ActivateGameOverlayInviteDialogConnectString" => {
            invite_dialog as *const () as usize
        }
        "SteamAPI_ISteamFriends_InviteUserToGame" => invite_user_to_game as *const () as usize,
        "SteamAPI_ISteamFriends_ActivateGameOverlay" => activate_overlay as *const () as usize,
        "SteamAPI_ISteamFriends_ActivateGameOverlayToUser" => {
            activate_overlay_to_user as *const () as usize
        }
        "SteamAPI_ISteamFriends_RequestUserInformation" => {
            request_user_information as *const () as usize
        }
        "SteamAPI_ISteamFriends_GetSmallFriendAvatar" => avatar_small as *const () as usize,
        "SteamAPI_ISteamFriends_GetMediumFriendAvatar" => avatar_medium as *const () as usize,
        "SteamAPI_ISteamFriends_GetLargeFriendAvatar" => avatar_large as *const () as usize,
        "SteamAPI_ISteamFriends_GetPlayerNickname" => get_player_nickname as *const () as usize,
        "SteamAPI_ISteamFriends_GetFriendSteamLevel" => {
            get_friend_steam_level as *const () as usize
        }
        "SteamAPI_ISteamFriends_GetPersonaName" => get_persona_name as *const () as usize,
        "SteamAPI_ISteamFriends_GetPersonaState" => get_persona_state as *const () as usize,
        "SteamAPI_ISteamUser_GetAuthSessionTicket" => get_auth_session_ticket as *const () as usize,
        "SteamAPI_ISteamUser_GetAuthTicketForWebApi" => {
            get_auth_ticket_for_web_api as *const () as usize
        }
        "SteamAPI_ISteamUser_CancelAuthTicket" => cancel_auth_ticket as *const () as usize,
        "SteamAPI_ISteamUser_BLoggedOn" => logged_on as *const () as usize,
        "SteamAPI_ISteamUser_RequestEncryptedAppTicket" => {
            request_encrypted_app_ticket as *const () as usize
        }
        "SteamAPI_ISteamUser_GetEncryptedAppTicket" => {
            get_encrypted_app_ticket as *const () as usize
        }
        "SteamAPI_ISteamFriends_ActivateGameOverlayInviteDialog" => {
            invite_dialog_lobby as *const () as usize
        }
        _ => return None,
    };
    log::throttled_key(("steam-lan resolve", &name), 1, |_| {
        log!("steam-lan {name}: lan");
    });
    Some(f)
}

/// Caps interned Steam LAN C-strings so dynamic remote presence values cannot grow unboundedly.
const MAX_INTERNED_STRINGS: usize = 20_000;

/// Trailing zero guard bytes appended after every interned Steam C-string's NUL terminator.
/// Some Steamworks callers copy returned `GetLobbyData` / `GetLobbyMemberData` / persona
/// pointers with fixed-size SIMD or `memmove` reads (up to 512 bytes) before parsing, which
/// faults if a short heap allocation sits right against an unmapped page boundary.
const CSTR_GUARD_BYTES: usize = 512;

/// Static zero-padded fallback returned for empty strings or when the intern pool is full.
static EMPTY_PADDED_CSTR: [c_char; 1 + CSTR_GUARD_BYTES] = [0; 1 + CSTR_GUARD_BYTES];

fn padded_c_bytes(s: &str) -> Box<[u8]> {
    let mut bytes = Vec::with_capacity(s.len() + 1 + CSTR_GUARD_BYTES);
    bytes.extend(s.bytes().filter(|&b| b != 0));
    bytes.resize(bytes.len() + 1 + CSTR_GUARD_BYTES, 0);
    bytes.into_boxed_slice()
}

pub fn c_str(s: &str) -> *const c_char {
    if s.is_empty() {
        return EMPTY_PADDED_CSTR.as_ptr();
    }
    // Most are asked for again and again: read lock only on cache hit.
    if let Some(c) = STATE.strings.read().get(s) {
        return c.as_ptr().cast::<c_char>();
    }
    let mut m = STATE.strings.write();
    if let Some(c) = m.get(s) {
        return c.as_ptr().cast::<c_char>();
    }
    if m.len() >= MAX_INTERNED_STRINGS {
        return EMPTY_PADDED_CSTR.as_ptr();
    }
    let boxed = padded_c_bytes(s);
    let ptr = boxed.as_ptr().cast::<c_char>();
    m.insert(s.to_string(), boxed);
    ptr
}

fn real(name: &str) -> Option<usize> {
    REAL.read().get(name).copied()
}

/// Calls the real method. For a stand-in (`steam/obj`) whose interface version has the
/// method with the newest signature, that's the real object's own C++ method of the
/// same name: steam_api's flat function calls the slot of the version the flat API was
/// built for, and a game fetching an older version through an old accessor holds an
/// object whose slots differ (one build's flat RequestUserInformation landed on the
/// older object's SetRichPresence, with the SteamID for its strings, and crashed).
/// Otherwise the flat function, with the real object (a stand-in's virtual call would
/// come straight back here). Not for a method that returns a class (a CSteamID): the
/// C++ method returns it through a hidden pointer (`real_friend_by_index`).
macro_rules! real_call {
    ($name:literal, fn(usize $(, $t:ty)*) -> $r:ty, $default:expr, $this:expr $(, $arg:expr)*) => {
        // SAFETY: `real_method` checks whether `$this` is a wrapped stand-in with a real vtable entry.
        if unsafe { crate::steam::abi::real_method($this, method_of($name)) }.is_some() {
            call_real!($this, method_of($name), fn($($t),*) -> $r, $default $(, $arg)*)
        } else {
            match real($name) {
                Some(f) => {
                    // SAFETY: `f` is the resolved `steam_api` export matching the declared `extern "C"` signature.
                    let f: unsafe extern "C" fn(usize $(, $t)*) -> $r = unsafe { std::mem::transmute(f) };
                    // SAFETY: Passes the unwrapped interface pointer and caller arguments to the real export.
                    unsafe { f(unwrap($this) $(, $arg)*) }
                }
                None => $default,
            }
        }
    };
}

/// "SteamAPI_ISteamFriends_GetFriendCount" -> "GetFriendCount".
fn method_of(flat: &str) -> &str {
    flat.rsplit('_').next().unwrap_or(flat)
}

mod friends;
mod ids;
pub(crate) mod input;
#[cfg(test)]
mod tests;
pub(crate) mod user;

use friends::*;
pub use friends::{friends, overlay_activated, publish_presence};
#[cfg(test)]
pub(crate) use ids::note_steam_id;
use ids::*;
pub use ids::{
    app_id, dump, dump_answer, ids_changed, ids_in, ids_in_text, ids_out, my_steam_id, peer_of,
    steam_id,
};
pub(crate) use ids::{
    cached_my_steam_id, dump_max, known_steam_ids, own_id_on, steam_id_cached, sync_own_id,
};
pub use input::input;
use input::*;
pub(crate) use user::real_steam_client;
use user::*;
pub use user::{
    auth_ticket_issued, auth_verdict, encrypted_ticket, encrypted_ticket_requested,
    ensure_ticket_bytes, is_synthetic_auth_ticket, web_ticket_issued,
};

pub use crate::steam::abi::bytes;
