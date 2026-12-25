//! Neighbour-save guessing helpers for SteamID and GFWL XUID adoption.
//!
//! Leaf module below `touch` and `adopt`: depends only on `super::state`.

use std::path::{Path, PathBuf};

use crate::log;

use super::state::{STATE, lock_sdk};

/// Where `token` sits in `name` as a whole token (nothing alphanumeric either side).
fn find_token(name: &str, token: &str) -> Option<usize> {
    let lower = name.to_ascii_lowercase();
    let mut from = 0;
    while let Some(i) = lower[from..].find(token).map(|i| i + from) {
        let end = i + token.len();
        let edge = |c: Option<char>| c.is_none_or(|c| !c.is_ascii_alphanumeric());
        if edge(lower[..i].chars().next_back()) && edge(lower[end..].chars().next()) {
            return Some(i);
        }
        from = end;
    }
    None
}

/// The newest modified time of any file under `p` (looking at no more than 10,000
/// entries); None for a folder without files.
fn newest_in(p: &Path) -> Option<std::time::SystemTime> {
    fn walk(p: &Path, seen: &mut usize, best: &mut Option<std::time::SystemTime>) {
        let Ok(meta) = std::fs::symlink_metadata(p) else {
            return;
        };
        *seen += 1;
        if *seen > 10_000 {
            return;
        }
        if meta.is_dir() {
            for e in std::fs::read_dir(p).into_iter().flatten().flatten() {
                walk(&e.path(), seen, best);
            }
        } else if let Ok(t) = meta.modified() {
            *best = Some(best.map_or(t, |b| b.max(t)));
        }
    }
    let mut best = None;
    walk(p, &mut 0, &mut best);
    best
}

