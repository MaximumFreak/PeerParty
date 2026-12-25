//! Steam, legacy, EOS/PlayFab, and GFWL identity-keyed save adoption helpers for `saves`.

use crate::log;

use super::hooks::arm_now;
use super::state::{
    STATE, add, add_pair, adopt_on, enabled, learn, lock_sdk, own_saves, save_slot,
};

/// The game was shown SteamID `own` in place of steam_api's `game`: saves under its
/// SteamID or account id start, once, from the ones under an earlier SteamID of its own
/// for this PC (`earlier`, newest first) or else steam_api's (module docs).
pub fn adopt_steam(own: u64, game: u64, earlier: &[u64]) {
    if own == game || game == 0 {
        return;
    }
    if !adopt_on() {
        log!("saves: the game's saves under SteamID {own} start empty (PEERPARTY_STEAM_SAVES=0)");
        return;
    }
    // A later player's saves start fresh unless asked to start from player 1's: steam_api's
    // SteamID is player 1's.
    if own_saves() && !enabled() {
        log!(
            "saves: player {}'s saves under SteamID {own} start empty (not from steam_api's SteamID's: that's player 1's)",
            save_slot() + 1
        );
        return;
    }
    let mut n = 0;
    for old in earlier.iter().filter(|o| **o != own && **o != game) {
        let mut m = 0;
        for (ours, from) in steam_names(own, *old) {
            m += usize::from(add(&ours, &from, true));
        }
        if m > 0 {
            log!(
                "saves: saves under SteamID {own} start from a copy of {old}'s (account {}), PeerParty's earlier one for this PC, if it has any",
                *old as u32
            );
        }
        n += m;
    }
    for (ours, from) in steam_names(own, game) {
        n += usize::from(add_pair(&ours, &from, true, true));
    }
    // With no earlier SteamID listed (a PC whose slot-0.id was deleted before ids were
    // kept), one is looked for among the save's neighbours before steam_api's is taken.
    // A listed one is exact: then a game with no save under it never had one.
    // The current peer's legacy 0x8000_0000+ ID is always tried explicitly first, so it
    // does not count as a listed previous peer ID here.
    let current_legacy = first_slot().map(crate::steam::ids::legacy_lan_steam_id);
    if should_guess_earlier(earlier, current_legacy) {
        let mut never = vec![game];
        never.extend(other_slot_steam_ids());
        *lock_sdk(&STATE.guess, "saves.guess") = Some((own, never));
    }
    if n > 0 {
        log!(
            "saves: saves under SteamID {own} (account {}) start from a copy of {game}'s (account {}) the first time; the originals are only read",
            own as u32,
            game as u32
        );
        arm_now();
    }
}

/// Whether `adopt_steam` should arm neighbour guessing (`STATE.guess`): true when no
/// earlier peer ID is listed (ignoring the current slot's legacy `0x8000_0000+` ID, which
/// is always included for in-place migration).
pub(super) fn should_guess_earlier(earlier: &[u64], current_legacy: Option<u64>) -> bool {
    earlier.iter().all(|id| Some(*id) == current_legacy)
}

/// Migrates a copy's own saves keyed by its legacy `0x8000_0000+` LAN SteamID to its new
/// positive-`i32` LAN SteamID, once only. Skipped under `--copy-saves` so player 1's save
/// replaces it instead.
pub fn adopt_legacy_steam(own: u64, legacy: u64) {
    if own == 0
        || legacy == 0
        || own == legacy
        || crate::config::HookConfig::global().saves.copy_saves
    {
        return;
    }
    let mut n = 0;
    for (ours, from) in steam_names(own, legacy) {
        n += usize::from(add(&ours, &from, true));
    }
    if n > 0 {
        log!(
            "saves: saves under SteamID {own} (account {}) start from a copy of legacy {legacy}'s (account {}) the first time",
            own as u32,
            legacy as u32
        );
        arm_now();
    }
}

