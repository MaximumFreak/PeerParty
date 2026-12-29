//! Binary `shortcuts.vdf` parser, writer, and Non-Steam shortcut helpers.

use std::fs;
use std::path::Path;

#[cfg(unix)]
use super::unique_tmp_path;
use super::{find_steam_root, steam_user_dirs};

/// Maximum nesting depth for binary VDF maps (guards against malformed input).
pub(crate) const MAX_VDF_DEPTH: usize = 32;

/// A typed value inside a binary VDF map.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VdfValue {
    /// Nested map of child entries (`0x00`).
    Map(Vec<VdfEntry>),
    /// NUL-terminated UTF-8/lossy string (`0x01`).
    Str(String),
    /// Little-endian 32-bit unsigned integer (`0x02`).
    U32(u32),
    /// Preserves less-common 4-byte binary VDF types (0x03 float, 0x04 ptr, 0x06 color).
    Raw4(u8, [u8; 4]),
    /// Preserves 8-byte binary VDF types (0x07 uint64).
    Raw8(u8, [u8; 8]),
}

/// A single key/value entry inside a binary VDF map.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VdfEntry {
    /// Entry key name.
    pub key: String,
    /// Associated VDF value.
    pub value: VdfValue,
}

/// Error returned while parsing or updating binary `shortcuts.vdf`.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum VdfError {
    /// Reached end of buffer before finishing the current field.
    #[error("unexpected end of binary VDF")]
    UnexpectedEnd,
    /// Encountered a string without a terminating NUL byte.
    #[error("unterminated string in binary VDF")]
    UnterminatedString,
    /// Nested map depth exceeded `MAX_VDF_DEPTH`.
    #[error("binary VDF nesting exceeds maximum depth")]
    MaxDepthExceeded,
    /// Truncated 4-byte integer value for the named key.
    #[error("truncated u32 for key {0:?}")]
    TruncatedU32(String),
    /// Truncated 4-byte raw value for the named key.
    #[error("truncated 4-byte value for key {0:?}")]
    Truncated4(String),
    /// Truncated 8-byte raw value for the named key.
    #[error("truncated 8-byte value for key {0:?}")]
    Truncated8(String),
    /// Encountered an unrecognized binary VDF type tag.
    #[error("unsupported binary VDF type 0x{kind:02x} for key {key:?}")]
    UnsupportedType {
        /// Unrecognized type tag byte.
        kind: u8,
        /// Key associated with the unsupported value.
        key: String,
    },
    /// Map ended without a `0x08` sentinel byte.
    #[error("unterminated binary VDF map (missing 0x08 sentinel)")]
    UnterminatedMap,
}

fn read_cstr(data: &[u8], pos: &mut usize) -> Result<String, VdfError> {
    let rest = data.get(*pos..).ok_or(VdfError::UnexpectedEnd)?;
    let rel = rest
        .iter()
        .position(|&b| b == 0)
        .ok_or(VdfError::UnterminatedString)?;
    let s = String::from_utf8_lossy(rest.get(..rel).ok_or(VdfError::UnexpectedEnd)?).into_owned();
    *pos += rel + 1;
    Ok(s)
}

/// Parses a binary VDF map starting at `pos` with nesting counter `depth`.
pub fn parse_vdf_map(
    data: &[u8],
    pos: &mut usize,
    depth: usize,
) -> Result<Vec<VdfEntry>, VdfError> {
    if depth > MAX_VDF_DEPTH {
        return Err(VdfError::MaxDepthExceeded);
    }
    let mut items = Vec::new();
    while let Some(&kind) = data.get(*pos) {
        *pos += 1;
        if kind == 0x08 {
            return Ok(items);
        }
        let key = read_cstr(data, pos)?;
        let value = match kind {
            0x00 => VdfValue::Map(parse_vdf_map(data, pos, depth + 1)?),
            0x01 => VdfValue::Str(read_cstr(data, pos)?),
            0x02 => {
                let bytes: [u8; 4] = data
                    .get(*pos..*pos + 4)
                    .and_then(|s| s.try_into().ok())
                    .ok_or_else(|| VdfError::TruncatedU32(key.clone()))?;
                *pos += 4;
                VdfValue::U32(u32::from_le_bytes(bytes))
            }
            0x03 | 0x04 | 0x06 => {
                let bytes: [u8; 4] = data
                    .get(*pos..*pos + 4)
                    .and_then(|s| s.try_into().ok())
                    .ok_or_else(|| VdfError::Truncated4(key.clone()))?;
                *pos += 4;
                VdfValue::Raw4(kind, bytes)
            }
            0x07 => {
                let bytes: [u8; 8] = data
                    .get(*pos..*pos + 8)
                    .and_then(|s| s.try_into().ok())
                    .ok_or_else(|| VdfError::Truncated8(key.clone()))?;
                *pos += 8;
                VdfValue::Raw8(kind, bytes)
            }
            _ => return Err(VdfError::UnsupportedType { kind, key }),
        };
        items.push(VdfEntry { key, value });
    }
    Err(VdfError::UnterminatedMap)
}

