//! Starting a save from another id's, for games that key their saves by user id.
//! Also `file_name`, for the stores that keep files a game names (EOS, Galaxy).
//!
//! Three cases, one mechanism:
//!
//! - **`--copy-saves`**: a second copy of a game on one PC starts from the first copy's
//!   progress, for testing multiplayer that a fresh save hasn't unlocked yet. A second
//!   copy plays under a LAN identity (a LAN SteamID, EOS id and PlayFab id), so a game
//!   that keys its saves by user id looks in a folder or file named after the LAN id
//!   and finds nothing. The first copy's save is copied whole, every run asked for:
//!   what the second copy had there is moved aside first to `<save>.peerparty-before`
//!   (the run before's to `-2`, then `-3`; older ones go), never merged file by file,
//!   so the second copy can't end up with half of each. Only a run started with
//!   `--copy-saves` copies; the launcher's switch for it resets after each start.
//! - **A SteamID of its own for this PC** (steamlan's `own_id_on`): the game's saves keyed
//!   by SteamID or account id are new ones, under the new id. The first time the game
//!   looks for one, an existing save is *copied* to the new name, once ever: only while
//!   nothing exists under the new name, so the game's progress under PeerParty is its
//!   own from then on. The copy comes from the save under an earlier PeerParty SteamID
//!   for this PC, if there is one (ids used to be random; the core lists them in
//!   `slot-0.previous`), else from steam_api's SteamID. A PC that ran a build which
//!   deleted `slot-0.id` without listing it has no list: there the save's neighbours
//!   named after another PeerParty SteamID (account 0x7800_0000 and up) are candidates, except
//!   steam_api's and every slot's now and second copies' earlier ones; the one with the
//!   newest file is taken, each candidate and the choice logged (`guess_earlier`). The original is only read,
//!   never written, renamed or deleted, so a game that rejects the copy (a save that
//!   names its owner inside) can only lose the copy. `PEERPARTY_STEAM_SAVES=0` (the
//!   launcher's "Start from the game's existing saves" switched off) leaves the new
//!   saves empty.
//! - **Earlier ids of the first copy**: saves keyed by its EOS id or PlayFab id start,
//!   the same once-only way, from the ones under the ids it had before (`slot-0.previous`).
//!
//! How: the first time the game touches a path holding one of the ids as a whole path
//! component or a file name token delimited by anything but a letter or digit
//! (`<id>\slot1.sav`, `<id>_save.dat`), the same path with the source id is copied over
//! it, the whole folder or the file, wherever it lives. Saves that aren't keyed by id
//! are shared already and need nothing.
//!
//! kernelbase's file entry points are hooked (kernel32's forward there): CreateFileW/A,
//! CreateFile2, GetFileAttributesW/A/ExW/ExA, FindFirstFileExW/A and CreateDirectoryW/A
//! cover how .NET, Unity and native games open or probe a save. They're only armed when
//! needed: at kernelbase's load for `--copy-saves`, for a SteamID of its own once the
//! game has asked for its SteamID, and when the LAN comes up for a first copy with
//! earlier ids (so a game without Steam, or one that keeps its SteamID, on a PC that
//! never had random ids, has no file hooks). The hooks only look at the path; the
//! game's call goes on unchanged.
//!
//! **A later player's own saves** (vfs.rs): players 2–4 keep theirs in PeerParty's data
//! folder, `<data>\saves\<game>\player-N`, from the hook's start when the launcher
//! says which player a copy is (`PEERPARTY_PLAYER_SLOT`, a split-screen session's spec),
//! else from when the LAN gives it a later slot. Its registry keys are its own too
//! (registry.rs), and its Steam Remote Storage (steam/remote.rs). Player 1 keeps the real
//! ones; with `PEERPARTY_SAVE_WATCH` its copy notes where they are, for the launcher's
//! save manager. `PEERPARTY_SEPARATE_SAVES=0` shares player 1's.
//!
//! - hooks.rs: the file calls.
//! - vfs.rs: where each path goes.
//! - registry.rs: `HKCU\Software\<vendor>` keys.
//! - screen_ini.rs: a game's saved screen settings (Unreal's, an engine's options.txt)
//!   in a split-screen pane.
//! - screen_learn.rs: where any other game keeps its resolution, learned in split screen.

