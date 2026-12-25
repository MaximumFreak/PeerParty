//! Hot-path save-id matching, ANSI decoding, and first-touch save copying.
//!
//! Downward module below `hooks::path`: depends on `state`, `copy`, `guess`, and `vfs`.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use crate::log;
use crate::sys::read;

use super::copy::{copy_fresh, is_empty_dir, replace, size_of_tree, worth_copying};
use super::guess::{guess_earlier, guess_gfwl};
use super::state::{BUSY, MAX_COPY, Pair, STATE, lock_sdk};
use super::vfs;

/// Where `path`'s save comes from, in the order to try: (root, source, once, fallback),
/// the root being the path up to the end of the component holding the id.
pub(super) fn sources_of(path: &str, pairs: &[Pair]) -> Vec<(String, String, bool, bool)> {
    let lower = path.to_ascii_lowercase();
    let mut out = Vec::new();
    for pair in pairs {
        let needle = pair.ours_lower.as_str();
        let mut from = 0;
        while let Some(i) = lower[from..].find(needle).map(|i| i + from) {
            let end = i + needle.len();
            let before = lower[..i].chars().next_back();
            let after = lower[end..].chars().next();
            let edge = |c: Option<char>| c.is_none_or(|c| !c.is_ascii_alphanumeric());
            if edge(before) && edge(after) {
                let next = |at: usize| path[at..].find(['\\', '/']).map_or(path.len(), |j| at + j);
                let mut stop = next(end);
                // Steam's folder for an account holds every game's files: under it, only
                // this game's folder (`userdata\<account>\<app id>`) is the save.
                if lower[..i]
                    .trim_end_matches(['\\', '/'])
                    .rsplit(['\\', '/'])
                    .next()
                    == Some("userdata")
                    && stop < path.len()
                {
                    stop = next(stop + 1);
                }
                let root = path[..stop].to_string();
                let source = if pair.from.is_empty() {
                    String::new()
                } else {
                    format!("{}{}{}", &path[..i], pair.from, &path[end..stop])
                };
                out.push((root, source, pair.once, pair.fallback));
                break;
            }
            from = end;
        }
    }
    out
}

/// For an id-keyed save in a later player's copy: the player's own path for `real`.
fn sandboxed(real: &str) -> Option<PathBuf> {
    let st = vfs::state().filter(|s| s.slot != 0)?;
    let full = vfs::full_path(real)?;
    let (zone, rel) = st.compiled.classify_cow(&full)?;
    Some(peerparty_protocol::saves::sandbox_path(&st.fs, zone, &rel))
}

