//! Reading Windows `.lnk` (MS-SHLLINK) shortcuts from Desktop and Start Menu folders so
//! scanned game folders can prefer the program a shortcut already points to.
//!
//! Parsed directly from the binary format with strict bounds checks rather than through
//! COM `IShellLinkW`, avoiding apartment state on background scan threads and keeping the
//! parser testable on synthetic buffers.

use std::collections::HashSet;
#[cfg(any(windows, test))]
use std::fs;
use std::path::{Path, PathBuf};

#[cfg(any(windows, test))]
const HEADER_SIZE: u32 = 0x4C;
#[cfg(any(windows, test))]
const LINK_CLSID: [u8; 16] = [
    0x01, 0x14, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46,
];

#[cfg(any(windows, test))]
const HAS_LINK_TARGET_ID_LIST: u32 = 1 << 0;
#[cfg(any(windows, test))]
const HAS_LINK_INFO: u32 = 1 << 1;
#[cfg(any(windows, test))]
const HAS_NAME: u32 = 1 << 2;
#[cfg(any(windows, test))]
const HAS_RELATIVE_PATH: u32 = 1 << 3;
#[cfg(any(windows, test))]
const HAS_WORKING_DIR: u32 = 1 << 4;
#[cfg(any(windows, test))]
const HAS_ARGUMENTS: u32 = 1 << 5;
#[cfg(any(windows, test))]
const HAS_ICON_LOCATION: u32 = 1 << 6;
#[cfg(any(windows, test))]
const IS_UNICODE: u32 = 1 << 7;

#[cfg(any(windows, test))]
const VOLUME_ID_AND_LOCAL_BASE_PATH: u32 = 1 << 0;
#[cfg(any(windows, test))]
const ENV_VAR_BLOCK_SIG: u32 = 0xA000_0001;
#[cfg(any(windows, test))]
const ENV_VAR_BLOCK_SIZE: usize = 0x314;

/// Cap on `.lnk` file size read from disk (1 MiB) and traversal limits.
#[cfg(any(windows, test))]
const MAX_LNK_BYTES: u64 = 1024 * 1024;
#[cfg(windows)]
const MAX_LNK_DEPTH: usize = 5;
#[cfg(windows)]
const MAX_LNK_FILES: usize = 4096;

#[cfg(any(windows, test))]
struct ParsedLnk {
    target: Option<String>,
    relative_path: Option<String>,
}

#[cfg(any(windows, test))]
fn rd16(b: &[u8], o: usize) -> Option<u16> {
    let s: [u8; 2] = b.get(o..o.checked_add(2)?)?.try_into().ok()?;
    Some(u16::from_le_bytes(s))
}

#[cfg(any(windows, test))]
fn rd32(b: &[u8], o: usize) -> Option<u32> {
    let s: [u8; 4] = b.get(o..o.checked_add(4)?)?.try_into().ok()?;
    Some(u32::from_le_bytes(s))
}

#[cfg(any(windows, test))]
fn read_ansi_z(buf: &[u8], start: usize) -> Option<String> {
    let tail = buf.get(start..)?;
    let end = tail.iter().position(|&b| b == 0).unwrap_or(tail.len());
    let bytes = tail.get(..end)?;
    match std::str::from_utf8(bytes) {
        Ok(s) => Some(s.to_string()),
        Err(_) => Some(bytes.iter().map(|&b| b as char).collect()),
    }
}

#[cfg(any(windows, test))]
fn read_utf16_z(buf: &[u8], start: usize) -> Option<String> {
    let tail = buf.get(start..)?;
    Some(
        char::decode_utf16(
            tail.as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes(*c))
                .take_while(|&u| u != 0),
        )
        .map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect(),
    )
}

#[cfg(any(windows, test))]
fn join_base_suffix(base: String, suffix: Option<String>) -> String {
    let Some(suffix) = suffix.filter(|s| !s.is_empty()) else {
        return base;
    };
    if base.is_empty() {
        return suffix;
    }
    let base_sep = base.ends_with('\\') || base.ends_with('/');
    let suffix_sep = suffix.starts_with('\\') || suffix.starts_with('/');
    if base_sep && suffix_sep {
        format!("{base}{}", suffix.trim_start_matches(['\\', '/']))
    } else if base_sep || suffix_sep {
        format!("{base}{suffix}")
    } else {
        format!("{base}\\{suffix}")
    }
}

