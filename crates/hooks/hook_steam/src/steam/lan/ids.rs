use std::collections::HashMap;
use std::sync::atomic::Ordering;

use peerparty_core::PeerId;
use peerparty_core::sync::traced::Mutex;

use super::{STATE as LAN, publish_presence, real};

/// Consolidated config and diagnostic dump state for SteamID mapping.
///
/// # Lock ordering
/// `dump_seen` and `dump_last` are independent leaf mutexes never held across
/// `LAN.book` or logging. All `OnceLock` fields are lock-free after first init.
struct IdsState {
    accounts_on: std::sync::OnceLock<bool>,
    dump_max: std::sync::OnceLock<usize>,
    dump_seen: Mutex<Option<HashMap<String, usize>>>,
    dump_last: Mutex<Option<HashMap<String, (String, usize)>>>,
    own_id_on: std::sync::OnceLock<bool>,
    app_id: std::sync::OnceLock<u32>,
}

impl IdsState {
    const fn new() -> Self {
        Self {
            accounts_on: std::sync::OnceLock::new(),
            dump_max: std::sync::OnceLock::new(),
            dump_seen: Mutex::new("steam.lan.ids.dump_seen", None),
            dump_last: Mutex::new("steam.lan.ids.dump_last", None),
            own_id_on: std::sync::OnceLock::new(),
            app_id: std::sync::OnceLock::new(),
        }
    }
}

static IDS: IdsState = IdsState::new();
use crate::log;
use crate::net;
use crate::steam::abi::{call_flat_id, call_real};

// ---- ids ----

/// A LAN SteamID for a copy without a real one (see `steam/ids`).
pub(super) use crate::steam::ids::lan_steam_id;

/// The SteamID book, worked out again when presence may have changed.
/// When `allow_publish` is false (callers holding `LockLevel::SdkState`), defers
/// `publish_presence()` to `lan::pump()` via `LAN.needs_publish` so no nested
/// `SdkState` lock is acquired.
fn book_inner(
    allow_publish: bool,
) -> peerparty_core::sync::traced::MutexGuard<'static, crate::steam::ids::Book> {
    let mut b = crate::sys::lock(&LAN.book);
    if b.stale()
        && let Some(lan) = net::lan()
    {
        b.mine = LAN.me.load(Ordering::Relaxed);
        let clashed_now = b.refresh(lan).clashed_now;
        LAN.needs_swap
            .store(b.needs_payload_swap(), Ordering::Release);
        LAN.book_dirty.store(false, Ordering::Release);
        if clashed_now {
            if allow_publish {
                drop(b);
                publish_presence();
                b = crate::sys::lock(&LAN.book);
            } else {
                LAN.needs_publish.store(true, Ordering::Release);
            }
        }
    }
    b
}

pub(super) fn book() -> peerparty_core::sync::traced::MutexGuard<'static, crate::steam::ids::Book> {
    book_inner(true)
}

/// Presence or players changed: work the SteamIDs out again on the next look.
pub fn ids_changed() {
    let mut b = crate::sys::lock(&LAN.book);
    b.dirty = true;
    LAN.book_dirty.store(true, Ordering::Release);
}

/// A peer's SteamID as this game knows it: the one it goes by on the network, or its
/// LAN one (no SteamID told, or one that clashes). Ours for ourselves.
/// Lock-free read of our settled SteamID (`0` before settling).
/// Safe while holding a `LockLevel::SdkState` lock; callers that want to settle
/// or sync `LAN.me` should call [`my_steam_id`] before acquiring `SdkState`.
pub(crate) fn cached_my_steam_id() -> u64 {
    LAN.me.load(Ordering::Acquire)
}

/// Like [`steam_id`], but uses [`cached_my_steam_id`] for our own peer and defers any
/// clash-triggered `publish_presence()` so callers holding a `LockLevel::SdkState` lock
/// never re-enter `SdkState`.
pub(crate) fn steam_id_cached(peer: PeerId) -> u64 {
    let lan = net::lan();
    if lan.is_some_and(|l| l.me() == peer) {
        return cached_my_steam_id();
    }
    let mut b = book_inner(false);
    if let Some(id) = b.shown(peer) {
        return id;
    }
    let id = lan_steam_id(peer);
    b.note(id, peer);
    id
}

/// Returns the synthetic or mapped 64-bit SteamID representing `peer`.
pub fn steam_id(peer: PeerId) -> u64 {
    let lan = net::lan();
    if lan.is_some_and(|l| l.me() == peer) {
        return my_steam_id();
    }
    let mut b = book();
    if let Some(id) = b.shown(peer) {
        return id;
    }
    let id = lan_steam_id(peer);
    b.note(id, peer);
    id
}

