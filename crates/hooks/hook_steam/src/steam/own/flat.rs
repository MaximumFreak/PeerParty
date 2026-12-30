//! Flat-function and C++ interface wrappers for SteamID mapping (`steam::own`).

use std::ffi::c_char;

use super::{STATE, account_to_steam, to_game, to_steam};
use crate::log;
use crate::steam::obj::{call_real, unwrap};
use crate::sys::pe::Export;
use crate::sys::vtable::vmethod;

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

/// Maps a caller-supplied array of game SteamIDs to PeerParty SteamIDs.
///
/// Returns `None` when `ids` is non-null with `n > 0` but unreadable.
unsafe fn map_leaderboard_user_ids(ids: *mut u64, n: i32) -> Option<Vec<u64>> {
    if ids.is_null() || n <= 0 {
        return Some(Vec::new());
    }
    // SAFETY: `read_unaligned_vec` rejects null pointers and bounds the read to `10_000` elements.
    let raw = unsafe { crate::sys::ffi::read_unaligned_vec(ids, n as usize, 10_000) }?;
    Some(raw.into_iter().map(to_steam).collect())
}

/// Rewrites the leading `CSteamID` field of a populated `LeaderboardEntry_t`.
///
/// # Safety
/// When `ok` is `true` and `entry` is non-null, it must point to a valid `LeaderboardEntry_t`.
unsafe fn finish_downloaded_entry(ok: bool, entry: *mut u64) -> bool {
    if ok && !entry.is_null() {
        // SAFETY: Non-null `entry` points to a populated `LeaderboardEntry_t` whose leading field is `CSteamID`.
        unsafe { entry.write_unaligned(to_game(entry.read_unaligned())) };
    }
    ok
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn download_entries_for_users(this: usize, board: u64, ids: *mut u64, n: i32) -> u64 {
        // SAFETY: Forwarded from caller's `download_entries_for_users` contract.
        let Some(mut mapped) = (unsafe { map_leaderboard_user_ids(ids, n) }) else {
            return 0;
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
        // SAFETY: Forwarded from caller's `get_downloaded_entry` contract.
        unsafe { finish_downloaded_entry(ok, entry) }
    }
}

/// Ensures `ISteamApps::GetLaunchCommandLine`'s output buffer is always NUL-terminated.
/// Managed wrappers (such as Steamworks.NET) allocate an uninitialized buffer and decode
/// it whenever the return value isn't -1, so an underlying client that returns 0 without
/// writing a NUL byte hands the game heap garbage as launch arguments.
///
/// # Safety
/// If `out` is non-null and `max > 0`, `out` must be writable for `max` bytes.
pub(super) unsafe fn sanitize_launch_command_line(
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
            && let Some(last) = slice.last_mut()
        {
            *last = 0;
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
    pub(super) unsafe extern "C" fn get_app_owner_old(out: *mut u64, this: usize) -> *mut u64 {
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

// ---- the C++ interfaces (`steam/obj`'s stand-ins): the same, on the real object ----

/// ISteamUserStats' methods that take or give a SteamID. GetUserStat's two overloads
/// (int32 and float: one slot each, `@N`, `steam/obj`) take the same arguments but for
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
        // SAFETY: Forwarded from caller's `v_download_entries_for_users` contract.
        let Some(mut mapped) = (unsafe { map_leaderboard_user_ids(ids, n) }) else {
            return 0;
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
        // SAFETY: Forwarded from caller's `v_get_downloaded_entry` contract.
        unsafe { finish_downloaded_entry(ok, entry) }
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