/// The LAN came up as the first copy: saves keyed by its EOS id, PlayFab id, or GFWL
/// XUID start, once, from the ones under the ids the slot had before (module docs), and
/// when PeerParty's synthetic GFWL stand-in is active, also adopt from an existing
/// sibling XUID save folder on this PC.
pub fn adopt_earlier_ids(lan: &peerparty_core::Lan) {
    if lan.slot() != 0 || lan.server() || own_saves() {
        return;
    }
    let earlier =
        peerparty_core::Identity::previous_ids(&peerparty_core::Identity::default_dir(), 0);
    let own_xuid = crate::gfwl::state::peer_xuid(lan.me());
    let mut n = 0;
    for old in earlier.iter().filter(|o| **o != lan.me()) {
        n += usize::from(add(&lan.me().hex(), &old.hex(), true));
        n += usize::from(add(
            &crate::playfab::entity_of(lan.me()),
            &crate::playfab::entity_of(*old),
            true,
        ));
        for (ours, from) in xuid_names(own_xuid, crate::gfwl::state::peer_xuid(*old)) {
            n += usize::from(add(&ours, &from, true));
        }
    }
    let gfwl_guess = crate::gfwl::active() && adopt_on();
    if gfwl_guess {
        let mut never = other_slot_gfwl_xuids();
        never.push(own_xuid);
        *lock_sdk(&STATE.guess_gfwl, "saves.guess_gfwl") = Some((own_xuid, never));
        for form in [format!("{own_xuid:016x}"), format!("{own_xuid:x}")] {
            n += usize::from(add_pair(&form, "", true, true));
        }
    }
    if n > 0 {
        if !earlier.is_empty() {
            log!(
                "saves: saves under this copy's ids start from a copy of the ones under its earlier ids ({}) the first time",
                earlier
                    .iter()
                    .map(|i| i.hex())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        if gfwl_guess {
            log!(
                "saves: saves under GFWL XUID {own_xuid:016x} will adopt from an existing sibling XUID save the first time; the originals are only read"
            );
        }
        // Called while the LAN is being set up: hooking takes the hook lock, which a
        // thread loading a module may hold while it waits for the LAN, so not from here.
        std::thread::spawn(arm_now);
    }
}

/// SteamIDs that are never the first copy's earlier one: every slot's now (from their
/// keys), and the other slots' earlier ones (second copies' saves).
fn other_slot_steam_ids() -> Vec<u64> {
    let dir = peerparty_core::Identity::default_dir();
    let mut out = Vec::new();
    for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().to_ascii_lowercase();
        let Some(rest) = name.strip_prefix("slot-") else {
            continue;
        };
        if rest.ends_with(".ed25519") {
            if let Some(id) = std::fs::read_to_string(e.path())
                .ok()
                .and_then(|t| id_of_key_file(&t))
            {
                out.push(crate::steam::ids::lan_steam_id(id));
                out.push(crate::steam::ids::legacy_lan_steam_id(id));
            }
        } else if let Some(slot) = rest
            .strip_suffix(".previous")
            .and_then(|n| n.parse::<u32>().ok())
            .filter(|n| *n != 0)
        {
            for id in peerparty_core::Identity::previous_ids(&dir, slot) {
                out.push(crate::steam::ids::lan_steam_id(id));
                out.push(crate::steam::ids::legacy_lan_steam_id(id));
            }
        }
    }
    out
}

/// GFWL XUIDs of other slots on this PC (never taken as player 1's existing save).
fn other_slot_gfwl_xuids() -> Vec<u64> {
    let dir = peerparty_core::Identity::default_dir();
    let mut out = Vec::new();
    for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().to_ascii_lowercase();
        let Some(rest) = name.strip_prefix("slot-") else {
            continue;
        };
        if let Some(slot) = rest
            .strip_suffix(".ed25519")
            .and_then(|n| n.parse::<u32>().ok())
            .filter(|n| *n != 0)
        {
            let _ = slot;
            if let Some(id) = std::fs::read_to_string(e.path())
                .ok()
                .and_then(|t| id_of_key_file(&t))
            {
                out.push(crate::gfwl::state::peer_xuid(id));
            }
        } else if let Some(slot) = rest
            .strip_suffix(".previous")
            .and_then(|n| n.parse::<u32>().ok())
            .filter(|n| *n != 0)
        {
            out.extend(
                peerparty_core::Identity::previous_ids(&dir, slot)
                    .into_iter()
                    .map(crate::gfwl::state::peer_xuid),
            );
        }
    }
    out
}