/// Every SteamID our game may have associated with `peer`, including any real SteamID
/// remembered before `Event::PeerLeft` removed their presence, plus their current/LAN ID.
pub(crate) fn known_steam_ids(peer: PeerId) -> Vec<u64> {
    let current = steam_id(peer);
    let mut out = crate::sys::lock(&LAN.book).known_ids(peer);
    if !out.contains(&current) {
        out.push(current);
    }
    out
}

#[cfg(test)]
pub(crate) fn note_steam_id(id: u64, peer: PeerId) {
    crate::sys::lock(&LAN.book).note(id, peer);
}

/// Whether account IDs (a SteamID's low 32 bits) are swapped in packets too while a
/// clash is on: only with `PEERPARTY_STEAM_ACCOUNTS=1`. Off by default: an account id
/// that two players share is usually small (a few hex digits), and as 4 bytes it turns
/// up in ordinary game data, which swapping would corrupt.
pub(super) fn accounts_on() -> bool {
    *IDS.accounts_on.get_or_init(|| {
        let on = crate::config::HookConfig::global().sdk.steam_accounts == Some(true);
        if on {
            log!("steam-lan account IDs in packets are swapped too on a SteamID clash (PEERPARTY_STEAM_ACCOUNTS=1)");
        }
        on
    })
}

/// `PEERPARTY_STEAM_DUMP=1` (or a count): log game packets, lobby chat and lobby data
/// in hex, with every SteamID or account ID found in them and how it's encoded. A
/// diagnostic for games whose players end up mixed up; off by default.
pub(crate) fn dump_max() -> usize {
    *IDS.dump_max.get_or_init(|| {
        let v = crate::config::HookConfig::global().sdk.steam_dump.clone();
        let n = match v.trim() {
            "" | "0" => 0,
            "1" => 400,
            x => x.parse().unwrap_or(400),
        };
        if n > 0 {
            log!(
                "steam-lan dump on (PEERPARTY_STEAM_DUMP): up to {n} packets each way, IDs flagged"
            );
        }
        n
    })
}

/// Logs `data` for the dump: the first 60 each way in full, after that only ones
/// holding an ID, up to `dump_max`.
pub fn dump(what: &str, peer: Option<PeerId>, data: &[u8]) {
    let max = dump_max();
    if max == 0 {
        return;
    }
    let mut all = book().all_ids();
    all.push(my_steam_id());
    all.sort_unstable();
    all.dedup();
    let found = crate::steam::ids::find_ids(data, &all);
    let k = {
        let mut g = crate::steam::lock_sdk(&IDS.dump_seen, "steam.lan.ids.dump_seen");
        let map = g.get_or_insert_with(HashMap::new);
        if let Some(c) = map.get_mut(what) {
            if *c >= max || (*c >= 60 && found.is_empty()) {
                return;
            }
            *c += 1;
            *c
        } else {
            map.insert(what.to_string(), 1);
            1
        }
    };
    let who = peer.map(|p| format!(" {}", p)).unwrap_or_default();
    let found = if found.is_empty() {
        String::new()
    } else {
        format!(" ids=[{}]", found.join(", "))
    };
    log!(
        "steam-lan dump {what}{who} #{k} len={}{found}: {}",
        data.len(),
        crate::steam::ids::hex_head(data, 160)
    );
}

/// For the dump: what the game was told for `what` (a lobby's members in order, its
/// owner), logged when it changes, up to `dump_max` times each.
pub fn dump_answer(what: &str, answer: impl FnOnce() -> String) {
    let max = dump_max();
    if max == 0 {
        return;
    }
    let answer = answer();
    let mut g = crate::steam::lock_sdk(&IDS.dump_last, "steam.lan.ids.dump_last");
    let map = g.get_or_insert_with(HashMap::new);
    if let Some(e) = map.get_mut(what) {
        if e.0 == answer || e.1 >= max {
            return;
        }
        log!("steam-lan dump {what}: {answer} (we're {})", my_steam_id());
        e.0 = answer;
        e.1 += 1;
        return;
    }
    if answer.is_empty() {
        return;
    }
    log!("steam-lan dump {what}: {answer} (we're {})", my_steam_id());
    map.insert(what.to_string(), (answer, 1));
}

#[inline]
fn fast_no_swap() -> bool {
    dump_max() == 0
        && !LAN.needs_swap.load(Ordering::Acquire)
        && !LAN.book_dirty.load(Ordering::Acquire)
}

