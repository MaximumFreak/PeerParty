//! SteamOS / Linux Gaming Mode self-installation:
//!
//! - Detects SteamOS (`/etc/os-release` `ID=steamos` or Steam Deck hardware/env).
//! - Reads and writes Steam's binary `userdata/*/config/shortcuts.vdf` without forcing
//!   Proton, preserving every existing Non-Steam shortcut and backing up the file first.
//! - Installs PeerParty cleanly under `~/.local/share/peerparty` (no root/sudo),
//!   symlinks `~/.local/bin/peerparty`, writes `~/.local/share/applications/peerparty.desktop`,
//!   and generates PeerParty icon and Steam grid artwork in code from `icon_art`.
//!
//! All parsers, VDF round-tripping, SteamOS detection, and temp-directory installation
//! logic compile and run unit tests on both Windows and Linux.

#![cfg_attr(not(unix), allow(dead_code))]

use std::fs;
use std::path::{Path, PathBuf};

use crate::icon_art;

/// Maximum nesting depth for binary VDF maps (guards against malformed input).
const MAX_VDF_DEPTH: usize = 32;

/// Whether the SteamOS Gaming Mode setup prompt should be shown in the launcher UI.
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

/// Returns true if `/etc/os-release` content identifies SteamOS or Steam Deck.
pub fn is_steamos_os_release(content: &str) -> bool {
    for raw in content.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        let key = k.trim();
        let val = v.trim().trim_matches('"').trim_matches('\'').trim();
        if key == "ID" && (val.eq_ignore_ascii_case("steamos") || val.eq_ignore_ascii_case("chimeraos")) {
            return true;
        }
        if key == "VARIANT_ID" {
            let lower = val.to_ascii_lowercase();
            if lower == "steamdeck" || lower.contains("deck") || lower.contains("handheld") {
                return true;
            }
        }
        if key == "ID_LIKE" && val.split_whitespace().any(|tok| tok.eq_ignore_ascii_case("steamos")) {
            return true;
        }
    }
    false
}

/// Pure SteamOS detection from `/etc/os-release`, `SteamDeck` env var, and DMI product name.
pub fn is_steamos_env(os_release: Option<&str>, steam_deck_env: Option<&str>, dmi_product: Option<&str>) -> bool {
    if os_release.is_some_and(is_steamos_os_release) {
        return true;
    }
    if steam_deck_env.is_some_and(|v| v.trim() == "1") {
        return true;
    }
    if let Some(prod) = dmi_product {
        let lower = prod.trim().to_ascii_lowercase();
        if lower == "jupiter" || lower == "galileo" || lower.contains("steam deck") {
            return true;
        }
    }
    false
}

/// Whether focusing a text input should invoke Steam's native On-Screen Keyboard (OSK).
pub fn should_open_steam_keyboard(pad_mode: bool, in_gamescope: bool, on_steamos: bool, wants_kb: bool) -> bool {
    wants_kb && pad_mode && (in_gamescope || on_steamos)
}

