//! SteamOS / Linux Gaming Mode self-installation:
//!
//! - Detects SteamOS (`/etc/os-release` `ID=steamos` or Steam Deck hardware/env).
//! - Reads and writes Steam's binary `userdata/*/config/shortcuts.vdf` without forcing
//!   Proton, preserving every existing Non-Steam shortcut and backing up the file first.
//! - Installs PeerParty cleanly under `~/.local/share/peerparty` (no root/sudo),
//!   symlinks `~/.local/bin/peerparty`, writes `~/.local/share/applications/peerparty.desktop`,
//!   and generates PeerParty icon (`icon_art`) and Steam grid poster artwork (`steamos_art`) in code.
//!
//! All parsers, VDF round-tripping, SteamOS detection, and temp-directory installation
//! logic compile and run unit tests on both Windows and Linux.
#![deny(unsafe_code)]
#![deny(clippy::undocumented_unsafe_blocks)]
#![deny(clippy::missing_safety_doc)]
#![cfg_attr(not(unix), allow(dead_code, reason = "used only on Unix targets"))]
pub mod handoff;
use peerparty_base::sync::Mutex;
use peerparty_rt::icon_art;
use peerparty_sys::{linux_vk_layer, steamos_art};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

/// Serializes writes to `~/.local/share/peerparty` so startup auto-sync and a manual
/// "Add to Steam Gaming Mode" click can never race on the install directory.
static INSTALL_LOCK: Mutex<()> = Mutex::new(());
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

pub(crate) fn unique_tmp_path(dst: &Path) -> PathBuf {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut name = dst
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(format!(".tmp.{}.{seq}", std::process::id()));
    dst.with_file_name(name)
}

/// Maximum nesting depth for binary VDF maps (guards against malformed input).
const MAX_VDF_DEPTH: usize = 32;

/// Filename written inside `~/.local/share/peerparty` to record the installed build version.
pub const VERSION_FILE: &str = ".version";

static BUILD_ID: OnceLock<String> = OnceLock::new();

/// Registers the running binary's build version tag (called at app startup).
pub fn set_current_build_id(tag: String) {
    let _ = BUILD_ID.set(tag);
}

/// Build version identifier for the currently running PeerParty binary.
pub fn current_build_id() -> String {
    BUILD_ID
        .get()
        .cloned()
        .unwrap_or_else(|| format!("v{}", env!("CARGO_PKG_VERSION")))
}

/// Returns true when the SteamOS prompt dismissal applies to the currently running build.
/// Dismissals from a different (or legacy unstamped) build reset so launching a newly
/// downloaded AppImage while unregistered offers Gaming Mode setup again.
pub fn is_prompt_dismissed(
    dismissed: bool,
    dismissed_version: Option<&str>,
    current_build: &str,
) -> bool {
    dismissed && dismissed_version.is_some_and(|v| v == current_build)
}

/// Whether the SteamOS Gaming Mode setup prompt should be shown in the PeerParty UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptDecision {
    Show,
    HiddenNotSteamOs,
    HiddenAlreadyRegistered,
    HiddenDismissed,
}

/// Pure decision function for showing the SteamOS setup prompt.
pub fn prompt_decision(on_steamos: bool, registered: bool, dismissed: bool) -> PromptDecision {
    if !on_steamos {
        PromptDecision::HiddenNotSteamOs
    } else if registered {
        PromptDecision::HiddenAlreadyRegistered
    } else if dismissed {
        PromptDecision::HiddenDismissed
    } else {
        PromptDecision::Show
    }
}

pub use peerparty_rt::steamos::{is_steamos, open_steam_keyboard, should_open_steam_keyboard};
#[cfg(test)]
use peerparty_rt::steamos::{is_steamos_env, is_steamos_os_release};

/// Discovers candidate Steam roots containing a `userdata` folder, deduplicated by
/// canonical path.
pub fn steam_roots_from(home: &Path, xdg_data_home: Option<&Path>) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(xdg) = xdg_data_home {
        candidates.push(xdg.join("Steam"));
    }
    candidates.push(home.join(".local/share/Steam"));
    candidates.push(home.join(".steam/steam"));
    candidates.push(home.join(".steam/root"));
    candidates.push(home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam"));
    let mut out = Vec::new();
    for dir in candidates {
        if !dir.join("userdata").is_dir() {
            continue;
        }
        let real = fs::canonicalize(&dir).unwrap_or(dir);
        if !out.contains(&real) {
            out.push(real);
        }
    }
    out
}

/// Finds the active Steam root on Linux/SteamOS.
pub fn find_steam_root() -> Option<PathBuf> {
    #[cfg(unix)]
    {
        let home = peerparty_rt::os::linux::home()?;
        let xdg = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute());
        steam_roots_from(&home, xdg.as_deref()).into_iter().next()
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// Lists numeric Steam user profile directories under `<steam_root>/userdata` (skipping `0`).
pub fn steam_user_dirs(steam_root: &Path) -> Vec<PathBuf> {
    let userdata = steam_root.join("userdata");
    let mut dirs: Vec<PathBuf> = fs::read_dir(userdata)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_dir()
                && p.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                    !n.is_empty() && n != "0" && n.bytes().all(|b| b.is_ascii_digit())
                })
        })
        .collect();
    dirs.sort();
    dirs
}