#[cfg(any(windows, test))]
fn parse_link_info(li: &[u8]) -> Option<String> {
    let header_size = rd32(li, 4)? as usize;
    if header_size < 28 || header_size > li.len() {
        return None;
    }
    let flags = rd32(li, 8)?;
    if flags & VOLUME_ID_AND_LOCAL_BASE_PATH == 0 {
        return None;
    }
    // Prefer the Unicode offsets when the extended LinkInfo header is present.
    if header_size >= 0x24 {
        let base_off = rd32(li, 28)? as usize;
        let suffix_off = rd32(li, 32)? as usize;
        if base_off != 0
            && let Some(base) = read_utf16_z(li, base_off).filter(|s| !s.is_empty())
        {
            let suffix = (suffix_off != 0)
                .then(|| read_utf16_z(li, suffix_off))
                .flatten();
            return Some(join_base_suffix(base, suffix));
        }
    }
    let base_off = rd32(li, 16)? as usize;
    let suffix_off = rd32(li, 24)? as usize;
    if base_off == 0 {
        return None;
    }
    let base = read_ansi_z(li, base_off).filter(|s| !s.is_empty())?;
    let suffix = (suffix_off != 0)
        .then(|| read_ansi_z(li, suffix_off))
        .flatten();
    Some(join_base_suffix(base, suffix))
}

#[cfg(any(windows, test))]
fn read_string_data(data: &[u8], pos: &mut usize, unicode: bool) -> Option<String> {
    let count = usize::from(rd16(data, *pos)?);
    let start = pos.checked_add(2)?;
    let byte_len = if unicode {
        count.checked_mul(2)?
    } else {
        count
    };
    let end = start.checked_add(byte_len)?;
    let slice = data.get(start..end)?;
    *pos = end;
    if unicode {
        let mut out = String::with_capacity(count);
        for r in char::decode_utf16(
            slice
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes(*c)),
        ) {
            out.push(r.unwrap_or(char::REPLACEMENT_CHARACTER));
        }
        Some(out)
    } else {
        match std::str::from_utf8(slice) {
            Ok(s) => Some(s.to_string()),
            Err(_) => Some(slice.iter().map(|&b| b as char).collect()),
        }
    }
}