/// Invokes Steam's native on-screen keyboard (`steam://open/keyboard`) on a short-lived
/// worker thread so the UI never blocks and the child process is always reaped (no zombies).
/// Only falls back to `xdg-open` inside Gamescope so desktop sessions never cold-launch Steam.
#[cfg_attr(not(target_os = "linux"), allow(unused_variables))]
pub fn open_steam_keyboard(in_gamescope: bool) {
    #[cfg(target_os = "linux")]
    let _ = std::thread::Builder::new().name("peerparty-osk".into()).spawn(move || {
        use std::process::{Command, Stdio};
        let ok = Command::new("steam")
            .args(["-ifrunning", "steam://open/keyboard"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if !ok && in_gamescope {
            let _ = Command::new("xdg-open")
                .arg("steam://open/keyboard")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    });
}

/// Returns true when running on SteamOS (e.g. Steam Deck Desktop or Gaming Mode).
pub fn is_steamos() -> bool {
    #[cfg(unix)]
    {
        let os_release = fs::read_to_string("/etc/os-release").ok();
        let steam_deck = std::env::var("SteamDeck").ok();
        let dmi = fs::read_to_string("/sys/devices/virtual/dmi/id/product_name").ok();
        is_steamos_env(os_release.as_deref(), steam_deck.as_deref(), dmi.as_deref())
    }
    #[cfg(not(unix))]
    {
        false
    }
}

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
        let home = crate::backend::linux::home()?;
        let xdg = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).filter(|p| p.is_absolute());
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
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| !n.is_empty() && n != "0" && n.bytes().all(|b| b.is_ascii_digit()))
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
    let rest = data.get(*pos..).ok_or_else(|| "unexpected end of binary VDF".to_string())?;
    let rel = rest.iter().position(|&b| b == 0).ok_or_else(|| "unterminated string in binary VDF".to_string())?;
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
                let bytes = data.get(*pos..*pos + 4).ok_or_else(|| format!("truncated u32 for key {key:?}"))?;
                *pos += 4;
                VdfValue::U32(u32::from_le_bytes(bytes.try_into().unwrap()))
            }
            0x03 | 0x04 | 0x06 => {
                let bytes = data.get(*pos..*pos + 4).ok_or_else(|| format!("truncated 4-byte value for key {key:?}"))?;
                *pos += 4;
                VdfValue::Raw4(kind, bytes.try_into().unwrap())
            }
            0x07 => {
                let bytes = data.get(*pos..*pos + 8).ok_or_else(|| format!("truncated 8-byte value for key {key:?}"))?;
                *pos += 8;
                VdfValue::Raw8(kind, bytes.try_into().unwrap())
            }
            _ => return Err(format!("unsupported binary VDF type 0x{kind:02x} for key {key:?}")),
        };
        items.push(VdfEntry { key, value });
    }
    Ok(items)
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
    let Ok(root) = parse_vdf_map(raw, &mut pos, 0) else { return false };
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

/// Returns true if any Steam user profile under `steam_root` has PeerParty in `shortcuts.vdf`.
pub fn is_registered_in_steam_root(steam_root: &Path) -> bool {
    for user_dir in steam_user_dirs(steam_root) {
        let vdf = user_dir.join("config").join("shortcuts.vdf");
        if let Ok(raw) = fs::read(&vdf)
            && is_registered_in_vdf(&raw)
        {
            return true;
        }
    }
    false
}

/// Returns true if PeerParty is already registered in Steam's `shortcuts.vdf` on this system.
pub fn is_registered() -> bool {
    find_steam_root().is_some_and(|root| is_registered_in_steam_root(&root))
}

fn make_peerparty_shortcut(exe_path: &str, start_dir: &str, icon_path: &str) -> (u32, Vec<VdfEntry>) {
    let exe_q = format!("\"{exe_path}\"");
    let dir_q = format!("\"{start_dir}\"");
    let appid = steam_shortcut_appid(&exe_q, "PeerParty");
    let s = |k: &str, v: &str| VdfEntry { key: k.into(), value: VdfValue::Str(v.into()) };
    let u = |k: &str, v: u32| VdfEntry { key: k.into(), value: VdfValue::U32(v) };
    let fields = vec![
        u("appid", appid),
        s("AppName", "PeerParty"),
        s("Exe", &exe_q),
        s("StartDir", &dir_q),
        s("icon", icon_path),
        s("ShortcutPath", ""),
        s("LaunchOptions", ""),
        u("IsHidden", 0),
        u("AllowDesktopConfig", 1),
        u("AllowOverlay", 1),
        u("OpenVR", 0),
        u("Devkit", 0),
        s("DevkitGameID", ""),
        u("DevkitOverrideAppID", 0),
        u("LastPlayTime", 0),
        s("FlatpakAppID", ""),
        VdfEntry { key: "tags".into(), value: VdfValue::Map(Vec::new()) },
    ];
    (appid, fields)
}

/// Inserts or replaces PeerParty in a binary `shortcuts.vdf`, preserving all other shortcuts
/// verbatim and reindexing entries `0..N`.
pub fn upsert_shortcuts_vdf(existing: Option<&[u8]>, exe_path: &str, start_dir: &str, icon_path: &str) -> Result<(u32, Vec<u8>), String> {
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
        .map(|(i, fields)| VdfEntry { key: i.to_string(), value: VdfValue::Map(fields) })
        .collect();
    let root = vec![VdfEntry { key: "shortcuts".into(), value: VdfValue::Map(reindexed) }];
    let mut out = Vec::new();
    write_vdf_map(&root, &mut out);
    Ok((appid, out))
}

