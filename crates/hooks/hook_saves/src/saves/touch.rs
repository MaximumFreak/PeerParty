//! Hot-path save-id matching, ANSI decoding, and first-touch save copying.
//!
//! Downward module below `hooks::path`: depends on `state`, `copy`, `guess`, and `vfs`.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use crate::log;
use crate::sys::read;

use super::copy::{
    copy_fresh_bounded, is_empty_dir, is_over_limit, replace_bounded, worth_copying,
};
use super::guess::{guess_earlier, guess_gfwl};
use super::state::{BUSY, Busy, MAX_COPY, Pair, STATE, lock_sdk};
use super::vfs;

/// Where `path`'s save comes from, in the order to try: (root, source, once, fallback),
/// the root being the path up to the end of the component holding the id.
pub(super) fn sources_of(path: &str, pairs: &[Pair]) -> Vec<(String, String, bool, bool)> {
    let mut buf = [0u8; 512];
    let lower_stack = if path.len() <= buf.len() {
        for (dst, src) in buf.iter_mut().zip(path.as_bytes()) {
            *dst = src.to_ascii_lowercase();
        }
        buf.get(..path.len())
            .and_then(|b| std::str::from_utf8(b).ok())
    } else {
        None
    };
    let lower_owned = lower_stack.is_none().then(|| path.to_ascii_lowercase());
    let lower: &str = lower_stack.or(lower_owned.as_deref()).unwrap_or("");
    let mut out = Vec::new();
    for pair in pairs {
        let needle = pair.ours_lower.as_str();
        let mut from = 0;
        while let Some(i) = lower
            .get(from..)
            .and_then(|s| s.find(needle))
            .map(|j| j + from)
        {
            let end = i.saturating_add(needle.len());
            let before = lower.get(..i).and_then(|s| s.chars().next_back());
            let after = lower.get(end..).and_then(|s| s.chars().next());
            let edge = |c: Option<char>| c.is_none_or(|c| !c.is_ascii_alphanumeric());
            if edge(before) && edge(after) {
                let next = |at: usize| {
                    path.get(at..)
                        .and_then(|s| s.find(['\\', '/']))
                        .map_or(path.len(), |j| at + j)
                };
                let mut stop = next(end);
                // Steam's folder for an account holds every game's files: under it, only
                // this game's folder (`userdata\<account>\<app id>`) is the save.
                if lower
                    .get(..i)
                    .and_then(|s| s.trim_end_matches(['\\', '/']).rsplit(['\\', '/']).next())
                    == Some("userdata")
                    && stop < path.len()
                {
                    stop = next(stop + 1);
                }
                if let Some(root) = path.get(..stop) {
                    let source = if pair.from.is_empty() {
                        String::new()
                    } else if let (Some(prefix), Some(suffix)) =
                        (path.get(..i), path.get(end..stop))
                    {
                        format!("{prefix}{}{suffix}", pair.from)
                    } else {
                        String::new()
                    };
                    out.push((root.to_string(), source, pair.once, pair.fallback));
                }
                break;
            }
            if end <= from {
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
        Some(rest)
            if !rest
                .as_bytes()
                .get(..4)
                .is_some_and(|p| p.eq_ignore_ascii_case(br"UNC\")) =>
        {
            rest
        }
        _ => full.as_str(),
    };
    // Matched in place: this runs for every file the game opens, and the ids are
    // only copied for the rare line below.
    static TEMP_DIR: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    let found = sources_of(path, &STATE.pairs.read());
    if found.first().is_some_and(|(root, ..)| {
        !worth_copying(
            root,
            TEMP_DIR
                .get_or_init(|| std::env::var("TEMP").ok())
                .as_deref(),
        )
    }) {
        return;
    }
    let Some((root, _, once, _)) = found.first().cloned() else {
        // Say which save-like paths the game uses that carry none of the ids, so a game
        // that names its saves some other way shows up in the log.
        if STATE.unmatched_shown.load(Ordering::Relaxed) < 40 {
            let b = path.as_bytes();
            if (b.windows(8).any(|w| w.eq_ignore_ascii_case(b"savegame"))
                || b.windows(8).any(|w| w.eq_ignore_ascii_case(b"my games")))
                && STATE.unmatched_shown.fetch_add(1, Ordering::Relaxed) < 40
            {
                let ids = STATE
                    .pairs
                    .read()
                    .iter()
                    .map(|p| p.ours.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                log!("saves: the game's save path {path} holds none of the ids {ids}");
            }
        }
        return;
    };
    let _copying = crate::saves::state::lock_copy(&root);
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
    if once {
        if root_p.is_dir() {
            // Empty (above): copy_fresh_bounded puts the copy in its place.
            let _ = std::fs::remove_dir(&root_p);
        }
        match copy_fresh_bounded(&source_p, &root_p, MAX_COPY) {
            Ok(n) => log!(
                "saves: {source} -> {} ({n} files copied, once)",
                root_p.display()
            ),
            Err(e) if is_over_limit(&e) => log!(
                "saves: {source} is over {} MB; not copied to {root}",
                MAX_COPY >> 20
            ),
            Err(e) => log!(
                "saves: copying {source} -> {} failed: {e}",
                root_p.display()
            ),
        }
        return;
    }
    match replace_bounded(&source_p, &root_p, MAX_COPY) {
        Ok((n, Some(b))) => log!(
            "saves: {source} -> {} ({n} files copied; what was there is now {})",
            root_p.display(),
            b.display()
        ),
        Ok((n, None)) => log!("saves: {source} -> {} ({n} files copied)", root_p.display()),
        Err(e) if is_over_limit(&e) => log!(
            "saves: {source} is over {} MB; not copied to {root}",
            MAX_COPY >> 20
        ),
        Err(e) => log!(
            "saves: replacing {} with {source} failed ({e}); it is as it was",
            root_p.display()
        ),
    }
}

fn contains_ascii_ci<T: Copy>(
    hay: &[T],
    needle_lower: &[u8],
    to_ascii_lower: impl Fn(T) -> Option<u8>,
) -> bool {
    if needle_lower.is_empty() || !needle_lower.is_ascii() {
        return true;
    }
    let Some((&first, rest)) = needle_lower.split_first() else {
        return true;
    };
    let n = needle_lower.len();
    if hay.len() < n {
        return false;
    }
    hay.windows(n).any(|w| {
        w.split_first().is_some_and(|(&h0, tail)| {
            to_ascii_lower(h0) == Some(first)
                && tail
                    .iter()
                    .zip(rest)
                    .all(|(&h, &b)| to_ascii_lower(h) == Some(b))
        })
    })
}

fn is_abs_win_u16(s: &[u16]) -> bool {
    matches!(
        s,
        [d, c, sep, ..]
            if *d <= 0x7f
                && (*d as u8).is_ascii_alphabetic()
                && *c == u16::from(b':')
                && (*sep == u16::from(b'\\') || *sep == u16::from(b'/'))
    ) || matches!(
        s,
        [a, b, ..]
            if (*a == u16::from(b'\\') || *a == u16::from(b'/'))
                && (*b == u16::from(b'\\') || *b == u16::from(b'/'))
    )
}

fn is_abs_win_u8(s: &[u8]) -> bool {
    matches!(s, [d, b':', b'\\' | b'/', ..] if d.is_ascii_alphabetic())
        || matches!(s, [b'\\' | b'/', b'\\' | b'/', ..])
}

enum Scratch<T> {
    Stack([T; 512], usize),
    Heap(Vec<T>),
}

impl<T> Scratch<T> {
    fn as_slice(&self) -> &[T] {
        match self {
            Self::Stack(buf, len) => buf.get(..*len).unwrap_or(buf),
            Self::Heap(v) => v.as_slice(),
        }
    }
}

unsafe fn copy_bounded_prefix<T: Copy + Default + PartialEq>(
    name: *const T,
    max_len: usize,
) -> Option<Scratch<T>> {
    const STACK_CAP: usize = 512;
    let zero = T::default();
    let mut stack = [zero; STACK_CAP];
    let mut heap: Option<Vec<T>> = None;
    let mut len = 0usize;
    while len < max_len {
        // SAFETY: `len < max_len` stays inside the readable region reported by `readable_end`.
        // Residual TOCTOU: another thread could unmap or reprotect the page between
        // `readable_end` and this dereference. That race is inherent to in-process hooking
        // of arbitrary caller pointers without kernel-level memory-pinning guarantees.
        let ch = unsafe { *name.add(len) };
        if ch == zero {
            return if len > 0 {
                Some(match heap {
                    Some(v) => Scratch::Heap(v),
                    None => Scratch::Stack(stack, len),
                })
            } else {
                None
            };
        }
        if let Some(v) = heap.as_mut() {
            v.push(ch);
        } else if let Some(slot) = stack.get_mut(len) {
            *slot = ch;
        } else {
            let mut v = Vec::with_capacity(max_len.min(1024));
            v.extend_from_slice(&stack);
            v.push(ch);
            heap = Some(v);
        }
        len += 1;
    }
    None
}

unsafe fn might_match_raw<T: Copy + Default + PartialEq>(
    name: *const T,
    check_align: bool,
    is_abs: fn(&[T]) -> bool,
    to_ascii_lower: fn(T) -> Option<u8>,
) -> bool {
    if (name as usize) < 0x10000 {
        return false;
    }
    if check_align && !name.is_aligned() {
        return true;
    }
    let Some(end) = crate::sys::win::readable_end(name as usize) else {
        return false;
    };
    let max_len = (end.saturating_sub(name as usize) / std::mem::size_of::<T>()).min(32768);
    // Copy the bounded prefix into an owned scratch buffer before touching any lock so we
    // never hold a borrowed slice into arbitrary caller memory across `STATE.pairs.read()`.
    // SAFETY: `name` is non-low (and aligned when `check_align` is set) and `max_len` is
    // bounded by `readable_end`.
    let Some(buf) = (unsafe { copy_bounded_prefix(name, max_len) }) else {
        return false;
    };
    let s = buf.as_slice();
    if !is_abs(s) {
        return true;
    }
    let pairs = STATE.pairs.read();
    if pairs
        .iter()
        .any(|p| contains_ascii_ci(s, p.ours_lower.as_bytes(), to_ascii_lower))
    {
        return true;
    }
    STATE.unmatched_shown.load(Ordering::Relaxed) < 40
        && (contains_ascii_ci(s, b"savegame", to_ascii_lower)
            || contains_ascii_ci(s, b"my games", to_ascii_lower))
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
    // SAFETY: Caller guarantees `might_match_w` safety contract.
    unsafe {
        might_match_raw(name, true, is_abs_win_u16, |h| {
            (h <= 0x7f).then(|| (h as u8).to_ascii_lowercase())
        })
    }
}

/// As `might_match_w`, for an ANSI (`*const u8`) path.
///
/// # Safety
/// `name` may be any pointer; low/null pointers are rejected before reading and reads are
/// bounded by `readable_end`.
pub(super) unsafe fn might_match_a(name: *const u8) -> bool {
    // SAFETY: Caller guarantees `might_match_a` safety contract.
    unsafe { might_match_raw(name, false, is_abs_win_u8, |h| Some(h.to_ascii_lowercase())) }
}

/// Called with every path the game opens or probes.
pub(super) fn touch(name: *const u16) {
    if !STATE.active.load(Ordering::Acquire) || name.is_null() || BUSY.with(|b| b.get()) {
        return;
    }
    let _busy = Busy::enter();
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: `name` is the non-null UTF-16 path passed to the hooked Win32 API.
        if unsafe { might_match_w(name) }
            && let Some(path) = read::wstr(name as usize)
        {
            seen(&path);
        }
    });
}

/// As `touch`, for an ANSI path (the system code page).
pub(super) fn touch_a(name: *const u8) {
    if !STATE.active.load(Ordering::Acquire) || name.is_null() || BUSY.with(|b| b.get()) {
        return;
    }
    let _busy = Busy::enter();
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: `name` is the non-null ANSI path passed to the hooked Win32 API.
        if unsafe { might_match_a(name) }
            && let Some(path) = ansi(name)
        {
            seen(&path);
        }
    });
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
    (n > 0).then(|| String::from_utf16_lossy(w.get(..n as usize).unwrap_or(&w)))
}