// ---- Binary shortcuts.vdf parser and writer ----

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VdfValue {
    Map(Vec<VdfEntry>),
    Str(String),
    U32(u32),
    /// Preserves less-common 4-byte binary VDF types (0x03 float, 0x04 ptr, 0x06 color).
    Raw4(u8, [u8; 4]),
    /// Preserves 8-byte binary VDF types (0x07 uint64).
    Raw8(u8, [u8; 8]),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VdfEntry {
    pub key: String,
    pub value: VdfValue,
}

fn read_cstr(data: &[u8], pos: &mut usize) -> Result<String, String> {
    let rest = data
        .get(*pos..)
        .ok_or_else(|| "unexpected end of binary VDF".to_string())?;
    let rel = rest
        .iter()
        .position(|&b| b == 0)
        .ok_or_else(|| "unterminated string in binary VDF".to_string())?;
    let s = String::from_utf8_lossy(&rest[..rel]).into_owned();
    *pos += rel + 1;
    Ok(s)
}

pub fn parse_vdf_map(data: &[u8], pos: &mut usize, depth: usize) -> Result<Vec<VdfEntry>, String> {
    if depth > MAX_VDF_DEPTH {
        return Err("binary VDF nesting exceeds maximum depth".into());
    }
    let mut items = Vec::new();
    while *pos < data.len() {
        let kind = data[*pos];
        *pos += 1;
        if kind == 0x08 {
            return Ok(items);
        }
        let key = read_cstr(data, pos)?;
        let value = match kind {
            0x00 => VdfValue::Map(parse_vdf_map(data, pos, depth + 1)?),
            0x01 => VdfValue::Str(read_cstr(data, pos)?),
            0x02 => {
                let bytes = data
                    .get(*pos..*pos + 4)
                    .ok_or_else(|| format!("truncated u32 for key {key:?}"))?;
                *pos += 4;
                VdfValue::U32(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
            }
            0x03 | 0x04 | 0x06 => {
                let bytes = data
                    .get(*pos..*pos + 4)
                    .ok_or_else(|| format!("truncated 4-byte value for key {key:?}"))?;
                *pos += 4;
                VdfValue::Raw4(kind, [bytes[0], bytes[1], bytes[2], bytes[3]])
            }
            0x07 => {
                let bytes = data
                    .get(*pos..*pos + 8)
                    .ok_or_else(|| format!("truncated 8-byte value for key {key:?}"))?;
                *pos += 8;
                VdfValue::Raw8(kind, std::array::from_fn(|i| bytes[i]))
            }
            _ => {
                return Err(format!(
                    "unsupported binary VDF type 0x{kind:02x} for key {key:?}"
                ));
            }
        };
        items.push(VdfEntry { key, value });
    }
    Err("unterminated binary VDF map (missing 0x08 sentinel)".into())
}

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

/// Standard IEEE 802.3 CRC-32 (matching Python's `zlib.crc32`).
fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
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

/// Returns true if a shortcut entry map represents PeerParty.
pub fn is_peerparty_shortcut(entries: &[VdfEntry]) -> bool {
    for e in entries {
        if let VdfValue::Str(s) = &e.value {
            if e.key.eq_ignore_ascii_case("appname") && s.trim().eq_ignore_ascii_case("peerparty") {
                return true;
            }
            if e.key.eq_ignore_ascii_case("exe") && s.to_ascii_lowercase().contains("peerparty") {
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
    let profiles: Vec<PathBuf> = steam_user_dirs(steam_root)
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
) -> Result<(u32, Vec<u8>), String> {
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
                    let mut exe = String::new();
                    let mut appname = String::new();
                    let mut allow_desktop: Option<u32> = None;
                    for f in fields {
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
                        } else if f.key.eq_ignore_ascii_case("allowdesktopconfig")
                            && let VdfValue::U32(v) = f.value
                        {
                            allow_desktop = Some(v);
                        }
                    }
                    let id = appid.unwrap_or_else(|| steam_shortcut_appid(&exe, &appname));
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
) -> Result<Option<(u32, Vec<u8>)>, String> {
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

/// Ensures every Steam user profile's PeerParty shortcut has `AllowDesktopConfig = 0` so
/// launching PeerParty via `steam://rungameid/<id>` in Desktop Mode automatically engages
/// Steam Input's Gamepad Action Set. Returns the 64-bit `rungameid` if registered,
/// preferring the most recently active Steam user profile on multi-account systems.
#[cfg(unix)]
pub fn ensure_peerparty_gamepad_shortcut() -> Option<u64> {
    let steam_root = find_steam_root()?;
    let mut user_dirs = steam_user_dirs(&steam_root);
    user_dirs.sort_by_key(|dir| {
        let cfg = dir.join("config");
        let mtime = fs::metadata(cfg.join("localconfig.vdf"))
            .or_else(|_| fs::metadata(cfg.join("shortcuts.vdf")))
            .and_then(|m| m.modified())
            .ok();
        std::cmp::Reverse(mtime)
    });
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

// ---- Artwork generation (no committed PNGs) ----

fn write_png(path: &Path, rgba: &[u8], w: u32, h: u32) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    let tmp = unique_tmp_path(path);
    if let Err(e) = image::save_buffer_with_format(
        &tmp,
        rgba,
        w,
        h,
        image::ExtendedColorType::Rgba8,
        image::ImageFormat::Png,
    ) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("{}: {e}", path.display()));
    }
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("{}: {e}", path.display())
    })
}

fn write_artwork(install_dir: &Path, icon_dir: &Path) -> Result<(), String> {
    let icon_px = icon_art::icon_rgba(256);
    write_png(&install_dir.join("peerparty.png"), &icon_px, 256, 256)?;
    write_png(&icon_dir.join("peerparty.png"), &icon_px, 256, 256)?;

    let (cw, ch) = steamos_art::CAPSULE_SIZE;
    let capsule = steamos_art::render_capsule();
    write_png(&install_dir.join("grid-capsule.png"), &capsule, cw, ch)?;

    let (ww, wh) = steamos_art::WIDE_SIZE;
    let wide = steamos_art::render_wide();
    write_png(&install_dir.join("grid-wide.png"), &wide, ww, wh)?;

    let (hw, hh) = steamos_art::HERO_SIZE;
    let hero = steamos_art::render_hero();
    write_png(&install_dir.join("grid-hero.png"), &hero, hw, hh)?;

    let (lw, lh) = steamos_art::LOGO_SIZE;
    let logo = steamos_art::render_logo();
    write_png(&install_dir.join("grid-logo.png"), &logo, lw, lh)?;
    Ok(())
}

// ---- Self-installation ----

#[derive(Clone, Debug)]
pub struct InstallPaths {
    pub current_exe: PathBuf,
    pub install_dir: PathBuf,
    pub bin_dir: PathBuf,
    pub apps_dir: PathBuf,
    pub icon_dir: PathBuf,
    pub steam_root: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallReport {
    pub install_dir: PathBuf,
    pub profiles_updated: usize,
    pub appid: Option<u32>,
    pub copied_windows_exe: bool,
}

fn same_file(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

fn copy_atomic(src: &Path, dst: &Path, executable: bool) -> Result<(), String> {
    if same_file(src, dst) {
        return Ok(());
    }
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    let tmp = unique_tmp_path(dst);
    if let Err(e) = fs::copy(src, &tmp) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("copy {} -> {}: {e}", src.display(), dst.display()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if executable { 0o755 } else { 0o644 };
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(mode));
    }
    #[cfg(not(unix))]
    let _ = executable;
    fs::rename(&tmp, dst).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("install {}: {e}", dst.display())
    })
}

