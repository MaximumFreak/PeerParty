//! Initial seeding (`first_use`), legacy-twin adoption, and Player 1 discovery watching.

use std::path::PathBuf;
use std::sync::atomic::Ordering;

use peerparty_protocol::saves::{self as layout, Discovered, Roots, Zone};

use super::state::{State, VFS, full_path, state};
use crate::log;
use crate::saves::copy::{copy_fresh, size_of_tree, write_whole};
use crate::saves::state::{Busy, MAX_COPY, lock_copy, lock_sdk};

/// The first time a game's folder (`seed_root`) is used this run: an older PeerParty's
/// twin of it is copied in, or (`seed`) player 1's, if the player has none of its own.
pub(super) fn first_use(st: &State, zone: Zone, rel: &str, full: &str) {
    let Some(seed) = layout::seed_root(zone, rel) else {
        return;
    };
    let mut key = format!("{}\\{}", zone.dir_name(), seed);
    if key.is_ascii() {
        key.make_ascii_lowercase();
    } else {
        key = key.to_lowercase();
    }
    if lock_sdk(&VFS.seeded, "saves.vfs.seeded").contains(&key) {
        return;
    }
    let _copying = lock_copy(&key);
    if !lock_sdk(&VFS.seeded, "saves.vfs.seeded").insert(key) {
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
        match copy_fresh(&old, &mine) {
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
    if size_of_tree(&from, MAX_COPY) > MAX_COPY {
        log!(
            "saves: player {}: player 1's {real_root} is over {} MB; player {} starts without it",
            st.slot + 1,
            MAX_COPY >> 20,
            st.slot + 1
        );
        return;
    }
    match copy_fresh(&from, &mine) {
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

const MAX_DISCOVERED_BYTES: u64 = 4 * 1024 * 1024;

/// Notes one line in player 1's `discovered.txt`, once.
pub fn note(st: &State, line: Discovered) {
    let _busy = Busy::enter();
    // Hold `VFS.noted` across the read-modify-write so concurrent discoveries
    // cannot overwrite each other's additions to `discovered.txt`.
    let mut n = lock_sdk(&VFS.noted, "saves.vfs.noted");
    if n.contains(&line) || n.len() >= layout::MAX_DISCOVERED {
        return;
    }
    n.insert(line.clone());
    let path = st.first.join(layout::DISCOVERED);
    let text = crate::util::local_store::read_to_string_bounded(&path, MAX_DISCOVERED_BYTES)
        .unwrap_or_default();
    let mut all = Discovered::parse_all(&text);
    if all.contains(&line) {
        return;
    }
    if all.len() >= layout::MAX_DISCOVERED {
        return;
    }
    all.push(line.clone());
    let mut out = String::with_capacity(all.len() * 64);
    for d in &all {
        out.push_str(&d.to_line());
        out.push_str("\r\n");
    }
    match std::fs::create_dir_all(&st.first).and_then(|()| write_whole(&path, out.as_bytes())) {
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
    let Some(st) = state() else { return };
    let text = crate::util::local_store::read_to_string_bounded(
        &st.first.join(layout::DISCOVERED),
        MAX_DISCOVERED_BYTES,
    )
    .unwrap_or_default();
    let mut g = VFS.noted_game_dir.write();
    let mut r = lock_sdk(&VFS.noted_registry, "saves.vfs.noted_registry");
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
    lock_sdk(&VFS.noted_registry, "saves.vfs.noted_registry")
        .iter()
        .cloned()
        .collect()
}

/// Zero-allocation check for whether `path == base` or `path` is under `base\`.
fn same_or_under_bs(path: &str, base: &str) -> bool {
    path.strip_prefix(base)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('\\'))
}

/// Zero-allocation case-insensitive ASCII check for whether `path == base` or `path` is
/// under `base\` (caller guarantees both inputs are ASCII).
fn same_or_under_bs_ascii_ci(path: &str, base: &str) -> bool {
    let pb = path.as_bytes();
    let bb = base.as_bytes();
    pb.get(..bb.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(bb))
        && (pb.len() == bb.len() || pb.get(bb.len()) == Some(&b'\\'))
}

fn registry_matches<'a>(path: &str, keys: impl IntoIterator<Item = &'a str>) -> bool {
    let trimmed = path.trim_matches('\\');
    let trimmed_ascii = trimmed.is_ascii();
    let mut lower_buf: Option<String> = None;
    for k in keys {
        if trimmed_ascii && k.is_ascii() {
            if same_or_under_bs_ascii_ci(trimmed, k) || same_or_under_bs_ascii_ci(k, trimmed) {
                return true;
            }
        } else {
            let p = lower_buf.get_or_insert_with(|| trimmed.to_lowercase());
            if same_or_under_bs(p, k) || same_or_under_bs(k, p) {
                return true;
            }
        }
    }
    false
}

/// Whether player 1's game was seen writing registry key `path` (`Software\...`) or one
/// above or below it.
pub fn written_by_first(path: &str) -> bool {
    let reg = lock_sdk(&VFS.noted_registry, "saves.vfs.noted_registry");
    registry_matches(path, reg.iter().map(String::as_str))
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

#[cfg(test)]
mod tests {
    use super::registry_matches;

    #[test]
    fn exact_match_mixed_case() {
        let keys = ["software\\vendor\\app"];
        assert!(registry_matches("Software\\Vendor\\App", keys));
        assert!(registry_matches("SOFTWARE\\VENDOR\\APP", keys));
    }

    #[test]
    fn parent_and_child_both_directions() {
        let keys = ["software\\vendor\\app"];
        assert!(registry_matches("Software\\Vendor", keys));
        assert!(registry_matches("Software\\Vendor\\App\\SubKey", keys));
    }

    #[test]
    fn trailing_backslashes() {
        let keys = ["software\\vendor\\app"];
        assert!(registry_matches("\\\\Software\\Vendor\\App\\\\", keys));
        assert!(registry_matches("Software\\Vendor\\\\", keys));
    }

    #[test]
    fn near_miss_prefix_rejected() {
        let keys = ["software\\foo"];
        assert!(!registry_matches("Software\\foo_bar", keys));
        assert!(!registry_matches("Software\\foobar", keys));
        assert!(!registry_matches("Software\\fo", keys));
    }

    #[test]
    fn non_ascii_unicode_paths() {
        let keys = ["software\\café\\app"];
        assert!(registry_matches("Software\\CAFÉ\\App", keys));
        assert!(registry_matches("Software\\CAFÉ", keys));
        assert!(registry_matches("Software\\CAFÉ\\App\\Sub", keys));
        assert!(!registry_matches("Software\\CAFÉ_extra", keys));
    }

    #[test]
    fn empty_string_behavior() {
        assert!(!registry_matches("", ["software\\vendor\\app"]));
        assert!(!registry_matches("\\\\", ["software\\vendor\\app"]));
        assert!(registry_matches("", [""]));
        assert!(registry_matches("", ["\\leading"]));
    }
}