/// The saves beside `root` (the save under SteamID `own`, by its SteamID or account id)
/// that may be an earlier PeerParty SteamID's: the same name with another PeerParty
/// SteamID in it (account 0x7800_0000 and up, where no real one is: steamids.rs), none of
/// `never`'s. Each with its newest file's time; None when it holds no file.
pub(super) fn earlier_candidates(
    root: &Path,
    own: u64,
    never: &[u64],
) -> Vec<(PathBuf, Option<std::time::SystemTime>)> {
    let (Some(parent), Some(name)) = (root.parent(), root.file_name().and_then(|n| n.to_str()))
    else {
        return Vec::new();
    };
    let forms = [(own.to_string(), true), ((own as u32).to_string(), false)];
    let Some((token, wide, at)) = forms
        .iter()
        .find_map(|(t, wide)| find_token(name, t).map(|at| (t.as_str(), *wide, at)))
    else {
        return Vec::new();
    };
    let (prefix, suffix) = (
        name[..at].to_ascii_lowercase(),
        name[at + token.len()..].to_ascii_lowercase(),
    );
    let mut out = Vec::new();
    for e in std::fs::read_dir(parent).into_iter().flatten().flatten() {
        let n = e.file_name().to_string_lossy().to_ascii_lowercase();
        if n.len() <= prefix.len() + suffix.len()
            || !n.starts_with(&prefix)
            || !n.ends_with(&suffix)
        {
            continue;
        }
        let mid = &n[prefix.len()..n.len() - suffix.len()];
        if !mid.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(v) = mid.parse::<u64>() else { continue };
        let id = if wide {
            if v >> 32 != own >> 32 {
                continue;
            }
            v
        } else {
            match u32::try_from(v) {
                Ok(a) => (own & !0xffff_ffff) | a as u64,
                Err(_) => continue,
            }
        };
        if (id as u32) < 0x7800_0000
            || id as u32 == own as u32
            || never.iter().any(|x| *x as u32 == id as u32)
        {
            continue;
        }
        out.push((e.path(), newest_in(&e.path())));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// The candidate whose newest file is the newest; one without files never wins.
pub(super) fn pick_newest(
    candidates: &[(PathBuf, Option<std::time::SystemTime>)],
) -> Option<PathBuf> {
    candidates
        .iter()
        .filter_map(|(p, t)| t.map(|t| (p, t)))
        .max_by_key(|(_, t)| *t)
        .map(|(p, _)| p.clone())
}

/// For `root`, a SteamID of its own's save with no earlier SteamID listed: the save under
/// an earlier PeerParty SteamID beside it, if one can be told (module docs). Every
/// candidate is logged, and why the one taken was.
pub(super) fn guess_earlier(root: &Path) -> Option<PathBuf> {
    let (own, never) = lock_sdk(&STATE.guess, "saves.guess").clone()?;
    let candidates = earlier_candidates(root, own, &never);
    if candidates.is_empty() {
        return None;
    }
    let ago = |t: &Option<std::time::SystemTime>| match t {
        Some(t) => format!(
            "newest file {} s old",
            t.elapsed().map_or(0, |d| d.as_secs())
        ),
        None => "no files".to_string(),
    };
    for (p, t) in &candidates {
        log!(
            "saves: earlier SteamID of this PC's? candidate {} ({})",
            p.display(),
            ago(t)
        );
    }
    let chosen = pick_newest(&candidates);
    match &chosen {
        Some(p) => {
            let with_files = candidates.iter().filter(|c| c.1.is_some()).count();
            let why = if with_files == 1 {
                "the only one with files".to_string()
            } else {
                format!("the newest files of {with_files}")
            };
            log!(
                "saves: {} taken as this PC's earlier SteamID's save for {}: {why}",
                p.display(),
                root.display()
            );
        }
        None => log!(
            "saves: no candidate for {} holds files; steam_api's save is next",
            root.display()
        ),
    }
    chosen
}

/// Sibling entries beside `root` (a GFWL save path carrying `own` as hex XUID) whose
/// name has the same prefix/suffix around another 13..=16-digit hex XUID not in `never`.
/// When `want_dir` is `Some(true)` only directories match; when `Some(false)` (or when
/// `suffix` begins with `.`) only regular files match.
pub(super) fn gfwl_candidates(
    root: &Path,
    own: u64,
    never: &[u64],
    want_dir: Option<bool>,
) -> Vec<(PathBuf, Option<std::time::SystemTime>)> {
    let (Some(parent), Some(name)) = (root.parent(), root.file_name().and_then(|n| n.to_str()))
    else {
        return Vec::new();
    };
    let forms = [format!("{own:016x}"), format!("{own:x}")];
    let Some((token, at)) = forms
        .iter()
        .find_map(|t| find_token(name, t).map(|at| (t.as_str(), at)))
    else {
        return Vec::new();
    };
    let (prefix, suffix) = (
        name[..at].to_ascii_lowercase(),
        name[at + token.len()..].to_ascii_lowercase(),
    );
    let expect_dir = want_dir.or_else(|| suffix.starts_with('.').then_some(false));
    let mut out = Vec::new();
    for e in std::fs::read_dir(parent).into_iter().flatten().flatten() {
        let n = e.file_name().to_string_lossy().to_ascii_lowercase();
        if n.len() <= prefix.len() + suffix.len()
            || !n.starts_with(&prefix)
            || !n.ends_with(&suffix)
        {
            continue;
        }
        let mid = &n[prefix.len()..n.len() - suffix.len()];
        if !(13..=16).contains(&mid.len()) || !mid.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let Ok(id) = u64::from_str_radix(mid, 16) else {
            continue;
        };
        if id == 0 || id == own || never.contains(&id) {
            continue;
        }
        if let Some(dir) = expect_dir {
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() != dir {
                continue;
            }
        }
        out.push((e.path(), newest_in(&e.path())));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// For `root`, a synthetic GFWL XUID save with no earlier PeerParty save found: adopt
/// from the newest existing sibling XUID save beside it (excluding other PeerParty slots).
pub(super) fn guess_gfwl(root: &Path, want_dir: Option<bool>) -> Option<PathBuf> {
    let (own, never) = lock_sdk(&STATE.guess_gfwl, "saves.guess_gfwl").clone()?;
    let candidates = gfwl_candidates(root, own, &never, want_dir);
    if candidates.is_empty() {
        return None;
    }
    let ago = |t: &Option<std::time::SystemTime>| match t {
        Some(t) => format!(
            "newest file {} s old",
            t.elapsed().map_or(0, |d| d.as_secs())
        ),
        None => "no files".to_string(),
    };
    for (p, t) in &candidates {
        log!(
            "saves: existing GFWL XUID save? candidate {} ({})",
            p.display(),
            ago(t)
        );
    }
    let chosen = pick_newest(&candidates);
    match &chosen {
        Some(p) => {
            let with_files = candidates.iter().filter(|c| c.1.is_some()).count();
            let why = if with_files == 1 {
                "the only one with files".to_string()
            } else {
                format!("the newest files of {with_files}")
            };
            log!(
                "saves: {} adopted as existing GFWL save for {}: {why}",
                p.display(),
                root.display()
            );
        }
        None => log!(
            "saves: no GFWL candidate for {} holds files",
            root.display()
        ),
    }
    chosen
}
