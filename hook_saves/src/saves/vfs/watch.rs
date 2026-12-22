//! Initial seeding (`first_use`), legacy-twin adoption, and Player 1 discovery watching.

use std::path::PathBuf;
use std::sync::atomic::Ordering;

use peerparty_protocol::saves::{self as layout, Discovered, Roots, Zone};

use super::{Busy, State, VFS, full_path};
use crate::log;

/// The first time a game's folder (`seed_root`) is used this run: an older PeerParty's
/// twin of it is copied in, or (`seed`) player 1's, if the player has none of its own.
pub(super) fn first_use(st: &State, zone: Zone, rel: &str, full: &str) {
    let Some(seed) = layout::seed_root(zone, rel) else {
        return;
    };
    let key = format!("{}\\{}", zone.dir_name(), seed).to_lowercase();
    if crate::saves::lock_sdk(&VFS.seeded, "saves.vfs.seeded").contains(&key) {
        return;
    }
    let _copying = crate::sys::lock(&crate::saves::STATE.copying);
    if !crate::saves::lock_sdk(&VFS.seeded, "saves.vfs.seeded").insert(key) {
        return;
    }
    let real_root = real_root(&st.roots, zone, &layout::normalize_cow(full), rel, &seed);
    let mine = layout::sandbox_path(&st.fs, zone, &seed);
    if mine.exists() {
        log!(
            "saves: player {}: {} is its own already ({})",
            st.slot + 1,
            real_root.as_deref().unwrap_or(&seed),
            mine.display()
        );
        return;
    }
    let Some(real_root) = real_root else { return };
    if let Some(old) = legacy_twin(&real_root, st.slot) {
        match crate::saves::copy_fresh(&old, &mine) {
            Ok(n) => log!(
                "saves: player {}: an older PeerParty's {} is now its own ({n} files copied to {})",
                st.slot + 1,
                old.display(),
                mine.display()
            ),
            Err(e) => log!(
                "saves: player {}: copying an older PeerParty's {} failed ({e})",
                st.slot + 1,
                old.display()
            ),
        }
        return;
    }
    if !st.seed {
        log!(
            "saves: player {}: {real_root} starts empty for it ({})",
            st.slot + 1,
            mine.display()
        );
        return;
    }
    let from = PathBuf::from(&real_root);
    if !from.exists() {
        log!(
            "saves: player {}: player 1 has no {real_root} to start from",
            st.slot + 1
        );
        return;
    }
    if crate::saves::size_of_tree(&from, crate::saves::MAX_COPY) > crate::saves::MAX_COPY {
        log!(
            "saves: player {}: player 1's {real_root} is over {} MB; player {} starts without it",
            st.slot + 1,
            crate::saves::MAX_COPY >> 20,
            st.slot + 1
        );
        return;
    }
    match crate::saves::copy_fresh(&from, &mine) {
        Ok(n) => log!(
            "saves: player {}: {real_root} starts as a copy of player 1's ({n} files copied to {})",
            st.slot + 1,
            mine.display()
        ),
        Err(e) => log!(
            "saves: player {}: copying player 1's {real_root} failed ({e}); it starts empty",
            st.slot + 1
        ),
    }
}

/// The real seed root: the path the game gave (`norm`, normalized), up to the end of
/// `seed`, `rel`'s first folders. `Zone::Other` prefixes `rel` and `seed` with the
/// extra-root index (`0\...`), so it resolves directly through `layout::real_path`.
/// Otherwise `rel` comes without trailing backslashes (`classify`) and the game's path
/// may have them (a folder named as `...\Game\`): cut where `rel` starts without them,
/// or the cut lands that many characters late (`...\Local\GGame`).
pub(super) fn real_root(
    roots: &Roots,
    zone: Zone,
    norm: &str,
    rel: &str,
    seed: &str,
) -> Option<String> {
    if zone == Zone::Other {
        return layout::real_path(roots, zone, seed);
    }
    let at = norm.trim_end_matches('\\').len().checked_sub(rel.len())?;
    Some(format!("{}{seed}", norm.get(..at)?))
}

/// An older PeerParty's twin of `real` for `slot`: `<real>.peerparty-<N>`.
fn legacy_twin(real: &str, slot: u32) -> Option<PathBuf> {
    let mut name = std::ffi::OsString::from(real);
    name.push(format!(".peerparty-{}", slot + 1));
    let p = PathBuf::from(name);
    p.is_dir().then_some(p)
}