// ---- Artwork generation from icon_art (no committed PNGs) ----

/// Renders a Steam grid banner (`w` x `h` RGBA) with PeerParty's navy-to-violet backdrop,
/// subtle accent glows, and the centered `icon_art` emblem.
fn render_grid_art(w: u32, h: u32, icon_size: usize) -> Vec<u8> {
    let mut px = vec![0u8; (w * h * 4) as usize];
    let wf = w.max(1) as f32;
    let hf = h.max(1) as f32;
    let cx = wf * 0.5;
    let cy = hf * 0.5;
    let glow_r = wf.min(hf) * 0.65;
    for y in 0..h {
        let fy = y as f32;
        for x in 0..w {
            let fx = x as f32;
            let t = ((fx / wf) + (fy / hf)) * 0.5;
            // Base gradient: deep navy (#111a33) to deep violet (#231a44).
            let mut r = 17.0 + (35.0 - 17.0) * t;
            let mut g = 26.0 + (26.0 - 26.0) * t;
            let mut b = 51.0 + (68.0 - 51.0) * t;
            // Soft radial cyan/magenta ambient glow behind the emblem.
            let dx = fx - cx;
            let dy = fy - cy;
            let dist = (dx * dx + dy * dy).sqrt();
            if dist < glow_r {
                let k = (1.0 - dist / glow_r).powi(2) * 0.28;
                let side = ((fx / wf) - 0.5).clamp(-0.5, 0.5) + 0.5;
                let gr = 79.0 + (255.0 - 79.0) * side;
                let gg = 224.0 + (92.0 - 224.0) * side;
                let gb = 255.0 + (168.0 - 255.0) * side;
                r += (gr - r) * k;
                g += (gg - g) * k;
                b += (gb - b) * k;
            }
            let idx = ((y * w + x) * 4) as usize;
            px[idx] = r.round().clamp(0.0, 255.0) as u8;
            px[idx + 1] = g.round().clamp(0.0, 255.0) as u8;
            px[idx + 2] = b.round().clamp(0.0, 255.0) as u8;
            px[idx + 3] = 255;
        }
    }
    if icon_size == 0 {
        return px;
    }
    let emblem = icon_art::icon_rgba(icon_size);
    let ox = (w as usize).saturating_sub(icon_size) / 2;
    let oy = (h as usize).saturating_sub(icon_size) / 2;
    for y in 0..icon_size {
        if oy + y >= h as usize {
            break;
        }
        for x in 0..icon_size {
            if ox + x >= w as usize {
                break;
            }
            let s = (y * icon_size + x) * 4;
            let a = f32::from(emblem[s + 3]) / 255.0;
            if a <= 0.0 {
                continue;
            }
            let d = ((oy + y) * w as usize + (ox + x)) * 4;
            for c in 0..3 {
                let bg = f32::from(px[d + c]);
                let fg = f32::from(emblem[s + c]);
                px[d + c] = (fg * a + bg * (1.0 - a)).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    px
}

/// Renders a transparent Steam hero logo (`w` x `h` RGBA) with the PeerParty emblem
/// centred on a clear background so SteamOS Gaming Mode composites it cleanly over
/// `grid-hero.png` without colliding with plain-text fallback titles.
fn render_logo_art(w: u32, h: u32, icon_size: usize) -> Vec<u8> {
    let mut px = vec![0u8; (w * h * 4) as usize];
    let emblem = icon_art::icon_rgba(icon_size);
    let ox = (w as usize).saturating_sub(icon_size) / 2;
    let oy = (h as usize).saturating_sub(icon_size) / 2;
    for y in 0..icon_size {
        if oy + y >= h as usize {
            break;
        }
        for x in 0..icon_size {
            if ox + x >= w as usize {
                break;
            }
            let s = (y * icon_size + x) * 4;
            let d = ((oy + y) * w as usize + (ox + x)) * 4;
            px[d..d + 4].copy_from_slice(&emblem[s..s + 4]);
        }
    }
    px
}

fn write_png(path: &Path, rgba: &[u8], w: u32, h: u32) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    let tmp = path.with_extension(format!("png.{}.tmp", std::process::id()));
    image::save_buffer_with_format(&tmp, rgba, w, h, image::ExtendedColorType::Rgba8, image::ImageFormat::Png)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("{}: {e}", path.display())
    })
}