fn desktop_entry_content(install_dir: &Path) -> String {
    let dir = install_dir.display();
    let exec_path = format!("{dir}/peerparty");
    let exec_bin = handoff::desktop_exec_arg(Path::new(&exec_path));
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=PeerParty\n\
         Comment=Local LAN, split-screen, and internet co-op\n\
         Exec={exec_bin}\n\
         Path={dir}\n\
         Icon={dir}/peerparty.png\n\
         Terminal=false\n\
         Categories=Game;Utility;\n\
         StartupWMClass=peerparty\n"
    )
}

fn write_version_stamp(install_dir: &Path, build_id: &str) -> Result<(), String> {
    let dst = install_dir.join(VERSION_FILE);
    let tmp = unique_tmp_path(&dst);
    if let Err(e) = fs::write(&tmp, format!("{}\n", build_id.trim())) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("{}: {e}", tmp.display()));
    }
    fs::rename(&tmp, &dst).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("{}: {e}", dst.display())
    })
}

fn parse_stable_semver(tag: &str) -> Option<(u32, u32, u32)> {
    let s = tag.trim().strip_prefix('v').unwrap_or(tag.trim());
    let mut parts = s.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next()?.parse::<u32>().ok()?;
    let patch = parts.next()?.parse::<u32>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// Returns true when both tags are plain stable semvers and `running` is strictly older
/// than `installed` (so launching an older AppImage won't silently downgrade Gaming Mode).
pub fn is_older_semver(running: &str, installed: &str) -> bool {
    match (parse_stable_semver(running), parse_stable_semver(installed)) {
        (Some(r), Some(i)) => r < i,
        _ => false,
    }
}

/// Returns true when the running process is executing from `install_dir/peerparty`
/// (either directly via `current_exe` or as an AppImage via `$APPIMAGE`).
pub fn is_running_from_install_dir(
    current_exe: &Path,
    appimage_env: Option<&Path>,
    install_dir: &Path,
) -> bool {
    let installed_bin = install_dir.join("peerparty");
    same_file(current_exe, &installed_bin)
        || appimage_env.is_some_and(|a| same_file(a, &installed_bin))
}

/// Returns true when an installed copy already exists in `install_dir`, we are running from
/// an external binary/AppImage, and the installed copy is missing a `.version` stamp or
/// differs from `current_build` without being a newer stable semver.
pub fn should_sync_installed_copy(
    current_exe: &Path,
    appimage_env: Option<&Path>,
    install_dir: &Path,
    current_build: &str,
) -> bool {
    if !install_dir.join("peerparty").is_file() {
        return false;
    }
    if is_running_from_install_dir(current_exe, appimage_env, install_dir) {
        return false;
    }
    let running = current_build.trim();
    match fs::read_to_string(install_dir.join(VERSION_FILE)) {
        Ok(raw) => {
            let installed = raw.trim();
            if installed.is_empty() {
                true
            } else if installed == running {
                false
            } else {
                !is_older_semver(running, installed)
            }
        }
        Err(_) => true,
    }
}

/// Resolves the binary to copy into `~/.local/share/peerparty`: prefers `$APPIMAGE` when
/// running as an AppImage (where `current_exe()` is the unwrapped ELF inside a temporary
/// FUSE mount) so Gaming Mode keeps the full self-contained AppImage bundle.
pub fn source_exe_for_install(current_exe: &Path, appimage_env: Option<&Path>) -> PathBuf {
    if let Some(appimage) = appimage_env
        && appimage.is_file()
    {
        return appimage.to_path_buf();
    }
    current_exe.to_path_buf()
}

/// Atomically updates `peerparty`, sibling `peerparty.exe` (if present), optional
/// `libpeerparty_vk_layer.so` (for unpacked installs), and `.version` in `install_dir`
/// without touching `shortcuts.vdf`. Returns true if `peerparty.exe` was copied.
pub fn sync_installed_binaries(
    current_exe: &Path,
    install_dir: &Path,
    build_id: &str,
) -> Result<bool, String> {
    let _guard = INSTALL_LOCK.lock();
    sync_installed_binaries_locked(current_exe, install_dir, build_id)
}

fn sync_installed_binaries_locked(
    current_exe: &Path,
    install_dir: &Path,
    build_id: &str,
) -> Result<bool, String> {
    let installed_bin = install_dir.join("peerparty");
    copy_atomic(current_exe, &installed_bin, true)?;

    let mut copied_windows_exe = false;
    if let Some(exe_dir) = current_exe.parent() {
        let sibling_exe = exe_dir.join("peerparty.exe");
        if sibling_exe.is_file() {
            copy_atomic(&sibling_exe, &install_dir.join("peerparty.exe"), true)?;
            copied_windows_exe = true;
        }
    }

    if let Some(layer_so) = linux_vk_layer::find_layer_so(Some(current_exe)) {
        copy_atomic(
            &layer_so,
            &install_dir.join(linux_vk_layer::LAYER_SO_NAME),
            true,
        )?;
    }

    write_version_stamp(install_dir, build_id)?;
    Ok(copied_windows_exe)
}

/// Installs PeerParty into `paths` (no root/sudo) and registers it in Steam's
/// `shortcuts.vdf` when `paths.steam_root` is present.
pub fn install_to(paths: &InstallPaths) -> Result<InstallReport, String> {
    let _guard = INSTALL_LOCK.lock();
    for d in [
        &paths.install_dir,
        &paths.bin_dir,
        &paths.apps_dir,
        &paths.icon_dir,
    ] {
        fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
    }

    let installed_bin = paths.install_dir.join("peerparty");
    let build_id = current_build_id();
    let copied_windows_exe =
        sync_installed_binaries_locked(&paths.current_exe, &paths.install_dir, &build_id)?;

    #[cfg(unix)]
    {
        let link = paths.bin_dir.join("peerparty");
        if fs::symlink_metadata(&link).is_ok() {
            let _ = fs::remove_file(&link);
        }
        std::os::unix::fs::symlink(&installed_bin, &link)
            .map_err(|e| format!("symlink {}: {e}", link.display()))?;
    }

    write_artwork(&paths.install_dir, &paths.icon_dir)?;

    let desktop_path = paths.apps_dir.join("peerparty.desktop");
    let desktop_tmp = unique_tmp_path(&desktop_path);
    if let Err(e) = fs::write(&desktop_tmp, desktop_entry_content(&paths.install_dir)) {
        let _ = fs::remove_file(&desktop_tmp);
        return Err(format!("{}: {e}", desktop_path.display()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&desktop_tmp, fs::Permissions::from_mode(0o644));
    }
    fs::rename(&desktop_tmp, &desktop_path).map_err(|e| {
        let _ = fs::remove_file(&desktop_tmp);
        format!("{}: {e}", desktop_path.display())
    })?;
    #[cfg(unix)]
    {
        let _ = std::process::Command::new("update-desktop-database")
            .arg(&paths.apps_dir)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }

    let mut profiles_updated = 0usize;
    let mut last_appid = None;
    if let Some(steam_root) = &paths.steam_root {
        let exe_str = installed_bin.to_string_lossy().into_owned();
        let dir_str = paths.install_dir.to_string_lossy().into_owned();
        let icon_str = paths
            .install_dir
            .join("peerparty.png")
            .to_string_lossy()
            .into_owned();
        for user_dir in steam_user_dirs(steam_root) {
            let config_dir = user_dir.join("config");
            let vdf_path = config_dir.join("shortcuts.vdf");
            let existing = if vdf_path.is_file() {
                let raw =
                    fs::read(&vdf_path).map_err(|e| format!("{}: {e}", vdf_path.display()))?;
                if !raw.is_empty() {
                    let bak = config_dir.join("shortcuts.vdf.peerparty.bak");
                    if !bak.exists() {
                        let _ = fs::copy(&vdf_path, &bak);
                    }
                }
                Some(raw)
            } else {
                None
            };
            let (appid, out_bytes) =
                upsert_shortcuts_vdf(existing.as_deref(), &exe_str, &dir_str, &icon_str)?;
            fs::create_dir_all(&config_dir)
                .map_err(|e| format!("{}: {e}", config_dir.display()))?;
            let tmp = unique_tmp_path(&vdf_path);
            if let Err(e) = fs::write(&tmp, &out_bytes) {
                let _ = fs::remove_file(&tmp);
                return Err(format!("{}: {e}", tmp.display()));
            }
            fs::rename(&tmp, &vdf_path).map_err(|e| {
                let _ = fs::remove_file(&tmp);
                format!("{}: {e}", vdf_path.display())
            })?;

            let grid_dir = config_dir.join("grid");
            fs::create_dir_all(&grid_dir).map_err(|e| format!("{}: {e}", grid_dir.display()))?;
            let art_map = [
                ("grid-capsule.png", format!("{appid}p.png")),
                ("grid-wide.png", format!("{appid}.png")),
                ("grid-hero.png", format!("{appid}_hero.png")),
                ("grid-logo.png", format!("{appid}_logo.png")),
                ("peerparty.png", format!("{appid}_icon.png")),
            ];
            for (src_name, dst_name) in art_map {
                let src = paths.install_dir.join(src_name);
                if src.is_file() {
                    let _ = copy_atomic(&src, &grid_dir.join(dst_name), false);
                }
            }
            profiles_updated += 1;
            last_appid = Some(appid);
        }
    }

    Ok(InstallReport {
        install_dir: paths.install_dir.clone(),
        profiles_updated,
        appid: last_appid,
        copied_windows_exe,
    })
}

/// Resolves default user-local paths on Linux/SteamOS and runs `install_to`.
#[cfg(unix)]
pub fn install_self() -> Result<InstallReport, String> {
    let home = peerparty_rt::os::linux::home().ok_or_else(|| "HOME is not set".to_string())?;
    let current_exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    let appimage_env = std::env::var_os("APPIMAGE")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let source_exe = source_exe_for_install(&current_exe, appimage_env.as_deref());
    let local_share = peerparty_rt::os::linux::xdg_dir("XDG_DATA_HOME", ".local/share")
        .unwrap_or_else(|| home.join(".local/share"));
    let paths = InstallPaths {
        current_exe: source_exe,
        install_dir: local_share.join("peerparty"),
        bin_dir: home.join(".local/bin"),
        apps_dir: local_share.join("applications"),
        icon_dir: local_share.join("icons/hicolor/256x256/apps"),
        steam_root: find_steam_root(),
    };
    install_to(&paths)
}

#[cfg(not(unix))]
pub fn install_self() -> Result<InstallReport, String> {
    Err("SteamOS Gaming Mode installation is only available on Linux/SteamOS".into())
}

/// If PeerParty is already installed under `~/.local/share/peerparty` and the user launches
/// a newer/different binary (such as a freshly downloaded AppImage in Desktop Mode),
/// atomically updates the installed binaries and `.version` stamp in place.
/// Also refreshes `.version` when running directly from `~/.local/share/peerparty` (e.g.
/// after an in-app update inside Gaming Mode).
#[cfg(unix)]
pub fn sync_installed_self_if_needed() -> Option<Result<String, String>> {
    let home = peerparty_rt::os::linux::home()?;
    let current_exe = std::env::current_exe().ok()?;
    let appimage_env = std::env::var_os("APPIMAGE")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let local_share = peerparty_rt::os::linux::xdg_dir("XDG_DATA_HOME", ".local/share")
        .unwrap_or_else(|| home.join(".local/share"));
    let install_dir = local_share.join("peerparty");
    let build_id = current_build_id();

    if is_running_from_install_dir(&current_exe, appimage_env.as_deref(), &install_dir) {
        let existing = fs::read_to_string(install_dir.join(VERSION_FILE)).ok();
        if existing.as_deref().map(str::trim) != Some(build_id.as_str()) {
            let _ = write_version_stamp(&install_dir, &build_id);
        }
        return None;
    }

    if !should_sync_installed_copy(
        &current_exe,
        appimage_env.as_deref(),
        &install_dir,
        &build_id,
    ) {
        return None;
    }

    let source_exe = source_exe_for_install(&current_exe, appimage_env.as_deref());
    Some(sync_installed_binaries(&source_exe, &install_dir, &build_id).map(|_| build_id))
}

#[cfg(not(unix))]
pub fn sync_installed_self_if_needed() -> Option<Result<String, String>> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("peerparty-steamos-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn detects_steamos_from_os_release_env_and_dmi() {
        assert!(is_steamos_os_release(
            "NAME=\"SteamOS\"\nID=steamos\nVERSION_ID=3.6\n"
        ));
        assert!(is_steamos_os_release("ID=\"steamos\"\n"));
        assert!(is_steamos_os_release("ID=arch\nVARIANT_ID=steamdeck\n"));
        assert!(is_steamos_os_release(
            "ID=bazzite\nVARIANT_ID=bazzite-deck\n"
        ));
        assert!(is_steamos_os_release("ID=chimeraos\n"));
        assert!(is_steamos_os_release("ID=holo\nID_LIKE=\"arch steamos\"\n"));
        assert!(!is_steamos_os_release("NAME=\"Ubuntu\"\nID=ubuntu\n"));
        assert!(!is_steamos_os_release("# ID=steamos\nID=fedora\n"));

        assert!(is_steamos_env(None, Some("1"), None));
        assert!(is_steamos_env(None, None, Some("Jupiter\n")));
        assert!(is_steamos_env(None, None, Some("Galileo")));
        assert!(is_steamos_env(None, None, Some("Valve Steam Deck")));
        assert!(!is_steamos_env(
            Some("ID=arch\n"),
            Some("0"),
            Some("Desktop PC")
        ));
        assert!(!is_steamos_env(None, None, None));
    }

    #[test]
    fn prompt_decision_respects_steamos_registered_and_dismissed_state() {
        assert_eq!(
            prompt_decision(false, false, false),
            PromptDecision::HiddenNotSteamOs
        );
        assert_eq!(
            prompt_decision(true, true, false),
            PromptDecision::HiddenAlreadyRegistered
        );
        assert_eq!(
            prompt_decision(true, false, true),
            PromptDecision::HiddenDismissed
        );
        assert_eq!(prompt_decision(true, false, false), PromptDecision::Show);
    }

    #[test]
    fn shortcut_appid_matches_steam_crc32_formula() {
        // Verified against Python: (zlib.crc32(b'"/home/deck/.local/share/peerparty/peerparty"PeerParty') | 0x80000000) & 0xFFFFFFFF
        let exe_q = "\"/home/deck/.local/share/peerparty/peerparty\"";
        let appid = steam_shortcut_appid(exe_q, "PeerParty");
        assert!(
            appid & 0x8000_0000 != 0,
            "shortcut appid always has high bit set"
        );
        assert_eq!(
            crc32_ieee(b"123456789"),
            0xCBF4_3926,
            "standard IEEE 802.3 CRC-32 check value"
        );
    }

    #[test]
    fn shortcuts_vdf_round_trip_preserves_existing_shortcuts_and_replaces_peerparty() {
        let s = |k: &str, v: &str| VdfEntry {
            key: k.into(),
            value: VdfValue::Str(v.into()),
        };
        let u = |k: &str, v: u32| VdfEntry {
            key: k.into(),
            value: VdfValue::U32(v),
        };
        let existing_other = vec![
            u("appid", 0x9123_4567),
            s("AppName", "LanternTool"),
            s("Exe", "\"/usr/bin/lanterntool\""),
            s("StartDir", "\"/usr/bin\""),
            s("LaunchOptions", "--fullscreen"),
            VdfEntry {
                key: "CustomFloat".into(),
                value: VdfValue::Raw4(0x03, [0x00, 0x00, 0x80, 0x3f]),
            },
            VdfEntry {
                key: "CustomU64".into(),
                value: VdfValue::Raw8(0x07, 42u64.to_le_bytes()),
            },
            VdfEntry {
                key: "tags".into(),
                value: VdfValue::Map(vec![s("0", "Utilities")]),
            },
        ];
        let old_peerparty = vec![
            u("appid", 0x8000_0001),
            s("AppName", "PeerParty"),
            s("Exe", "\"/tmp/old/peerparty\""),
            s("StartDir", "\"/tmp/old\""),
        ];
        let initial_root = vec![VdfEntry {
            key: "shortcuts".into(),
            value: VdfValue::Map(vec![
                VdfEntry {
                    key: "0".into(),
                    value: VdfValue::Map(existing_other.clone()),
                },
                VdfEntry {
                    key: "1".into(),
                    value: VdfValue::Map(old_peerparty),
                },
            ]),
        }];
        let mut initial_bytes = Vec::new();
        write_vdf_map(&initial_root, &mut initial_bytes);
        assert!(is_registered_in_vdf(&initial_bytes));

        let exe = "/home/deck/.local/share/peerparty/peerparty";
        let dir = "/home/deck/.local/share/peerparty";
        let icon = "/home/deck/.local/share/peerparty/peerparty.png";
        let (appid, updated_bytes) =
            upsert_shortcuts_vdf(Some(&initial_bytes), exe, dir, icon).unwrap();
        assert!(is_registered_in_vdf(&updated_bytes));

        let mut pos = 0;
        let parsed = parse_vdf_map(&updated_bytes, &mut pos, 0).unwrap();
        assert_eq!(pos, updated_bytes.len());
        assert_eq!(parsed.len(), 1);
        let VdfValue::Map(shortcuts) = &parsed[0].value else {
            panic!("expected shortcuts map")
        };
        assert_eq!(
            shortcuts.len(),
            2,
            "old PeerParty replaced instead of duplicated"
        );
        assert_eq!(shortcuts[0].key, "0");
        assert_eq!(
            shortcuts[0].value,
            VdfValue::Map(existing_other),
            "existing shortcut preserved verbatim"
        );
        assert_eq!(shortcuts[1].key, "1");
        let VdfValue::Map(pp) = &shortcuts[1].value else {
            panic!("expected PeerParty map")
        };
        assert!(pp.contains(&u("appid", appid)));
        assert!(pp.contains(&s("AppName", "PeerParty")));
        assert!(pp.contains(&s("Exe", &format!("\"{exe}\""))));
        assert!(pp.contains(&s("StartDir", &format!("\"{dir}\""))));
        assert!(pp.contains(&s("icon", icon)));
        assert!(
            !pp.iter()
                .any(|e| e.key.to_ascii_lowercase().contains("compat")),
            "must not force Proton"
        );
    }

    #[test]
    fn vdf_parser_enforces_depth_limit_on_small_stack() {
        let mut deep = Vec::new();
        for _ in 0..=MAX_VDF_DEPTH + 4 {
            deep.push(0x00);
            deep.extend_from_slice(b"a\0");
        }
        deep.extend(std::iter::repeat_n(0x08, MAX_VDF_DEPTH + 6));
        let handle = std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(move || {
                let mut pos = 0;
                parse_vdf_map(&deep, &mut pos, 0)
            })
            .unwrap();
        let res = handle.join().unwrap();
        assert!(
            res.is_err(),
            "deeply nested binary VDF must error instead of overflowing stack"
        );
    }

    #[test]
    fn install_to_copies_binaries_writes_desktop_art_and_registers_shortcuts() {
        let root = temp_dir("install");
        let src_dir = root.join("download");
        fs::create_dir_all(&src_dir).unwrap();
        let cur_exe = src_dir.join("peerparty");
        let cur_win = src_dir.join("peerparty.exe");
        fs::write(&cur_exe, b"fake-linux-elf").unwrap();
        fs::write(&cur_win, b"fake-windows-pe").unwrap();

        let steam_root = root.join("home/.local/share/Steam");
        let profile_cfg = steam_root.join("userdata/12345678/config");
        let zero_cfg = steam_root.join("userdata/0/config");
        fs::create_dir_all(&profile_cfg).unwrap();
        fs::create_dir_all(&zero_cfg).unwrap();

        // Seed an existing shortcut in profile 12345678 so backup & preservation are tested.
        let s = |k: &str, v: &str| VdfEntry {
            key: k.into(),
            value: VdfValue::Str(v.into()),
        };
        let existing_root = vec![VdfEntry {
            key: "shortcuts".into(),
            value: VdfValue::Map(vec![VdfEntry {
                key: "0".into(),
                value: VdfValue::Map(vec![
                    s("AppName", "HarborDeck"),
                    s("Exe", "\"/usr/bin/harbordeck\""),
                ]),
            }]),
        }];
        let mut existing_bytes = Vec::new();
        write_vdf_map(&existing_root, &mut existing_bytes);
        fs::write(profile_cfg.join("shortcuts.vdf"), &existing_bytes).unwrap();

        assert!(!is_registered_in_steam_root(&steam_root));
        assert_eq!(steam_roots_from(&root.join("home"), None).len(), 1);

        let paths = InstallPaths {
            current_exe: cur_exe,
            install_dir: root.join("home/.local/share/peerparty"),
            bin_dir: root.join("home/.local/bin"),
            apps_dir: root.join("home/.local/share/applications"),
            icon_dir: root.join("home/.local/share/icons/hicolor/256x256/apps"),
            steam_root: Some(steam_root.clone()),
        };

        let report = install_to(&paths).unwrap();
        assert_eq!(report.profiles_updated, 1, "skips userdata/0");
        assert!(report.copied_windows_exe);
        let appid = report.appid.expect("appid returned");

        assert_eq!(
            fs::read(paths.install_dir.join("peerparty")).unwrap(),
            b"fake-linux-elf"
        );
        assert_eq!(
            fs::read(paths.install_dir.join("peerparty.exe")).unwrap(),
            b"fake-windows-pe"
        );
        assert!(paths.install_dir.join("peerparty.png").is_file());
        assert!(paths.icon_dir.join("peerparty.png").is_file());
        assert!(paths.install_dir.join("grid-capsule.png").is_file());
        assert!(paths.install_dir.join("grid-wide.png").is_file());
        assert!(paths.install_dir.join("grid-hero.png").is_file());
        assert!(paths.install_dir.join("grid-logo.png").is_file());

        let desktop = fs::read_to_string(paths.apps_dir.join("peerparty.desktop")).unwrap();
        assert!(desktop.contains("Name=PeerParty"));
        assert!(desktop.contains("StartupWMClass=peerparty"));

        assert!(
            profile_cfg.join("shortcuts.vdf.peerparty.bak").is_file(),
            "original shortcuts.vdf backed up"
        );
        assert!(is_registered_in_steam_root(&steam_root));
        assert!(
            !zero_cfg.join("shortcuts.vdf").exists(),
            "userdata/0 untouched"
        );

        let grid = profile_cfg.join("grid");
        assert_eq!(
            image::image_dimensions(grid.join(format!("{appid}p.png"))).unwrap(),
            steamos_art::CAPSULE_SIZE
        );
        assert_eq!(
            image::image_dimensions(grid.join(format!("{appid}.png"))).unwrap(),
            steamos_art::WIDE_SIZE
        );
        assert_eq!(
            image::image_dimensions(grid.join(format!("{appid}_hero.png"))).unwrap(),
            steamos_art::HERO_SIZE
        );
        assert_eq!(
            image::image_dimensions(grid.join(format!("{appid}_logo.png"))).unwrap(),
            steamos_art::LOGO_SIZE
        );
        assert_eq!(
            image::image_dimensions(grid.join(format!("{appid}_icon.png"))).unwrap(),
            (256, 256)
        );

        // Re-running when already executing from install_dir must succeed without self-truncation.
        let reinstall_paths = InstallPaths {
            current_exe: paths.install_dir.join("peerparty"),
            ..paths
        };
        let report2 = install_to(&reinstall_paths).unwrap();
        assert_eq!(report2.appid, Some(appid));
        assert_eq!(
            fs::read(reinstall_paths.install_dir.join("peerparty")).unwrap(),
            b"fake-linux-elf"
        );
        assert_eq!(
            fs::read_to_string(reinstall_paths.install_dir.join(VERSION_FILE))
                .unwrap()
                .trim(),
            current_build_id()
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn is_registered_requires_all_profiles_with_config_dir() {
        let root = temp_dir("multi-profile");
        let steam_root = root.join("Steam");
        let cfg_a = steam_root.join("userdata/11111111/config");
        let cfg_b = steam_root.join("userdata/22222222/config");
        let empty_c = steam_root.join("userdata/33333333");
        fs::create_dir_all(&cfg_a).unwrap();
        fs::create_dir_all(&cfg_b).unwrap();
        fs::create_dir_all(&empty_c).unwrap();

        let (_, pp_vdf) =
            upsert_shortcuts_vdf(None, "/opt/peerparty", "/opt", "/opt/peerparty.png").unwrap();
        fs::write(cfg_a.join("shortcuts.vdf"), &pp_vdf).unwrap();
        // Profile B has no PeerParty shortcut yet -> not registered overall.
        assert!(!is_registered_in_steam_root(&steam_root));

        // Once profile B also has PeerParty, registered is true (empty profile C without config/ ignored).
        fs::write(cfg_b.join("shortcuts.vdf"), &pp_vdf).unwrap();
        assert!(is_registered_in_steam_root(&steam_root));

        // Removing PeerParty from profile B makes registered false again.
        fs::write(cfg_b.join("shortcuts.vdf"), b"").unwrap();
        assert!(!is_registered_in_steam_root(&steam_root));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn should_sync_installed_copy_respects_version_and_prevents_downgrade() {
        let root = temp_dir("auto-sync");
        let install_dir = root.join("installed");
        let download_dir = root.join("downloads");
        fs::create_dir_all(&install_dir).unwrap();
        fs::create_dir_all(&download_dir).unwrap();

        let installed_bin = install_dir.join("peerparty");
        let downloaded_bin = download_dir.join("peerparty");
        let downloaded_win = download_dir.join("peerparty.exe");
        fs::write(&installed_bin, b"old-elf").unwrap();
        fs::write(&downloaded_bin, b"new-elf").unwrap();
        fs::write(&downloaded_win, b"new-pe").unwrap();

        // Missing .version stamp (legacy install) -> should sync.
        assert!(should_sync_installed_copy(
            &downloaded_bin,
            None,
            &install_dir,
            "nightly (abc1234)"
        ));
        // Running from install_dir itself (directly or via APPIMAGE) -> never sync.
        assert!(!should_sync_installed_copy(
            &installed_bin,
            None,
            &install_dir,
            "nightly (abc1234)"
        ));
        assert!(!should_sync_installed_copy(
            &downloaded_bin,
            Some(&installed_bin),
            &install_dir,
            "nightly (abc1234)"
        ));

        // Perform sync and verify binaries + version stamp updated.
        assert!(sync_installed_binaries(&downloaded_bin, &install_dir, "v1.6.0").unwrap());
        assert_eq!(fs::read(&installed_bin).unwrap(), b"new-elf");
        assert_eq!(
            fs::read(install_dir.join("peerparty.exe")).unwrap(),
            b"new-pe"
        );
        assert_eq!(
            fs::read_to_string(install_dir.join(VERSION_FILE))
                .unwrap()
                .trim(),
            "v1.6.0"
        );

        // Same version -> no sync.
        assert!(!should_sync_installed_copy(
            &downloaded_bin,
            None,
            &install_dir,
            "v1.6.0"
        ));
        // Older stable semver -> no silent downgrade.
        assert!(!should_sync_installed_copy(
            &downloaded_bin,
            None,
            &install_dir,
            "v1.5.4"
        ));
        // Newer stable semver or nightly -> sync.
        assert!(should_sync_installed_copy(
            &downloaded_bin,
            None,
            &install_dir,
            "v1.6.1"
        ));
        assert!(should_sync_installed_copy(
            &downloaded_bin,
            None,
            &install_dir,
            "nightly (def5678)"
        ));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn prompt_dismissal_is_scoped_to_build_version() {
        assert!(!is_prompt_dismissed(false, Some("v1.6.0"), "v1.6.0"));
        assert!(is_prompt_dismissed(true, Some("v1.6.0"), "v1.6.0"));
        assert!(!is_prompt_dismissed(true, Some("v1.5.4"), "v1.6.0"));
        assert!(!is_prompt_dismissed(true, None, "v1.6.0"));
    }

    #[test]
    fn shortcut_sets_allow_desktop_config_zero_and_computes_rungameid() {
        let (appid, vdf) = upsert_shortcuts_vdf(
            None,
            "/home/deck/.local/share/peerparty/peerparty",
            "/home/deck/.local/share/peerparty",
            "/home/deck/.local/share/peerparty/peerparty.png",
        )
        .unwrap();
        assert_eq!(find_peerparty_shortcut_in_vdf(&vdf), Some((appid, Some(0))));
        assert_eq!(
            steam_shortcut_rungameid(0x8000_0001),
            (0x8000_0001u64 << 32) | 0x0200_0000
        );
        // No-op when already 0.
        assert_eq!(set_peerparty_allow_desktop_config(&vdf, 0).unwrap(), None);
        // Flipping to 1 and back to 0 round-trips cleanly.
        let (id1, vdf1) = set_peerparty_allow_desktop_config(&vdf, 1)
            .unwrap()
            .expect("changed to 1");
        assert_eq!(id1, appid);
        assert_eq!(
            find_peerparty_shortcut_in_vdf(&vdf1),
            Some((appid, Some(1)))
        );
        let (id0, vdf0) = set_peerparty_allow_desktop_config(&vdf1, 0)
            .unwrap()
            .expect("changed back to 0");
        assert_eq!(id0, appid);
        assert_eq!(
            find_peerparty_shortcut_in_vdf(&vdf0),
            Some((appid, Some(0)))
        );
    }

    #[test]
    fn parse_vdf_map_rejects_truncated_maps_without_end_sentinel() {
        let (_, valid) =
            upsert_shortcuts_vdf(None, "/opt/peerparty", "/opt", "/opt/peerparty.png").unwrap();
        // Drop the trailing root 0x08 sentinel.
        let missing_root_end = &valid[..valid.len() - 1];
        let mut pos = 0;
        assert!(parse_vdf_map(missing_root_end, &mut pos, 0).is_err());
        assert!(
            upsert_shortcuts_vdf(
                Some(missing_root_end),
                "/opt/peerparty",
                "/opt",
                "/opt/peerparty.png"
            )
            .is_err(),
            "truncated shortcuts.vdf must error rather than silently dropping shortcuts"
        );

        // Truncate inside the nested shortcuts map.
        let truncated_nested = &valid[..valid.len() - 2];
        let mut pos2 = 0;
        assert!(parse_vdf_map(truncated_nested, &mut pos2, 0).is_err());
    }

    #[test]
    fn source_exe_prefers_appimage_and_sync_copies_vk_layer() {
        let root = temp_dir("appimage-vklayer");
        let mount_bin = root.join("mount/usr/bin");
        let mount_lib = root.join("mount/usr/lib");
        let install_dir = root.join("installed");
        fs::create_dir_all(&mount_bin).unwrap();
        fs::create_dir_all(&mount_lib).unwrap();
        fs::create_dir_all(&install_dir).unwrap();

        let inner_elf = mount_bin.join("peerparty");
        let layer_so = mount_lib.join(linux_vk_layer::LAYER_SO_NAME);
        let appimage = root.join("PeerParty-Linux-SteamOS.AppImage");
        let missing_appimage = root.join("missing.AppImage");
        fs::write(&inner_elf, b"inner-elf").unwrap();
        fs::write(&layer_so, b"fake-vk-layer").unwrap();
        fs::write(&appimage, b"full-appimage").unwrap();

        assert_eq!(
            source_exe_for_install(&inner_elf, Some(&appimage)),
            appimage,
            "existing $APPIMAGE must be preferred over FUSE-mounted inner ELF"
        );
        assert_eq!(
            source_exe_for_install(&inner_elf, Some(&missing_appimage)),
            inner_elf,
            "non-existent $APPIMAGE falls back to current_exe"
        );
        assert_eq!(source_exe_for_install(&inner_elf, None), inner_elf);

        // Unpacked install copies ../lib/libpeerparty_vk_layer.so into install_dir.
        sync_installed_binaries(&inner_elf, &install_dir, "v1.7.0").unwrap();
        assert_eq!(
            fs::read(install_dir.join(linux_vk_layer::LAYER_SO_NAME)).unwrap(),
            b"fake-vk-layer"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn desktop_entry_quotes_exec_path_with_spaces_and_percent() {
        let entry = desktop_entry_content(Path::new("/home/deck/My Apps 100%/peerparty"));
        assert!(
            entry.contains("Exec=\"/home/deck/My Apps 100%%/peerparty/peerparty\"\n"),
            "unexpected desktop entry:\n{entry}"
        );
    }
}