/// Expands `%VAR%` references using the current process environment.
#[cfg(any(windows, test))]
fn expand_env_vars(s: &str) -> String {
    if !s.contains('%') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(open) = rest.find('%') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        if let Some(close) = after.find('%') {
            let name = &after[..close];
            if !name.is_empty()
                && let Ok(val) = std::env::var(name)
            {
                out.push_str(&val);
                rest = &after[close + 1..];
                continue;
            }
            out.push('%');
            out.push_str(name);
            out.push('%');
            rest = &after[close + 1..];
        } else {
            out.push('%');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

#[cfg(any(windows, test))]
fn parse_lnk(data: &[u8]) -> Option<ParsedLnk> {
    if data.len() < HEADER_SIZE as usize {
        return None;
    }
    if rd32(data, 0)? != HEADER_SIZE || data.get(4..20)? != LINK_CLSID {
        return None;
    }
    let flags = rd32(data, 20)?;
    let mut pos = HEADER_SIZE as usize;

    if flags & HAS_LINK_TARGET_ID_LIST != 0 {
        let id_size = usize::from(rd16(data, pos)?);
        pos = pos.checked_add(2)?.checked_add(id_size)?;
        if pos > data.len() {
            return None;
        }
    }

    let mut target = None;
    if flags & HAS_LINK_INFO != 0 {
        let li_size = rd32(data, pos)? as usize;
        let li_end = pos.checked_add(li_size)?;
        if li_size < 28 || li_end > data.len() {
            return None;
        }
        target = parse_link_info(data.get(pos..li_end)?);
        pos = li_end;
    }

    let unicode = flags & IS_UNICODE != 0;
    let mut relative_path = None;
    for flag in [
        HAS_NAME,
        HAS_RELATIVE_PATH,
        HAS_WORKING_DIR,
        HAS_ARGUMENTS,
        HAS_ICON_LOCATION,
    ] {
        if flags & flag != 0 {
            let s = read_string_data(data, &mut pos, unicode)?;
            if flag == HAS_RELATIVE_PATH && !s.is_empty() {
                relative_path = Some(s);
            }
        }
    }

    // ExtraData: walk blocks to find EnvironmentVariableDataBlock if LinkInfo didn't yield a target.
    if target.is_none() {
        while let Some(block_size_u32) = rd32(data, pos) {
            let block_size = block_size_u32 as usize;
            if block_size < 4 {
                break;
            }
            let Some(block_end) = pos.checked_add(block_size) else {
                break;
            };
            if block_end > data.len() {
                break;
            }
            if block_size >= ENV_VAR_BLOCK_SIZE
                && rd32(data, pos + 4) == Some(ENV_VAR_BLOCK_SIG)
                && let Some(block) = data.get(pos..block_end)
            {
                let raw = block
                    .get(0x10C..0x314)
                    .and_then(|s| read_utf16_z(s, 0))
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        block
                            .get(0x08..0x10C)
                            .and_then(|s| read_ansi_z(s, 0))
                            .filter(|s| !s.is_empty())
                    });
                if let Some(raw) = raw {
                    let expanded = expand_env_vars(&raw);
                    if !expanded.is_empty() {
                        target = Some(expanded);
                        break;
                    }
                }
            }
            pos = block_end;
        }
    }

    Some(ParsedLnk {
        target,
        relative_path,
    })
}

/// Extracts the target path from a `.lnk` byte buffer (from `LinkInfo` or
/// `EnvironmentVariableDataBlock`), or `None` if malformed or not a local target.
#[cfg(test)]
pub fn parse_target(data: &[u8]) -> Option<String> {
    parse_lnk(data)?.target
}

/// Reads a `.lnk` file and returns its `.exe` target path, if any.
#[cfg(any(windows, test))]
pub fn target_from_file(lnk_path: &Path) -> Option<PathBuf> {
    let data = crate::read_bytes_bounded(lnk_path, MAX_LNK_BYTES).ok()?;
    let parsed = parse_lnk(&data)?;
    let path = match parsed.target {
        Some(t) => PathBuf::from(t),
        None => {
            let rel = parsed.relative_path?;
            lnk_path.parent()?.join(rel)
        }
    };
    path.extension()
        .is_some_and(|x| x.eq_ignore_ascii_case("exe"))
        .then_some(path)
}