/// Serializes a slice of binary VDF entries into `out`, terminated with `0x08`.
pub fn write_vdf_map(items: &[VdfEntry], out: &mut Vec<u8>) {
    for entry in items {
        match &entry.value {
            VdfValue::Map(children) => {
                out.push(0x00);
                out.extend_from_slice(entry.key.as_bytes());
                out.push(0);
                write_vdf_map(children, out);
            }
            VdfValue::Str(s) => {
                out.push(0x01);
                out.extend_from_slice(entry.key.as_bytes());
                out.push(0);
                out.extend_from_slice(s.as_bytes());
                out.push(0);
            }
            VdfValue::U32(n) => {
                out.push(0x02);
                out.extend_from_slice(entry.key.as_bytes());
                out.push(0);
                out.extend_from_slice(&n.to_le_bytes());
            }
            VdfValue::Raw4(kind, bytes) => {
                out.push(*kind);
                out.extend_from_slice(entry.key.as_bytes());
                out.push(0);
                out.extend_from_slice(bytes);
            }
            VdfValue::Raw8(kind, bytes) => {
                out.push(*kind);
                out.extend_from_slice(entry.key.as_bytes());
                out.push(0);
                out.extend_from_slice(bytes);
            }
        }
    }
    out.push(0x08);
}

const CRC32_IEEE_POLY: u32 = 0xEDB8_8320;

const fn crc32_ieee_entry(i: u32) -> u32 {
    let mut crc = i;
    let mut j = 0;
    while j < 8 {
        let mask = (crc & 1).wrapping_neg();
        crc = (crc >> 1) ^ (CRC32_IEEE_POLY & mask);
        j += 1;
    }
    crc
}

const CRC32_IEEE_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        #[expect(
            clippy::indexing_slicing,
            reason = "i is strictly bounded by `while i < 256` during const table init"
        )]
        {
            table[i] = crc32_ieee_entry(i as u32);
        }
        i += 1;
    }
    table
};

/// Standard IEEE 802.3 CRC-32 (matching Python's `zlib.crc32`).
pub(crate) fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in bytes {
        let idx = ((crc ^ u32::from(b)) & 0xFF) as usize;
        crc = (crc >> 8) ^ CRC32_IEEE_TABLE.get(idx).copied().unwrap_or(0);
    }
    !crc
}

/// Steam's Non-Steam shortcut appid: `crc32(exe_quoted + app_name) | 0x80000000`.
pub fn steam_shortcut_appid(exe_quoted: &str, app_name: &str) -> u32 {
    let mut buf = String::with_capacity(exe_quoted.len() + app_name.len());
    buf.push_str(exe_quoted);
    buf.push_str(app_name);
    crc32_ieee(buf.as_bytes()) | 0x8000_0000
}

fn is_peerparty_exe(raw_exe: &str) -> bool {
    let trimmed = raw_exe.trim().trim_matches('"');
    let name = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    let b = name.as_bytes();
    name.eq_ignore_ascii_case("peerparty")
        || name.eq_ignore_ascii_case("peerparty.exe")
        || (b.len() >= 9
            && b.get(..9)
                .is_some_and(|p| p.eq_ignore_ascii_case(b"peerparty"))
            && b.get(b.len() - 9..)
                .is_some_and(|s| s.eq_ignore_ascii_case(b".appimage")))
}

/// Returns true if a shortcut entry map represents PeerParty.
pub fn is_peerparty_shortcut(entries: &[VdfEntry]) -> bool {
    for e in entries {
        if let VdfValue::Str(s) = &e.value {
            if e.key.eq_ignore_ascii_case("appname") && s.trim().eq_ignore_ascii_case("peerparty") {
                return true;
            }
            if e.key.eq_ignore_ascii_case("exe") && is_peerparty_exe(s) {
                return true;
            }
        }
    }
    false
}