pub(super) fn ids_in_with(from: PeerId, data: &mut [u8], accounts: bool) {
    if fast_no_swap() {
        return;
    }
    dump(if accounts { "in" } else { "text-in" }, Some(from), data);
    let n = crate::steam::ids::swapped_in(&book(), from, data, accounts);
    if n.any() {
        let (ids, accounts) = (n.ids, n.accounts);
        crate::log_throttled!(3, |k| {
            log!(
                "steam-lan SteamID clash: swapped {ids} SteamID(s) and {accounts} account ID(s) in what a LAN player sent (n={k})"
            );
        });
    }
}

/// What `from` sent (a packet), with SteamIDs and account IDs as this game knows them
/// (only while a clash is on).
pub fn ids_in(from: PeerId, data: &mut [u8]) {
    if fast_no_swap() {
        return;
    }
    ids_in_with(from, data, accounts_on());
}

/// `data` for `to`, with SteamIDs and account IDs as it knows them (only for copies
/// that don't handle clashes themselves).
pub fn ids_out(to: PeerId, data: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    if fast_no_swap() {
        return std::borrow::Cow::Borrowed(data);
    }
    dump("out", Some(to), data);
    crate::steam::ids::swapped_out(&book(), to, data, accounts_on())
}

/// Text from `from` (lobby data, rich presence), with SteamIDs as this game knows them
/// (not account IDs: they're short numbers in text).
pub fn ids_in_text(from: PeerId, text: String) -> String {
    let mut b = text.into_bytes();
    ids_in_with(from, &mut b, false);
    String::from_utf8(b).unwrap_or_default()
}

/// The LAN peer (not us) with SteamID `id`.
pub(super) fn lan_peer(id: u64) -> Option<PeerId> {
    if let Some(p) = book().peer(id) {
        return Some(p);
    }
    // A SteamID the game kept from before we mapped it (includes companion servers so
    // P2P and friend-relationship checks against a companion lobby owner still resolve).
    net::lan()
        .map(|l| l.peers())
        .unwrap_or_default()
        .into_iter()
        .map(|(p, _)| p)
        .find(|p| steam_id(*p) == id)
}

/// The LAN player (us included) with SteamID `id`, or the host of game server `id`.
pub fn peer_of(id: u64) -> Option<PeerId> {
    if id != 0 && id == my_steam_id() {
        return net::lan().map(|l| l.me());
    }
    // Our network SteamID, should the game have picked it up.
    if let Some(lan) =
        net::lan().filter(|l| id == lan_steam_id(l.me()) && crate::sys::lock(&LAN.book).clashed)
    {
        return Some(lan.me());
    }
    lan_peer(id).or_else(|| crate::steam::gs::host_of(id))
}

/// Decides what SteamID this copy presents to the game, whether `steam_api`'s SteamID
/// must be mapped to it (`steamown`), and whether the first copy adopts saves under it.
pub(super) fn resolve_steam_id(
    first: bool,
    server: bool,
    own_id: bool,
    lan_id: u64,
    real: Option<u64>,
) -> (u64, Option<u64>, bool) {
    if server {
        // A dedicated/companion server that also initializes Steam's client API
        // (e.g. TerrariaServer.exe) gets a LAN SteamID while steam_api underneath still
        // knows its own SteamID: map between them both ways so client callbacks such as
        // UserStatsReceived_t match GetSteamID(). Pure SteamGameServer-only servers never
        // fetch ISteamUser, so `real` is None and no mapping is set.
        return (lan_id, real.filter(|&r| r != lan_id), false);
    }
    if first {
        let own = real.is_some_and(|r| own_id && r != lan_id);
        let id = if own { lan_id } else { real.unwrap_or(lan_id) };
        (id, real.filter(|&r| r != id), own)
    } else {
        // A second+ copy always gets a LAN SteamID while steam_api underneath still knows
        // the player by its own SteamID: map between them both ways so callbacks (such as
        // UserStatsReceived_t) match GetSteamID().
        (lan_id, real.filter(|&r| r != lan_id), false)
    }
}

/// If our SteamID settled before `ISteamUser` was seen (possible on a second+ copy),
/// finish wiring `steamown` once `steam_api`'s real SteamID can be read.
pub(crate) fn sync_own_id() {
    if LAN.own_checked.load(Ordering::Acquire) {
        return;
    }
    let known = LAN.me.load(Ordering::Relaxed);
    if known == 0 || crate::steam::abi::seen("SteamUser").is_none() {
        return;
    }
    if let Some(game) = real_steam_id() {
        if game != known {
            crate::steam::own::set(known, game);
        }
        LAN.own_checked.store(true, Ordering::Release);
    } else if crate::steam::client_started() {
        LAN.own_checked.store(true, Ordering::Release);
    }
}