/// Player 1 wrote `path`: notes the game's folder for it in `discovered.txt`.
pub(super) fn watch(st: &State, path: &str) {
    let Some(full) = full_path(path) else { return };
    let Some((zone, rel)) = st.compiled.classify_cow(&full) else {
        return;
    };
    let norm = layout::normalize_cow(&full);
    let line = if zone == Zone::GameDir {
        // Logs and caches aren't saves: noted, the save manager would list a mod
        // loader's log as player 1's saves and open its folder.
        if layout::noise_in_game_dir(&rel) {
            crate::log_throttled!(4, |_| log!(
                "saves: player 1 wrote {norm} in the game's folder: a log or cache, not noted as saves"
            ));
            return;
        }
        // A file the game wrote in its folder, as it is (a whole folder there could be
        // the game's data).
        Discovered::Files {
            zone,
            rel: rel.into_owned(),
            real: norm.into_owned(),
        }
    } else {
        let Some(seed) = layout::seed_root(zone, &rel) else {
            return;
        };
        let real = real_root(&st.roots, zone, &norm, &rel, &seed).unwrap_or_default();
        Discovered::Files {
            zone,
            rel: seed,
            real,
        }
    };
    note(st, line);
}

/// Notes one line in player 1's `discovered.txt`, once.
pub fn note(st: &State, line: Discovered) {
    let _busy = Busy::enter();
    {
        let mut n = crate::saves::lock_sdk(&VFS.noted, "saves.vfs.noted");
        if n.contains(&line) || n.len() >= layout::MAX_DISCOVERED {
            return;
        }
        n.insert(line.clone());
    }
    let path = st.first.join(layout::DISCOVERED);
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let mut all = Discovered::parse_all(&text);
    if all.contains(&line) {
        return;
    }
    if all.len() >= layout::MAX_DISCOVERED {
        return;
    }
    all.push(line.clone());
    let out: String = all.iter().map(|d| d.to_line() + "\r\n").collect();
    match std::fs::create_dir_all(&st.first)
        .and_then(|()| crate::saves::write_whole(&path, out.as_bytes()))
    {
        Ok(()) => log!(
            "saves: player 1's saves seen at {}",
            line.to_line().replace('\t', " ")
        ),
        Err(e) => log!("saves: {} couldn't be written ({e})", path.display()),
    }
}

/// Player 1's notes, read once by a later player (its game-folder saves and the keys its
/// game writes aren't read through).
pub fn load_noted() {
    let _busy = Busy::enter();
    let Some(st) = super::state() else { return };
    let text = std::fs::read_to_string(st.first.join(layout::DISCOVERED)).unwrap_or_default();
    let mut g = VFS.noted_game_dir.write();
    let mut r = crate::saves::lock_sdk(&VFS.noted_registry, "saves.vfs.noted_registry");
    for d in Discovered::parse_all(&text) {
        match d {
            Discovered::Files {
                zone: Zone::GameDir,
                rel,
                ..
            } => {
                g.insert(rel.to_lowercase());
            }
            Discovered::Registry(k) => {
                r.insert(k.to_lowercase());
            }
            _ => {}
        }
    }
    VFS.noted_game_dir_any
        .store(!g.is_empty(), Ordering::Release);
}

/// The registry keys player 1's game was seen writing (`software\<vendor>\<product>`).
pub fn noted_registry() -> Vec<String> {
    crate::saves::lock_sdk(&VFS.noted_registry, "saves.vfs.noted_registry")
        .iter()
        .cloned()
        .collect()
}

/// Whether player 1's game was seen writing registry key `path` (`Software\...`) or one
/// above or below it.
pub fn written_by_first(path: &str) -> bool {
    let p = path.trim_matches('\\').to_lowercase();
    crate::saves::lock_sdk(&VFS.noted_registry, "saves.vfs.noted_registry")
        .iter()
        .any(|k| p == *k || p.starts_with(&format!("{k}\\")) || k.starts_with(&format!("{p}\\")))
}

/// A listing in the game's folder shows the game's files, not a later player's own
/// there (said once).
pub fn listing_gap(path: &str) {
    if VFS.listing_gap.swap(true, Ordering::Relaxed) {
        return;
    }
    log!(
        "gap: saves: a listing of {path} in the game's folder shows the game's files; files player 2+ made there are left out of it"
    );
}