/// A path the game opens or probes: copy its save in first, if it has one to start from.
fn seen(path: &str) {
    // One spelling per save ("C:/x", "x" from the game's folder, "\\?\C:\x"), so DONE
    // knows a save it has copied whichever way the game names it next (under
    // --copy-saves a second copy would replace what this run has saved since).
    let full = vfs::full_path(path).unwrap_or_else(|| path.to_string());
    let path = match full.strip_prefix(r"\\?\") {
        Some(rest) if !rest.to_ascii_uppercase().starts_with(r"UNC\") => rest,
        _ => full.as_str(),
    };
    // Matched in place: this runs for every file the game opens, and the ids are
    // only copied for the rare line below.
    let found = sources_of(path, &STATE.pairs.read());
    if found
        .first()
        .is_some_and(|(root, ..)| !worth_copying(root, std::env::var("TEMP").ok().as_deref()))
    {
        return;
    }
    let Some((root, _, once, _)) = found.first().cloned() else {
        // Say which save-like paths the game uses that carry none of the ids, so a game
        // that names its saves some other way shows up in the log.
        if STATE.unmatched_shown.load(Ordering::Relaxed) < 40 {
            let lower = path.to_ascii_lowercase();
            if (lower.contains("savegame") || lower.contains("my games"))
                && STATE.unmatched_shown.fetch_add(1, Ordering::Relaxed) < 40
            {
                let ids = STATE
                    .pairs
                    .read()
                    .iter()
                    .map(|p| p.ours.clone())
                    .collect::<Vec<_>>()
                    .join(", ");
                log!("saves: the game's save path {path} holds none of the ids {ids}");
            }
        }
        return;
    };
    let _copying = crate::sys::lock(&STATE.copying);
    if !lock_sdk(&STATE.done, "saves.done").insert(root.to_ascii_lowercase()) {
        return;
    }
    // A later player's id-keyed save is in its own folder: the copy goes there, from
    // its own earlier one if it has it, else player 1's.
    let root_p = sandboxed(&root).unwrap_or_else(|| PathBuf::from(&root));
    // Never over a save the new id has; an empty folder is no save yet.
    if once && root_p.exists() && !is_empty_dir(&root_p) {
        log!(
            "saves: {} is the game's own already; nothing copied",
            root_p.display()
        );
        return;
    }
    let tried: Vec<&(String, String, bool, bool)> = found
        .iter()
        .filter(|f| f.0.eq_ignore_ascii_case(&root))
        .collect();
    // The order: the save under an id listed as an earlier one, one told from its
    // neighbours (a SteamID of its own only), then steam_api's.
    let want_dir = if root.len() < path.len() || root_p.is_dir() {
        Some(true)
    } else if root_p.is_file() {
        Some(false)
    } else {
        None
    };
    let own_first = |p: &str| {
        sandboxed(p)
            .filter(|s| s.exists())
            .unwrap_or_else(|| PathBuf::from(p))
    };
    let source = tried
        .iter()
        .filter(|f| !f.1.is_empty())
        .map(|f| (own_first(&f.1), f.3))
        .find(|(p, fallback)| !fallback && p.exists())
        .map(|(p, _)| p);
    let source = source.or_else(|| {
        if once && tried.iter().any(|f| f.3) {
            guess_earlier(&root_p).or_else(|| guess_gfwl(&root_p, want_dir))
        } else {
            None
        }
    });
    let source = source.or_else(|| {
        tried
            .iter()
            .find(|f| f.3 && !f.1.is_empty() && Path::new(&f.1).exists())
            .map(|f| PathBuf::from(&f.1))
    });
    let Some(source_p) = source else {
        let listed: Vec<&str> = found
            .iter()
            .map(|f| f.1.as_str())
            .filter(|s| !s.is_empty())
            .collect();
        log!(
            "saves: {root} has nothing to start from ({})",
            listed.join(", ")
        );
        return;
    };
    let source = source_p.display().to_string();
    // Either way the copy runs inside the game's file call.
    if size_of_tree(&source_p, MAX_COPY) > MAX_COPY {
        log!(
            "saves: {source} is over {} MB; not copied to {root}",
            MAX_COPY >> 20
        );
        return;
    }
    if once {
        if root_p.is_dir() {
            // Empty (above): copy_fresh puts the copy in its place.
            let _ = std::fs::remove_dir(&root_p);
        }
        match copy_fresh(&source_p, &root_p) {
            Ok(n) => log!(
                "saves: {source} -> {} ({n} files copied, once)",
                root_p.display()
            ),
            Err(e) => log!(
                "saves: copying {source} -> {} failed: {e}",
                root_p.display()
            ),
        }
        return;
    }
    match replace(&source_p, &root_p) {
        Ok((n, Some(b))) => log!(
            "saves: {source} -> {} ({n} files copied; what was there is now {})",
            root_p.display(),
            b.display()
        ),
        Ok((n, None)) => log!("saves: {source} -> {} ({n} files copied)", root_p.display()),
        Err(e) => log!(
            "saves: replacing {} with {source} failed ({e}); it is as it was",
            root_p.display()
        ),
    }
}

fn contains_ascii_ci_u16(hay: &[u16], needle_lower: &[u8]) -> bool {
    if needle_lower.is_empty() || !needle_lower.is_ascii() {
        return true;
    }
    let n = needle_lower.len();
    if hay.len() < n {
        return false;
    }
    let first = needle_lower[0];
    let first_upper = first.to_ascii_uppercase();
    for i in 0..=hay.len() - n {
        let c = hay[i];
        if c != first as u16 && c != first_upper as u16 {
            continue;
        }
        if hay[i + 1..i + n]
            .iter()
            .zip(&needle_lower[1..])
            .all(|(&h, &b)| h <= 0x7f && (h as u8).to_ascii_lowercase() == b)
        {
            return true;
        }
    }
    false
}

fn contains_ascii_ci_u8(hay: &[u8], needle_lower: &[u8]) -> bool {
    if needle_lower.is_empty() || !needle_lower.is_ascii() {
        return true;
    }
    let n = needle_lower.len();
    if hay.len() < n {
        return false;
    }
    let first = needle_lower[0];
    let first_upper = first.to_ascii_uppercase();
    for i in 0..=hay.len() - n {
        let c = hay[i];
        if c != first && c != first_upper {
            continue;
        }
        if hay[i + 1..i + n]
            .iter()
            .zip(&needle_lower[1..])
            .all(|(&h, &b)| h.to_ascii_lowercase() == b)
        {
            return true;
        }
    }
    false
}

fn is_abs_win_u16(s: &[u16]) -> bool {
    (s.len() >= 3
        && s[0] <= 0x7f
        && (s[0] as u8).is_ascii_alphabetic()
        && s[1] == b':' as u16
        && (s[2] == b'\\' as u16 || s[2] == b'/' as u16))
        || (s.len() >= 2
            && (s[0] == b'\\' as u16 || s[0] == b'/' as u16)
            && (s[1] == b'\\' as u16 || s[1] == b'/' as u16))
}

fn is_abs_win_u8(s: &[u8]) -> bool {
    (s.len() >= 3 && s[0].is_ascii_alphabetic() && s[1] == b':' && (s[2] == b'\\' || s[2] == b'/'))
        || (s.len() >= 2 && (s[0] == b'\\' || s[0] == b'/') && (s[1] == b'\\' || s[1] == b'/'))
}

/// Fast zero-allocation pre-filter for `touch`: skips `read::wstr` (`VirtualQuery`),
/// `GetFullPathNameW`, and all string allocations for absolute paths that contain none
/// of `PAIRS`'s ids (and no save-like hint while `UNMATCHED_SHOWN < 40`). Relative paths
/// fall through so `GetFullPathNameW` resolves CWD.
///
/// # Safety
/// `name` may be any pointer; low/null pointers are rejected before reading and reads are
/// bounded by `readable_end`.
pub(super) unsafe fn might_match_w(name: *const u16) -> bool {
    if (name as usize) < 0x10000 {
        return false;
    }
    if !name.is_aligned() {
        return true;
    }
    let Some(end) = crate::sys::win::readable_end(name as usize) else {
        return false;
    };
    let max_len = (end.saturating_sub(name as usize) / std::mem::size_of::<u16>()).min(32768);
    let mut len = 0usize;
    // SAFETY: `len < max_len` stays inside the readable region reported by `readable_end`, and `name` is aligned.
    while len < max_len && unsafe { *name.add(len) } != 0 {
        len += 1;
    }
    if len == 0 || len == max_len {
        return false;
    }
    // SAFETY: The loop above verified `name[..len]` is aligned and readable without NUL terminators.
    let s = unsafe { std::slice::from_raw_parts(name, len) };
    if !is_abs_win_u16(s) {
        return true;
    }
    let pairs = STATE.pairs.read();
    if pairs
        .iter()
        .any(|p| contains_ascii_ci_u16(s, p.ours_lower.as_bytes()))
    {
        return true;
    }
    STATE.unmatched_shown.load(Ordering::Relaxed) < 40
        && (contains_ascii_ci_u16(s, b"savegame") || contains_ascii_ci_u16(s, b"my games"))
}

/// As `might_match_w`, for an ANSI (`*const u8`) path.
///
/// # Safety
/// `name` may be any pointer; low/null pointers are rejected before reading and reads are
/// bounded by `readable_end`.
pub(super) unsafe fn might_match_a(name: *const u8) -> bool {
    if (name as usize) < 0x10000 {
        return false;
    }
    let Some(end) = crate::sys::win::readable_end(name as usize) else {
        return false;
    };
    let max_len = end.saturating_sub(name as usize).min(32768);
    let mut len = 0usize;
    // SAFETY: `len < max_len` stays inside the readable region reported by `readable_end`.
    while len < max_len && unsafe { *name.add(len) } != 0 {
        len += 1;
    }
    if len == 0 || len == max_len {
        return false;
    }
    // SAFETY: The loop above verified `name[..len]` is mapped and readable.
    let s = unsafe { std::slice::from_raw_parts(name, len) };
    if !is_abs_win_u8(s) {
        return true;
    }
    let pairs = STATE.pairs.read();
    if pairs
        .iter()
        .any(|p| contains_ascii_ci_u8(s, p.ours_lower.as_bytes()))
    {
        return true;
    }
    STATE.unmatched_shown.load(Ordering::Relaxed) < 40
        && (contains_ascii_ci_u8(s, b"savegame") || contains_ascii_ci_u8(s, b"my games"))
}

/// Called with every path the game opens or probes.
pub(super) fn touch(name: *const u16) {
    if !STATE.active.load(Ordering::Acquire) || name.is_null() || BUSY.with(|b| b.get()) {
        return;
    }
    BUSY.with(|b| b.set(true));
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: `name` is the non-null UTF-16 path passed to the hooked Win32 API.
        if unsafe { might_match_w(name) }
            && let Some(path) = read::wstr(name as usize)
        {
            seen(&path);
        }
    });
    BUSY.with(|b| b.set(false));
}

