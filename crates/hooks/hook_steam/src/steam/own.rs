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
//! C++ interfaces gets the same: those interfaces are stand-ins (`steam/obj`) whose
//! methods here map the SteamID and call the real object's. Not covered: SteamIDs inside
//! other structs those return. `PEERPARTY_SKIP=steamown` turns all of this off.

use peerparty_core::sync::{RwLock, traced};
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use crate::log;
use crate::sys::vtable::vmethod;
use crate::sys::win::{executable, readable, writable};

mod flat;
pub use flat::{apps, note, resolve, ugc, user_stats};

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
pub(super) struct OwnState {
    /// The SteamID the game is shown, and steam_api's for the same player; 0 while unset.
    pub(super) own: AtomicU64,
    pub(super) steam: AtomicU64,
    /// Original vtable -> PeerParty's copy (its slot 0).
    copies: LazyLock<traced::Mutex<HashMap<usize, usize>>>,
    ours: LazyLock<traced::Mutex<HashSet<usize>>>,
    /// Written when steam_api loads, read on every swapped call: a read lock, so calls from
    /// several game threads never wait on each other.
    pub(super) real: LazyLock<RwLock<HashMap<String, usize>>>,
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

pub(super) static STATE: OwnState = OwnState::new();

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
        crate::steam::abi::sync_own_id();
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
pub(super) fn account_to_steam(acc: u32) -> u32 {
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
    while let Some(chunk) = data.get_mut(i..i + 8) {
        if chunk == from {
            chunk.copy_from_slice(&to);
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
/// Upper bound on a `CCallbackBase` callback struct size returned by `GetCallbackSizeBytes`.
/// Real Steamworks callback structs are far smaller; capping at 64 KiB prevents a corrupt
/// return value from scanning up to 1 MiB of heap memory.
const MAX_CALLBACK_BYTES: usize = 64 * 1024;

/// Whether registered callback objects get the swapping vtable: in a game started through PeerParty, unless
/// the game keeps steam_api's SteamID (`steamlan::own_id_on`: `steamid` mode official,
/// or auto with Valve's Steam client in the game), or `PEERPARTY_SKIP=steamown`. The
/// same decision as the calls' swap, so `steamid` mode lan swaps classic callbacks too,
/// with the Steam client loaded. A game whose SteamID turns out to be kept anyway only
/// pays a check per callback.
fn wrap_wanted() -> bool {
    crate::net::enabled()
        && !crate::net::skip("steamown")
        && (crate::steam::abi::own_id_on()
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
    if writable(obj, W) && obj.is_multiple_of(align_of::<AtomicUsize>()) {
        // SAFETY: `obj` is non-null, `writable(obj, W)` verified the vtable pointer word is
        // writable, and `obj` is aligned for `AtomicUsize`. Using `compare_exchange` against
        // the `vtable` we observed ensures we do not clobber a concurrent swap.
        let slot = unsafe { &*(obj as *const AtomicUsize) };
        let _ = slot.compare_exchange(vtable, copy, Ordering::AcqRel, Ordering::Acquire);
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
    if let Some(s0) = v.get_mut(2) {
        *s0 = run_result as *const () as usize;
    }
    if let Some(s1) = v.get_mut(3) {
        *s1 = run as *const () as usize;
    }
    let leaked: &'static mut [usize] = Box::leak(v.into_boxed_slice());
    Some(leaked.as_ptr() as usize + 2 * W)
}

/// The class's own vtable, behind PeerParty's copy in `this`.
///
/// Note: `wrap()` inserts cloned vtables into `STATE.ours` before installing them, while
/// unit tests invoke `run`/`run_result` directly on a `copy_vtable` result before adding
/// it to `STATE.ours`, so this helper validates pointer readability and bounds directly.
unsafe fn original(this: usize) -> Option<usize> {
    if this == 0 || !readable(this, W) {
        return None;
    }
    // SAFETY: `readable(this, W)` verified the vtable pointer word is readable.
    let copy = unsafe { *(this as *const usize) };
    let orig_slot = copy.checked_sub(2 * W)?;
    if !readable(orig_slot, W) {
        return None;
    }
    // SAFETY: `copy` was installed by `copy_vtable` with the original vtable stored at
    // `copy - 2 * W`, and `orig_slot` was verified readable above.
    let orig = unsafe { *(orig_slot as *const usize) };
    (orig != 0 && readable(orig, 3 * W)).then_some(orig)
}

/// Returns `obj`'s original `CCallbackBase` vtable, unwrapping PeerParty's `steamown`
/// copy if `wrap(obj)` replaced it. Used by `steam-lan`'s own callback delivery so
/// PeerParty-synthesized callbacks (which legitimately carry another player's real SteamID,
/// such as Player 1 joining Player 2's lobby) are never rewritten into this copy's ID.
///
/// # Safety
/// `obj` must point to a live `CCallbackBase` with a readable vtable pointer.
pub unsafe fn original_vtable(obj: usize) -> usize {
    if obj == 0 || !readable(obj, W) {
        return 0;
    }
    // SAFETY: `readable(obj, W)` verified the vtable pointer word is readable.
    let vt = unsafe { *(obj as *const usize) };
    if vt != 0
        && crate::sys::lock(&STATE.ours).contains(&vt)
        && let Some(orig_slot) = vt.checked_sub(2 * W)
        && readable(orig_slot, W)
    {
        // SAFETY: `vt` is in `STATE.ours`, so it was allocated by `copy_vtable` with the
        // original vtable at `vt - 2 * W`, and `orig_slot` was verified readable above.
        unsafe { *(orig_slot as *const usize) }
    } else {
        vt
    }
}

/// `GetCallbackSizeBytes`, slot 2, capped at [`MAX_CALLBACK_BYTES`].
unsafe fn param_size(this: usize, vtable: usize) -> usize {
    // SAFETY: `vtable` is a valid `CCallbackBase` vtable with slot 2 readable.
    let f = unsafe { *((vtable + 2 * W) as *const usize) };
    let size = crate::steam::abi::call_vmethod!(f, this, fn() -> i32);
    if size < 0 {
        return 0;
    }
    (size as usize).min(MAX_CALLBACK_BYTES)
}

vmethod! {
    /// `Run(void* param)`.
    fn run(this: usize, param: *mut u8) {
        // SAFETY: `this` is a wrapped `CCallbackBase` object.
        let Some(vtable) = (unsafe { original(this) }) else {
            return;
        };
        if pair().is_some() {
            // SAFETY: `param` points to `param_size(this, vtable)` bytes (capped at `MAX_CALLBACK_BYTES`); `rewrite_raw` checks writability.
            unsafe { rewrite_raw(param, param_size(this, vtable)) };
        }
        // SAFETY: `vtable` is the original `CCallbackBase` vtable with slot 1 readable.
        let f = unsafe { *((vtable + W) as *const usize) };
        crate::steam::abi::call_vmethod!(f, this, fn(*mut u8), param);
    }
}

vmethod! {
    /// `Run(void* param, bool io_failure, SteamAPICall_t call)`.
    fn run_result(this: usize, param: *mut u8, failed: bool, call: u64) {
        // SAFETY: `this` is a wrapped `CCallbackBase` object.
        let Some(vtable) = (unsafe { original(this) }) else {
            return;
        };
        if pair().is_some() && !failed {
            // SAFETY: `param` points to `param_size(this, vtable)` bytes (capped at `MAX_CALLBACK_BYTES`); `rewrite_raw` checks writability.
            unsafe { rewrite_raw(param, param_size(this, vtable)) };
        }
        // SAFETY: `vtable` is the original `CCallbackBase` vtable with slot 0 readable.
        let f = unsafe { *(vtable as *const usize) };
        crate::steam::abi::call_vmethod!(f, this, fn(*mut u8, bool, u64), param, failed, call);
    }
}

#[cfg(test)]
mod tests;
