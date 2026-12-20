//! The rest of Galaxy's interfaces, answered the way a signed-in Galaxy with no GOG
//! account behind it would: Galaxy's own client isn't signed in under PeerParty, so each of
//! these calls would fail through GetError, which GOG's C# glue throws as an exception
//! (a game may catch its stats one; a failed RequestUserData can make it quit).
//!
//! - IStats: stats and achievements live on disk per game and LAN player
//!   (`%LOCALAPPDATA%\peerparty\galaxy\<game>\<LAN id>\stats.tsv`), written on
//!   `StoreStatsAndAchievements`. Achievements only GOG knows about (names, display
//!   names) are the ones the game touched. Leaderboards fail through their listeners as
//!   if offline. Other LAN players' stats read as zero.
//! - IUtils: no images, no notifications, GOG services "connected"; the overlay is
//!   PeerParty's (visible when it shows, initialized when there's a launcher to show it).
//!   A web page opens in the player's browser.
//! - IApps stays with Galaxy: DLC ownership is never PeerParty's to answer.
//! - IStorage and ICloudStorage: files on disk next to the stats (`storage\`,
//!   `cloud\<container>\`). Shared files fail as if offline.
//! - ITelemetry: events go nowhere and report success.
//! - IChat: a chat room with a LAN player carries messages on LAN channel "galaxy:im".
//! - ICustomNetworking (connections to a game's own servers through GOG): fails at once
//!   through the listener, logged as a gap.
//! - IUser's tokens, tickets and session id, and IFriends' avatars, friend invitations
//!   and FindUser, for LAN players.
//!
//! Every method here has the newest SDK's signature; a slot whose signature differs in
//! an older SDK (`name~args` in galaxyvt.rs) stays with Galaxy.

use peerparty_core::sync::traced::Mutex;
use std::collections::{BTreeMap, HashMap};
use std::ffi::{CString, c_char};
use std::path::PathBuf;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use super::{
    Gid, SIGNED_IN, by_value, c_str, copy_out, friends_list, galaxy_id, gid, lan, later, my_id,
    my_name, name_of, ours, peer_of, real_method, s, targets,
};
use crate::log;
use crate::sys::vtable::vmethod;

/// LAN channel socket for IChat messages: room id (8 bytes LE), then the text.
pub const IM: &str = "galaxy:im";

const USER_STATS_AND_ACHIEVEMENTS_RETRIEVE: &str = "USER_STATS_AND_ACHIEVEMENTS_RETRIEVE";
const STATS_AND_ACHIEVEMENTS_STORE: &str = "STATS_AND_ACHIEVEMENTS_STORE";
const ACHIEVEMENT_CHANGE: &str = "ACHIEVEMENT_CHANGE";
const LEADERBOARDS_RETRIEVE: &str = "LEADERBOARDS_RETRIEVE";
const LEADERBOARD_ENTRIES_RETRIEVE: &str = "LEADERBOARD_ENTRIES_RETRIEVE";
const LEADERBOARD_SCORE_UPDATE: &str = "LEADERBOARD_SCORE_UPDATE_LISTENER";
const LEADERBOARD_RETRIEVE: &str = "LEADERBOARD_RETRIEVE";
const USER_TIME_PLAYED_RETRIEVE: &str = "USER_TIME_PLAYED_RETRIEVE";
const OVERLAY_VISIBILITY_CHANGE: &str = "OVERLAY_VISIBILITY_CHANGE";
const FILE_SHARE: &str = "FILE_SHARE";
const SHARED_FILE_DOWNLOAD: &str = "SHARED_FILE_DOWNLOAD";
const CLOUD_STORAGE_GET_FILE_LIST: &str = "CLOUD_STORAGE_GET_FILE_LIST";
const CLOUD_STORAGE_GET_FILE: &str = "CLOUD_STORAGE_GET_FILE";
const CLOUD_STORAGE_PUT_FILE: &str = "CLOUD_STORAGE_PUT_FILE";
const CLOUD_STORAGE_DELETE_FILE: &str = "CLOUD_STORAGE_DELETE_FILE";
const TELEMETRY_EVENT_SEND: &str = "TELEMETRY_EVENT_SEND_LISTENER";
const CHAT_ROOM_WITH_USER_RETRIEVE: &str = "CHAT_ROOM_WITH_USER_RETRIEVE_LISTENER";
const CHAT_ROOM_MESSAGE_SEND: &str = "CHAT_ROOM_MESSAGE_SEND_LISTENER";
const CHAT_ROOM_MESSAGES: &str = "CHAT_ROOM_MESSAGES_LISTENER";
const CHAT_ROOM_MESSAGES_RETRIEVE: &str = "CHAT_ROOM_MESSAGES_RETRIEVE_LISTENER";
const CONNECTION_OPEN: &str = "CUSTOM_NETWORKING_CONNECTION_OPEN";
const CONNECTION_CLOSE: &str = "CUSTOM_NETWORKING_CONNECTION_CLOSE";
const ENCRYPTED_APP_TICKET_RETRIEVE: &str = "ENCRYPTED_APP_TICKET_RETRIEVE";
const OPERATIONAL_STATE_CHANGE: &str = "OPERATIONAL_STATE_CHANGE";
const PLAYFAB_CREATE_OPENID_CONNECTION: &str = "PLAYFAB_CREATE_OPENID_CONNECTION";
const PLAYFAB_LOGIN_WITH_OPENID_CONNECT: &str = "PLAYFAB_LOGIN_WITH_OPENID_CONNECT";
const FRIEND_INVITATION_SEND: &str = "FRIEND_INVITATION_SEND_LISTENER";
const FRIEND_INVITATION_LIST_RETRIEVE: &str = "FRIEND_INVITATION_LIST_RETRIEVE_LISTENER";
const SENT_FRIEND_INVITATION_LIST_RETRIEVE: &str = "SENT_FRIEND_INVITATION_LIST_RETRIEVE_LISTENER";
const FRIEND_INVITATION_RESPOND_TO: &str = "FRIEND_INVITATION_RESPOND_TO_LISTENER";
const FRIEND_DELETE: &str = "FRIEND_DELETE_LISTENER";
const USER_FIND: &str = "USER_FIND_LISTENER";

// Failure reasons (each listener's own enum).
const STATS_CONNECTION_FAILURE: u32 = 1;
const ENTRIES_CONNECTION_FAILURE: u32 = 2;
const SCORE_CONNECTION_FAILURE: u32 = 2;
const CLOUD_NOT_FOUND: u32 = 3;
const CLOUD_BUFFER_TOO_SMALL: u32 = 7;
const CLOUD_WRITE_FUNC_ERROR: u32 = 8;
const CLOUD_READ_FUNC_ERROR: u32 = 6;
const CLOUD_PUT_CONNECTION_FAILURE: u32 = 5;
const CHAT_CONNECTION_FAILURE: u32 = 2;
const CUSTOM_CONNECTION_FAILURE: u32 = 1;
const USER_NOT_FOUND: u32 = 1;

const OVERLAY_STATE_NOT_SUPPORTED: u32 = 1;
const OVERLAY_STATE_INITIALIZED: u32 = 4;
const GOG_SERVICES_CONNECTED: u32 = 1;

/// Calls the listener given with a call and the global ones of its type, on the game's
/// thread from ProcessData.
fn notify(kind: &'static str, listener: usize, f: impl Fn(usize) + Send + 'static) {
    let to = targets(kind, listener);
    later(move || {
        for l in to {
            f(l);
        }
    });
}

/// A C string for a listener call made later.
fn owned(text: &str) -> CString {
    CString::new(text.replace('\0', "")).unwrap_or_default()
}

fn bytes<'a>(p: *const u8, n: u32) -> &'a [u8] {
    let len = n as usize;
    if p.is_null()
        || len == 0
        || len > MAX_CLOUD_FILE
        || !crate::sys::read::readable(p as usize, len)
    {
        return &[];
    }
    unsafe { crate::sys::ffi::bounded_bytes(p, len, MAX_CLOUD_FILE) }.unwrap_or(&[])
}

fn now() -> u32 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as u32)
}

// ---- on disk ----

/// `%LOCALAPPDATA%\peerparty\galaxy\<exe>\<LAN id>\` (`PEERPARTY_GALAXY_DIR` replaces
/// it, for tests).
fn root() -> Option<PathBuf> {
    use crate::util::local_store;
    if let Some(d) = crate::config::HookConfig::global().galaxy_dir() {
        return Some(d);
    }
    Some(local_store::game_dir("galaxy")?.join(lan()?.me().hex()))
}

/// A name the game gave, kept to one ordinary file (`local_store::file_name`).
fn safe(name: &str) -> Option<String> {
    crate::util::local_store::file_name(name)
}

fn storage_path(name: &str) -> Option<PathBuf> {
    Some(root()?.join("storage").join(safe(name)?))
}

fn cloud_path(container: &str, name: &str) -> Option<PathBuf> {
    Some(
        root()?
            .join("cloud")
            .join(safe(container)?)
            .join(safe(name)?),
    )
}

/// Files in a folder: (name, size, modified), sorted by name.
fn listing(dir: Option<PathBuf>) -> Vec<(String, u32, u32)> {
    let Some(dir) = dir else { return Vec::new() };
    let mut v: Vec<(String, u32, u32)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let m = e.metadata().ok().filter(|m| m.is_file())?;
            let t = m
                .modified()
                .ok()?
                .duration_since(std::time::UNIX_EPOCH)
                .ok()?
                .as_secs() as u32;
            Some((
                e.file_name().to_string_lossy().into_owned(),
                m.len() as u32,
                t,
            ))
        })
        .collect();
    v.sort();
    v
}

fn write_file(path: Option<PathBuf>, data: &[u8]) -> bool {
    let Some(p) = path else { return false };
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    crate::ipc::local_store("GOG Galaxy", &p);
    crate::saves::write_whole(&p, data).is_ok()
}

// ---- state ----