/// Returns true if raw `shortcuts.vdf` bytes already contain a PeerParty shortcut.
pub fn is_registered_in_vdf(raw: &[u8]) -> bool {
    if raw.is_empty() {
        return false;
    }
    let mut pos = 0;
    let Ok(root) = parse_vdf_map(raw, &mut pos, 0) else {
        return false;
    };
    for entry in &root {
        if entry.key.eq_ignore_ascii_case("shortcuts")
            && let VdfValue::Map(shortcuts) = &entry.value
        {
            return shortcuts.iter().any(|s| match &s.value {
                VdfValue::Map(fields) => is_peerparty_shortcut(fields),
                _ => false,
            });
        }
    }
    false
}

/// Returns true if every Steam user profile with a `config/` directory under `steam_root`
/// has PeerParty registered in `shortcuts.vdf`.
pub fn is_registered_in_steam_root(steam_root: &Path) -> bool {
    let profiles: Vec<std::path::PathBuf> = steam_user_dirs(steam_root)
        .into_iter()
        .filter(|user_dir| user_dir.join("config").is_dir())
        .collect();
    if profiles.is_empty() {
        return false;
    }
    profiles.iter().all(|user_dir| {
        let vdf = user_dir.join("config").join("shortcuts.vdf");
        fs::read(&vdf).is_ok_and(|raw| is_registered_in_vdf(&raw))
    })
}

/// Returns true if PeerParty is already registered in Steam's `shortcuts.vdf` on this system.
pub fn is_registered() -> bool {
    find_steam_root().is_some_and(|root| is_registered_in_steam_root(&root))
}

fn make_peerparty_shortcut(
    exe_path: &str,
    start_dir: &str,
    icon_path: &str,
) -> (u32, Vec<VdfEntry>) {
    let exe_q = format!("\"{exe_path}\"");
    let dir_q = format!("\"{start_dir}\"");
    let appid = steam_shortcut_appid(&exe_q, "PeerParty");
    let s = |k: &str, v: &str| VdfEntry {
        key: k.into(),
        value: VdfValue::Str(v.into()),
    };
    let u = |k: &str, v: u32| VdfEntry {
        key: k.into(),
        value: VdfValue::U32(v),
    };
    let fields = vec![
        u("appid", appid),
        s("AppName", "PeerParty"),
        s("Exe", &exe_q),
        s("StartDir", &dir_q),
        s("icon", icon_path),
        s("ShortcutPath", ""),
        s("LaunchOptions", ""),
        u("IsHidden", 0),
        u("AllowDesktopConfig", 0),
        u("AllowOverlay", 1),
        u("OpenVR", 0),
        u("Devkit", 0),
        s("DevkitGameID", ""),
        u("DevkitOverrideAppID", 0),
        u("LastPlayTime", 0),
        s("FlatpakAppID", ""),
        VdfEntry {
            key: "tags".into(),
            value: VdfValue::Map(Vec::new()),
        },
    ];
    (appid, fields)
}

/// Inserts or replaces PeerParty in a binary `shortcuts.vdf`, preserving all other shortcuts
/// verbatim and reindexing entries `0..N`.
pub fn upsert_shortcuts_vdf(
    existing: Option<&[u8]>,
    exe_path: &str,
    start_dir: &str,
    icon_path: &str,
) -> Result<(u32, Vec<u8>), VdfError> {
    let mut kept: Vec<Vec<VdfEntry>> = Vec::new();
    if let Some(raw) = existing
        && !raw.is_empty()
    {
        let mut pos = 0;
        let root = parse_vdf_map(raw, &mut pos, 0)?;
        for entry in root {
            if entry.key.eq_ignore_ascii_case("shortcuts")
                && let VdfValue::Map(shortcuts) = entry.value
            {
                for s in shortcuts {
                    if let VdfValue::Map(fields) = s.value
                        && !is_peerparty_shortcut(&fields)
                    {
                        kept.push(fields);
                    }
                }
                break;
            }
        }
    }
    let (appid, pp_fields) = make_peerparty_shortcut(exe_path, start_dir, icon_path);
    kept.push(pp_fields);
    let reindexed: Vec<VdfEntry> = kept
        .into_iter()
        .enumerate()
        .map(|(i, fields)| VdfEntry {
            key: i.to_string(),
            value: VdfValue::Map(fields),
        })
        .collect();
    let root = vec![VdfEntry {
        key: "shortcuts".into(),
        value: VdfValue::Map(reindexed),
    }];
    let mut out = Vec::new();
    write_vdf_map(&root, &mut out);
    Ok((appid, out))
}