/// Normalizes a path for case-insensitive matching against shortcut targets: strips the
/// `\\?\` verbatim prefix, normalizes separators to `\`, resolves `.` and `..` lexically,
/// and folds ASCII/Unicode case to lowercase.
pub fn norm_path(path: &Path) -> String {
    let raw_in = path.to_string_lossy();
    let bytes = raw_in.as_bytes();
    let is_sep = |b: &u8| *b == b'\\' || *b == b'/';
    let has_verbatim = bytes.len() >= 4
        && bytes.get(..2).is_some_and(|p| p.iter().all(is_sep))
        && bytes.get(2) == Some(&b'?')
        && bytes.get(3).is_some_and(is_sep);
    let (is_unc, raw) = if has_verbatim {
        let rest = raw_in.get(4..).unwrap_or_default();
        let rest_b = rest.as_bytes();
        if rest_b.len() >= 4
            && rest_b
                .get(..3)
                .is_some_and(|p| p.eq_ignore_ascii_case(b"UNC"))
            && rest_b.get(3).is_some_and(is_sep)
        {
            (true, rest.get(4..).unwrap_or_default())
        } else {
            (false, rest)
        }
    } else {
        let unc = bytes.get(..2).is_some_and(|p| p.iter().all(is_sep));
        (unc, raw_in.as_ref())
    };
    let mut parts: Vec<&str> = Vec::new();
    let trimmed = if is_unc {
        raw.trim_start_matches(['\\', '/'])
    } else {
        raw
    };
    let mut drive: Option<&str> = None;
    for (i, seg) in trimmed.split(['\\', '/']).enumerate() {
        if i == 0 && !is_unc && matches!(seg.as_bytes(), [d, b':'] if d.is_ascii_alphabetic()) {
            drive = Some(seg);
            continue;
        }
        match seg {
            "" | "." => {}
            ".." => {
                // Keep UNC server/share intact.
                let floor = if is_unc { 2 } else { 0 };
                if parts.len() > floor {
                    parts.pop();
                }
            }
            other => parts.push(other),
        }
    }
    let push_lower = |out: &mut String, s: &str| {
        if s.is_ascii() {
            out.extend(s.bytes().map(|b| b.to_ascii_lowercase() as char));
        } else {
            for ch in s.chars() {
                out.extend(ch.to_lowercase());
            }
        }
    };
    let mut out = String::with_capacity(raw.len());
    if is_unc {
        out.push_str(r"\\");
    } else if let Some(d) = drive {
        push_lower(&mut out, d);
        out.push('\\');
    }
    for (i, part) in parts.iter().enumerate() {
        if i > 0 {
            out.push('\\');
        }
        push_lower(&mut out, part);
    }
    out
}

#[cfg(any(windows, test))]
fn folder_prefixes(folders: &[PathBuf]) -> Vec<String> {
    let mut out = Vec::new();
    let mut push = |p: String| {
        if p.is_empty() || p.starts_with(r"\\") {
            return;
        }
        let pref = if p.ends_with('\\') {
            p
        } else {
            format!("{p}\\")
        };
        if !out.contains(&pref) {
            out.push(pref);
        }
    };
    for f in folders {
        let norm = norm_path(f);
        if norm.starts_with(r"\\") {
            continue;
        }
        push(norm);
        if let Ok(canon) = fs::canonicalize(f) {
            push(norm_path(&canon));
        }
    }
    out
}

#[cfg(any(windows, test))]
fn target_in_folders(norm_target: &str, prefixes: &[String]) -> bool {
    !norm_target.starts_with(r"\\") && prefixes.iter().any(|p| norm_target.starts_with(p))
}

/// Collects normalized `.exe` target paths from `.lnk` shortcuts in the standard Windows
/// Desktop and Start Menu folders (current user and public/all-users) that fall under one
/// of the scanned `folders`. Returns an empty set on non-Windows platforms.
pub fn collect_shortcut_targets(folders: &[PathBuf]) -> HashSet<String> {
    #[cfg(windows)]
    {
        collect_windows_shortcuts(folders)
    }
    #[cfg(not(windows))]
    {
        let _ = folders;
        HashSet::new()
    }
}

#[cfg(windows)]
fn shortcut_roots() -> Vec<PathBuf> {
    use peerparty_sys::win_shell::{KnownFolder, known_folder_path};
    let mut candidates = Vec::new();
    if let Some(p) = known_folder_path(KnownFolder::Desktop)
        .or_else(|| std::env::var_os("USERPROFILE").map(|u| PathBuf::from(u).join("Desktop")))
    {
        candidates.push(p);
    }
    if let Some(p) = known_folder_path(KnownFolder::PublicDesktop)
        .or_else(|| std::env::var_os("PUBLIC").map(|u| PathBuf::from(u).join("Desktop")))
    {
        candidates.push(p);
    }
    if let Some(p) = known_folder_path(KnownFolder::Programs).or_else(|| {
        std::env::var_os("APPDATA").map(|u| {
            PathBuf::from(u)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs")
        })
    }) {
        candidates.push(p);
    }
    if let Some(p) = known_folder_path(KnownFolder::CommonPrograms).or_else(|| {
        std::env::var_os("PROGRAMDATA").map(|u| {
            PathBuf::from(u)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs")
        })
    }) {
        candidates.push(p);
    }
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for dir in candidates {
        if dir.is_dir() && seen.insert(norm_path(&dir)) {
            out.push(dir);
        }
    }
    out
}

