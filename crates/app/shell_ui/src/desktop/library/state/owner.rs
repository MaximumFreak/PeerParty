//! Executable ownership resolution, recent-launch remapping, and moved-executable rekeying.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::backend::{GameEntry as Game, GameSource as Source};
use peerparty_rt::store::{self, Settings};

/// The key of the library game in `games` whose folder holds the program `exe_key` (a
/// `key_of`), the innermost such folder. A game added by hand owns no folder: its folder
/// is only where its program happens to be.
pub(crate) fn owner(games: &[Game], exe_key: &str) -> Option<String> {
    let exe = Path::new(exe_key);
    games
        .iter()
        .filter(|g| g.source != Source::Added && !g.dir.as_os_str().is_empty())
        .filter_map(|g| {
            if !exe.starts_with(store::key_of(&g.dir)) {
                return None;
            }
            let k = store::key_of(&g.exe);
            (k != exe_key).then_some((g.dir.components().count(), k))
        })
        .max_by_key(|(depth, _)| *depth)
        .map(|(_, k)| k)
}

pub(super) fn build_owner_index(
    games: &[Game],
) -> (HashSet<String>, HashMap<PathBuf, Vec<String>>) {
    let mut keys = HashSet::with_capacity(games.len());
    let mut by_dir: HashMap<PathBuf, Vec<String>> = HashMap::new();
    for g in games {
        let exe_key = store::key_of(&g.exe);
        if g.source != Source::Added && !g.dir.as_os_str().is_empty() {
            by_dir
                .entry(PathBuf::from(store::key_of(&g.dir)))
                .or_default()
                .push(exe_key.clone());
        }
        keys.insert(exe_key);
    }
    (keys, by_dir)
}

pub(super) fn owner_from_index(
    by_dir: &HashMap<PathBuf, Vec<String>>,
    exe_key: &str,
) -> Option<String> {
    Path::new(exe_key).ancestors().find_map(|dir| {
        by_dir
            .get(dir)?
            .iter()
            .rev()
            .find(|k| k.as_str() != exe_key)
            .cloned()
    })
}

pub(super) fn resolve_recent_launches(
    out: &[Game],
    picked: &HashMap<String, String>,
    launches: Vec<store::Recent>,
) -> HashMap<String, u64> {
    let (out_keys, owner_dirs) = build_owner_index(out);
    let mut recent: HashMap<String, u64> = HashMap::new();
    for r in launches {
        let key = store::key_of(&r.exe);
        let game = if out_keys.contains(&key) {
            key.clone()
        } else {
            picked
                .get(&key)
                .cloned()
                .or_else(|| owner_from_index(&owner_dirs, &key))
                .unwrap_or(key)
        };
        let when = recent.entry(game).or_insert(r.when);
        *when = (*when).max(r.when);
    }
    recent
}

/// Options and Hide kept under a program an earlier scan took for a game (a tool in its
/// folder, before the rules knew better) moved to the program found now, so a better
/// pick keeps what the player set. True if any moved.
pub(crate) fn rekey_moved(settings: &mut Settings, games: &[Game]) -> bool {
    let keys: HashSet<String> = games.iter().map(|g| store::key_of(&g.exe)).collect();
    let mut moved = false;
    let mut stale: Vec<String> = settings
        .games
        .keys()
        .filter(|k| !keys.contains(*k))
        .cloned()
        .collect();
    stale.sort();
    for old in stale {
        let Some(new) = owner(games, &old) else {
            continue;
        };
        if settings.games.contains_key(&new) {
            continue;
        }
        let Some(mut o) = settings.games.remove(&old) else {
            continue;
        };
        // Picked by hand in place of the one found then: now it's the one found.
        o.exe = o.exe.filter(|e| store::key_of(e) != new);
        eprintln!(
            "peerparty: library: {old}: its options now belong to {new}, the program found for its game"
        );
        settings.games.insert(new, o);
        moved = true;
    }
    let stale: Vec<String> = settings
        .hidden
        .iter()
        .filter(|k| !keys.contains(*k))
        .cloned()
        .collect();
    for old in stale {
        let Some(new) = owner(games, &old) else {
            continue;
        };
        settings.hidden.retain(|h| *h != old);
        if !settings.hidden.contains(&new) {
            eprintln!(
                "peerparty: library: {old}: hidden, so {new} (the program found for its game) is too"
            );
            settings.hidden.push(new);
        }
        moved = true;
    }
    moved
}