/// Computes Steam's 64-bit `steam://rungameid/<id>` identifier from a Non-Steam
/// `shortcuts.vdf` 32-bit `appid`.
pub fn steam_shortcut_rungameid(appid: u32) -> u64 {
    (u64::from(appid) << 32) | 0x0200_0000
}

/// Looks up PeerParty's Non-Steam shortcut in raw `shortcuts.vdf` bytes, returning
/// `(appid, AllowDesktopConfig)`.
pub fn find_peerparty_shortcut_in_vdf(raw: &[u8]) -> Option<(u32, Option<u32>)> {
    if raw.is_empty() {
        return None;
    }
    let mut pos = 0;
    let root = parse_vdf_map(raw, &mut pos, 0).ok()?;
    for entry in &root {
        if entry.key.eq_ignore_ascii_case("shortcuts")
            && let VdfValue::Map(shortcuts) = &entry.value
        {
            for s in shortcuts {
                if let VdfValue::Map(fields) = &s.value
                    && is_peerparty_shortcut(fields)
                {
                    let mut appid: Option<u32> = None;
                    let mut exe: &str = "";
                    let mut appname: &str = "";
                    let mut allow_desktop: Option<u32> = None;
                    for f in fields {
                        if f.key.eq_ignore_ascii_case("appid")
                            && let VdfValue::U32(v) = f.value
                        {
                            appid = Some(v);
                        } else if f.key.eq_ignore_ascii_case("exe")
                            && let VdfValue::Str(v) = &f.value
                        {
                            exe = v.as_str();
                        } else if f.key.eq_ignore_ascii_case("appname")
                            && let VdfValue::Str(v) = &f.value
                        {
                            appname = v.as_str();
                        } else if f.key.eq_ignore_ascii_case("allowdesktopconfig")
                            && let VdfValue::U32(v) = f.value
                        {
                            allow_desktop = Some(v);
                        }
                    }
                    let id = appid.unwrap_or_else(|| steam_shortcut_appid(exe, appname));
                    return Some((id, allow_desktop));
                }
            }
        }
    }
    None
}

/// Updates `AllowDesktopConfig` on an existing PeerParty entry in `shortcuts.vdf` without
/// altering any other shortcut or field. Returns `Ok(Some((appid, bytes)))` when changed,
/// `Ok(None)` if PeerParty is absent or already has the requested value.
pub fn set_peerparty_allow_desktop_config(
    raw: &[u8],
    allow: u32,
) -> Result<Option<(u32, Vec<u8>)>, VdfError> {
    if raw.is_empty() {
        return Ok(None);
    }
    let mut pos = 0;
    let mut root = parse_vdf_map(raw, &mut pos, 0)?;
    let mut found_appid: Option<u32> = None;
    let mut changed = false;
    for entry in &mut root {
        if entry.key.eq_ignore_ascii_case("shortcuts")
            && let VdfValue::Map(shortcuts) = &mut entry.value
        {
            for s in shortcuts {
                if let VdfValue::Map(fields) = &mut s.value
                    && is_peerparty_shortcut(fields)
                {
                    let mut appid: Option<u32> = None;
                    let mut exe = String::new();
                    let mut appname = String::new();
                    let mut saw_allow = false;
                    for f in fields.iter_mut() {
                        if f.key.eq_ignore_ascii_case("appid")
                            && let VdfValue::U32(v) = f.value
                        {
                            appid = Some(v);
                        } else if f.key.eq_ignore_ascii_case("exe")
                            && let VdfValue::Str(v) = &f.value
                        {
                            exe = v.clone();
                        } else if f.key.eq_ignore_ascii_case("appname")
                            && let VdfValue::Str(v) = &f.value
                        {
                            appname = v.clone();
                        } else if f.key.eq_ignore_ascii_case("allowdesktopconfig") {
                            saw_allow = true;
                            if f.value != VdfValue::U32(allow) {
                                f.value = VdfValue::U32(allow);
                                changed = true;
                            }
                        }
                    }
                    if !saw_allow {
                        fields.push(VdfEntry {
                            key: "AllowDesktopConfig".into(),
                            value: VdfValue::U32(allow),
                        });
                        changed = true;
                    }
                    if found_appid.is_none() {
                        found_appid =
                            Some(appid.unwrap_or_else(|| steam_shortcut_appid(&exe, &appname)));
                    }
                }
            }
            break;
        }
    }
    if changed && let Some(appid) = found_appid {
        let mut out = Vec::new();
        write_vdf_map(&root, &mut out);
        Ok(Some((appid, out)))
    } else {
        Ok(None)
    }
}