#[cfg(any(windows, test))]
fn resolve_shortcut_target(
    lnk_path: &Path,
    prefixes: &[String],
) -> Option<(String, Option<String>)> {
    let target = target_from_file(lnk_path)?;
    let norm = norm_path(&target);
    if !target_in_folders(&norm, prefixes) {
        return None;
    }
    let canon = fs::canonicalize(&target).ok().map(|p| norm_path(&p));
    Some((norm, canon))
}

#[cfg(windows)]
fn par_filter_map_lnk<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> Option<R> + Sync) -> Vec<R> {
    let workers = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(8)
        .min(items.len());
    if workers <= 1 {
        return items.iter().filter_map(f).collect();
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let mut results = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for _ in 0..workers {
            handles.push(scope.spawn(|| {
                let mut local = Vec::new();
                loop {
                    let idx = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(item) = items.get(idx) else {
                        break;
                    };
                    if let Some(val) = f(item) {
                        local.push((idx, val));
                    }
                }
                local
            }));
        }
        let mut all = Vec::new();
        for handle in handles {
            if let Ok(mut batch) = handle.join() {
                all.append(&mut batch);
            }
        }
        all
    });
    results.sort_by_key(|(idx, _)| *idx);
    results.into_iter().map(|(_, val)| val).collect()
}