mod adopt;
mod copy;
mod guess;
pub(crate) mod hooks;
pub mod registry;
pub mod screen_ini;
pub mod screen_learn;
mod state;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_edge;
mod touch;
pub mod vfs;

pub use adopt::{
    adopt_earlier_ids, adopt_legacy_steam, adopt_steam, earlier_own_steam_ids, first_slot,
    learn_lan,
};
pub use copy::{set_aside_unreadable, write_whole};
pub use hooks::{arm_now, attach_kernelbase};
pub(crate) use state::{BUSY, Busy, lock_sdk};
pub use state::{adopt_on, enabled, learn, own_saves, save_slot};
pub(crate) use touch::ansi;

#[cfg(test)]
use state::{MAX_COPY, Pair};
#[cfg(test)]
use touch::sources_of;

use std::sync::atomic::Ordering;

use crate::log;

/// Whether player 1's copy notes where its saves are (`PEERPARTY_SAVE_WATCH`).
pub fn watching() -> bool {
    vfs::state().is_some_and(|s| s.slot == 0)
}

/// At the hook's start: the player the launcher made this copy (`PEERPARTY_PLAYER_SLOT`,
/// or a split-screen session's spec), so its saves are its own before the game first
/// reads them. A game that reads its save before its LAN comes up would otherwise read,
/// and keep writing, player 1's. The hooks go in at kernelbase (watch.rs).
pub fn own_slot_from_host(slot: u32, why: &str) {
    let c = crate::config::HookConfig::global();
    if slot == u32::MAX {
        return;
    }
    if c.saves.separate_saves == Some(false) {
        if slot != 0 {
            log!(
                "saves: player {}'s saves are player 1's (PEERPARTY_SEPARATE_SAVES=0, \"Shared with Player 1\")",
                slot + 1
            );
        }
        return;
    }
    state::STATE.slot_given.store(true, Ordering::Relaxed);
    if slot == 0 {
        if c.saves.save_watch {
            vfs::start(0);
        }
        return;
    }
    state::STATE.own_slot.store(slot, Ordering::Relaxed);
    log!(
        "saves: this copy is player {} ({why}): its saves, registry and Steam Remote Storage are its own from the start",
        slot + 1
    );
    vfs::start(slot);
    vfs::load_noted();
    registry::seed_build_defaults();
}

/// The LAN came up: a copy the launcher gave no player keeps its own saves when the LAN
/// made it a later one (`--multi-instance` started by hand).
pub fn learn_slot(lan: &peerparty_core::Lan) {
    let slot = lan.slot();
    if slot == u32::MAX || lan.server() {
        return;
    }
    if state::STATE.slot_given.load(Ordering::Relaxed) {
        let given = state::STATE.own_slot.load(Ordering::Relaxed);
        if given != slot {
            log!(
                "saves: the LAN gave this copy player {}'s slot, but it was started as player {}: its saves stay player {}'s",
                slot + 1,
                given + 1,
                given + 1
            );
        }
        return;
    }
    if slot == 0 || crate::config::HookConfig::global().saves.separate_saves == Some(false) {
        return;
    }
    if state::STATE.own_slot.swap(slot, Ordering::Relaxed) == slot {
        return;
    }
    log!(
        "saves: this copy is the PC's copy {} (from its LAN slot, after the game started): saves are its own from now on",
        slot + 1
    );
    vfs::start(slot);
    vfs::load_noted();
    registry::seed_build_defaults();
    // Called while the LAN is being set up: not from here (adopt_earlier_ids).
    std::thread::spawn(|| {
        arm_now();
        registry::arm_now();
    });
}