#[cfg(any(unix, test))]
fn sort_user_dirs_by_recent_config(user_dirs: &mut [std::path::PathBuf]) {
    user_dirs.sort_by_cached_key(|dir| {
        let cfg = dir.join("config");
        let mtime = fs::metadata(cfg.join("localconfig.vdf"))
            .or_else(|_| fs::metadata(cfg.join("shortcuts.vdf")))
            .and_then(|m| m.modified())
            .ok();
        std::cmp::Reverse(mtime)
    });
}

/// Ensures every Steam user profile's PeerParty shortcut has `AllowDesktopConfig = 0` so
/// launching PeerParty via `steam://rungameid/<id>` in Desktop Mode automatically engages
/// Steam Input's Gamepad Action Set. Returns the 64-bit `rungameid` if registered,
/// preferring the most recently active Steam user profile on multi-account systems.
#[cfg(unix)]
pub fn ensure_peerparty_gamepad_shortcut() -> Option<u64> {
    let steam_root = find_steam_root()?;
    let mut user_dirs = steam_user_dirs(&steam_root);
    sort_user_dirs_by_recent_config(&mut user_dirs);
    let mut best_appid: Option<u32> = None;
    for user_dir in user_dirs {
        let cfg = user_dir.join("config");
        if !cfg.is_dir() {
            continue;
        }
        let vdf_path = cfg.join("shortcuts.vdf");
        let Ok(raw) = fs::read(&vdf_path) else {
            continue;
        };
        let Some((appid, allow_desktop)) = find_peerparty_shortcut_in_vdf(&raw) else {
            continue;
        };
        if best_appid.is_none() {
            best_appid = Some(appid);
        }
        match set_peerparty_allow_desktop_config(&raw, 0) {
            Ok(Some((_, updated))) => {
                let bak = cfg.join("shortcuts.vdf.peerparty.bak");
                if !bak.exists() {
                    let _ = fs::copy(&vdf_path, &bak);
                }
                let tmp = unique_tmp_path(&vdf_path);
                if fs::write(&tmp, &updated).is_ok() && fs::rename(&tmp, &vdf_path).is_ok() {
                    peerparty_rt::logging::shell_note(&format!(
                        "steamos: updated {} AllowDesktopConfig={allow_desktop:?}->0 (appid={appid})",
                        vdf_path.display()
                    ));
                } else {
                    let _ = fs::remove_file(&tmp);
                    peerparty_rt::logging::shell_note(&format!(
                        "steamos: failed writing AllowDesktopConfig=0 to {}",
                        vdf_path.display()
                    ));
                }
            }
            Ok(None) => {}
            Err(e) => {
                peerparty_rt::logging::shell_note(&format!(
                    "steamos: failed parsing {} for AllowDesktopConfig update: {e}",
                    vdf_path.display()
                ));
            }
        }
    }
    let Some(appid) = best_appid else {
        peerparty_rt::logging::shell_note(
            "steamos: no PeerParty Non-Steam shortcut found in shortcuts.vdf",
        );
        return None;
    };
    let rungameid = steam_shortcut_rungameid(appid);
    peerparty_rt::logging::shell_note(&format!(
        "steamos: resolved PeerParty shortcut appid={appid} rungameid={rungameid}"
    ));
    Some(rungameid)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn crc32_ieee_reference(bytes: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in bytes {
            crc ^= u32::from(b);
            for _ in 0..8 {
                if crc & 1 != 0 {
                    crc = (crc >> 1) ^ CRC32_IEEE_POLY;
                } else {
                    crc >>= 1;
                }
            }
        }
        !crc
    }

    #[test]
    fn crc32_ieee_empty_and_check_vector() {
        assert_eq!(crc32_ieee(b""), 0x0000_0000);
        assert_eq!(crc32_ieee(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn crc32_ieee_non_ascii_utf8_matches_reference() {
        let samples = [
            "héllo wörld".as_bytes(),
            "日本語ショートカット".as_bytes(),
            "🎮 PeerParty".as_bytes(),
        ];
        for (idx, sample) in samples.iter().enumerate() {
            assert_eq!(
                crc32_ieee(sample),
                crc32_ieee_reference(sample),
                "crc32 mismatch on non-ASCII sample {idx}"
            );
        }
    }

    #[test]
    fn crc32_ieee_matches_reference_for_4k_and_patterns() {
        let pattern_4k: Vec<u8> = (0..4096usize)
            .map(|i| ((i.wrapping_mul(131)).wrapping_add(i >> 3) ^ 0xA5) as u8)
            .collect();
        let all_bytes: Vec<u8> = (0..=255u8).collect();
        let cases: [&[u8]; 5] = [b"", b"123456789", &[0x00, 0xFF], &all_bytes, &pattern_4k];
        for (idx, payload) in cases.iter().enumerate() {
            assert_eq!(
                crc32_ieee(payload),
                crc32_ieee_reference(payload),
                "crc32 mismatch on case {idx} (len={})",
                payload.len()
            );
        }
    }

    #[test]
    fn sort_user_dirs_prefers_newest_localconfig_with_shortcuts_fallback() -> std::io::Result<()> {
        use std::time::{Duration, SystemTime};

        struct TempDirGuard(std::path::PathBuf);
        impl Drop for TempDirGuard {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        let stamp = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let base = std::env::temp_dir().join(format!(
            "peerparty_steamos_vdf_sort_{}_{stamp}",
            std::process::id()
        ));
        let _guard = TempDirGuard(base.clone());
        let base_time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);

        let write_with_mtime = |path: &Path, secs: u64| -> std::io::Result<()> {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            let file = fs::File::create(path)?;
            file.set_modified(base_time + Duration::from_secs(secs))
        };

        let newest_local = base.join("newest_local");
        write_with_mtime(&newest_local.join("config").join("localconfig.vdf"), 30)?;
        write_with_mtime(&newest_local.join("config").join("shortcuts.vdf"), 5)?;

        let newer_shortcuts_only = base.join("newer_shortcuts_only");
        write_with_mtime(
            &newer_shortcuts_only.join("config").join("shortcuts.vdf"),
            20,
        )?;

        let older_local = base.join("older_local");
        write_with_mtime(&older_local.join("config").join("localconfig.vdf"), 10)?;

        let empty_user = base.join("empty_user");
        fs::create_dir_all(empty_user.join("config"))?;

        let mut dirs = vec![
            empty_user.clone(),
            older_local.clone(),
            newer_shortcuts_only.clone(),
            newest_local.clone(),
        ];
        sort_user_dirs_by_recent_config(&mut dirs);

        assert_eq!(
            dirs,
            vec![newest_local, newer_shortcuts_only, older_local, empty_user]
        );
        Ok(())
    }

    #[test]
    fn is_peerparty_shortcut_matches_appname_and_exe_basename_only() {
        let entry = |k: &str, v: &str| VdfEntry {
            key: k.to_string(),
            value: VdfValue::Str(v.to_string()),
        };

        // Positive cases.
        assert!(is_peerparty_shortcut(&[entry("appname", "PeerParty")]));
        assert!(is_peerparty_shortcut(&[entry(
            "exe",
            "\"/home/deck/Applications/PeerParty-Linux-SteamOS.AppImage\""
        )]));
        assert!(is_peerparty_shortcut(&[entry(
            "exe",
            "/usr/local/bin/peerparty"
        )]));
        assert!(is_peerparty_shortcut(&[entry(
            "exe",
            "\"C:\\Tools\\PeerParty\\peerparty.exe\""
        )]));

        // Negative cases: parent directory or unrelated basename containing "peerparty".
        assert!(!is_peerparty_shortcut(&[
            entry("appname", "Other Launcher"),
            entry("exe", "\"/home/deck/peerparty-tools/other.exe\"")
        ]));
        assert!(!is_peerparty_shortcut(&[
            entry("appname", "Mod Tool"),
            entry("exe", "/home/deck/peerparty/helper")
        ]));
        assert!(!is_peerparty_shortcut(&[
            entry("appname", "Alt"),
            entry("exe", "/home/deck/bin/peerparty_launcher.exe")
        ]));
        assert!(!is_peerparty_shortcut(&[
            entry("appname", "Alt"),
            entry("exe", "/home/deck/my-peerparty.appimage")
        ]));
    }
}
