//! One SteamID for the game, whatever it asks.
//!
//! With a SteamID of its own for this PC (steamlan's `own_id_on`), PeerParty answers the
//! game's own questions with it (`GetSteamID`, lobby members, P2P identities, persona
//! names), but steam_api underneath still knows the player by the SteamID it gives. So
//! without more, the game would meet both: stats requested for "its" SteamID would be
//! for a stranger as far as steam_api knows, and a callback naming the player
//! (`UserStatsReceived_t`, `PersonaStateChange_t`, `AvatarImageLoaded_t`...) would name
//! someone the game isn't. This module maps between the two where they cross:
//!
//! - **Into steam_api**: SteamIDs and account ids PeerParty passes on (the friends
//!   functions in steamlan.rs) and the flat functions that take one (`ISteamUserStats`'
//!   per-user stats, achievements and leaderboard entries, `ISteamUGC`'s per-user
//!   queries) get steam_api's for ours.
//! - **Out of steam_api**: every callback and call result it delivers, whichever way the
//!   game dispatches (`ManualDispatch_GetNextCallback`, `GetAPICallResult`, or the
//!   `CCallbackBase` objects of classic dispatch), has steam_api's SteamID swapped for
//!   ours wherever it appears as 8 bytes, as do the flat functions that return one
//!   (`ISteamApps::GetAppOwner`, a leaderboard entry's user). A SteamID's 8 bytes are
//!   distinctive (universe and account type in the top byte), so this is safe on any
//!   payload; a bare account id isn't, and isn't swapped on the way out.
//!
//! Classic dispatch calls the game's objects directly, so each registered object gets a
//! copy of its class's vtable (one per class) whose two `Run` slots swap and then call the
//! class's own; the copy keeps the RTTI pointer before it and every other slot as it was.
//!
//! A native game calling `ISteamUserStats`, `ISteamApps` or `ISteamUGC` through their
//! C++ interfaces gets the same: those interfaces are stand-ins (steamobj.rs) whose
//! methods here map the SteamID and call the real object's. Not covered: SteamIDs inside
//! other structs those return. `PEERPARTY_SKIP=steamown` turns all of this off.

use peerparty_core::sync::{RwLock, traced};
use std::collections::{HashMap, HashSet};
use std::ffi::c_char;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::log;
use crate::steam::obj::{call_real, unwrap};
use crate::sys::pe::Export;
use crate::sys::vtable::vmethod;
use crate::sys::win::{executable, readable, writable};

fn init_copies() -> traced::Mutex<HashMap<usize, usize>> {
    traced::Mutex::new("steam.own.copies", HashMap::new())
}

fn init_ours() -> traced::Mutex<HashSet<usize>> {
    traced::Mutex::new("steam.own.ours", HashSet::new())
}

/// Consolidated runtime state for SteamID swapping and callback vtable wrapping.
///
/// # Lock ordering
/// 1. `copies` (`steam.own.copies`) -> `ours` (`steam.own.ours`): `wrap()` holds `copies`
///    while inserting a newly cloned vtable into `ours`. Never acquire `copies` while
///    holding `ours`.
/// 2. `real` (`RwLock`): independent leaf lock written once when `steam_api` loads and
///    read lock-free of the mutexes on swapped flat calls.
/// 3. `own` and `steam`: lock-free `AtomicU64` pair.
struct OwnState {
    /// The SteamID the game is shown, and steam_api's for the same player; 0 while unset.
    own: AtomicU64,
    steam: AtomicU64,
    /// Original vtable -> PeerParty's copy (its slot 0).
    copies: LazyLock<traced::Mutex<HashMap<usize, usize>>>,
    ours: LazyLock<traced::Mutex<HashSet<usize>>>,
    /// Written when steam_api loads, read on every swapped call: a read lock, so calls from
    /// several game threads never wait on each other.
    real: LazyLock<RwLock<HashMap<String, usize>>>,
}

impl OwnState {
    const fn new() -> Self {
        Self {
            own: AtomicU64::new(0),
            steam: AtomicU64::new(0),
            copies: LazyLock::new(init_copies),
            ours: LazyLock::new(init_ours),
            real: LazyLock::new(RwLock::default),
        }
    }
}

static STATE: OwnState = OwnState::new();

/// The game is shown `own`; steam_api knows the player as `steam`.
pub fn set(own: u64, steam: u64) {
    if own == steam || own == 0 || steam == 0 || crate::net::skip("steamown") {
        return;
    }
    STATE.steam.store(steam, Ordering::SeqCst);
    if STATE.own.swap(own, Ordering::SeqCst) != own {
        log!(
            "steamown: steam_api's SteamID {steam} is {own} to the game, both ways (calls in, callbacks out)"
        );
    }
}

fn pair() -> Option<(u64, u64)> {
    let mut own = STATE.own.load(Ordering::Acquire);
    if own == 0 {
        crate::steam::lan::sync_own_id();
        own = STATE.own.load(Ordering::Acquire);
    }
    (own != 0).then(|| (own, STATE.steam.load(Ordering::Acquire)))
}