#[derive(Default)]
struct Stats {
    loaded: bool,
    ints: BTreeMap<String, i32>,
    floats: BTreeMap<String, f32>,
    /// Average-rate stats: (count so far, session length so far).
    rates: BTreeMap<String, (f64, f64)>,
    /// Achievements the game touched: unlock time (0: locked).
    achievements: BTreeMap<String, u32>,
    /// Unlocked since the last store: the store tells the achievement listeners.
    unlocked: Vec<String>,
}

#[derive(Default)]
struct Ext {
    stats: Stats,
    cloud_list: Vec<(String, u32, u32, String)>,
    /// Chat rooms with LAN players: room id -> the other player's GalaxyID.
    rooms: HashMap<u64, u64>,
    /// Each room's messages: (message id, sender, send time, text).
    history: HashMap<u64, Vec<(u64, u64, u32, String)>>,
    unread: HashMap<u64, u32>,
    /// The messages GetChatRoomMessageByIndex reads: the last retrieved or received.
    current: Vec<(u64, u64, u32, String)>,
    /// The room those messages are in.
    current_room: u64,
    visit: String,
}

static X: LazyLock<Mutex<Ext>> = LazyLock::new(|| Mutex::new("galaxy.ext.x", Default::default()));
static NEXT_INDEX: AtomicU32 = AtomicU32::new(0);
static NEXT_MESSAGE: AtomicU64 = AtomicU64::new(1);
static SESSION: LazyLock<u64> = LazyLock::new(|| {
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    (t ^ (std::process::id() as u64).rotate_left(32)) | 1
});

fn with_stats<T>(f: impl FnOnce(&mut Stats) -> T) -> T {
    let mut x = crate::galaxy::lock_sdk(&X, "galaxy.ext.x");
    if !x.stats.loaded {
        x.stats.loaded = true;
        load(&mut x.stats);
    }
    f(&mut x.stats)
}

fn load(st: &mut Stats) {
    load_from(root().as_deref(), st);
}

fn load_from(dir: Option<&std::path::Path>, st: &mut Stats) {
    let Some(text) = dir.and_then(|r| std::fs::read_to_string(r.join("stats.tsv")).ok()) else {
        return;
    };
    for line in text.lines() {
        let mut it = line.splitn(3, '\t');
        let (Some(kind), Some(name), Some(value)) = (it.next(), it.next(), it.next()) else {
            continue;
        };
        let name = name.to_string();
        match kind {
            "i" => {
                st.ints.insert(name, value.parse().unwrap_or(0));
            }
            "f" => {
                st.floats.insert(name, value.parse().unwrap_or(0.0));
            }
            "r" => {
                let (c, l) = value.split_once('\t').unwrap_or((value, "0"));
                st.rates
                    .insert(name, (c.parse().unwrap_or(0.0), l.parse().unwrap_or(0.0)));
            }
            "a" => {
                st.achievements.insert(name, value.parse().unwrap_or(0));
            }
            _ => {}
        }
    }
}

fn save(st: &Stats) -> bool {
    save_to(root().as_deref(), st)
}

fn save_to(dir: Option<&std::path::Path>, st: &Stats) -> bool {
    let mut out = String::new();
    let clean = |n: &str| n.replace(['\t', '\n', '\r'], " ");
    for (k, v) in &st.ints {
        out += &format!("i\t{}\t{v}\n", clean(k));
    }
    for (k, v) in &st.floats {
        out += &format!("f\t{}\t{v}\n", clean(k));
    }
    for (k, (c, l)) in &st.rates {
        out += &format!("r\t{}\t{c}\t{l}\n", clean(k));
    }
    for (k, v) in &st.achievements {
        out += &format!("a\t{}\t{v}\n", clean(k));
    }
    write_file(dir.map(|r| r.join("stats.tsv")), out.as_bytes())
}

/// This player (GalaxyID() is 0) or another one.
fn is_me(user: Gid) -> bool {
    let id = gid(user);
    id == 0 || id == my_id()
}