#[cfg(windows)]
fn collect_windows_shortcuts(folders: &[PathBuf]) -> HashSet<String> {
    let prefixes = folder_prefixes(folders);
    if prefixes.is_empty() {
        return HashSet::new();
    }
    let mut lnk_paths = Vec::new();
    let mut stack: Vec<(PathBuf, usize)> = shortcut_roots().into_iter().map(|d| (d, 0)).collect();
    'walk: while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for e in entries.flatten() {
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                if depth < MAX_LNK_DEPTH {
                    stack.push((e.path(), depth + 1));
                }
            } else if e
                .file_name()
                .as_encoded_bytes()
                .last_chunk::<4>()
                .is_some_and(|ext| ext.eq_ignore_ascii_case(b".lnk"))
            {
                lnk_paths.push(e.path());
                if lnk_paths.len() >= MAX_LNK_FILES {
                    break 'walk;
                }
            }
        }
    }
    let resolved = par_filter_map_lnk(&lnk_paths, |path| resolve_shortcut_target(path, &prefixes));
    let mut targets = HashSet::with_capacity(resolved.len());
    for (norm, canon) in resolved {
        targets.insert(norm);
        if let Some(c) = canon {
            targets.insert(c);
        }
    }
    targets
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(flags: u32) -> Vec<u8> {
        let mut b = vec![0u8; HEADER_SIZE as usize];
        b[0..4].copy_from_slice(&HEADER_SIZE.to_le_bytes());
        b[4..20].copy_from_slice(&LINK_CLSID);
        b[20..24].copy_from_slice(&flags.to_le_bytes());
        b
    }

    fn link_info_ansi(base: &str, suffix: &str) -> Vec<u8> {
        let header_size: u32 = 28;
        let vol_size: u32 = 16;
        let base_off = header_size + vol_size;
        let suffix_off = base_off + base.len() as u32 + 1;
        let total = suffix_off + suffix.len() as u32 + 1;
        let mut li = Vec::with_capacity(total as usize);
        li.extend_from_slice(&total.to_le_bytes());
        li.extend_from_slice(&header_size.to_le_bytes());
        li.extend_from_slice(&VOLUME_ID_AND_LOCAL_BASE_PATH.to_le_bytes());
        li.extend_from_slice(&header_size.to_le_bytes()); // VolumeIDOffset
        li.extend_from_slice(&base_off.to_le_bytes());
        li.extend_from_slice(&0u32.to_le_bytes()); // CommonNetworkRelativeLinkOffset
        li.extend_from_slice(&suffix_off.to_le_bytes());
        // Dummy VolumeID (16 bytes)
        li.extend_from_slice(&vol_size.to_le_bytes());
        li.extend_from_slice(&[0u8; 12]);
        li.extend_from_slice(base.as_bytes());
        li.push(0);
        li.extend_from_slice(suffix.as_bytes());
        li.push(0);
        li
    }

    fn link_info_unicode(base: &str, suffix: &str) -> Vec<u8> {
        let header_size: u32 = 0x24;
        let vol_size: u32 = 16;
        let base_u: Vec<u8> = base
            .encode_utf16()
            .chain(Some(0))
            .flat_map(u16::to_le_bytes)
            .collect();
        let suffix_u: Vec<u8> = suffix
            .encode_utf16()
            .chain(Some(0))
            .flat_map(u16::to_le_bytes)
            .collect();
        let base_off = header_size + vol_size;
        let suffix_off = base_off + base_u.len() as u32;
        let total = suffix_off + suffix_u.len() as u32;
        let mut li = Vec::with_capacity(total as usize);
        li.extend_from_slice(&total.to_le_bytes());
        li.extend_from_slice(&header_size.to_le_bytes());
        li.extend_from_slice(&VOLUME_ID_AND_LOCAL_BASE_PATH.to_le_bytes());
        li.extend_from_slice(&header_size.to_le_bytes());
        li.extend_from_slice(&0u32.to_le_bytes()); // ANSI base omitted
        li.extend_from_slice(&0u32.to_le_bytes());
        li.extend_from_slice(&0u32.to_le_bytes()); // ANSI suffix omitted
        li.extend_from_slice(&base_off.to_le_bytes());
        li.extend_from_slice(&suffix_off.to_le_bytes());
        li.extend_from_slice(&vol_size.to_le_bytes());
        li.extend_from_slice(&[0u8; 12]);
        li.extend_from_slice(&base_u);
        li.extend_from_slice(&suffix_u);
        li
    }

    #[test]
    fn parses_ansi_and_unicode_link_info() {
        // ANSI with IDList skipped before LinkInfo.
        let mut buf = header(HAS_LINK_TARGET_ID_LIST | HAS_LINK_INFO);
        buf.extend_from_slice(&4u16.to_le_bytes());
        buf.extend_from_slice(&[1, 2, 0, 0]);
        buf.extend_from_slice(&link_info_ansi(r"C:\Games\Amber Forge", "RUN_GAME.exe"));
        assert_eq!(
            parse_target(&buf).as_deref(),
            Some(r"C:\Games\Amber Forge\RUN_GAME.exe")
        );

        // Unicode LinkInfo with non-ASCII folder name.
        let mut ubuf = header(HAS_LINK_INFO);
        ubuf.extend_from_slice(&link_info_unicode(r"C:\Games\Café Quest\Launch.exe", ""));
        assert_eq!(
            parse_target(&ubuf).as_deref(),
            Some(r"C:\Games\Café Quest\Launch.exe")
        );
    }

    #[test]
    fn parses_env_var_extra_data_block() {
        let mut buf = header(HAS_NAME | IS_UNICODE);
        // NAME_STRING: "Go"
        buf.extend_from_slice(&2u16.to_le_bytes());
        for c in "Go".encode_utf16() {
            buf.extend_from_slice(&c.to_le_bytes());
        }
        // EnvironmentVariableDataBlock
        let mut block = vec![0u8; ENV_VAR_BLOCK_SIZE];
        block[0..4].copy_from_slice(&(ENV_VAR_BLOCK_SIZE as u32).to_le_bytes());
        block[4..8].copy_from_slice(&ENV_VAR_BLOCK_SIG.to_le_bytes());
        let target_u: Vec<u8> = r"C:\Games\Pebble Drift\Start.exe"
            .encode_utf16()
            .chain(Some(0))
            .flat_map(u16::to_le_bytes)
            .collect();
        block[0x10C..0x10C + target_u.len()].copy_from_slice(&target_u);
        buf.extend_from_slice(&block);
        buf.extend_from_slice(&0u32.to_le_bytes()); // terminal block
        assert_eq!(
            parse_target(&buf).as_deref(),
            Some(r"C:\Games\Pebble Drift\Start.exe")
        );
    }

    #[test]
    fn resolves_relative_path_from_lnk_file() {
        let root = std::env::temp_dir().join(format!("peerparty-lnk-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("sub")).unwrap();
        let lnk = root.join("sub").join("Play.lnk");
        let mut buf = header(HAS_RELATIVE_PATH | IS_UNICODE);
        let rel = r"..\RUN_GAME.exe";
        buf.extend_from_slice(&(rel.encode_utf16().count() as u16).to_le_bytes());
        for c in rel.encode_utf16() {
            buf.extend_from_slice(&c.to_le_bytes());
        }
        fs::write(&lnk, &buf).unwrap();
        let got = target_from_file(&lnk).unwrap();
        assert_eq!(norm_path(&got), norm_path(&root.join("RUN_GAME.exe")));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_malformed_and_truncated_buffers() {
        assert_eq!(parse_target(&[]), None);
        assert_eq!(parse_target(&[0u8; 75]), None);
        // Wrong CLSID
        let mut bad = header(HAS_LINK_INFO);
        bad[4] ^= 0xff;
        assert_eq!(parse_target(&bad), None);
        // Out-of-bounds IDList
        let mut oob = header(HAS_LINK_TARGET_ID_LIST);
        oob.extend_from_slice(&500u16.to_le_bytes());
        assert_eq!(parse_target(&oob), None);
        // Huge LinkInfoSize
        let mut oob_li = header(HAS_LINK_INFO);
        oob_li.extend_from_slice(&u32::MAX.to_le_bytes());
        oob_li.extend_from_slice(&[0u8; 32]);
        assert_eq!(parse_target(&oob_li), None);
        // Truncated StringData
        let mut trunc_s = header(HAS_NAME | IS_UNICODE);
        trunc_s.extend_from_slice(&100u16.to_le_bytes());
        trunc_s.extend_from_slice(&[0u8; 4]);
        assert_eq!(parse_target(&trunc_s), None);
        // Malformed ExtraData block with size < 4 terminates cleanly
        let mut zero_extra = header(0);
        zero_extra.extend_from_slice(&2u32.to_le_bytes());
        assert_eq!(parse_target(&zero_extra), None);
        // Header size mismatch
        let mut bad_hdr = header(0);
        bad_hdr[0..4].copy_from_slice(&0x4Du32.to_le_bytes());
        assert_eq!(parse_target(&bad_hdr), None);
        // LinkInfo header_size < 28 or > li.len()
        let mut bad_li_hdr = header(HAS_LINK_INFO);
        bad_li_hdr.extend_from_slice(&32u32.to_le_bytes());
        bad_li_hdr.extend_from_slice(&12u32.to_le_bytes());
        bad_li_hdr.extend_from_slice(&[0u8; 24]);
        assert_eq!(parse_target(&bad_li_hdr), None);
        // LinkInfo with out-of-bounds base_off and huge suffix_off
        let mut oob_base = header(HAS_LINK_INFO);
        let mut li = vec![0u8; 36];
        li[0..4].copy_from_slice(&36u32.to_le_bytes());
        li[4..8].copy_from_slice(&0x24u32.to_le_bytes());
        li[8..12].copy_from_slice(&VOLUME_ID_AND_LOCAL_BASE_PATH.to_le_bytes());
        li[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
        li[28..32].copy_from_slice(&u32::MAX.to_le_bytes());
        oob_base.extend_from_slice(&li);
        assert_eq!(parse_target(&oob_base), None);
        // Unicode StringData with count overflowing byte_len (u16::MAX * 2)
        let mut overflow_s = header(HAS_NAME | IS_UNICODE);
        overflow_s.extend_from_slice(&u16::MAX.to_le_bytes());
        overflow_s.extend_from_slice(&[0x41, 0x00]);
        assert_eq!(parse_target(&overflow_s), None);
        // Odd-length UTF-16 tail in read_utf16_z does not panic
        assert_eq!(read_utf16_z(&[0x41, 0x00, 0x42], 0).as_deref(), Some("A"));
        // Invalid UTF-8 in ANSI string falls back losslessly without panicking
        assert!(read_ansi_z(&[0xFF, 0xFE, 0x00], 0).is_some());
        // ExtraData block with u32::MAX size terminates cleanly
        let mut huge_extra = header(0);
        huge_extra.extend_from_slice(&u32::MAX.to_le_bytes());
        huge_extra.extend_from_slice(&ENV_VAR_BLOCK_SIG.to_le_bytes());
        assert_eq!(parse_target(&huge_extra), None);
    }

    #[test]
    fn normalizes_paths_consistently() {
        assert_eq!(
            norm_path(Path::new(r"\\?\C:\Games\Foo\..\Bar/Run.EXE")),
            r"c:\games\bar\run.exe"
        );
        assert_eq!(
            norm_path(Path::new(r"\\?\UNC\Server\Share\Game\Play.exe")),
            r"\\server\share\game\play.exe"
        );
        assert_eq!(
            norm_path(Path::new(r"\\?\unc\Server\Share\Game\Play.exe")),
            r"\\server\share\game\play.exe"
        );
        assert_eq!(
            norm_path(Path::new(r"\\?\UNC\Server\Share\..\..\Other/App.EXE")),
            r"\\server\share\other\app.exe"
        );
        assert_eq!(norm_path(Path::new(r"C:\")), r"c:\");
        assert_eq!(
            norm_path(Path::new("C:/Apps/./Sub/../Bin/Run.exe")),
            r"c:\apps\bin\run.exe"
        );
        assert_eq!(
            join_base_suffix(r"C:\Games\".to_string(), Some(r"\Run.exe".to_string())),
            r"C:\Games\Run.exe"
        );
    }

    #[test]
    fn filters_targets_to_scanned_folders_and_skips_unc() {
        let prefixes = folder_prefixes(&[
            PathBuf::from(r"C:\Games"),
            PathBuf::from(r"\\Offline\Share"),
        ]);
        assert!(target_in_folders(
            &norm_path(Path::new(r"C:\Games\Amber\Run.exe")),
            &prefixes
        ));
        assert!(!target_in_folders(
            &norm_path(Path::new(r"C:\Games2\Amber\Run.exe")),
            &prefixes
        ));
        assert!(!target_in_folders(
            &norm_path(Path::new(r"\\Offline\Share\Game\Run.exe")),
            &prefixes
        ));
        assert!(!target_in_folders(
            &norm_path(Path::new(r"Z:\Disconnected\Game.exe")),
            &prefixes
        ));
    }

    #[test]
    fn resolves_shortcut_target_only_within_scanned_prefixes() {
        let root = std::env::temp_dir().join(format!("peerparty-lnk-res-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let in_dir = root.join("games");
        let out_dir = root.join("other");
        let created = fs::create_dir_all(&in_dir).is_ok() && fs::create_dir_all(&out_dir).is_ok();
        assert!(created);
        let in_lnk = in_dir.join("Play.lnk");
        let mut buf = header(HAS_RELATIVE_PATH | IS_UNICODE);
        let rel = "Game.exe";
        buf.extend_from_slice(&(rel.encode_utf16().count() as u16).to_le_bytes());
        for c in rel.encode_utf16() {
            buf.extend_from_slice(&c.to_le_bytes());
        }
        assert!(fs::write(&in_lnk, &buf).is_ok());
        let in_prefixes = folder_prefixes(std::slice::from_ref(&in_dir));
        let out_prefixes = folder_prefixes(std::slice::from_ref(&out_dir));
        let got = resolve_shortcut_target(&in_lnk, &in_prefixes);
        assert_eq!(
            got.as_ref().map(|(norm, _)| norm.as_str()),
            Some(norm_path(&in_dir.join("Game.exe")).as_str())
        );
        assert_eq!(resolve_shortcut_target(&in_lnk, &out_prefixes), None);
        let _ = fs::remove_dir_all(&root);
    }
}