/// A SteamID the game passes, as steam_api knows it.
pub fn to_steam(id: u64) -> u64 {
    match pair() {
        Some((own, steam)) if id == own => steam,
        _ => id,
    }
}

/// A SteamID from steam_api, as the game knows it.
pub fn to_game(id: u64) -> u64 {
    match pair() {
        Some((own, steam)) if id == steam => own,
        _ => id,
    }
}

/// An account id the game passes (ours is distinctive: the top bit set), as steam_api
/// knows it.
fn account_to_steam(acc: u32) -> u32 {
    match pair() {
        Some((own, steam)) if acc == own as u32 => steam as u32,
        _ => acc,
    }
}

/// Swaps steam_api's SteamID for ours wherever it appears as 8 little-endian bytes.
pub fn rewrite(data: &mut [u8]) -> usize {
    let Some((own, steam)) = pair() else { return 0 };
    let (from, to) = (steam.to_le_bytes(), own.to_le_bytes());
    let mut n = 0;
    let mut i = 0;
    while i + 8 <= data.len() {
        if data[i..i + 8] == from {
            data[i..i + 8].copy_from_slice(&to);
            n += 1;
            i += 8;
        } else {
            i += 1;
        }
    }
    n
}

/// As `rewrite`, on memory steam_api handed out, if it's writable.
///
/// # Safety
/// `p` must point to `len` bytes, or be checked unusable here.
pub unsafe fn rewrite_raw(p: *mut u8, len: usize) -> usize {
    if pair().is_none() || !(8..=1 << 20).contains(&len) || !writable(p as usize, len) {
        return 0;
    }
    // SAFETY: `writable(p, len)` succeeded above and `bounded_bytes_mut` caps length at 1 MiB.
    let Some(slice) = (unsafe { crate::sys::ffi::bounded_bytes_mut(p, len, 1 << 20) }) else {
        return 0;
    };
    let n = rewrite(slice);
    if n > 0 {
        crate::log_throttled!(4, |k| log!(
            "steamown: steam_api's SteamID swapped for ours in a callback ({n}x, n={k})"
        ));
    }
    n
}

// ---- classic dispatch ----

const W: usize = size_of::<usize>();
/// Upper bound on slots copied from a callback subclass's vtable; copying stops earlier
/// as soon as a slot past `CCallbackBase`'s three isn't an executable code pointer.
const MAX_SLOTS: usize = 256;

/// Whether registered callback objects get the swapping vtable: in a game started through PeerParty, unless
/// the game keeps steam_api's SteamID (`steamlan::own_id_on`: `steamid` mode official,
/// or auto with Valve's Steam client in the game), or `PEERPARTY_SKIP=steamown`. The
/// same decision as the calls' swap, so `steamid` mode lan swaps classic callbacks too,
/// with the Steam client loaded. A game whose SteamID turns out to be kept anyway only
/// pays a check per callback.
fn wrap_wanted() -> bool {
    crate::net::enabled()
        && !crate::net::skip("steamown")
        && (crate::steam::lan::own_id_on()
            || crate::window::session_slot().is_some_and(|s| s != 0)
            || crate::net::lan().is_some_and(|l| l.slot() != 0 && !l.server())
            || std::env::var_os(peerparty_protocol::env::MULTI_INSTANCE).is_some())
}

/// A `CCallbackBase` the game registers (a callback, or a call result): from now on
/// steam_api's runs of it go through `run`/`run_result` here.
///
/// # Safety
/// `obj` is the object the game passed to `SteamAPI_RegisterCallback`/`RegisterCallResult`.
pub unsafe fn wrap(obj: usize) {
    if obj == 0 || !wrap_wanted() || !readable(obj, W) {
        return;
    }
    // SAFETY: `readable(obj, W)` verified the vtable pointer word is readable.
    let vtable = unsafe { *(obj as *const usize) };
    if vtable == 0 || crate::sys::lock(&STATE.ours).contains(&vtable) {
        return;
    }
    let copy = {
        let mut copies = crate::steam::lock_sdk(&STATE.copies, "steam.own.copies");
        match copies.get(&vtable) {
            Some(c) => *c,
            None => {
                let Some(c) = copy_vtable(vtable) else { return };
                copies.insert(vtable, c);
                crate::sys::lock(&STATE.ours).insert(c);
                c
            }
        }
    };
    if writable(obj, W) {
        // SAFETY: `writable(obj, W)` verified the vtable pointer word is writable.
        unsafe { *(obj as *mut usize) = copy };
    }
}