/// Our SteamID. The first copy on this PC: one of its own for this PC (derived from
/// PeerParty's identity), so every PC's game sees a different SteamID and account ID
/// even when steam_api gives every player the same one; or, with the game's SteamID
/// kept (`steamid` mode, `own_id_on`), the one steam_api gives. A LAN one for a second
/// copy, and for a dedicated server (which never holds the PC's first slot).
pub fn my_steam_id() -> u64 {
    let known = LAN.me.load(Ordering::Relaxed);
    if known != 0 {
        sync_own_id();
        return known;
    }
    let Some(lan) = net::lan() else { return 0 };
    let first = lan.slot() == 0 && !lan.server();
    let real = real_steam_id();
    let own_id = if first && real.is_some() {
        own_id_on()
    } else {
        false
    };
    let (id, map_from, own) =
        resolve_steam_id(first, lan.server(), own_id, lan_steam_id(lan.me()), real);
    if let Some(game) = map_from {
        // steam_api still knows the player by its own SteamID: what goes to it and comes
        // back from it is mapped (steamown.rs).
        crate::steam::own::set(id, game);
        if own {
            // Saves keyed by SteamID start from a copy of an earlier one of its own for
            // this PC, else steam_api's (saves.rs).
            crate::saves::adopt_steam(id, game, &crate::saves::earlier_own_steam_ids());
        }
    }
    // The first copy waits for the game to fetch its ISteamUser before settling. Once
    // SteamUser is seen and SteamAPI_Init has run, settle anyway if steam_api gave no
    // plausible SteamID when we're assigning this PC's own ID, so presence still publishes.
    let no_real_needed = first
        && own_id_on()
        && crate::steam::abi::seen("SteamUser").is_some()
        && crate::steam::client_started();
    if real.is_some() || !first || no_real_needed {
        LAN.me.store(id, Ordering::Release);
        if real.is_some() {
            LAN.own_checked.store(true, Ordering::Release);
        }
        {
            let mut b = crate::sys::lock(&LAN.book);
            b.mine = id;
            b.dirty = true;
            LAN.book_dirty.store(true, Ordering::Release);
        }
        if !first && !lan.server() {
            // Migrate this copy's own saves from its legacy 0x8000_0000+ LAN SteamID once
            // (skipped under --copy-saves so player 1's save replaces it instead).
            crate::saves::adopt_legacy_steam(id, crate::steam::ids::legacy_lan_steam_id(lan.me()));
            // --copy-saves: saves under this LAN SteamID start from the first copy's: under
            // its own SteamID for this PC when it has one, else (or when that has no
            // save yet) steam_api's.
            let mut mains = Vec::new();
            if own_id_on()
                && let Some(slot0) = crate::saves::first_slot()
            {
                mains.push(lan_steam_id(slot0));
                mains.push(crate::steam::ids::legacy_lan_steam_id(slot0));
            }
            mains.extend(real);
            for main in mains {
                crate::saves::learn(&id.to_string(), &main.to_string());
                crate::saves::learn(&(id as u32).to_string(), &(main as u32).to_string());
            }
        } else if first && no_real_needed && real.is_none() {
            crate::saves::adopt_legacy_steam(id, crate::steam::ids::legacy_lan_steam_id(lan.me()));
        }
        log!(
            "steam-lan our SteamID is {id} ({})",
            if own {
                format!(
                    "this PC's own, account {}; steam_api's is {}",
                    id as u32,
                    real.unwrap_or(0)
                )
            } else if first && real.is_some() {
                "the game's own from steam_api".to_string()
            } else if lan.server() {
                match real {
                    Some(game) => {
                        format!("a LAN one: this is a dedicated server; steam_api's is {game}")
                    }
                    None => "a LAN one: this is a dedicated server".to_string(),
                }
            } else if first && no_real_needed {
                format!(
                    "this PC's own, account {}; steam_api gave no SteamID",
                    id as u32
                )
            } else if let Some(game) = real {
                format!("a LAN one: another copy has this PC's; steam_api's is {game}")
            } else {
                "a LAN one: another copy has this PC's".to_string()
            }
        );
        publish_presence();
    }
    id
}

