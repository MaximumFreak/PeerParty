//! Process-global save-pair adoption, copy serialization, and player-slot state.
//!
//! Leaf module: sibling modules (`adopt`, `copy`, `vfs`) depend downward on
//! `super::state::STATE` rather than upward on `super::STATE`.

use std::cell::Cell;
use std::collections::HashSet;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use peerparty_core::sync::RwLock;
use peerparty_core::sync::traced::Mutex;

/// One id as it appears in paths, and where its save starts from.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Pair {
    /// The id the game builds paths from now.
    pub(super) ours: String,
    /// Pre-lowercased `ours` for zero-allocation hot-path matching.
    pub(super) ours_lower: String,
    /// The id whose save it starts from.
    pub(super) from: String,
    /// Copy only while nothing exists under `ours` (a SteamID of its own, earlier ids);
    /// otherwise (`--copy-saves`) the source replaces it whole, the one there kept as a
    /// backup (`replace`).
    pub(super) once: bool,
    /// steam_api's own save, the last thing a SteamID of its own starts from: tried only
    /// once no earlier PeerParty SteamID's save is found (`guess_earlier`).
    pub(super) fallback: bool,
}

fn init_done() -> Mutex<HashSet<String>> {
    Mutex::new("saves.done", HashSet::new())
}

/// Process-global save-pair adoption, copy serialization, and player-slot state.
///
/// # Lock ordering
/// Lock-free atomics (`active`, `unmatched_shown`, `own_slot`, `slot_given`, `write_next`)
/// and TLS `BUSY` guard the hot hooked file paths without locking:
/// 1. `copying` -> `done` (in `before_open`) or `copying` -> `vfs::VFS.seeded` (in
///    `vfs::first_use`), serializing save copy-up across threads.
/// 2. `pairs`, `guess`, `guess_gfwl` — leaf locks, never nested with `copying` or each
///    other. `active` is updated with `Release` after `pairs` is populated.
pub(super) struct SavesState {
    /// A SteamID of its own for this PC (`adopt_steam`): the id, and the SteamIDs whose saves
    /// are never taken for an earlier one of its own (steam_api's, this PC's slots' now).
    pub(super) guess: Mutex<Option<(u64, Vec<u64>)>>,
    /// A synthetic GFWL XUID for this PC (`adopt_earlier_ids`): the XUID, and other slots'
    /// XUIDs that are never taken as player 1's existing save.
    pub(super) guess_gfwl: Mutex<Option<(u64, Vec<u64>)>>,
    pub(super) pairs: RwLock<Vec<Pair>>,
    pub(super) active: AtomicBool,
    pub(super) unmatched_shown: AtomicUsize,
    /// Roots already handled this run (the side the game uses now).
    pub(super) done: LazyLock<Mutex<HashSet<String>>>,
    /// Held while a save is looked at and copied: a second thread touching the same save
    /// meanwhile (a loader thread opening the file the main thread's touch is copying)
    /// waits for the copy to finish rather than opening it half written.
    pub(super) copying: Mutex<()>,
    /// The slot of a copy whose saves are its own (1 and up); 0 while off.
    pub(super) own_slot: AtomicU32,
    /// Whether the slot came from the launcher (`PEERPARTY_PLAYER_SLOT`, a session's spec):
    /// then the LAN's slot doesn't move the saves.
    pub(super) slot_given: AtomicBool,
    pub(super) write_next: AtomicU64,
}

impl SavesState {
    const fn new() -> Self {
        Self {
            guess: Mutex::new("saves.guess", None),
            guess_gfwl: Mutex::new("saves.guess_gfwl", None),
            pairs: RwLock::new(Vec::new()),
            active: AtomicBool::new(false),
            unmatched_shown: AtomicUsize::new(0),
            done: LazyLock::new(init_done),
            copying: Mutex::new("saves.copying", ()),
            own_slot: AtomicU32::new(0),
            slot_given: AtomicBool::new(false),
            write_next: AtomicU64::new(0),
        }
    }
}

pub(super) static STATE: SavesState = SavesState::new();

/// A larger save than this (a folder of replays, say) isn't copied: copying runs inside
/// the game's own file call.
pub(super) const MAX_COPY: u64 = 1 << 30;

thread_local! {
    /// Set while PeerParty itself is copying, so its own file calls pass straight through.
    pub(crate) static BUSY: Cell<bool> = const { Cell::new(false) };
}

/// RAII guard marking this thread's file calls as PeerParty's own so hooks pass through,
/// guaranteeing `BUSY` is restored even if a panic unwinds.
pub(crate) struct Busy(bool);

impl Busy {
    pub(crate) fn enter() -> Self {
        Self(BUSY.with(|b| b.replace(true)))
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        let was = self.0;
        BUSY.with(|b| b.set(was));
    }
}

pub(crate) fn lock_sdk<'a, L: crate::sys::Lockable + ?Sized>(
    m: &'a L,
    name: &'static str,
) -> crate::sys::lock_order::OrderedGuard<L::Guard<'a>> {
    crate::sys::lock_order::lock_ordered(m, crate::sys::lock_order::LockLevel::SdkState, name)
}

#[cfg(test)]
thread_local! {
    /// `--copy-saves` for a test on this thread, over the process's settings.
    pub(super) static TEST_COPY_SAVES: Cell<Option<bool>> = const { Cell::new(None) };
}

/// `--copy-saves`, or a later player starting from player 1's saves (`SAVE_SEED`).
pub fn enabled() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_COPY_SAVES.with(Cell::get) {
        return on;
    }
    let c = crate::config::HookConfig::global();
    c.saves.copy_saves || c.saves.save_seed
}

/// Whether a game given a SteamID of its own starts from the saves under steam_api's
/// (`PEERPARTY_STEAM_SAVES`, on unless 0).
pub fn adopt_on() -> bool {
    crate::config::HookConfig::global().saves.steam_saves != Some(false)
}

/// Whether this copy's saves are its own (a later player's), known already.
pub fn own_saves() -> bool {
    STATE.own_slot.load(Ordering::Relaxed) != 0
}

/// The player this copy's saves are (0 for player 1, or while not kept apart).
pub fn save_slot() -> u32 {
    STATE.own_slot.load(Ordering::Relaxed)
}

pub(super) fn add(ours: &str, from: &str, once: bool) -> bool {
    add_pair(ours, from, once, false)
}

pub(super) fn add_pair(ours: &str, from: &str, once: bool, fallback: bool) -> bool {
    if ours.is_empty()
        || (from.is_empty() && !(once && fallback))
        || ours.eq_ignore_ascii_case(from)
    {
        return false;
    }
    let mut p = STATE.pairs.write();
    if p.iter()
        .any(|q| q.ours.eq_ignore_ascii_case(ours) && q.from.eq_ignore_ascii_case(from))
    {
        return false;
    }
    p.push(Pair {
        ours: ours.to_string(),
        ours_lower: ours.to_ascii_lowercase(),
        from: from.to_string(),
        once,
        fallback,
    });
    STATE.active.store(true, Ordering::Release);
    true
}

/// `--copy-saves`: paths containing `lan` get `main`'s copy first. Several mains for one
/// LAN id are tried in the order learned, the first that exists winning.
pub fn learn(lan: &str, main: &str) {
    // `--copy-saves` replaces the copy's save each run; starting from player 1's
    // (`SAVE_SEED`) copies only while it has none.
    if enabled()
        && add(
            lan,
            main,
            !crate::config::HookConfig::global().saves.copy_saves,
        )
    {
        crate::log!("saves: paths with {lan} start from {main}'s copy");
    }
}