/// [original vtable, its RTTI pointer, slots...]: returns the address of slot 0.
fn copy_vtable(vtable: usize) -> Option<usize> {
    if !readable(vtable, 3 * W) {
        return None;
    }
    let rtti = vtable
        .checked_sub(W)
        .filter(|&a| readable(a, W))
        .map_or(0, |a| {
            // SAFETY: `readable(a, W)` verified the RTTI pointer slot is readable.
            unsafe { *(a as *const usize) }
        });
    let mut v = vec![vtable, rtti];
    for i in 0..MAX_SLOTS {
        let Some(at) = vtable.checked_add(i * W) else {
            break;
        };
        if !readable(at, W) {
            break;
        }
        // SAFETY: `readable(at, W)` verified the vtable slot is readable.
        let slot = unsafe { *(at as *const usize) };
        // Always keep CCallbackBase's three slots; stop copying subclass virtuals once
        // the table leaves executable code pointers.
        if i >= 3 && !executable(slot) {
            break;
        }
        v.push(slot);
    }
    // Need the 2 header entries plus all 3 CCallbackBase slots before rewriting slots 0 and 1.
    if v.len() < 5 {
        return None;
    }
    // MSVC puts the two Run overloads in reverse declaration order: the call result's
    // first, then the callback's (steam.rs `deliver_registered`).
    v[2] = run_result as *const () as usize;
    v[3] = run as *const () as usize;
    let leaked: &'static mut [usize] = Box::leak(v.into_boxed_slice());
    Some(leaked.as_ptr() as usize + 2 * W)
}

/// The class's own vtable, behind PeerParty's copy in `this`.
unsafe fn original(this: usize) -> usize {
    // SAFETY: Caller guarantees `this` points to an object wrapped by `copy_vtable`.
    unsafe {
        let copy = *(this as *const usize);
        *((copy - 2 * W) as *const usize)
    }
}

/// Returns `obj`'s original `CCallbackBase` vtable, unwrapping PeerParty's `steamown`
/// copy if `wrap(obj)` replaced it. Used by `steam-lan`'s own callback delivery so
/// PeerParty-synthesized callbacks (which legitimately carry another player's real SteamID,
/// such as Player 1 joining Player 2's lobby) are never rewritten into this copy's ID.
///
/// # Safety
/// `obj` must point to a live `CCallbackBase` with a readable vtable pointer.
pub unsafe fn original_vtable(obj: usize) -> usize {
    // SAFETY: Caller guarantees `obj` has a readable vtable pointer.
    let vt = unsafe { *(obj as *const usize) };
    if vt != 0 && crate::sys::lock(&STATE.ours).contains(&vt) {
        // SAFETY: `vt` is in `STATE.ours`, so it was allocated by `copy_vtable` with the original vtable at `vt - 2 * W`.
        unsafe { *((vt - 2 * W) as *const usize) }
    } else {
        vt
    }
}

/// `GetCallbackSizeBytes`, slot 2.
unsafe fn param_size(this: usize, vtable: usize) -> usize {
    // SAFETY: `vtable` is a valid `CCallbackBase` vtable with slot 2 readable.
    let f = unsafe { *((vtable + 2 * W) as *const usize) };
    crate::steam::obj::call_vmethod!(f, this, fn() -> i32).max(0) as usize
}

vmethod! {
    /// `Run(void* param)`.
    fn run(this: usize, param: *mut u8) {
        // SAFETY: `this` is a wrapped `CCallbackBase` object.
        let vtable = unsafe { original(this) };
        if pair().is_some() {
            // SAFETY: `param` points to `param_size(this, vtable)` bytes; `rewrite_raw` checks writability.
            unsafe { rewrite_raw(param, param_size(this, vtable)) };
        }
        // SAFETY: `vtable` is the original `CCallbackBase` vtable with slot 1 readable.
        let f = unsafe { *((vtable + W) as *const usize) };
        crate::steam::obj::call_vmethod!(f, this, fn(*mut u8), param)
    }
}

vmethod! {
    /// `Run(void* param, bool io_failure, SteamAPICall_t call)`.
    fn run_result(this: usize, param: *mut u8, failed: bool, call: u64) {
        // SAFETY: `this` is a wrapped `CCallbackBase` object.
        let vtable = unsafe { original(this) };
        if pair().is_some() && !failed {
            // SAFETY: `param` points to `param_size(this, vtable)` bytes; `rewrite_raw` checks writability.
            unsafe { rewrite_raw(param, param_size(this, vtable)) };
        }
        // SAFETY: `vtable` is the original `CCallbackBase` vtable with slot 0 readable.
        let f = unsafe { *(vtable as *const usize) };
        crate::steam::obj::call_vmethod!(f, this, fn(*mut u8, bool, u64), param, failed, call)
    }
}

// ---- flat functions ----

const FLAT: &[&str] = &[
    "SteamAPI_ISteamUserStats_RequestUserStats",
    "SteamAPI_ISteamUserStats_GetUserStatInt32",
    "SteamAPI_ISteamUserStats_GetUserStatFloat",
    "SteamAPI_ISteamUserStats_GetUserAchievement",
    "SteamAPI_ISteamUserStats_GetUserAchievementAndUnlockTime",
    "SteamAPI_ISteamUserStats_DownloadLeaderboardEntriesForUsers",
    "SteamAPI_ISteamUserStats_GetDownloadedLeaderboardEntry",
    "SteamAPI_ISteamApps_GetAppOwner",
    "SteamAPI_ISteamApps_GetLaunchCommandLine",
    "SteamAPI_ISteamUGC_CreateQueryUserUGCRequest",
];

/// steam_api's exports: the real flat functions this module stands in front of.
pub fn note(exports: &[Export]) {
    let mut real = STATE.real.write();
    for e in exports {
        if FLAT.contains(&e.name.as_str()) {
            real.insert(e.name.clone(), e.addr as usize);
        }
    }
}

