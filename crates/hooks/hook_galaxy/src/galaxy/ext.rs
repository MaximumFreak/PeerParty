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
//! an older SDK (`name~args` in vt.rs) stays with Galaxy.

use peerparty_core::sync::traced::Mutex;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ffi::{CString, c_char};
use std::fmt::Write;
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

/// The most a cloud file read keeps: past it, the read fails.
const MAX_CLOUD_FILE: usize = 200 << 20;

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
    // SAFETY: `p` was checked non-null, readable, and `len <= MAX_CLOUD_FILE` above.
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

#[derive(Default, Clone)]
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
    history: HashMap<u64, VecDeque<(u64, u64, u32, String)>>,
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
    let loaded = crate::galaxy::lock_sdk(&X, "galaxy.ext.x").stats.loaded;
    if !loaded {
        let mut initial = Stats {
            loaded: true,
            ..Default::default()
        };
        load(&mut initial);
        let mut x = crate::galaxy::lock_sdk(&X, "galaxy.ext.x");
        if !x.stats.loaded {
            x.stats = initial;
        }
        return f(&mut x.stats);
    }
    let mut x = crate::galaxy::lock_sdk(&X, "galaxy.ext.x");
    f(&mut x.stats)
}

fn load(st: &mut Stats) {
    load_from(root().as_deref(), st);
}

const MAX_STATS_FILE_BYTES: u64 = 1024 * 1024;

fn load_from(dir: Option<&std::path::Path>, st: &mut Stats) {
    let Some(bytes) = dir.and_then(|r| {
        crate::util::local_store::read_bounded(&r.join("stats.tsv"), MAX_STATS_FILE_BYTES).ok()
    }) else {
        return;
    };
    let text = String::from_utf8_lossy(&bytes);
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
        let _ = writeln!(out, "i\t{}\t{v}", clean(k));
    }
    for (k, v) in &st.floats {
        let _ = writeln!(out, "f\t{}\t{v}", clean(k));
    }
    for (k, (c, l)) in &st.rates {
        let _ = writeln!(out, "r\t{}\t{c}\t{l}", clean(k));
    }
    for (k, v) in &st.achievements {
        let _ = writeln!(out, "a\t{}\t{v}", clean(k));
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
                // SAFETY: forwards caller arguments verbatim to the target vmethod with global listener 0.
                unsafe { $target(this $(, $a)*, 0) }
            }
        }
        legacy_forward!($($rest)*);
    };
    ($(#[$m:meta])* fn $name:ident($($a:ident: $t:ty),* $(,)?) -> bool => $body:expr; $($rest:tt)*) => {
        vmethod! {
            $(#[$m])*
            fn $name($($a: $t),*) -> bool {
                // SAFETY: forwards caller arguments verbatim to the target vmethod.
                unsafe { $body }
            }
        }
        legacy_forward!($($rest)*);
    };
    ($(#[$m:meta])* fn $name:ident($($a:ident: $t:ty),* $(,)?) $(-> $r:ty)? => $body:expr; $($rest:tt)*) => {
        vmethod! {
            $(#[$m])*
            fn $name($($a: $t),*) $(-> $r)? {
                // SAFETY: forwards caller arguments verbatim to the target vmethod.
                unsafe { $body }
            }
        }
        legacy_forward!($($rest)*);
    };
}

// ---- IApps ----

/// Nothing: DLC ownership is Galaxy's to answer.
pub fn apps() -> Vec<(&'static str, usize)> {
    Vec::new()
}

mod chat;
mod cloud;
mod social;
mod stats;
#[cfg(test)]
mod tests;
mod utils;

pub use chat::{chat, custom_networking, pump};
pub use cloud::{cloud_storage, storage, telemetry};
pub use social::{friends, user};
pub use stats::stats;
pub use utils::{overlay_changed, utils};