fn write_artwork(install_dir: &Path, icon_dir: &Path) -> Result<(), String> {
    let icon_px = icon_art::icon_rgba(256);
    write_png(&install_dir.join("peerparty.png"), &icon_px, 256, 256)?;
    write_png(&icon_dir.join("peerparty.png"), &icon_px, 256, 256)?;

    let capsule = render_grid_art(600, 900, 280);
    write_png(&install_dir.join("grid-capsule.png"), &capsule, 600, 900)?;

    let wide = render_grid_art(920, 430, 220);
    write_png(&install_dir.join("grid-wide.png"), &wide, 920, 430)?;

    // Hero backdrop omits the center emblem so `{appid}_logo.png` floats cleanly on top.
    let hero = render_grid_art(1920, 620, 0);
    write_png(&install_dir.join("grid-hero.png"), &hero, 1920, 620)?;

    let logo = render_logo_art(512, 256, 200);
    write_png(&install_dir.join("grid-logo.png"), &logo, 512, 256)?;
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
    let tmp = dst.with_extension(format!("tmp.{}", std::process::id()));
    fs::copy(src, &tmp).map_err(|e| format!("copy {} -> {}: {e}", src.display(), dst.display()))?;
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
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=PeerParty\n\
         Comment=Local LAN, split-screen, and internet co-op launcher\n\
         Exec={dir}/peerparty\n\
         Path={dir}\n\
         Icon={dir}/peerparty.png\n\
         Terminal=false\n\
         Categories=Game;Utility;\n\
         StartupWMClass=peerparty\n"
    )
}