fn real(name: &str) -> Option<usize> {
    STATE.real.read().get(name).copied()
}

/// PeerParty's stand-in for flat function `name`, if it maps SteamIDs or guards output buffers.
pub fn resolve(name: &str) -> Option<usize> {
    real(name)?;
    if name == "SteamAPI_ISteamApps_GetLaunchCommandLine" {
        return Some(get_launch_command_line as *const () as usize);
    }
    if crate::net::skip("steamown") {
        return None;
    }
    let f: usize = match name {
        "SteamAPI_ISteamUserStats_RequestUserStats" => request_user_stats as *const () as usize,
        "SteamAPI_ISteamUserStats_GetUserStatInt32" => get_user_stat_i32 as *const () as usize,
        "SteamAPI_ISteamUserStats_GetUserStatFloat" => get_user_stat_f32 as *const () as usize,
        "SteamAPI_ISteamUserStats_GetUserAchievement" => get_user_achievement as *const () as usize,
        "SteamAPI_ISteamUserStats_GetUserAchievementAndUnlockTime" => {
            get_user_achievement_time as *const () as usize
        }
        "SteamAPI_ISteamUserStats_DownloadLeaderboardEntriesForUsers" => {
            download_entries_for_users as *const () as usize
        }
        "SteamAPI_ISteamUserStats_GetDownloadedLeaderboardEntry" => {
            get_downloaded_entry as *const () as usize
        }
        "SteamAPI_ISteamApps_GetAppOwner" => {
            if crate::steam::obj::flat_returns_class() {
                get_app_owner_old as *const () as usize
            } else {
                get_app_owner as *const () as usize
            }
        }
        "SteamAPI_ISteamUGC_CreateQueryUserUGCRequest" => {
            create_query_user_ugc as *const () as usize
        }
        _ => return None,
    };
    Some(f)
}

/// Calls steam_api's flat function: `this` first, the real object (a C++ stand-in's
/// methods below would map the SteamID again).
macro_rules! flat {
    ($name:literal, fn(usize $(, $t:ty)*) -> $r:ty, $default:expr, $this:expr $(, $arg:expr)*) => {
        match real($name) {
            Some(f) => {
                // SAFETY: `f` is the resolved `steam_api` export matching the declared `extern "C"` signature.
                let f: unsafe extern "C" fn(usize $(, $t)*) -> $r = unsafe { std::mem::transmute(f) };
                // SAFETY: Caller passes the real unwrapped interface pointer and matching FFI arguments.
                unsafe { f(unwrap($this) $(, $arg)*) }
            }
            None => $default,
        }
    };
}

macro_rules! flat_user_stats {
    ($( $fn:ident($($a:ident: $t:ty),* $(,)?) -> $r:ty = $default:expr => $export:literal; )*) => {
        $(
            crate::sys::ffi::ffi_fn! {
                unsafe extern "C" fn $fn(this: usize, id: u64 $(, $a: $t)*) -> $r {
                    flat!($export, fn(usize, u64 $(, $t)*) -> $r, $default, this, to_steam(id) $(, $a)*)
                }
            }
        )*
    };
}

flat_user_stats! {
    request_user_stats() -> u64 = 0 => "SteamAPI_ISteamUserStats_RequestUserStats";
    get_user_stat_i32(name: *const c_char, out: *mut i32) -> bool = false => "SteamAPI_ISteamUserStats_GetUserStatInt32";
    get_user_stat_f32(name: *const c_char, out: *mut f32) -> bool = false => "SteamAPI_ISteamUserStats_GetUserStatFloat";
    get_user_achievement(name: *const c_char, out: *mut bool) -> bool = false => "SteamAPI_ISteamUserStats_GetUserAchievement";
    get_user_achievement_time(name: *const c_char, out: *mut bool, time: *mut u32) -> bool = false => "SteamAPI_ISteamUserStats_GetUserAchievementAndUnlockTime";
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn download_entries_for_users(this: usize, board: u64, ids: *mut u64, n: i32) -> u64 {
        let mut mapped: Vec<u64> = if ids.is_null() || n <= 0 {
            Vec::new()
        } else {
            // SAFETY: `read_unaligned_vec` rejects null pointers and bounds the read to `10_000` elements.
            let Some(raw) = (unsafe { crate::sys::ffi::read_unaligned_vec(ids, n as usize, 10_000) }) else {
                return 0;
            };
            raw.into_iter().map(to_steam).collect()
        };
        let p = if mapped.is_empty() { ids } else { mapped.as_mut_ptr() };
        flat!("SteamAPI_ISteamUserStats_DownloadLeaderboardEntriesForUsers", fn(usize, u64, *mut u64, i32) -> u64, 0, this, board, p, n)
    }
}

crate::sys::ffi::ffi_fn! {
    /// `LeaderboardEntry_t` starts with the entry's CSteamID.
    unsafe extern "C" fn get_downloaded_entry(this: usize, entries: u64, index: i32, entry: *mut u64, details: *mut i32, max: i32) -> bool {
        let ok = flat!(
            "SteamAPI_ISteamUserStats_GetDownloadedLeaderboardEntry",
            fn(usize, u64, i32, *mut u64, *mut i32, i32) -> bool,
            false,
            this,
            entries,
            index,
            entry,
            details,
            max
        );
        if ok && !entry.is_null() {
            // SAFETY: Non-null `entry` points to a populated `LeaderboardEntry_t` whose leading field is `CSteamID`.
            unsafe { entry.write_unaligned(to_game(entry.read_unaligned())) };
        }
        ok
    }
}