/// As `touch`, for an ANSI path (the system code page).
pub(super) fn touch_a(name: *const u8) {
    if !STATE.active.load(Ordering::Acquire) || name.is_null() || BUSY.with(|b| b.get()) {
        return;
    }
    BUSY.with(|b| b.set(true));
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: `name` is the non-null ANSI path passed to the hooked Win32 API.
        if unsafe { might_match_a(name) }
            && let Some(path) = ansi(name)
        {
            seen(&path);
        }
    });
    BUSY.with(|b| b.set(false));
}

pub(crate) fn ansi(p: *const u8) -> Option<String> {
    use windows_sys::Win32::Globalization::{CP_ACP, MultiByteToWideChar};
    if (p as usize) < 0x10000 {
        return None;
    }
    let end = crate::sys::win::readable_end(p as usize)?;
    let max = (end - p as usize).min(32768);
    let mut len = 0usize;
    // SAFETY: `len < max` stays inside the readable region reported by `readable_end`.
    while len < max && unsafe { *p.add(len) } != 0 {
        len += 1;
    }
    if len == 0 || len == max {
        return None;
    }
    // SAFETY: Sizing query only; `p` is readable for `len` bytes and output buffer is null with size 0.
    let n = unsafe { MultiByteToWideChar(CP_ACP, 0, p, len as i32, std::ptr::null_mut(), 0) };
    if n <= 0 {
        return None;
    }
    let mut w = vec![0u16; n as usize];
    // SAFETY: `p` is readable for `len` bytes and `w` has capacity for `n` UTF-16 code units.
    let n = unsafe { MultiByteToWideChar(CP_ACP, 0, p, len as i32, w.as_mut_ptr(), n) };
    (n > 0).then(|| String::from_utf16_lossy(&w[..n as usize]))
}