/// How a GFWL XUID shows up in a path: 16-digit padded hex, unpadded hex, or decimal.
fn xuid_names(own: u64, from: u64) -> Vec<(String, String)> {
    let mut v = vec![(format!("{own:016x}"), format!("{from:016x}"))];
    let (a, b) = (format!("{own:x}"), format!("{from:x}"));
    if a != v[0].0 || b != v[0].1 {
        v.push((a, b));
    }
    v.push((own.to_string(), from.to_string()));
    v
}

/// The SteamIDs of its own this PC's first copy had before (its legacy `0x8000_0000+`
/// SteamID for the current peer id, plus its earlier peer ids').
pub fn earlier_own_steam_ids() -> Vec<u64> {
    let mut out = Vec::new();
    if let Some(current) = first_slot() {
        out.push(crate::steam::ids::legacy_lan_steam_id(current));
    }
    for id in peerparty_core::Identity::previous_ids(&peerparty_core::Identity::default_dir(), 0) {
        out.push(crate::steam::ids::lan_steam_id(id));
        out.push(crate::steam::ids::legacy_lan_steam_id(id));
    }
    out
}

/// How a SteamID shows up in a path: decimal, its account id, hex padded or not.
pub(super) fn steam_names(own: u64, game: u64) -> Vec<(String, String)> {
    let mut v = vec![
        (own.to_string(), game.to_string()),
        (format!("{own:016x}"), format!("{game:016x}")),
        (format!("{own:x}"), format!("{game:x}")),
    ];
    if own as u32 != game as u32 {
        v.push(((own as u32).to_string(), (game as u32).to_string()));
    }
    v.dedup();
    v
}

/// The LAN came up: a copy in a slot other than the first maps its ids (EOS, PlayFab,
/// and GFWL XUID, from its peer id) to the first slot's. A dedicated server keeps its own.
pub fn learn_lan(lan: &peerparty_core::Lan) {
    if lan.slot() == 0 || lan.slot() == u32::MAX || lan.server() {
        return;
    }
    if !enabled() {
        return;
    }
    let Some(main) = first_slot() else { return };
    learn(&lan.me().hex(), &main.hex());
    learn(
        &crate::playfab::entity_of(lan.me()),
        &crate::playfab::entity_of(main),
    );
    for (ours, from) in xuid_names(
        crate::gfwl::state::peer_xuid(lan.me()),
        crate::gfwl::state::peer_xuid(main),
    ) {
        learn(&ours, &from);
    }
}

/// The first copy's LAN identity on this PC: the id of the first slot's signing key
/// (core's `Identity::claim`). Only read: a missing key isn't made here.
pub fn first_slot() -> Option<peerparty_core::PeerId> {
    let first = peerparty_core::Identity::default_dir().join("slot-0.ed25519");
    let id = std::fs::read_to_string(&first)
        .ok()
        .and_then(|s| id_of_key_file(&s));
    if id.is_none() {
        log!("saves: no first-slot identity at {}", first.display());
    }
    id
}

/// The peer id for a slot's key file, read the way the core reads it.
pub(super) fn id_of_key_file(text: &str) -> Option<peerparty_core::PeerId> {
    let key = peerparty_core::inet::public::IdentityKey::from_text(text)?;
    Some(peerparty_core::PeerId::of_key(&key.public()))
}