/// Ensures `ISteamApps::GetLaunchCommandLine`'s output buffer is always NUL-terminated.
/// Managed wrappers (such as Steamworks.NET) allocate an uninitialized buffer and decode
/// it whenever the return value isn't -1, so an underlying client that returns 0 without
/// writing a NUL byte hands the game heap garbage as launch arguments.
///
/// # Safety
/// If `out` is non-null and `max > 0`, `out` must be writable for `max` bytes.
unsafe fn sanitize_launch_command_line(
    out: *mut c_char,
    max: i32,
    call: impl FnOnce() -> i32,
) -> i32 {
    if !out.is_null() && max > 0 {
        // SAFETY: Caller guarantees non-null `out` is writable for `max > 0` bytes.
        unsafe { *out = 0 };
    }
    let ret = call();
    if !out.is_null() && max > 0 {
        if ret <= 0 {
            // SAFETY: Caller guarantees non-null `out` is writable for `max > 0` bytes.
            unsafe { *out = 0 };
        } else if let Some(slice) =
            // SAFETY: `bounded_bytes_mut` checks non-null and caps length at 1 MiB within caller's `max` bytes.
            unsafe {
                crate::sys::ffi::bounded_bytes_mut(out.cast::<u8>(), max as usize, 1 << 20)
            }
            && !slice.is_empty()
            && !slice.contains(&0)
        {
            let last = slice.len() - 1;
            slice[last] = 0;
        }
    }
    ret
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn get_launch_command_line(this: usize, out: *mut c_char, max: i32) -> i32 {
        let call = || flat!("SteamAPI_ISteamApps_GetLaunchCommandLine", fn(usize, *mut c_char, i32) -> i32, 0, this, out, max);
        // SAFETY: `out` and `max` come directly from the caller's `GetLaunchCommandLine` invocation.
        unsafe { sanitize_launch_command_line(out, max, call) }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn get_app_owner_old(out: *mut u64, this: usize) -> *mut u64 {
        // SAFETY: Forwards the caller's interface pointer to `get_app_owner`.
        let id = unsafe { get_app_owner(this) };
        if !out.is_null() {
            // SAFETY: Non-null `out` is the caller's hidden `CSteamID` return slot.
            unsafe { out.write_unaligned(id) };
        }
        out
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn get_app_owner(this: usize) -> u64 {
        let raw = match real("SteamAPI_ISteamApps_GetAppOwner") {
            Some(f) => crate::steam::obj::call_flat_id!(f, unwrap(this)),
            None => 0,
        };
        let id = to_game(raw);
        crate::log_throttled!(3, |_| log!("steamown: GetAppOwner is {raw} from steam_api, {id} to the game"));
        id
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn create_query_user_ugc(this: usize, account: u32, list: i32, matching: i32, sort: i32, creator: u32, consumer: u32, page: u32) -> u64 {
        flat!(
            "SteamAPI_ISteamUGC_CreateQueryUserUGCRequest",
            fn(usize, u32, i32, i32, i32, u32, u32, u32) -> u64,
            0,
            this,
            account_to_steam(account),
            list,
            matching,
            sort,
            creator,
            consumer,
            page
        )
    }
}

// ---- the C++ interfaces (steamobj.rs's stand-ins): the same, on the real object ----

/// ISteamUserStats' methods that take or give a SteamID. GetUserStat's two overloads
/// (int32 and float: one slot each, `@N`, steamobj.rs) take the same arguments but for
/// the pointer, so each is mapped the same way to its own slot.
pub fn user_stats() -> Vec<(&'static str, usize)> {
    if crate::net::skip("steamown") {
        return Vec::new();
    }
    vec![
        (
            "RequestUserStats",
            v_request_user_stats as *const () as usize,
        ),
        ("GetUserStat~3@0", v_get_user_stat_0 as *const () as usize),
        ("GetUserStat~3@1", v_get_user_stat_1 as *const () as usize),
        (
            "GetUserAchievement",
            v_get_user_achievement as *const () as usize,
        ),
        (
            "GetUserAchievementAndUnlockTime",
            v_get_user_achievement_time as *const () as usize,
        ),
        (
            "DownloadLeaderboardEntriesForUsers",
            v_download_entries_for_users as *const () as usize,
        ),
        (
            "GetDownloadedLeaderboardEntry",
            v_get_downloaded_entry as *const () as usize,
        ),
    ]
}

pub fn apps() -> Vec<(&'static str, usize)> {
    let mut out = vec![(
        "GetLaunchCommandLine",
        v_get_launch_command_line as *const () as usize,
    )];
    if !crate::net::skip("steamown") {
        out.push(("GetAppOwner", v_get_app_owner as *const () as usize));
    }
    out
}

pub fn ugc() -> Vec<(&'static str, usize)> {
    if crate::net::skip("steamown") {
        return Vec::new();
    }
    vec![(
        "CreateQueryUserUGCRequest",
        v_create_query_user_ugc as *const () as usize,
    )]
}

vmethod! {
    fn v_request_user_stats(this: usize, id: u64) -> u64 {
        call_real!(this, "RequestUserStats", fn(u64) -> u64, 0, to_steam(id))
    }
}

vmethod! {
    fn v_get_user_stat_0(this: usize, id: u64, name: *const c_char, out: *mut u8) -> bool {
        call_real!(this, "GetUserStat~3@0", fn(u64, *const c_char, *mut u8) -> bool, false, to_steam(id), name, out)
    }
}

vmethod! {
    fn v_get_user_stat_1(this: usize, id: u64, name: *const c_char, out: *mut u8) -> bool {
        call_real!(this, "GetUserStat~3@1", fn(u64, *const c_char, *mut u8) -> bool, false, to_steam(id), name, out)
    }
}

vmethod! {
    fn v_get_user_achievement(this: usize, id: u64, name: *const c_char, out: *mut bool) -> bool {
        call_real!(this, "GetUserAchievement", fn(u64, *const c_char, *mut bool) -> bool, false, to_steam(id), name, out)
    }
}

vmethod! {
    fn v_get_user_achievement_time(this: usize, id: u64, name: *const c_char, out: *mut bool, time: *mut u32) -> bool {
        call_real!(
            this,
            "GetUserAchievementAndUnlockTime",
            fn(u64, *const c_char, *mut bool, *mut u32) -> bool,
            false,
            to_steam(id),
            name,
            out,
            time
        )
    }
}

vmethod! {
    fn v_download_entries_for_users(this: usize, board: u64, ids: *mut u64, n: i32) -> u64 {
        let mut mapped: Vec<u64> = if ids.is_null() || n <= 0 {
            Vec::new()
        } else {
            // SAFETY: `read_unaligned_vec` rejects null pointers and bounds the read to `10_000` elements.
            let Some(raw) = (unsafe { crate::sys::ffi::read_unaligned_vec(ids, n as usize, 10_000) }) else {
                return 0;
            };
            raw.into_iter().map(to_steam).collect()
        };
        let p = if mapped.is_empty() { ids } else { mapped.as_mut_ptr() };
        call_real!(this, "DownloadLeaderboardEntriesForUsers", fn(u64, *mut u64, i32) -> u64, 0, board, p, n)
    }
}

vmethod! {
    fn v_get_downloaded_entry(this: usize, entries: u64, index: i32, entry: *mut u64, details: *mut i32, max: i32) -> bool {
        let ok = call_real!(
            this,
            "GetDownloadedLeaderboardEntry",
            fn(u64, i32, *mut u64, *mut i32, i32) -> bool,
            false,
            entries,
            index,
            entry,
            details,
            max
        );
        if ok && !entry.is_null() {
            // SAFETY: Non-null `entry` points to a populated `LeaderboardEntry_t` whose leading field is `CSteamID`.
            unsafe { entry.write_unaligned(to_game(entry.read_unaligned())) };
        }
        ok
    }
}

vmethod! {
    /// Ensures `GetLaunchCommandLine` always NUL-terminates the caller's buffer.
    fn v_get_launch_command_line(this: usize, out: *mut c_char, max: i32) -> i32 {
        let call = || call_real!(this, "GetLaunchCommandLine", fn(*mut c_char, i32) -> i32, 0, out, max);
        // SAFETY: `out` and `max` come directly from the caller's `GetLaunchCommandLine` invocation.
        unsafe { sanitize_launch_command_line(out, max, call) }
    }
}

vmethod! {
    /// Returns a CSteamID: through the hidden pointer after `this`.
    fn v_get_app_owner(this: usize, ret: *mut u64) -> *mut u64 {
        let r = call_real!(this, "GetAppOwner", fn(*mut u64) -> *mut u64, std::ptr::null_mut(), ret);
        let r = if r.is_null() && !ret.is_null() {
            // SAFETY: Non-null `ret` is the caller's hidden `CSteamID` return slot.
            unsafe { ret.write_unaligned(0) };
            ret
        } else {
            r
        };
        if !r.is_null() {
            // SAFETY: Non-null `r` points to the returned `CSteamID` slot.
            unsafe { r.write_unaligned(to_game(r.read_unaligned())) };
        }
        r
    }
}

vmethod! {
    fn v_create_query_user_ugc(this: usize, account: u32, list: i32, matching: i32, sort: i32, creator: u32, consumer: u32, page: u32) -> u64 {
        call_real!(
            this,
            "CreateQueryUserUGCRequest",
            fn(u32, i32, i32, i32, u32, u32, u32) -> u64,
            0,
            account_to_steam(account),
            list,
            matching,
            sort,
            creator,
            consumer,
            page
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use peerparty_core::sync::Mutex;

    /// The tests share the one mapping.
    static ONE: Mutex<()> = Mutex::new(());

    #[test]
    fn swaps_only_whole_steamids_and_maps_both_ways() {
        let _one = crate::sys::lock(&ONE);
        let own = 0x0110_0001_8000_0042u64;
        let steam = 0x0110_0001_0000_1234u64;
        STATE.own.store(0, Ordering::SeqCst);
        assert_eq!(to_steam(own), own);
        let mut cb = [0u8; 24];
        cb[..8].copy_from_slice(&480u64.to_le_bytes());
        cb[12..20].copy_from_slice(&steam.to_le_bytes());
        assert_eq!(rewrite(&mut cb.clone()), 0);
        STATE.steam.store(steam, Ordering::SeqCst);
        STATE.own.store(own, Ordering::SeqCst);
        assert_eq!(to_steam(own), steam);
        assert_eq!(to_game(steam), own);
        assert_eq!(to_steam(12345), 12345);
        assert_eq!(account_to_steam(own as u32), 0x1234);
        assert_eq!(account_to_steam(0x1234), 0x1234);
        // UserStatsReceived_t-like: the SteamID at an unaligned offset is found; a bare
        // account id (0x1234) elsewhere is left alone.
        cb[4..8].copy_from_slice(&0x1234u32.to_le_bytes());
        assert_eq!(rewrite(&mut cb), 1);
        assert_eq!(u64::from_le_bytes(cb[12..20].try_into().unwrap()), own);
        assert_eq!(u32::from_le_bytes(cb[4..8].try_into().unwrap()), 0x1234);
        STATE.own.store(0, Ordering::SeqCst);
    }

    vmethod! {
        fn test_run_result(this: usize, param: *mut u8, _failed: bool, _call: u64) {
            // SAFETY: Test passes a valid `[usize; 2]` object and a non-empty `param` buffer.
            unsafe { *(this as *mut usize).add(1) = 100 + *param as usize };
        }
    }
    vmethod! {
        fn test_run(this: usize, param: *mut u8) {
            // SAFETY: Test passes a valid `[usize; 2]` object and a 16-byte `param` buffer.
            unsafe { *(this as *mut usize).add(1) = *(param.add(8)) as usize };
        }
    }
    vmethod! {
        fn test_size(_this: usize) -> i32 { 16 }
    }
    vmethod! {
        fn test_extra(_this: usize) -> i32 { 42 }
    }

    #[test]
    fn copy_vtable_preserves_subclass_slots_beyond_16() {
        // RTTI slot (0), 3 CCallbackBase slots, 21 subclass virtual slots (24 total),
        // then a non-executable sentinel (0) marking the end of the vtable.
        let mut raw = vec![
            0usize,
            test_run_result as *const () as usize,
            test_run as *const () as usize,
            test_size as *const () as usize,
        ];
        raw.extend(std::iter::repeat_n(test_extra as *const () as usize, 21));
        raw.push(0usize);
        let vt = raw.as_ptr() as usize + W;
        let copy = copy_vtable(vt).unwrap();
        // SAFETY: `copy_vtable` preserves all 24 slots, so slot 23 is readable.
        let slot23 = unsafe { *((copy + 23 * W) as *const usize) };
        assert_eq!(slot23, test_extra as *const () as usize);
        assert_eq!(crate::steam::obj::call_vmethod!(slot23, 0, fn() -> i32), 42);
    }

    #[test]
    fn a_wrapped_callback_object_sees_the_games_steamid() {
        let _one = crate::sys::lock(&ONE);
        let own = 0x0110_0001_8000_0077u64;
        let steam = 0x0110_0001_0000_4321u64;
        // A CCallbackBase: vtable [run result, run, size], then a field the test reads.
        let vt: &'static [usize] = Box::leak(Box::new([
            0usize,
            test_run_result as *const () as usize,
            test_run as *const () as usize,
            test_size as *const () as usize,
        ]));
        let mut obj = Box::new([vt.as_ptr() as usize + W, 0usize]);
        let p = obj.as_mut_ptr() as usize;
        let copy = copy_vtable(vt.as_ptr() as usize + W).unwrap();
        // SAFETY: `p` points to the live `[usize; 2]` test object.
        unsafe { *(p as *mut usize) = copy };
        STATE.steam.store(steam, Ordering::SeqCst);
        STATE.own.store(own, Ordering::SeqCst);
        let mut param = [0u8; 16];
        param[..8].copy_from_slice(&steam.to_le_bytes());
        param[8] = 7;
        // SAFETY: `p` has the copied vtable and `param` holds 16 writable bytes.
        unsafe { run(p, param.as_mut_ptr()) };
        assert_eq!(u64::from_le_bytes(param[..8].try_into().unwrap()), own);
        assert_eq!(obj[1], 7);
        // SAFETY: `p` has the copied vtable and `param` holds 16 writable bytes.
        unsafe { run_result(p, param.as_mut_ptr(), false, 1) };
        assert_eq!(obj[1], 100 + (own as u8) as usize);

        // Registering `copy` in `OURS` lets `original_vtable` unwrap it so `steam-lan`
        // callback delivery bypasses `steamown` and preserves another player's real SteamID.
        crate::sys::lock(&STATE.ours).insert(copy);
        let orig_vt = vt.as_ptr() as usize + W;
        // SAFETY: `p` points to the live test object with a readable vtable pointer.
        assert_eq!(unsafe { original_vtable(p) }, orig_vt);
        let mut lan_param = [0u8; 16];
        lan_param[..8].copy_from_slice(&steam.to_le_bytes());
        lan_param[8] = 9;
        // SAFETY: `original_vtable(p)` is the live `vt` slice with slot 1 readable.
        let slot = unsafe { *((original_vtable(p) + W) as *const usize) };
        crate::steam::obj::call_vmethod!(slot, p, fn(*mut u8), lan_param.as_mut_ptr());
        assert_eq!(
            u64::from_le_bytes(lan_param[..8].try_into().unwrap()),
            steam,
            "steam-lan callback delivered via original_vtable must not rewrite peer's SteamID"
        );
        assert_eq!(obj[1], 9);
        crate::sys::lock(&STATE.ours).remove(&copy);
        assert_eq!(
            // SAFETY: `p` points to the live test object with a readable vtable pointer.
            unsafe { original_vtable(p) },
            copy,
            "unwrapped vtable returned unchanged"
        );
        STATE.own.store(0, Ordering::SeqCst);
    }

    #[test]
    fn launch_command_line_is_always_nul_terminated() {
        // Underlying client returns 0 without touching an uninitialized buffer.
        let mut buf = [0xA5u8; 32];
        // SAFETY: `buf` is writable for `buf.len()` bytes.
        let rc = unsafe {
            sanitize_launch_command_line(buf.as_mut_ptr().cast(), buf.len() as i32, || 0)
        };
        assert_eq!(rc, 0);
        assert_eq!(buf[0], 0, "empty return must NUL-terminate the buffer");

        // Underlying client writes scratch bytes and returns -1.
        let mut buf = [0xA5u8; 16];
        // SAFETY: `buf` is writable for `buf.len()` bytes.
        let rc = unsafe {
            sanitize_launch_command_line(buf.as_mut_ptr().cast(), buf.len() as i32, || {
                buf[0] = b'X';
                -1
            })
        };
        assert_eq!(rc, -1);
        assert_eq!(buf[0], 0);

        // Real launch arguments are preserved verbatim.
        let mut buf = [0xA5u8; 32];
        // SAFETY: `buf` is writable for `buf.len()` bytes.
        let rc = unsafe {
            sanitize_launch_command_line(buf.as_mut_ptr().cast(), buf.len() as i32, || {
                let msg = b"+connect_lobby 42\0";
                buf[..msg.len()].copy_from_slice(msg);
                msg.len() as i32
            })
        };
        assert_eq!(rc, 18);
        assert_eq!(&buf[..18], b"+connect_lobby 42\0");

        // Non-NUL-terminated write filling the whole buffer gets capped with NUL.
        let mut buf = [0xA5u8; 4];
        // SAFETY: `buf` is writable for `buf.len()` bytes.
        let rc = unsafe {
            sanitize_launch_command_line(buf.as_mut_ptr().cast(), buf.len() as i32, || {
                buf.copy_from_slice(b"ABCD");
                4
            })
        };
        assert_eq!(rc, 4);
        assert_eq!(&buf, b"ABC\0");

        // Null pointer or non-positive capacity does not touch memory.
        assert_eq!(
            // SAFETY: Null pointer is handled without dereferencing.
            unsafe { sanitize_launch_command_line(std::ptr::null_mut(), 16, || 0) },
            0
        );
        assert_eq!(
            // SAFETY: Zero capacity is handled without dereferencing.
            unsafe { sanitize_launch_command_line(buf.as_mut_ptr().cast(), 0, || 0) },
            0
        );

        // Both ISteamApps008 and 009 carry GetLaunchCommandLine in the vtable layout.
        assert_eq!(
            crate::steam::obj::slot("STEAMAPPS_INTERFACE_VERSION008", "GetLaunchCommandLine"),
            Some(26)
        );
        assert!(
            crate::steam::obj::slot("STEAMAPPS_INTERFACE_VERSION009", "GetLaunchCommandLine")
                .is_some()
        );
    }

    #[test]
    fn get_app_owner_old_writes_out_and_handles_null() {
        let mut out = 99u64;
        let p: *mut u64 = &mut out;
        // SAFETY: `p` is a valid writable `u64` slot.
        assert_eq!(unsafe { get_app_owner_old(p, 0) }, p);
        assert_eq!(out, 0);
        // SAFETY: Null `out` pointer is handled without dereferencing.
        assert!(unsafe { get_app_owner_old(std::ptr::null_mut(), 0) }.is_null());

        let mut buf = [0xAAu8; 16];
        // SAFETY: Offset 1 is within `buf` (16 bytes), leaving room for an 8-byte unaligned write.
        let unaligned = unsafe { buf.as_mut_ptr().add(1) }.cast::<u64>();
        // SAFETY: `unaligned` has 15 bytes available in `buf` for an unaligned `u64` write.
        assert_eq!(unsafe { get_app_owner_old(unaligned, 0) }, unaligned);
        assert_eq!(buf[0], 0xAA);
        assert_eq!(&buf[1..9], &0u64.to_le_bytes());
        assert_eq!(buf[9], 0xAA);
    }
}