/// Installs PeerParty into `paths` (no root/sudo) and registers it in Steam's
/// `shortcuts.vdf` when `paths.steam_root` is present.
pub fn install_to(paths: &InstallPaths) -> Result<InstallReport, String> {
    for d in [&paths.install_dir, &paths.bin_dir, &paths.apps_dir, &paths.icon_dir] {
        fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
    }

    let installed_bin = paths.install_dir.join("peerparty");
    copy_atomic(&paths.current_exe, &installed_bin, true)?;

    let mut copied_windows_exe = false;
    if let Some(exe_dir) = paths.current_exe.parent() {
        let sibling_exe = exe_dir.join("peerparty.exe");
        if sibling_exe.is_file() {
            copy_atomic(&sibling_exe, &paths.install_dir.join("peerparty.exe"), true)?;
            copied_windows_exe = true;
        }
    }

    #[cfg(unix)]
    {
        let link = paths.bin_dir.join("peerparty");
        if fs::symlink_metadata(&link).is_ok() {
            let _ = fs::remove_file(&link);
        }
        std::os::unix::fs::symlink(&installed_bin, &link).map_err(|e| format!("symlink {}: {e}", link.display()))?;
    }

    write_artwork(&paths.install_dir, &paths.icon_dir)?;

    let desktop_path = paths.apps_dir.join("peerparty.desktop");
    fs::write(&desktop_path, desktop_entry_content(&paths.install_dir)).map_err(|e| format!("{}: {e}", desktop_path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&desktop_path, fs::Permissions::from_mode(0o644));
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
        let icon_str = paths.install_dir.join("peerparty.png").to_string_lossy().into_owned();
        for user_dir in steam_user_dirs(steam_root) {
            let config_dir = user_dir.join("config");
            let vdf_path = config_dir.join("shortcuts.vdf");
            let existing = if vdf_path.is_file() {
                let raw = fs::read(&vdf_path).map_err(|e| format!("{}: {e}", vdf_path.display()))?;
                if !raw.is_empty() {
                    let bak = config_dir.join("shortcuts.vdf.peerparty.bak");
                    let _ = fs::copy(&vdf_path, &bak);
                }
                Some(raw)
            } else {
                None
            };
            let (appid, out_bytes) = upsert_shortcuts_vdf(existing.as_deref(), &exe_str, &dir_str, &icon_str)?;
            fs::create_dir_all(&config_dir).map_err(|e| format!("{}: {e}", config_dir.display()))?;
            let tmp = config_dir.join(format!("shortcuts.vdf.{}.tmp", std::process::id()));
            fs::write(&tmp, &out_bytes).map_err(|e| format!("{}: {e}", tmp.display()))?;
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
                    let _ = fs::copy(&src, grid_dir.join(dst_name));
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
    let home = crate::backend::linux::home().ok_or_else(|| "HOME is not set".to_string())?;
    let current_exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    let local_share = crate::backend::linux::xdg_dir("XDG_DATA_HOME", ".local/share").unwrap_or_else(|| home.join(".local/share"));
    let paths = InstallPaths {
        current_exe,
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

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("peerparty-steamos-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn detects_steamos_from_os_release_env_and_dmi() {
        assert!(is_steamos_os_release("NAME=\"SteamOS\"\nID=steamos\nVERSION_ID=3.6\n"));
        assert!(is_steamos_os_release("ID=\"steamos\"\n"));
        assert!(is_steamos_os_release("ID=arch\nVARIANT_ID=steamdeck\n"));
        assert!(is_steamos_os_release("ID=bazzite\nVARIANT_ID=bazzite-deck\n"));
        assert!(is_steamos_os_release("ID=chimeraos\n"));
        assert!(is_steamos_os_release("ID=holo\nID_LIKE=\"arch steamos\"\n"));
        assert!(!is_steamos_os_release("NAME=\"Ubuntu\"\nID=ubuntu\n"));
        assert!(!is_steamos_os_release("# ID=steamos\nID=fedora\n"));

        assert!(is_steamos_env(None, Some("1"), None));
        assert!(is_steamos_env(None, None, Some("Jupiter\n")));
        assert!(is_steamos_env(None, None, Some("Galileo")));
        assert!(is_steamos_env(None, None, Some("Valve Steam Deck")));
        assert!(!is_steamos_env(Some("ID=arch\n"), Some("0"), Some("Desktop PC")));
        assert!(!is_steamos_env(None, None, None));
    }

    #[test]
    fn prompt_decision_respects_steamos_registered_and_dismissed_state() {
        assert_eq!(prompt_decision(false, false, false), PromptDecision::HiddenNotSteamOs);
        assert_eq!(prompt_decision(true, true, false), PromptDecision::HiddenAlreadyRegistered);
        assert_eq!(prompt_decision(true, false, true), PromptDecision::HiddenDismissed);
        assert_eq!(prompt_decision(true, false, false), PromptDecision::Show);
    }

    #[test]
    fn shortcut_appid_matches_steam_crc32_formula() {
        // Verified against Python: (zlib.crc32(b'"/home/deck/.local/share/peerparty/peerparty"PeerParty') | 0x80000000) & 0xFFFFFFFF
        let exe_q = "\"/home/deck/.local/share/peerparty/peerparty\"";
        let appid = steam_shortcut_appid(exe_q, "PeerParty");
        assert!(appid & 0x8000_0000 != 0, "shortcut appid always has high bit set");
        assert_eq!(crc32_ieee(b"123456789"), 0xCBF4_3926, "standard IEEE 802.3 CRC-32 check value");
    }

    #[test]
    fn shortcuts_vdf_round_trip_preserves_existing_shortcuts_and_replaces_peerparty() {
        let s = |k: &str, v: &str| VdfEntry { key: k.into(), value: VdfValue::Str(v.into()) };
        let u = |k: &str, v: u32| VdfEntry { key: k.into(), value: VdfValue::U32(v) };
        let existing_other = vec![
            u("appid", 0x9123_4567),
            s("AppName", "LanternTool"),
            s("Exe", "\"/usr/bin/lanterntool\""),
            s("StartDir", "\"/usr/bin\""),
            s("LaunchOptions", "--fullscreen"),
            VdfEntry { key: "CustomFloat".into(), value: VdfValue::Raw4(0x03, [0x00, 0x00, 0x80, 0x3f]) },
            VdfEntry { key: "CustomU64".into(), value: VdfValue::Raw8(0x07, 42u64.to_le_bytes()) },
            VdfEntry { key: "tags".into(), value: VdfValue::Map(vec![s("0", "Utilities")]) },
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
                VdfEntry { key: "0".into(), value: VdfValue::Map(existing_other.clone()) },
                VdfEntry { key: "1".into(), value: VdfValue::Map(old_peerparty) },
            ]),
        }];
        let mut initial_bytes = Vec::new();
        write_vdf_map(&initial_root, &mut initial_bytes);
        assert!(is_registered_in_vdf(&initial_bytes));

        let exe = "/home/deck/.local/share/peerparty/peerparty";
        let dir = "/home/deck/.local/share/peerparty";
        let icon = "/home/deck/.local/share/peerparty/peerparty.png";
        let (appid, updated_bytes) = upsert_shortcuts_vdf(Some(&initial_bytes), exe, dir, icon).unwrap();
        assert!(is_registered_in_vdf(&updated_bytes));

        let mut pos = 0;
        let parsed = parse_vdf_map(&updated_bytes, &mut pos, 0).unwrap();
        assert_eq!(pos, updated_bytes.len());
        assert_eq!(parsed.len(), 1);
        let VdfValue::Map(shortcuts) = &parsed[0].value else { panic!("expected shortcuts map") };
        assert_eq!(shortcuts.len(), 2, "old PeerParty replaced instead of duplicated");
        assert_eq!(shortcuts[0].key, "0");
        assert_eq!(shortcuts[0].value, VdfValue::Map(existing_other), "existing shortcut preserved verbatim");
        assert_eq!(shortcuts[1].key, "1");
        let VdfValue::Map(pp) = &shortcuts[1].value else { panic!("expected PeerParty map") };
        assert!(pp.contains(&u("appid", appid)));
        assert!(pp.contains(&s("AppName", "PeerParty")));
        assert!(pp.contains(&s("Exe", &format!("\"{exe}\""))));
        assert!(pp.contains(&s("StartDir", &format!("\"{dir}\""))));
        assert!(pp.contains(&s("icon", icon)));
        assert!(!pp.iter().any(|e| e.key.to_ascii_lowercase().contains("compat")), "must not force Proton");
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
        assert!(res.is_err(), "deeply nested binary VDF must error instead of overflowing stack");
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
        let s = |k: &str, v: &str| VdfEntry { key: k.into(), value: VdfValue::Str(v.into()) };
        let existing_root = vec![VdfEntry {
            key: "shortcuts".into(),
            value: VdfValue::Map(vec![VdfEntry {
                key: "0".into(),
                value: VdfValue::Map(vec![s("AppName", "HarborDeck"), s("Exe", "\"/usr/bin/harbordeck\"")]),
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

        assert_eq!(fs::read(paths.install_dir.join("peerparty")).unwrap(), b"fake-linux-elf");
        assert_eq!(fs::read(paths.install_dir.join("peerparty.exe")).unwrap(), b"fake-windows-pe");
        assert!(paths.install_dir.join("peerparty.png").is_file());
        assert!(paths.icon_dir.join("peerparty.png").is_file());
        assert!(paths.install_dir.join("grid-capsule.png").is_file());
        assert!(paths.install_dir.join("grid-wide.png").is_file());
        assert!(paths.install_dir.join("grid-hero.png").is_file());
        assert!(paths.install_dir.join("grid-logo.png").is_file());

        let desktop = fs::read_to_string(paths.apps_dir.join("peerparty.desktop")).unwrap();
        assert!(desktop.contains("Name=PeerParty"));
        assert!(desktop.contains("StartupWMClass=peerparty"));

        assert!(profile_cfg.join("shortcuts.vdf.peerparty.bak").is_file(), "original shortcuts.vdf backed up");
        assert!(is_registered_in_steam_root(&steam_root));
        assert!(!zero_cfg.join("shortcuts.vdf").exists(), "userdata/0 untouched");

        let grid = profile_cfg.join("grid");
        assert!(grid.join(format!("{appid}p.png")).is_file());
        assert!(grid.join(format!("{appid}.png")).is_file());
        assert!(grid.join(format!("{appid}_hero.png")).is_file());
        assert!(grid.join(format!("{appid}_logo.png")).is_file());
        assert!(grid.join(format!("{appid}_icon.png")).is_file());

        // Re-running when already executing from install_dir must succeed without self-truncation.
        let reinstall_paths = InstallPaths { current_exe: paths.install_dir.join("peerparty"), ..paths };
        let report2 = install_to(&reinstall_paths).unwrap();
        assert_eq!(report2.appid, Some(appid));
        assert_eq!(fs::read(reinstall_paths.install_dir.join("peerparty")).unwrap(), b"fake-linux-elf");

        let _ = fs::remove_dir_all(&root);
    }
}