/// Whether the first copy shows the game a SteamID of its own for this PC:
/// `PEERPARTY_MODE_STEAMID` (the launcher's "Steam player ID" setting, global or per
/// game) `lan` always, `official` never, `auto` (the default) unless the Steam
/// client is in the game, whose SteamIDs are each player's own already.
pub(crate) fn own_id_on() -> bool {
    *IDS.own_id_on.get_or_init(|| {
        let mode = crate::config::HookConfig::global().mode_text("steamid");
        let (on, why) = match mode.as_str() {
            "lan" | "on" | "own" | "1" => (true, "steamid mode lan"),
            "official" | "off" | "game" | "0" => (false, "steamid mode official"),
            _ if steam_client_in_game() => (false, "auto: Steam runs the game"),
            _ => (true, "auto: Steam isn't running the game"),
        };
        log!(
            "steam-lan {} ({why})",
            if on {
                "the game gets a SteamID of its own for this PC"
            } else {
                "the game keeps steam_api's SteamID"
            }
        );
        on
    })
}

/// Whether a steamclient module in the game was loaded from a Steam install (a steam.exe
/// beside it).
pub(crate) fn steam_client_in_game() -> bool {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW};
    ["steamclient64.dll", "steamclient.dll"].iter().any(|n| {
        let w: Vec<u16> = n.encode_utf16().chain(Some(0)).collect();
        // SAFETY: `w` is a NUL-terminated UTF-16 module name.
        let m = unsafe { GetModuleHandleW(w.as_ptr()) };
        if m.is_null() {
            return false;
        }
        let mut buf = [0u16; 1024];
        // SAFETY: `m` is a valid module handle and `buf` holds `buf.len()` `u16` elements.
        let len = unsafe { GetModuleFileNameW(m, buf.as_mut_ptr(), buf.len() as u32) } as usize;
        let slice = buf.get(..len.min(buf.len())).unwrap_or(&buf);
        let path = std::path::PathBuf::from(String::from_utf16_lossy(slice));
        path.parent().is_some_and(|d| d.join("steam.exe").is_file())
    })
}

pub(super) fn real_steam_id() -> Option<u64> {
    let user = crate::steam::abi::seen("SteamUser")?;
    // The flat function where there is one: it returns the SteamID as a plain number,
    // while the C++ method returns a class, whose hidden return pointer not every
    // steam_api build expects in the same place. Some flat APIs without versioned
    // accessors return the class too, through a hidden pointer before `self`.
    if let Some(f) = real("SteamAPI_ISteamUser_GetSteamID") {
        let out = call_flat_id!(f, crate::steam::abi::unwrap(user));
        if plausible_steam_id(out) {
            return Some(out);
        }
    }
    let mut out = 0u64;
    let _ = call_real!(
        user,
        "GetSteamID",
        fn(*mut u64) -> *mut u64,
        std::ptr::null_mut(),
        &mut out
    );
    plausible_steam_id(out).then_some(out)
}

/// An individual account's SteamID: universe 1-4, account type 1, an account id.
pub(super) fn plausible_steam_id(id: u64) -> bool {
    (1..=4).contains(&(id >> 56)) && (id >> 52) & 0xF == 1 && id as u32 != 0
}

/// LAN friends in a stable order.
pub(super) fn lan_friends() -> Vec<(PeerId, String)> {
    let mut v: Vec<(PeerId, String)> = net::lan()
        .map(|l| l.peers())
        .unwrap_or_default()
        .into_iter()
        .filter(|(p, _)| !net::has_live_host(*p))
        .collect();
    v.sort_by_key(|(id, _)| *id);
    v
}

/// The game's Steam app id: `SteamAppId` (the launcher sets it), else `SteamGameId`'s low
/// 24 bits (Steam sets both for a game it starts), else a `steam_appid.txt` in the
/// working folder or beside the exe (where steam_api itself looks). Found once.
pub fn app_id() -> u32 {
    *IDS.app_id.get_or_init(|| {
        let env = |k: &str| {
            std::env::var(k)
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok())
        };
        if let Some(id) = env("SteamAppId").filter(|&id| id != 0) {
            return id as u32;
        }
        if let Some(id) = env("SteamGameId")
            .map(|g| (g & 0xFF_FFFF) as u32)
            .filter(|&id| id != 0)
        {
            return id;
        }
        let mut dirs = Vec::new();
        dirs.extend(std::env::current_dir().ok());
        dirs.extend(
            std::env::current_exe()
                .ok()
                .and_then(|e| e.parent().map(|p| p.to_path_buf())),
        );
        dirs.iter()
            .find_map(|d| {
                appid_in(
                    &crate::util::local_store::read_to_string_bounded(
                        &d.join("steam_appid.txt"),
                        64,
                    )
                    .ok()?,
                )
            })
            .unwrap_or(0)
    })
}

/// The id in a steam_appid.txt's text: its first number.
pub(super) fn appid_in(text: &str) -> Option<u32> {
    let digits: String = text
        .trim_start_matches('\u{feff}')
        .trim()
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse().ok().filter(|&id| id != 0)
}