/// Defines a `pub fn $group() -> Vec<(&'static str, usize)>` registration table alongside
/// its `vmethod!` definitions, keeping literal `-> bool` intact for `vmethod!`'s ABI arm.
macro_rules! vtable_group {
    (pub fn $group:ident() { $($body:tt)* }) => {
        vtable_group!(@parse $group [] $($body)*);
    };
    (@parse $group:ident [$($entry:expr,)*]) => {
        pub fn $group() -> Vec<(&'static str, usize)> {
            vec![$($entry,)*]
        }
    };
    (@parse $group:ident [$($entry:expr,)*]
        $slot:literal => ($target:expr); $($rest:tt)*
    ) => {
        vtable_group!(@parse $group [$($entry,)* ($slot, $target),] $($rest)*);
    };
    (@parse $group:ident [$($entry:expr,)*]
        $slot:literal => $target:ident; $($rest:tt)*
    ) => {
        vtable_group!(@parse $group [$($entry,)* ($slot, $target as *const () as usize),] $($rest)*);
    };
    (@parse $group:ident [$($entry:expr,)*]
        $(#[$m:meta])*
        $slot:literal $(| $alias:literal)* fn $name:ident($($a:ident: $t:ty),* $(,)?) -> bool $body:block
        $($rest:tt)*
    ) => {
        vmethod! { $(#[$m])* fn $name($($a: $t),*) -> bool $body }
        vtable_group!(@parse $group
            [$($entry,)* ($slot, $name as *const () as usize), $(($alias, $name as *const () as usize),)*]
            $($rest)*
        );
    };
    (@parse $group:ident [$($entry:expr,)*]
        $(#[$m:meta])*
        $slot:literal $(| $alias:literal)* fn $name:ident($($a:ident: $t:ty),* $(,)?) $(-> $r:ty)? $body:block
        $($rest:tt)*
    ) => {
        vmethod! { $(#[$m])* fn $name($($a: $t),*) $(-> $r)? $body }
        vtable_group!(@parse $group
            [$($entry,)* ($slot, $name as *const () as usize), $(($alias, $name as *const () as usize),)*]
            $($rest)*
        );
    };
}

/// Defines older-SDK `name~N` forwarding shims via `vmethod!`.
macro_rules! legacy_forward {
    () => {};
    ($(#[$m:meta])* fn $name:ident($($a:ident: $t:ty),* $(,)?) $(-> $r:ty)? => $target:ident(..., 0); $($rest:tt)*) => {
        vmethod! {
            $(#[$m])*
            fn $name(this: usize $(, $a: $t)*) $(-> $r)? {
                unsafe { $target(this $(, $a)*, 0) }
            }
        }
        legacy_forward!($($rest)*);
    };
    ($(#[$m:meta])* fn $name:ident($($a:ident: $t:ty),* $(,)?) -> bool => $body:expr; $($rest:tt)*) => {
        vmethod! { $(#[$m])* fn $name($($a: $t),*) -> bool { unsafe { $body } } }
        legacy_forward!($($rest)*);
    };
    ($(#[$m:meta])* fn $name:ident($($a:ident: $t:ty),* $(,)?) $(-> $r:ty)? => $body:expr; $($rest:tt)*) => {
        vmethod! { $(#[$m])* fn $name($($a: $t),*) $(-> $r)? { unsafe { $body } } }
        legacy_forward!($($rest)*);
    };
}

// ---- IStats ----

fn achievement_at(index: u32) -> String {
    with_stats(|st| {
        st.achievements
            .keys()
            .nth(index as usize)
            .cloned()
            .unwrap_or_default()
    })
}

fn stored(listener: usize, reset: bool) {
    let (ok, unlocked) = with_stats(|st| {
        if reset {
            let keep: Vec<String> = st.achievements.keys().cloned().collect();
            *st = Stats {
                loaded: true,
                ..Default::default()
            };
            for k in keep {
                st.achievements.insert(k, 0);
            }
        }
        (save(st), std::mem::take(&mut st.unlocked))
    });
    if !ok {
        log!("galaxy stats: couldn't write them to disk");
    }
    for a in &unlocked {
        log!("galaxy achievement unlocked: {a}");
        crate::ipc::note_notice(peerparty_protocol::ipc::Notice::achievement(a));
    }
    notify(STATS_AND_ACHIEVEMENTS_STORE, listener, |l| {
        virt!(l, 1, fn())
    });
    if !unlocked.is_empty() {
        let names: Vec<CString> = unlocked.iter().map(|a| owned(a)).collect();
        notify(ACHIEVEMENT_CHANGE, 0, move |l| {
            for n in &names {
                virt!(l, 1, fn(*const c_char), n.as_ptr());
            }
        });
    }
}

// Leaderboards live on GOG's servers: every request fails as if offline.

fn leaderboard_gap() {
    crate::log_gap!("galaxy", "leaderboards (answered as offline)");
}

fn entries_failed(name: *const c_char, listener: usize) {
    ours();
    leaderboard_gap();
    let n = owned(&s(name));
    notify(LEADERBOARD_ENTRIES_RETRIEVE, listener, move |l| {
        virt!(
            l,
            2,
            fn(*const c_char, u32),
            n.as_ptr(),
            ENTRIES_CONNECTION_FAILURE
        )
    });
}

fn score_failed(name: *const c_char, score: i32, listener: usize) {
    ours();
    leaderboard_gap();
    let n = owned(&s(name));
    notify(LEADERBOARD_SCORE_UPDATE, listener, move |l| {
        virt!(
            l,
            2,
            fn(*const c_char, i32, u32),
            n.as_ptr(),
            score,
            SCORE_CONNECTION_FAILURE
        )
    });
}

fn leaderboard_failed(name: *const c_char, listener: usize) {
    ours();
    leaderboard_gap();
    let n = owned(&s(name));
    notify(LEADERBOARD_RETRIEVE, listener, move |l| {
        virt!(
            l,
            2,
            fn(*const c_char, u32),
            n.as_ptr(),
            STATS_CONNECTION_FAILURE
        )
    });
}

vtable_group! {
    pub fn stats() {
        "RequestUserStatsAndAchievements~1" => request_stats_1;
        "StoreStatsAndAchievements~0" => store_stats_0;
        "ResetStatsAndAchievements~0" => reset_stats_0;
        "RequestLeaderboards~0" => request_leaderboards_0;
        "RequestLeaderboardEntriesGlobal~3" => entries_global_3;
        "RequestLeaderboardEntriesAroundUser~4" => entries_around_4;
        "RequestLeaderboardEntriesForUsers~3" => entries_for_users_3;
        "SetLeaderboardScore~3" => set_score_3;
        "SetLeaderboardScoreWithDetails~5" => set_score_details_5;
        "FindLeaderboard~1" => find_leaderboard_1;
        "FindOrCreateLeaderboard~4" => find_or_create_leaderboard_4;
        "RequestUserTimePlayed~1" => request_time_played_1;

        "RequestUserStatsAndAchievements" fn request_stats(_this: usize, user: Gid, listener: usize) {
            ours();
            let id = if is_me(user) { my_id() } else { gid(user) };
            with_stats(|_| ());
            notify(USER_STATS_AND_ACHIEVEMENTS_RETRIEVE, listener, move |l| virt!(l, 1, fn(Gid), by_value(&id)));
        }
        "GetStatInt" fn get_stat_int(_this: usize, name: *const c_char, user: Gid) -> i32 {
            ours();
            if !is_me(user) {
                return 0;
            }
            let n = s(name);
            with_stats(|st| st.ints.get(&n).copied().unwrap_or(0))
        }
        "GetStatFloat" fn get_stat_float(_this: usize, name: *const c_char, user: Gid) -> f32 {
            ours();
            if !is_me(user) {
                return 0.0;
            }
            let n = s(name);
            with_stats(|st| {
                st.floats.get(&n).copied().or_else(|| st.rates.get(&n).map(|(c, l)| if *l > 0.0 { (c / l) as f32 } else { 0.0 })).unwrap_or(0.0)
            })
        }
        "SetStatInt" fn set_stat_int(_this: usize, name: *const c_char, value: i32) {
            ours();
            let n = s(name);
            with_stats(|st| st.ints.insert(n, value));
        }
        "SetStatFloat" fn set_stat_float(_this: usize, name: *const c_char, value: f32) {
            ours();
            let n = s(name);
            with_stats(|st| st.floats.insert(n, value));
        }
        "UpdateAvgRateStat" fn update_avg_rate(_this: usize, name: *const c_char, count: f32, length: f64) {
            ours();
            let n = s(name);
            with_stats(|st| {
                let r = st.rates.entry(n).or_insert((0.0, 0.0));
                r.0 += count as f64;
                r.1 += length;
            });
        }
        "GetAchievementsNumber" fn achievements_number(_this: usize) -> u32 { ours(); with_stats(|st| st.achievements.len() as u32) }
        "GetAchievementName" fn achievement_name(_this: usize, index: u32) -> *const c_char { ours(); c_str(&achievement_at(index)) }
        "GetAchievementNameCopy" fn achievement_name_copy(_this: usize, index: u32, buf: *mut c_char, len: u32) {
            ours();
            copy_out(&achievement_at(index), buf, len);
        }
        "GetAchievement" fn get_achievement(_this: usize, name: *const c_char, unlocked: *mut bool, time: *mut u32, user: Gid) {
            ours();
            let n = s(name);
            let t = if is_me(user) { with_stats(|st| *st.achievements.entry(n).or_insert(0)) } else { 0 };
            unsafe {
                if !unlocked.is_null() {
                    *unlocked = t != 0;
                }
                if !time.is_null() {
                    *time = t;
                }
            }
        }
        "SetAchievement" fn set_achievement(_this: usize, name: *const c_char) {
            ours();
            let n = s(name);
            with_stats(|st| {
                let t = st.achievements.entry(n.clone()).or_insert(0);
                if *t == 0 {
                    *t = now().max(1);
                    st.unlocked.push(n);
                }
            });
        }
        "ClearAchievement" fn clear_achievement(_this: usize, name: *const c_char) {
            ours();
            let n = s(name);
            with_stats(|st| {
                st.achievements.insert(n.clone(), 0);
                st.unlocked.retain(|u| *u != n);
            });
        }
        "StoreStatsAndAchievements" fn store_stats(_this: usize, listener: usize) { ours(); stored(listener, false) }
        "ResetStatsAndAchievements" fn reset_stats(_this: usize, listener: usize) { ours(); stored(listener, true) }
        "GetAchievementDisplayName" | "GetLeaderboardDisplayName" fn same_name(_this: usize, name: *const c_char) -> *const c_char { ours(); c_str(&s(name)) }
        "GetAchievementDisplayNameCopy" | "GetLeaderboardDisplayNameCopy" fn same_name_copy(_this: usize, name: *const c_char, buf: *mut c_char, len: u32) { ours(); copy_out(&s(name), buf, len) }
        "GetAchievementDescription" fn empty_for_name(_this: usize, _name: *const c_char) -> *const c_char { ours(); c_str("") }
        "GetAchievementDescriptionCopy" fn empty_for_name_copy(_this: usize, _name: *const c_char, buf: *mut c_char, len: u32) { ours(); copy_out("", buf, len) }
        "IsAchievementVisible" | "IsAchievementVisibleWhileLocked" fn yes_for_name(_this: usize, _name: *const c_char) -> bool { ours(); true }
        "GetLeaderboardSortMethod" | "GetLeaderboardDisplayType" | "GetLeaderboardEntryCount" fn zero_for_name(_this: usize, _name: *const c_char) -> u32 { ours(); 0 }
        "RequestLeaderboards" fn request_leaderboards(_this: usize, listener: usize) {
            ours();
            leaderboard_gap();
            notify(LEADERBOARDS_RETRIEVE, listener, |l| virt!(l, 2, fn(u32), STATS_CONNECTION_FAILURE));
        }
        "RequestLeaderboardEntriesGlobal" fn entries_global(_this: usize, name: *const c_char, _start: u32, _end: u32, listener: usize) { entries_failed(name, listener) }
        "RequestLeaderboardEntriesAroundUser" fn entries_around(_this: usize, name: *const c_char, _before: u32, _after: u32, _user: Gid, listener: usize) { entries_failed(name, listener) }
        "RequestLeaderboardEntriesForUsers" fn entries_for_users(_this: usize, name: *const c_char, _users: *const u64, _count: u32, listener: usize) { entries_failed(name, listener) }
        "GetRequestedLeaderboardEntry" fn requested_entry(_this: usize, _index: u32, rank: *mut u32, score: *mut i32, user: *mut u64) {
            ours();
            unsafe {
                for p in [rank, score as *mut u32] {
                    if !p.is_null() {
                        *p = 0;
                    }
                }
                if !user.is_null() {
                    *user = 0;
                }
            }
        }
        "GetRequestedLeaderboardEntryWithDetails" fn requested_entry_details(_this: usize, index: u32, rank: *mut u32, score: *mut i32, _details: *mut u8, _size: u32, out: *mut u32, user: *mut u64) {
            unsafe { requested_entry(_this, index, rank, score, user) };
            if !out.is_null() {
                unsafe { *out = 0 };
            }
        }
        "SetLeaderboardScore" fn set_score(_this: usize, name: *const c_char, score: i32, _force: bool, listener: usize) { score_failed(name, score, listener) }
        "SetLeaderboardScoreWithDetails" fn set_score_details(_this: usize, name: *const c_char, score: i32, _details: *const u8, _size: u32, _force: bool, listener: usize) {
            score_failed(name, score, listener)
        }
        "FindLeaderboard" fn find_leaderboard(_this: usize, name: *const c_char, listener: usize) { leaderboard_failed(name, listener) }
        "FindOrCreateLeaderboard" fn find_or_create_leaderboard(_this: usize, name: *const c_char, _display: *const c_char, _sort: *const u32, _kind: *const u32, listener: usize) {
            leaderboard_failed(name, listener)
        }
        "RequestUserTimePlayed" fn request_time_played(_this: usize, user: Gid, listener: usize) {
            ours();
            let id = if is_me(user) { my_id() } else { gid(user) };
            notify(USER_TIME_PLAYED_RETRIEVE, listener, move |l| virt!(l, 1, fn(Gid), by_value(&id)));
        }
        "GetUserTimePlayed" fn time_played(_this: usize, _user: Gid) -> u32 { ours(); 0 }
    }
}

// ---- IUtils ----

vtable_group! {
    pub fn utils() {
        // GetNotification's id was a uint32_t before 1.95 and a uint64_t NotificationID after.
        "GetNotification~5" => (if super::sdk() < (1, 95, 0) {
            get_notification_5_u32 as *const () as usize
        } else {
            get_notification_5 as *const () as usize
        });

        "GetImageSize" fn image_size(_this: usize, _id: u32, w: *mut i32, h: *mut i32) {
            ours();
            unsafe {
                if !w.is_null() {
                    *w = 0;
                }
                if !h.is_null() {
                    *h = 0;
                }
            }
        }
        // `unsigned char*` before 1.114.9: the same call.
        "GetImageRGBA" | "GetImageRGBA~3" fn image_rgba(_this: usize, _id: u32, buf: *mut u8, len: u32) {
            ours();
            if !buf.is_null() {
                unsafe { std::ptr::write_bytes(buf, 0, len as usize) };
            }
        }
        "RegisterForNotification" | "DisableOverlayPopups" fn nothing_for_name(_this: usize, _name: *const c_char) { ours(); }
        "GetNotification" fn get_notification(_this: usize, _id: u64, consumable: *mut bool, kind: *mut c_char, klen: u32, _content: *mut u8, _size: u32) -> u32 {
            ours();
            if !consumable.is_null() {
                unsafe { *consumable = false };
            }
            copy_out("", kind, klen);
            0
        }
        "ShowOverlayWithWebPage" fn show_web_page(_this: usize, url: *const c_char) {
            ours();
            let u = s(url);
            if web_url(&u) {
                log!("galaxy: the game opened {u}, in the player's browser");
                open_in_browser(u);
            } else {
                log!("galaxy: the game asked the overlay for {u:?}, not a web page; ignored");
            }
        }
        "IsOverlayVisible" fn overlay_visible(_this: usize) -> bool { ours(); crate::overlay::visible() }
        "GetOverlayState" fn overlay_state(_this: usize) -> u32 {
            ours();
            if crate::ipc::enabled() { OVERLAY_STATE_INITIALIZED } else { OVERLAY_STATE_NOT_SUPPORTED }
        }
        "GetGogServicesConnectionState" fn services_state(_this: usize) -> u32 { ours(); GOG_SERVICES_CONNECTED }
    }
}

/// An http(s) address with nothing a shell could read as more than one: no spaces,
/// quotes or control characters.
fn web_url(u: &str) -> bool {
    let lower = u.to_ascii_lowercase();
    (lower.starts_with("https://") || lower.starts_with("http://"))
        && u.len() > "http://".len()
        && !u
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '"' || c == '\'' || c == '`')
}

/// Opens a web address with the default browser through the shell's URL handler (not a
/// program given the address on its command line), on a thread of its own so the
/// game's thread isn't held while it starts.
fn open_in_browser(url: String) {
    #[link(name = "shell32")]
    unsafe extern "system" {
        fn ShellExecuteW(
            hwnd: usize,
            op: *const u16,
            file: *const u16,
            params: *const u16,
            dir: *const u16,
            show: i32,
        ) -> isize;
    }
    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoInitializeEx(reserved: *const core::ffi::c_void, flags: u32) -> i32;
        fn CoUninitialize();
    }
    const COINIT_APARTMENTTHREADED: u32 = 0x2;
    const COINIT_DISABLE_OLE1DDE: u32 = 0x4;
    const SW_SHOWNORMAL: i32 = 1;
    let wide = |s: &str| {
        s.encode_utf16()
            .chain(std::iter::once(0))
            .collect::<Vec<u16>>()
    };
    let _ = std::thread::Builder::new()
        .name("peerparty-url".into())
        .spawn(move || {
            let (op, file) = (wide("open"), wide(&url));
            unsafe {
                let hr = CoInitializeEx(
                    std::ptr::null(),
                    COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE,
                );
                let r = ShellExecuteW(
                    0,
                    op.as_ptr(),
                    file.as_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    SW_SHOWNORMAL,
                );
                if r <= 32 {
                    log!("galaxy: the browser didn't open {url} (error {r})");
                }
                if hr >= 0 {
                    CoUninitialize();
                }
            }
        });
}

/// PeerParty's overlay showed or hid: Galaxy's overlay visibility listeners hear it.
pub fn overlay_changed(on: bool) {
    if SIGNED_IN.load(Ordering::Relaxed) {
        notify(OVERLAY_VISIBILITY_CHANGE, 0, move |l| {
            virt!(l, 1, fn(bool), on)
        });
    }
}

// ---- IApps ----

/// Nothing: DLC ownership is Galaxy's to answer.
pub fn apps() -> Vec<(&'static str, usize)> {
    Vec::new()
}

// ---- IStorage ----

fn storage_files() -> Vec<(String, u32, u32)> {
    listing(root().map(|r| r.join("storage")))
}

fn storage_entry(name: *const c_char) -> Option<(String, u32, u32)> {
    let n = safe(&s(name))?;
    storage_files().into_iter().find(|(f, ..)| *f == n)
}

fn storage_name_at(index: u32) -> String {
    storage_files()
        .into_iter()
        .nth(index as usize)
        .map(|e| e.0)
        .unwrap_or_default()
}

vtable_group! {
    pub fn storage() {
        "FileShare~1" => file_share_1;
        "DownloadSharedFile~1" => download_shared_1;

        "FileWrite" fn file_write(_this: usize, name: *const c_char, data: *const u8, size: u32) {
            ours();
            let n = s(name);
            if !write_file(storage_path(&n), bytes(data, size)) {
                log!("galaxy FileWrite {n}: couldn't write it");
            }
        }
        "FileRead" fn file_read(_this: usize, name: *const c_char, data: *mut u8, size: u32) -> u32 {
            ours();
            if data.is_null() || size == 0 {
                return 0;
            }
            let Some(got) = storage_path(&s(name)).and_then(|p| std::fs::read(p).ok()) else { return 0 };
            let n = got.len().min(size as usize);
            if n > 0 {
                unsafe { std::ptr::copy_nonoverlapping(got.as_ptr(), data, n) };
            }
            n as u32
        }
        "FileDelete" fn file_delete(_this: usize, name: *const c_char) {
            ours();
            if let Some(p) = storage_path(&s(name)) {
                let _ = std::fs::remove_file(p);
            }
        }
        "FileExists" fn file_exists(_this: usize, name: *const c_char) -> bool { ours(); storage_path(&s(name)).is_some_and(|p| p.is_file()) }
        "GetFileSize" fn file_size(_this: usize, name: *const c_char) -> u32 { ours(); storage_entry(name).map_or(0, |e| e.1) }
        "GetFileTimestamp" fn file_timestamp(_this: usize, name: *const c_char) -> u32 { ours(); storage_entry(name).map_or(0, |e| e.2) }
        "GetFileCount" fn file_count(_this: usize) -> u32 { ours(); storage_files().len() as u32 }
        "GetFileNameByIndex" fn file_name_at(_this: usize, index: u32) -> *const c_char { ours(); c_str(&storage_name_at(index)) }
        "GetFileNameCopyByIndex" fn file_name_copy_at(_this: usize, index: u32, buf: *mut c_char, len: u32) { ours(); copy_out(&storage_name_at(index), buf, len) }
        "FileShare" fn file_share(_this: usize, name: *const c_char, listener: usize) {
            ours();
            crate::log_gap!("galaxy", "FileShare (shared files answered as offline)");
            let n = owned(&s(name));
            notify(FILE_SHARE, listener, move |l| virt!(l, 2, fn(*const c_char, u32), n.as_ptr(), STATS_CONNECTION_FAILURE));
        }
        "DownloadSharedFile" fn download_shared(_this: usize, id: u64, listener: usize) {
            ours();
            crate::log_gap!("galaxy", "DownloadSharedFile (shared files answered as offline)");
            notify(SHARED_FILE_DOWNLOAD, listener, move |l| virt!(l, 2, fn(u64, u32), id, STATS_CONNECTION_FAILURE));
        }
        "GetSharedFileName" fn shared_name(_this: usize, _id: u64) -> *const c_char { ours(); c_str("") }
        "GetSharedFileNameCopy" fn shared_name_copy(_this: usize, _id: u64, buf: *mut c_char, len: u32) { ours(); copy_out("", buf, len) }
        "GetSharedFileSize" fn shared_size(_this: usize, _id: u64) -> u32 { ours(); 0 }
        "GetSharedFileOwner" fn shared_owner(_this: usize, ret: *mut u64, _id: u64) -> *mut u64 {
            ours();
            if !ret.is_null() {
                unsafe { *ret = 0 };
            }
            ret
        }
        "SharedFileRead" fn shared_read(_this: usize, _id: u64, _data: *mut u8, _size: u32, _offset: u32) -> u32 { ours(); 0 }
        "SharedFileClose" fn shared_close(_this: usize, _id: u64) { ours(); }
        "GetDownloadedSharedFileCount" fn downloaded_count(_this: usize) -> u32 { ours(); 0 }
        "GetDownloadedSharedFileByIndex" fn downloaded_at(_this: usize, _index: u32) -> u64 { ours(); 0 }
    }
}

// ---- ICloudStorage ----

type WriteFunc = unsafe extern "C" fn(usize, *const u8, i32) -> i32;
type ReadFunc = unsafe extern "C" fn(usize, *mut u8, i32) -> i32;
type RewindFunc = unsafe extern "C" fn(usize, u32) -> i32;
/// ICloudStorage::ReadPhase.
const CHECKSUM_CALCULATING: u32 = 0;
const UPLOADING: u32 = 1;
/// The most a cloud file read keeps: past it, the read fails.
const MAX_CLOUD_FILE: usize = 200 << 20;

fn cloud_at<T>(index: u32, f: impl FnOnce(&(String, u32, u32, String)) -> T) -> Option<T> {
    crate::galaxy::lock_sdk(&X, "galaxy.ext.x")
        .cloud_list
        .get(index as usize)
        .map(f)
}

fn get_succeeded(container: &str, name: &str, size: u32, listener: usize) {
    let (c, n) = (owned(container), owned(name));
    let id = owned("");
    // Before 1.148.14 the success has four arguments (no savegame id).
    let short = super::sdk() < (1, 148, 14);
    notify(CLOUD_STORAGE_GET_FILE, listener, move |l| {
        if short {
            virt!(
                l,
                1,
                fn(*const c_char, *const c_char, u32, u32),
                c.as_ptr(),
                n.as_ptr(),
                size,
                0
            )
        } else {
            virt!(
                l,
                1,
                fn(*const c_char, *const c_char, u32, u32, *const c_char),
                c.as_ptr(),
                n.as_ptr(),
                size,
                0,
                id.as_ptr()
            )
        }
    });
}

fn get_failed(container: &str, name: &str, reason: u32, listener: usize) {
    let (c, n) = (owned(container), owned(name));
    notify(CLOUD_STORAGE_GET_FILE, listener, move |l| {
        virt!(
            l,
            2,
            fn(*const c_char, *const c_char, u32),
            c.as_ptr(),
            n.as_ptr(),
            reason
        )
    });
}

fn cloud_read(container: &str, name: &str) -> Option<Vec<u8>> {
    std::fs::read(cloud_path(container, name)?).ok()
}

fn put_done(container: &str, name: &str, data: Option<&[u8]>, listener: usize) {
    let ok = data.is_some_and(|d| write_file(cloud_path(container, name), d));
    let (c, n) = (owned(container), owned(name));
    let reason = if data.is_some() {
        CLOUD_PUT_CONNECTION_FAILURE
    } else {
        CLOUD_READ_FUNC_ERROR
    };
    notify(CLOUD_STORAGE_PUT_FILE, listener, move |l| {
        if ok {
            virt!(
                l,
                1,
                fn(*const c_char, *const c_char),
                c.as_ptr(),
                n.as_ptr()
            )
        } else {
            virt!(
                l,
                2,
                fn(*const c_char, *const c_char, u32),
                c.as_ptr(),
                n.as_ptr(),
                reason
            )
        }
    });
}

/// Everything `read` hands out, or None when it fails.
fn read_all(param: usize, read: usize) -> Option<Vec<u8>> {
    if read == 0 {
        return Some(Vec::new());
    }
    let read: ReadFunc = unsafe { std::mem::transmute(read) };
    let mut out = Vec::new();
    let mut chunk = vec![0u8; 64 << 10];
    loop {
        let n = unsafe { read(param, chunk.as_mut_ptr(), chunk.len() as i32) };
        if n < 0 {
            return None;
        }
        if n == 0 {
            return Some(out);
        }
        let take = (n as usize).min(chunk.len());
        if out.len().saturating_add(take) > MAX_CLOUD_FILE {
            return None;
        }
        out.extend_from_slice(&chunk[..take]);
    }
}

/// Rewinds the caller's stream for `phase`; returns true when no rewind callback was
/// supplied or it returned 0 (success per ICloudStorage::RewindFunc).
fn rewind(param: usize, f: usize, phase: u32) -> bool {
    if f == 0 {
        return true;
    }
    let f: RewindFunc = unsafe { std::mem::transmute(f) };
    unsafe { f(param, phase) == 0 }
}

vtable_group! {
    pub fn cloud_storage() {
        // 1.148.6 (metadata keys and values) and 1.148.14 (savegame type and time): one argument fewer.
        "PutFile~7@4" => cloud_put_buffer_7;
        "PutFile~8@5" => cloud_put_func_8;
        // 1.148.x: no expected hash.
        "DeleteFile~3@2" => cloud_delete_3;

        "OpenSavegame" | "CloseSavegame" fn nothing(_this: usize) { ours(); }
        "GetFileList" fn cloud_list(_this: usize, container: *const c_char, listener: usize) {
            ours();
            let c = s(container);
            let files: Vec<(String, u32, u32, String)> = listing(root().zip(safe(&c)).map(|(r, c)| r.join("cloud").join(c)))
                .into_iter()
                .map(|(n, size, t)| {
                    let hash = cloud_path(&c, &n).and_then(|p| std::fs::read(p).ok()).map(|d| crate::util::crypto::md5_hex(&d)).unwrap_or_default();
                    (n, size, t, hash)
                })
                .collect();
            let count = files.len() as u32;
            let used = files.iter().fold(0u32, |a, f| a.saturating_add(f.1));
            crate::galaxy::lock_sdk(&X, "galaxy.ext.x").cloud_list = files;
            // GOG's default quota is 200 MB a game.
            notify(CLOUD_STORAGE_GET_FILE_LIST, listener, move |l| virt!(l, 1, fn(u32, u32, u32), count, 200 << 20, used));
        }
        "GetFileNameByIndex" fn cloud_name_at(_this: usize, index: u32) -> *const c_char { ours(); c_str(&cloud_at(index, |e| e.0.clone()).unwrap_or_default()) }
        "GetFileSizeByIndex" fn cloud_size_at(_this: usize, index: u32) -> u32 { ours(); cloud_at(index, |e| e.1).unwrap_or(0) }
        "GetFileTimestampByIndex" fn cloud_time_at(_this: usize, index: u32) -> u32 { ours(); cloud_at(index, |e| e.2).unwrap_or(0) }
        "GetFileHashByIndex" fn cloud_hash_at(_this: usize, index: u32) -> *const c_char { ours(); c_str(&cloud_at(index, |e| e.3.clone()).unwrap_or_default()) }
        // MSVC puts overloads in reverse order: the buffer forms come first.
        "GetFile~5@4#1" fn cloud_get_buffer(_this: usize, container: *const c_char, name: *const c_char, buf: *mut u8, len: u32, listener: usize) {
            ours();
            let (c, n) = (s(container), s(name));
            match cloud_read(&c, &n) {
                None => get_failed(&c, &n, CLOUD_NOT_FOUND, listener),
                Some(d) if d.len() > len as usize || (!d.is_empty() && buf.is_null()) => {
                    get_failed(&c, &n, CLOUD_BUFFER_TOO_SMALL, listener)
                }
                Some(d) => {
                    if !d.is_empty() {
                        unsafe { std::ptr::copy_nonoverlapping(d.as_ptr(), buf, d.len()) };
                    }
                    get_succeeded(&c, &n, d.len() as u32, listener);
                }
            }
        }
        "GetFile~5@4#2" fn cloud_get_func(_this: usize, container: *const c_char, name: *const c_char, param: usize, write: usize, listener: usize) {
            ours();
            let (c, n) = (s(container), s(name));
            let Some(d) = cloud_read(&c, &n) else { return get_failed(&c, &n, CLOUD_NOT_FOUND, listener) };
            if !d.is_empty() && write == 0 {
                return get_failed(&c, &n, CLOUD_WRITE_FUNC_ERROR, listener);
            }
            if write != 0 {
                let write: WriteFunc = unsafe { std::mem::transmute(write) };
                for chunk in d.chunks(64 << 10) {
                    if unsafe { write(param, chunk.as_ptr(), chunk.len() as i32) } < 0 {
                        return get_failed(&c, &n, CLOUD_WRITE_FUNC_ERROR, listener);
                    }
                }
            }
            get_succeeded(&c, &n, d.len() as u32, listener);
        }
        "GetFileMetadata" fn cloud_metadata(_this: usize, container: *const c_char, name: *const c_char, listener: usize) {
            ours();
            let (c, n) = (s(container), s(name));
            match cloud_path(&c, &n).and_then(|p| std::fs::metadata(p).ok()).filter(|m| m.is_file()) {
                Some(m) => get_succeeded(&c, &n, m.len() as u32, listener),
                None => get_failed(&c, &n, CLOUD_NOT_FOUND, listener),
            }
        }
        "PutFile~8@4" fn cloud_put_buffer(_this: usize, container: *const c_char, name: *const c_char, buf: *const u8, len: u32, listener: usize, _kind: u32, _time: u32, _hash: *const c_char) {
            ours();
            put_done(&s(container), &s(name), Some(bytes(buf, len)), listener);
        }
        "PutFile~9@5" fn cloud_put_func(_this: usize, container: *const c_char, name: *const c_char, param: usize, read: usize, rewind_f: usize, listener: usize, _kind: u32, _time: u32, _hash: *const c_char) {
            ours();
            let data = if rewind(param, rewind_f, UPLOADING) { read_all(param, read) } else { None };
            put_done(&s(container), &s(name), data.as_deref(), listener);
        }
        "CalculateHash~4" fn hash_buffer(_this: usize, buf: *const u8, len: u32, out: *mut c_char, size: u32) {
            ours();
            copy_out(&crate::util::crypto::md5_hex(bytes(buf, len)), out, size);
        }
        "CalculateHash~5" fn hash_func(_this: usize, param: usize, read: usize, rewind_f: usize, out: *mut c_char, size: u32) {
            ours();
            if !rewind(param, rewind_f, CHECKSUM_CALCULATING) {
                copy_out("", out, size);
                return;
            }
            let Some(data) = read_all(param, read) else {
                copy_out("", out, size);
                return;
            };
            copy_out(&crate::util::crypto::md5_hex(&data), out, size);
        }
        "DeleteFile" fn cloud_delete(_this: usize, container: *const c_char, name: *const c_char, listener: usize, _hash: *const c_char) {
            ours();
            let (c, n) = (s(container), s(name));
            let ok = cloud_path(&c, &n).is_some_and(|p| std::fs::remove_file(p).is_ok());
            let (cc, nn) = (owned(&c), owned(&n));
            notify(CLOUD_STORAGE_DELETE_FILE, listener, move |l| {
                if ok {
                    virt!(l, 1, fn(*const c_char, *const c_char), cc.as_ptr(), nn.as_ptr())
                } else {
                    virt!(l, 2, fn(*const c_char, *const c_char, u32), cc.as_ptr(), nn.as_ptr(), CLOUD_NOT_FOUND)
                }
            });
        }
    }
}

// ---- ITelemetry ----

fn visit() -> String {
    let mut x = crate::galaxy::lock_sdk(&X, "galaxy.ext.x");
    if x.visit.is_empty() {
        x.visit = format!("{:016x}", *SESSION ^ now() as u64);
    }
    x.visit.clone()
}

vtable_group! {
    pub fn telemetry() {
        "AddObjectParam" => nothing_for_name;
        "AddArrayParam" => nothing_for_name;
        "CloseParam" => nothing;
        "ClearParams" => nothing;
        "SetSamplingClass" => nothing_for_name;

        "AddStringParam" fn param_2(_this: usize, _name: *const c_char, _value: *const c_char) { ours(); }
        "AddIntParam" fn param_int(_this: usize, _name: *const c_char, _value: i32) { ours(); }
        "AddFloatParam" fn param_float(_this: usize, _name: *const c_char, _value: f64) { ours(); }
        "AddBoolParam" fn param_bool(_this: usize, _name: *const c_char, _value: bool) { ours(); }
        "SendTelemetryEvent" | "SendAnonymousTelemetryEvent" fn send_event(_this: usize, kind: *const c_char, listener: usize) -> u32 {
            ours();
            let index = NEXT_INDEX.fetch_add(1, Ordering::Relaxed);
            let k = owned(&s(kind));
            notify(TELEMETRY_EVENT_SEND, listener, move |l| virt!(l, 1, fn(*const c_char, u32), k.as_ptr(), index));
            index
        }
        "GetVisitID" fn visit_id(_this: usize) -> *const c_char { ours(); c_str(&visit()) }
        "GetVisitIDCopy" fn visit_id_copy(_this: usize, buf: *mut c_char, len: u32) { ours(); copy_out(&visit(), buf, len) }
        "ResetVisitID" fn reset_visit(_this: usize) { ours(); crate::galaxy::lock_sdk(&X, "galaxy.ext.x").visit.clear(); }
    }
}

// ---- IChat ----

/// The same room id on both sides: from the pair of GalaxyIDs, in order.
pub fn room_of(a: u64, b: u64) -> u64 {
    let (lo, hi) = if a < b { (a, b) } else { (b, a) };
    let mut h = peerparty_core::hash::Fnv1a64::new();
    h.write_bytes(&lo.to_le_bytes());
    h.write_bytes(&hi.to_le_bytes());
    h.finish_u64() | 1
}

/// The messages GetChatRoomMessageByIndex reads, set as the listener call telling of
/// them is made: set earlier, a later message the same tick would replace them first.
fn showing(room: u64, msgs: &[(u64, u64, u32, String)]) {
    let mut x = crate::galaxy::lock_sdk(&X, "galaxy.ext.x");
    x.current = msgs.to_vec();
    x.current_room = room;
}

const MAX_CHAT_ROOMS: usize = 256;
const MAX_CHAT_HISTORY: usize = 512;
const MAX_CHAT_BYTES: usize = 16 * 1024;
const MAX_CHAT_PUMP: usize = 64;

fn push_history(x: &mut Ext, room: u64, m: (u64, u64, u32, String)) {
    let hist = x.history.entry(room).or_default();
    if hist.len() >= MAX_CHAT_HISTORY {
        let drop_n = hist.len() - MAX_CHAT_HISTORY + 1;
        hist.drain(..drop_n);
    }
    hist.push(m);
}

fn longest(v: &[(u64, u64, u32, String)]) -> u32 {
    v.iter()
        .map(|m| {
            u32::try_from(m.3.len())
                .unwrap_or(u32::MAX)
                .saturating_add(1)
        })
        .max()
        .unwrap_or(0)
}

vtable_group! {
    pub fn chat() {
        "RequestChatRoomWithUser~1" => chat_room_with_1;
        "RequestChatRoomMessages~3" => chat_messages_3;
        "SendChatRoomMessage~2" => chat_send_2;
        "GetChatRoomMessageByIndex~7" => chat_message_at_room;
        "GetChatRoomMessageByIndex~6" => chat_message_at_6;

        "RequestChatRoomWithUser" fn chat_room_with(_this: usize, user: Gid, listener: usize) {
            ours();
            let id = gid(user);
            if peer_of(id).is_none() || id == my_id() {
                notify(CHAT_ROOM_WITH_USER_RETRIEVE, listener, move |l| virt!(l, 2, fn(Gid, u32), by_value(&id), CHAT_CONNECTION_FAILURE));
                return;
            }
            let room = room_of(my_id(), id);
            crate::galaxy::lock_sdk(&X, "galaxy.ext.x").rooms.insert(room, id);
            notify(CHAT_ROOM_WITH_USER_RETRIEVE, listener, move |l| virt!(l, 1, fn(Gid, u64), by_value(&id), room));
        }
        "RequestChatRoomMessages" fn chat_messages(_this: usize, room: u64, limit: u32, before: u64, listener: usize) {
            ours();
            let msgs = {
                let x = crate::galaxy::lock_sdk(&X, "galaxy.ext.x");
                let all = x.history.get(&room).cloned().unwrap_or_default();
                let upto = if before == 0 { all.len() } else { all.iter().position(|m| m.0 == before).unwrap_or(all.len()) };
                let from = upto.saturating_sub(if limit == 0 { upto } else { limit as usize });
                all[from..upto].to_vec()
            };
            let (count, long) = (msgs.len() as u32, longest(&msgs));
            notify(CHAT_ROOM_MESSAGES_RETRIEVE, listener, move |l| {
                showing(room, &msgs);
                virt!(l, 1, fn(u64, u32, u32), room, count, long)
            });
        }
        "SendChatRoomMessage" fn chat_send(_this: usize, room: u64, msg: *const c_char, listener: usize) -> u32 {
            ours();
            let index = NEXT_INDEX.fetch_add(1, Ordering::Relaxed);
            let text = s(msg);
            let to = crate::galaxy::lock_sdk(&X, "galaxy.ext.x").rooms.get(&room).copied();
            let sent = match (lan(), to.and_then(peer_of)) {
                (Some(lan), Some(peer)) => {
                    let mut packet = room.to_le_bytes().to_vec();
                    packet.extend_from_slice(text.as_bytes());
                    let r = lan.send(peer, IM, 0, &packet, true, true, true);
                    crate::log_throttled!(4, |n| log!("galaxy chat message n={n} to {} -> {r:?}", to.unwrap_or(0)));
                    !matches!(r, peerparty_core::SendResult::Dropped | peerparty_core::SendResult::NoChannel)
                }
                _ => false,
            };
            if !sent {
                notify(CHAT_ROOM_MESSAGE_SEND, listener, move |l| virt!(l, 2, fn(u64, u32, u32), room, index, CHAT_CONNECTION_FAILURE));
                return index;
            }
            let id = NEXT_MESSAGE.fetch_add(1, Ordering::Relaxed);
            let t = now();
            push_history(&mut crate::galaxy::lock_sdk(&X, "galaxy.ext.x"), room, (id, my_id(), t, text));
            notify(CHAT_ROOM_MESSAGE_SEND, listener, move |l| virt!(l, 1, fn(u64, u32, u64, u32), room, index, id, t));
            index
        }
        "GetChatRoomMessageByIndex" fn chat_message_at(_this: usize, index: u32, id: *mut u64, kind: *mut u32, sender: *mut u64, time: *mut u32, buf: *mut c_char, len: u32) -> u32 {
            ours();
            let Some(m) = crate::galaxy::lock_sdk(&X, "galaxy.ext.x").current.get(index as usize).cloned() else { return 0 };
            unsafe {
                if !id.is_null() {
                    *id = m.0;
                }
                if !kind.is_null() {
                    *kind = 1; // CHAT_MESSAGE_TYPE_CHAT_MESSAGE
                }
                if !sender.is_null() {
                    *sender = m.1;
                }
                if !time.is_null() {
                    *time = m.2;
                }
            }
            unsafe { crate::sys::ffi::copy_cstr(buf.cast::<u8>(), len as usize, &m.3) as u32 }
        }
        "GetChatRoomMemberCount" fn chat_member_count(_this: usize, room: u64) -> u32 { ours(); if crate::galaxy::lock_sdk(&X, "galaxy.ext.x").rooms.contains_key(&room) { 2 } else { 0 } }
        "GetChatRoomMemberUserIDByIndex" fn chat_member_at(_this: usize, ret: *mut u64, room: u64, index: u32) -> *mut u64 {
            ours();
            let other = crate::galaxy::lock_sdk(&X, "galaxy.ext.x").rooms.get(&room).copied();
            if !ret.is_null() {
                unsafe {
                    *ret = match (index, other) {
                        (0, Some(_)) => my_id(),
                        (1, Some(o)) => o,
                        _ => 0,
                    }
                };
            }
            ret
        }
        "GetChatRoomUnreadMessageCount" fn chat_unread(_this: usize, room: u64) -> u32 { ours(); crate::galaxy::lock_sdk(&X, "galaxy.ext.x").unread.get(&room).copied().unwrap_or(0) }
        "MarkChatRoomAsRead" fn chat_read(_this: usize, room: u64) { ours(); crate::galaxy::lock_sdk(&X, "galaxy.ext.x").unread.remove(&room); }
    }
}

/// From ProcessData: chat messages LAN players sent us.
pub fn pump() {
    let Some(lan) = lan() else { return };
    for _ in 0..MAX_CHAT_PUMP {
        let Some(p) = lan.receive_where(None, |s| s == IM) else {
            break;
        };
        if p.data.len() < 8 {
            continue;
        }
        let from = galaxy_id(p.peer);
        let room = u64::from_le_bytes(std::array::from_fn(|i| p.data[i]));
        if room != room_of(my_id(), from) {
            log!("galaxy chat message from {from} for a room that isn't ours; dropped");
            continue;
        }
        crate::log_throttled!(4, |n| log!("galaxy chat message n={n} from {from}"));
        let raw = &p.data[8..p.data.len().min(8 + MAX_CHAT_BYTES)];
        let text = String::from_utf8_lossy(raw).into_owned();
        let m = (
            NEXT_MESSAGE.fetch_add(1, Ordering::Relaxed),
            from,
            now(),
            text,
        );
        {
            let mut x = crate::galaxy::lock_sdk(&X, "galaxy.ext.x");
            if !x.rooms.contains_key(&room) && x.rooms.len() >= MAX_CHAT_ROOMS {
                continue;
            }
            x.rooms.insert(room, from);
            push_history(&mut x, room, m.clone());
            let unread = x.unread.entry(room).or_default();
            *unread = unread.saturating_add(1);
        }
        let msgs = vec![m];
        let long = longest(&msgs);
        notify(CHAT_ROOM_MESSAGES, 0, move |l| {
            showing(room, &msgs);
            virt!(l, 1, fn(u64, u32, u32), room, 1, long)
        });
    }
}

// ---- ICustomNetworking ----

vtable_group! {
    pub fn custom_networking() {
        "OpenConnection~1" => open_connection_1;
        "CloseConnection~1" => close_connection_1;

        "OpenConnection" fn open_connection(_this: usize, connect: *const c_char, listener: usize) {
            ours();
            let c = s(connect);
            crate::log::gap("galaxy", &format!("OpenConnection {c} (custom networking through GOG isn't carried; it fails)"));
            let cs = owned(&c);
            notify(CONNECTION_OPEN, listener, move |l| virt!(l, 2, fn(*const c_char, u32), cs.as_ptr(), CUSTOM_CONNECTION_FAILURE));
        }
        "CloseConnection" fn close_connection(_this: usize, id: u64, listener: usize) {
            ours();
            notify(CONNECTION_CLOSE, listener, move |l| virt!(l, 1, fn(u64, u32), id, 0));
        }
        "SendData" fn send_data(_this: usize, _id: u64, _data: *const u8, _size: u32) { ours(); }
        "GetAvailableDataSize" fn available_data(_this: usize, _id: u64) -> u32 { ours(); 0 }
        "PeekData" | "ReadData" fn read_data(_this: usize, _id: u64, _dest: *mut u8, _size: u32) { ours(); }
        "PopData" fn pop_data(_this: usize, _id: u64, _size: u32) { ours(); }
    }
}

// ---- IUser: tokens, tickets, session ----

/// PeerParty's ticket: a local identity string, not a GOG ticket.
fn ticket() -> Vec<u8> {
    format!("peerparty-galaxy-ticket:{}", my_id()).into_bytes()
}

fn b64url(data: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..=c.len() {
            out.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    out
}

fn id_token_for(id: u64, raw_name: &str, t: u64) -> String {
    let header = b64url(br#"{"alg":"none","typ":"JWT"}"#);
    let name: String = raw_name
        .chars()
        .filter(|c| !matches!(c, '"' | '\\') && !c.is_control())
        .collect();
    let body = b64url(
        format!(
            r#"{{"iss":"peerparty","sub":"{id}","name":"{name}","iat":{t},"exp":{}}}"#,
            t + 86400
        )
        .as_bytes(),
    );
    format!("{header}.{body}.")
}

/// Tokens name the player; the ID token is a JWT (unsigned) for games that read its
/// claims.
fn token(kind: &str) -> String {
    let id = my_id();
    match kind {
        "id" => id_token_for(id, &my_name(), now() as u64),
        k => format!("peerparty-{k}-{id}"),
    }
}

vtable_group! {
    pub fn user() {
        "RequestEncryptedAppTicket~2" => request_ticket_2;
        "ReportInvalidAccessToken~1" => report_invalid_token_1;

        "SignOut" fn sign_out(_this: usize) {
            ours();
            if SIGNED_IN.swap(false, Ordering::Relaxed) {
                log!("galaxy signed out");
            }
            notify(OPERATIONAL_STATE_CHANGE, 0, |l| virt!(l, 1, fn(u32), 0));
        }
        "RequestEncryptedAppTicket" fn request_ticket(_this: usize, _data: *const u8, _size: u32, listener: usize) {
            ours();
            notify(ENCRYPTED_APP_TICKET_RETRIEVE, listener, |l| virt!(l, 1, fn()));
        }
        "GetEncryptedAppTicket" fn get_ticket(_this: usize, buf: *mut u8, max: u32, current: *mut u32) {
            ours();
            let t = ticket();
            if !current.is_null() {
                unsafe { *current = t.len() as u32 };
            }
            if !buf.is_null() {
                let n = t.len().min(max as usize);
                if n > 0 {
                    unsafe { std::ptr::copy_nonoverlapping(t.as_ptr(), buf, n) };
                }
            }
        }
        "CreateOpenIDConnection" fn create_openid(_this: usize, _secret: *const c_char, _title: *const c_char, _connection: *const c_char, _ignore_nonce: bool, listener: usize) {
            ours();
            notify(PLAYFAB_CREATE_OPENID_CONNECTION, listener, |l| virt!(l, 1, fn(bool), true));
        }
        "LoginWithOpenIDConnect" fn login_openid(_this: usize, _title: *const c_char, _connection: *const c_char, _token: *const c_char, _create: bool, _request: *const c_char, _secret: *const c_char, listener: usize) {
            ours();
            notify(PLAYFAB_LOGIN_WITH_OPENID_CONNECT, listener, |l| virt!(l, 1, fn()));
        }
        "GetSessionID" fn session_id(_this: usize) -> u64 { ours(); *SESSION }
        "GetAccessToken" fn access_token(_this: usize) -> *const c_char { ours(); c_str(&token("access")) }
        "GetAccessTokenCopy" fn access_token_copy(_this: usize, buf: *mut c_char, len: u32) { ours(); copy_out(&token("access"), buf, len) }
        "GetRefreshToken" fn refresh_token(_this: usize) -> *const c_char { ours(); c_str(&token("refresh")) }
        "GetRefreshTokenCopy" fn refresh_token_copy(_this: usize, buf: *mut c_char, len: u32) { ours(); copy_out(&token("refresh"), buf, len) }
        "GetIDToken" fn id_token(_this: usize) -> *const c_char { ours(); c_str(&token("id")) }
        "GetIDTokenCopy" fn id_token_copy(_this: usize, buf: *mut c_char, len: u32) { ours(); copy_out(&token("id"), buf, len) }
        "ReportInvalidAccessToken" fn report_invalid_token(_this: usize, _token: *const c_char, _info: *const c_char) -> bool { ours(); false }
    }
}

// ---- IFriends: avatars, friend invitations, FindUser ----

static AVATAR_CRITERIA: AtomicU32 = AtomicU32::new(0);

/// A LAN player by name (any case) or GalaxyID.
fn find(spec: &str) -> Option<u64> {
    let spec = spec.trim();
    if let Ok(id) = spec.parse::<u64>()
        && peer_of(id).is_some()
    {
        return Some(id);
    }
    if spec.eq_ignore_ascii_case(&my_name()) {
        return Some(my_id());
    }
    friends_list()
        .into_iter()
        .map(|(p, _)| galaxy_id(p))
        .find(|id| name_of(*id).is_some_and(|n| n.eq_ignore_ascii_case(spec)))
}

vtable_group! {
    pub fn friends() {
        "GetFriendAvatarImageRGBA~4" => avatar_rgba_4;
        "SendFriendInvitation~1" => send_friend_invitation_1;
        "RequestFriendInvitationList~0" => request_invitation_list_0;
        "RequestSentFriendInvitationList~0" => request_sent_invitation_list_0;
        "RespondToFriendInvitation~2" => respond_to_invitation_2;
        "DeleteFriend~1" => delete_friend_1;
        "FindUser~1" => find_user_1;

        "GetDefaultAvatarCriteria" fn default_avatar_criteria(_this: usize) -> u32 { ours(); AVATAR_CRITERIA.load(Ordering::Relaxed) }
        // A uint32_t before the AvatarCriteria enum: the same call.
        "SetDefaultAvatarCriteria" | "SetDefaultAvatarCriteria~1" fn set_default_avatar_criteria(_this: usize, c: u32) { ours(); AVATAR_CRITERIA.store(c, Ordering::Relaxed) }
        "GetFriendAvatarUrl" fn avatar_url(this: usize, user: Gid, kind: u32) -> *const c_char {
            if peer_of(gid(user)).is_some() {
                ours();
                return c_str("");
            }
            real!(this, "GetFriendAvatarUrl", fn(Gid, u32) -> *const c_char, c_str(""), user, kind)
        }
        "GetFriendAvatarUrlCopy" fn avatar_url_copy(this: usize, user: Gid, kind: u32, buf: *mut c_char, len: u32) {
            if peer_of(gid(user)).is_some() {
                ours();
                return copy_out("", buf, len);
            }
            real!(this, "GetFriendAvatarUrlCopy", fn(Gid, u32, *mut c_char, u32) -> (), (), user, kind, buf, len)
        }
        "GetFriendAvatarImageRGBA" fn avatar_rgba(this: usize, user: Gid, kind: u32, buf: *mut u8, len: u32) {
            if peer_of(gid(user)).is_some() {
                ours();
                if !buf.is_null() {
                    unsafe { std::ptr::write_bytes(buf, 0, len as usize) };
                }
                return;
            }
            real!(this, "GetFriendAvatarImageRGBA", fn(Gid, u32, *mut u8, u32) -> (), (), user, kind, buf, len)
        }
        // LAN players are friends already; GOG friend invitations have nothing to do.
        "SendFriendInvitation" fn send_friend_invitation(_this: usize, user: Gid, listener: usize) {
            ours();
            let id = gid(user);
            notify(FRIEND_INVITATION_SEND, listener, move |l| virt!(l, 1, fn(Gid), by_value(&id)));
        }
        "RequestFriendInvitationList" fn request_invitation_list(_this: usize, listener: usize) { ours(); notify(FRIEND_INVITATION_LIST_RETRIEVE, listener, |l| virt!(l, 1, fn())) }
        "RequestSentFriendInvitationList" fn request_sent_invitation_list(_this: usize, listener: usize) { ours(); notify(SENT_FRIEND_INVITATION_LIST_RETRIEVE, listener, |l| virt!(l, 1, fn())) }
        "GetFriendInvitationCount" fn invitation_count(_this: usize) -> u32 { ours(); 0 }
        "GetFriendInvitationByIndex" fn invitation_at(_this: usize, _index: u32, user: *mut u64, time: *mut u32) {
            ours();
            unsafe {
                if !user.is_null() {
                    *user = 0;
                }
                if !time.is_null() {
                    *time = 0;
                }
            }
        }
        "RespondToFriendInvitation" fn respond_to_invitation(_this: usize, user: Gid, accept: bool, listener: usize) {
            ours();
            let id = gid(user);
            notify(FRIEND_INVITATION_RESPOND_TO, listener, move |l| virt!(l, 1, fn(Gid, bool), by_value(&id), accept));
        }
        "DeleteFriend" fn delete_friend(_this: usize, user: Gid, listener: usize) {
            ours();
            let id = gid(user);
            notify(FRIEND_DELETE, listener, move |l| virt!(l, 1, fn(Gid), by_value(&id)));
        }
        "FindUser" fn find_user(_this: usize, spec: *const c_char, listener: usize) {
            ours();
            let sp = s(spec);
            let found = find(&sp);
            let cs = owned(&sp);
            notify(USER_FIND, listener, move |l| match found {
                Some(id) => virt!(l, 1, fn(*const c_char, Gid), cs.as_ptr(), by_value(&id)),
                None => virt!(l, 2, fn(*const c_char, u32), cs.as_ptr(), USER_NOT_FOUND),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_web_addresses_open_a_browser() {
        assert!(web_url("https://www.gog.com/game/x?a=1&b=2"));
        assert!(web_url("HTTP://example.com"));
        assert!(!web_url("file:///C:/Windows/System32/calc.exe"));
        assert!(!web_url("https://a.com\" /select,C:/x"));
        assert!(!web_url("https://a.com x"));
        assert!(!web_url("http://"));
    }

    #[test]
    fn chat_rooms_are_the_same_on_both_sides() {
        assert_eq!(room_of(5, 9), room_of(9, 5));
        assert_ne!(room_of(5, 9), room_of(5, 10));
        assert_eq!(room_of(1, 2) & 1, 1);
    }

    #[test]
    fn id_tokens_are_jwts() {
        assert_eq!(b64url(b"Man"), "TWFu");
        assert_eq!(b64url(b"Ma"), "TWE");
        assert_eq!(b64url(b"M"), "TQ");
        let t = token("id");
        assert_eq!(t.matches('.').count(), 2);

        let clean = id_token_for(42, "P1\n\r\t\"\\x\x07", 1_000);
        let expected_body =
            b64url(br#"{"iss":"peerparty","sub":"42","name":"P1x","iat":1000,"exp":87400}"#);
        let parts: Vec<&str> = clean.split('.').collect();
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[1], expected_body);
        assert_eq!(parts[2], "");
    }

    #[test]
    fn stats_round_trip_through_their_file() {
        let dir =
            std::env::temp_dir().join(format!("peerparty-galaxy-stats-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut st = Stats {
            loaded: true,
            ..Default::default()
        };
        st.ints.insert("kills".into(), 7);
        st.floats.insert("distance".into(), 1.5);
        st.rates.insert("rate".into(), (3.0, 2.0));
        st.achievements.insert("first blood".into(), 1234);
        st.achievements.insert("locked".into(), 0);
        assert!(save_to(Some(&dir), &st));
        let mut back = Stats::default();
        load_from(Some(&dir), &mut back);
        assert_eq!(back.ints, st.ints);
        assert_eq!(back.floats, st.floats);
        assert_eq!(back.rates, st.rates);
        assert_eq!(back.achievements, st.achievements);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn names_stay_one_path_component() {
        assert_eq!(safe("../save.dat").as_deref(), Some(".._save.dat"));
        assert_eq!(safe("a\\b:c").as_deref(), Some("a_b_c"));
        assert_eq!(safe(".."), None);
        assert_eq!(safe(""), None);
    }

    #[test]
    fn push_history_caps_at_max_and_longest_computes_nul_length() {
        let mut x = Ext::default();
        assert_eq!(longest(&[]), 0);

        for i in 0..(MAX_CHAT_HISTORY as u64 + 10) {
            push_history(&mut x, 7, (i, 1, 0, format!("msg-{i}")));
        }
        let hist = x.history.get(&7).expect("history present");
        assert_eq!(hist.len(), MAX_CHAT_HISTORY);
        assert_eq!(hist.first().unwrap().0, 10);
        assert_eq!(hist.last().unwrap().0, MAX_CHAT_HISTORY as u64 + 9);

        let sample = vec![(1, 1, 0, "hi".into()), (2, 1, 0, "hello world".into())];
        assert_eq!(longest(&sample), 12);
    }

    #[test]
    fn bytes_helper_handles_null_and_zero_len() {
        let data = [1u8, 2, 3, 4];
        assert!(bytes(std::ptr::null(), 10).is_empty());
        assert!(bytes(data.as_ptr(), 0).is_empty());
        assert_eq!(bytes(data.as_ptr(), 4), &[1, 2, 3, 4]);
    }

    #[test]
    fn web_url_rejects_control_chars_quotes_and_other_schemes() {
        assert!(!web_url("javascript:alert(1)"));
        assert!(!web_url("ftp://example.com"));
        assert!(!web_url("https://example.com/'test'"));
        assert!(!web_url("https://example.com/`cmd`"));
        assert!(!web_url("https://example.com/\nfoo"));
        assert!(!web_url("https://example.com/\tfoo"));
        assert!(!web_url("https://example.com/\x07"));
    }

    #[test]
    fn chat_message_at_returns_zero_for_null_or_empty_buffer() {
        showing(99, &[(10, 42, 123, "hello".into())]);
        let (mut id, mut kind, mut sender, mut time) = (0u64, 0u32, 0u64, 0u32);
        let n = unsafe {
            chat_message_at(
                0,
                0,
                &mut id,
                &mut kind,
                &mut sender,
                &mut time,
                std::ptr::null_mut(),
                16,
            )
        };
        assert_eq!(n, 0);
        assert_eq!((id, kind, sender, time), (10, 1, 42, 123));

        let mut buf = [0 as c_char; 16];
        let n = unsafe {
            chat_message_at(
                0,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                buf.as_mut_ptr(),
                0,
            )
        };
        assert_eq!(n, 0);

        let n = unsafe {
            chat_message_at(
                0,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                buf.as_mut_ptr(),
                buf.len() as u32,
            )
        };
        assert_eq!(n, 5);

        showing(100, &[(11, 42, 456, "日本語".into())]);
        let mut utf8 = [0x7F as c_char; 6];
        let n = unsafe {
            chat_message_at(
                0,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                utf8.as_mut_ptr(),
                utf8.len() as u32,
            )
        };
        assert_eq!(n, 3);
        let raw: Vec<u8> = utf8.iter().map(|&b| b as u8).collect();
        assert_eq!(std::str::from_utf8(&raw[..n as usize]), Ok("日"));
        assert_eq!(raw[n as usize], 0);
    }
}

// ---- older SDKs' shapes ----
//
// Before per-call listeners (1.125 to 1.139, by interface) these calls had no listener
// argument, and some had fewer others: the same call, its result going to the global
// listeners, which were all those SDKs had.

legacy_forward! {
    fn request_stats_1(user: Gid) => request_stats(..., 0);
    fn store_stats_0() => store_stats(..., 0);
    fn reset_stats_0() => reset_stats(..., 0);
    fn request_leaderboards_0() => request_leaderboards(..., 0);
    fn entries_global_3(name: *const c_char, start: u32, end: u32) => entries_global(..., 0);
    fn entries_around_4(name: *const c_char, before: u32, after: u32, user: Gid) => entries_around(..., 0);
    fn entries_for_users_3(name: *const c_char, users: *const u64, count: u32) => entries_for_users(..., 0);
    fn set_score_3(name: *const c_char, score: i32, force: bool) => set_score(..., 0);
    fn set_score_details_5(name: *const c_char, score: i32, details: *const u8, size: u32, force: bool) => set_score_details(..., 0);
    fn find_leaderboard_1(name: *const c_char) => find_leaderboard(..., 0);
    /// The sort method and display type went by reference in 1.70 and by value from
    /// 1.72: pointer-sized either way, and not read.
    fn find_or_create_leaderboard_4(this: usize, name: *const c_char, display: *const c_char, _sort: usize, _kind: usize) => find_or_create_leaderboard(this, name, display, std::ptr::null(), std::ptr::null(), 0);
    fn request_time_played_1(user: Gid) => request_time_played(..., 0);

    /// 1.95 to 1.128: no "consumable" flag.
    fn get_notification_5(this: usize, id: u64, kind: *mut c_char, klen: u32, content: *mut u8, size: u32) -> u32 => get_notification(this, id, std::ptr::null_mut(), kind, klen, content, size);
    /// Before 1.95: a uint32_t id too.
    fn get_notification_5_u32(this: usize, id: u32, kind: *mut c_char, klen: u32, content: *mut u8, size: u32) -> u32 => get_notification(this, id as u64, std::ptr::null_mut(), kind, klen, content, size);

    fn file_share_1(name: *const c_char) => file_share(..., 0);
    fn download_shared_1(id: u64) => download_shared(..., 0);

    fn chat_room_with_1(user: Gid) => chat_room_with(..., 0);
    fn chat_messages_3(room: u64, limit: u32, before: u64) => chat_messages(..., 0);
    fn chat_send_2(room: u64, msg: *const c_char) -> u32 => chat_send(..., 0);
    /// 1.104.4 to 1.109: no message type.
    fn chat_message_at_6(this: usize, index: u32, id: *mut u64, sender: *mut u64, time: *mut u32, buf: *mut c_char, len: u32) -> u32 => chat_message_at(this, index, id, std::ptr::null_mut(), sender, time, buf, len);

    fn open_connection_1(connect: *const c_char) => open_connection(..., 0);
    fn close_connection_1(id: u64) => close_connection(..., 0);

    fn request_ticket_2(data: *const u8, size: u32) => request_ticket(..., 0);
    fn report_invalid_token_1(this: usize, token: *const c_char) -> bool => report_invalid_token(this, token, std::ptr::null()) != 0;

    fn send_friend_invitation_1(user: Gid) => send_friend_invitation(..., 0);
    fn request_invitation_list_0() => request_invitation_list(..., 0);
    fn request_sent_invitation_list_0() => request_sent_invitation_list(..., 0);
    fn respond_to_invitation_2(user: Gid, accept: bool) => respond_to_invitation(..., 0);
    fn delete_friend_1(user: Gid) => delete_friend(..., 0);
    fn find_user_1(spec: *const c_char) => find_user(..., 0);

    fn cloud_put_buffer_7(this: usize, container: *const c_char, name: *const c_char, buf: *const u8, len: u32, listener: usize, _a: usize, _b: usize) => cloud_put_buffer(this, container, name, buf, len, listener, 0, 0, std::ptr::null());
    fn cloud_put_func_8(this: usize, container: *const c_char, name: *const c_char, param: usize, read: usize, rewind_f: usize, listener: usize, _a: usize, _b: usize) => cloud_put_func(this, container, name, param, read, rewind_f, listener, 0, 0, std::ptr::null());
    fn cloud_delete_3(this: usize, container: *const c_char, name: *const c_char, listener: usize) => cloud_delete(this, container, name, listener, std::ptr::null());
}

vmethod! {
    /// 1.104.3: the room first, no message type.
    fn chat_message_at_room(
        this: usize,
        index: u32,
        room: *mut u64,
        id: *mut u64,
        sender: *mut u64,
        time: *mut u32,
        buf: *mut c_char,
        len: u32,
    ) -> u32 {
        if !room.is_null() {
            unsafe { *room = crate::galaxy::lock_sdk(&X, "galaxy.ext.x").current_room };
        }
        unsafe { chat_message_at(this, index, id, std::ptr::null_mut(), sender, time, buf, len) }
    }
}

vmethod! {
    /// `unsigned char*` before 1.114.9. A player who isn't on the LAN is Galaxy's, in
    /// this SDK's shape.
    fn avatar_rgba_4(this: usize, user: Gid, kind: u32, buf: *mut u8, len: u32) {
        if peer_of(gid(user)).is_none() {
            return real!(this, "GetFriendAvatarImageRGBA~4", fn(Gid, u32, *mut u8, u32) -> (), (), user, kind, buf, len);
        }
        unsafe { avatar_rgba(this, user, kind, buf, len) }
    }
}
