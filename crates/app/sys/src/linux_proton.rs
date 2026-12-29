//! Automatic Proton, Steam Linux Runtime, Compatdata, Heroic, and Lutris runner
//! resolution for Linux and SteamOS.
//!
//! When PeerParty is launched via Steam (`peerparty %command%`), Steam already supplies
//! the full `reaper` / `pressure-vessel` / `proton waitforexitandrun` prefix. When a user
//! launches a Windows `.exe` directly from PeerParty's Linux/SteamOS GUI or CLI (without
//! `%command%`), this module resolves the exact Proton + Steam Linux Runtime + compatdata
//! prefix (or Heroic/Lutris runner) so the game launches cleanly without falling back to a
//! bare `wine` binary that doesn't exist on SteamOS.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

mod common;
mod heroic;
mod lutris;
mod slot;

pub use common::{
    ResolvedRunner, compat_mounts_for_paths, find_steam_linux_runtime, is_container_reserved_path,
};
use common::{
    canonical_or_lexical, find_linux_runtime, find_proton_in_roots, is_ascii_digits_only,
    is_single_normal_component, join_library_paths, prefix_slug,
};
#[cfg(test)]
use common::{exe_is_in_dir, lexical_normalize};
use heroic::resolve_heroic;
use lutris::resolve_lutris;
pub use slot::{
    command_for_split_slot, compat_data_for_split_slot, proton_log_dir_for_slot,
    seed_vkd3d_slot_cache, shared_shader_cache_dir, shared_shader_cache_env,
    stage_windows_exe_for_container,
};
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_runners;

/// Standard Steam root locations on Linux and SteamOS (native + Flatpak).
pub fn default_steam_roots(home: &Path) -> Vec<PathBuf> {
    [
        home.join(".local/share/Steam"),
        home.join(".steam/steam"),
        home.join(".steam/root"),
        home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam"),
    ]
    .into_iter()
    .filter(|p| p.join("steamapps").is_dir())
    .collect()
}

/// Parses Steam's `libraryfolders.vdf` and returns the root + every additional library path.
pub fn steam_libraries(steam_root: &Path) -> Vec<PathBuf> {
    let mut libs = vec![steam_root.to_path_buf()];
    let mut seen_canon = vec![canonical_or_lexical(steam_root)];
    let vdf = steam_root.join("steamapps").join("libraryfolders.vdf");
    if let Ok(text) = fs::read_to_string(&vdf) {
        for line in text.lines() {
            if let Some((k, v)) = parse_vdf_kv(line)
                && k.eq_ignore_ascii_case("path")
                && !v.is_empty()
            {
                let p = PathBuf::from(v);
                if p.join("steamapps").is_dir() && !libs.contains(&p) {
                    let canon = canonical_or_lexical(&p);
                    if !seen_canon.contains(&canon) {
                        seen_canon.push(canon);
                        libs.push(p);
                    }
                }
            }
        }
    }
    libs
}

/// Matches `exe` against installed `appmanifest_*.acf` manifests across `libraries`,
/// returning `(appid, library_root)` when the executable lives inside a Steam app's
/// `steamapps/common/<installdir>` folder.
pub fn match_steam_app(exe: &Path, libraries: &[PathBuf]) -> Option<(String, PathBuf)> {
    match_steam_app_with_root(exe, libraries).map(|(id, lib, _)| (id, lib))
}

fn match_steam_app_with_root(
    exe: &Path,
    libraries: &[PathBuf],
) -> Option<(String, PathBuf, PathBuf)> {
    let exe_canon = fs::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
    for lib in libraries {
        let steamapps = lib.join("steamapps");
        let Ok(rd) = fs::read_dir(&steamapps) else {
            continue;
        };
        for entry in rd.flatten() {
            let name = entry.file_name();
            let s = name.to_string_lossy();
            if !(s.starts_with("appmanifest_") && s.ends_with(".acf")) {
                continue;
            }
            let Ok(text) = fs::read_to_string(entry.path()) else {
                continue;
            };
            let mut appid = None;
            let mut installdir = None;
            for line in text.lines() {
                if let Some((k, v)) = parse_vdf_kv(line) {
                    if k.eq_ignore_ascii_case("appid") {
                        appid = Some(v);
                    } else if k.eq_ignore_ascii_case("installdir") {
                        installdir = Some(v);
                    }
                }
            }
            if let (Some(id), Some(dir)) = (appid, installdir)
                && is_ascii_digits_only(&id)
                && is_single_normal_component(&dir)
            {
                let app_root = steamapps.join("common").join(dir);
                let app_canon = fs::canonicalize(&app_root).unwrap_or_else(|_| app_root.clone());
                if exe_canon.starts_with(&app_canon) {
                    return Some((id, lib.clone(), app_root));
                }
            }
        }
    }
    None
}

/// Parses `CompatToolMapping` entries (`appid -> tool_name`) from Steam's `config/config.vdf`.
pub fn parse_compat_tool_mapping(config_vdf: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let mut in_mapping = false;
    let mut depth = 0i32;
    let mut current_app: Option<String> = None;
    for raw in config_vdf.lines() {
        let line = raw.trim();
        if !in_mapping {
            if let Some(k) = parse_vdf_single_key(line)
                && k.eq_ignore_ascii_case("CompatToolMapping")
            {
                in_mapping = true;
                depth = 0;
            }
            continue;
        }
        if line == "{" {
            depth += 1;
            continue;
        }
        if line == "}" {
            depth -= 1;
            if depth <= 1 {
                current_app = None;
            }
            if depth <= 0 {
                break;
            }
            continue;
        }
        if depth == 1 {
            if let Some(app) = parse_vdf_single_key(line) {
                current_app = Some(app);
            }
        } else if depth == 2
            && let (Some(app), Some((k, v))) = (&current_app, parse_vdf_kv(line))
            && k.eq_ignore_ascii_case("name")
            && !v.is_empty()
        {
            out.insert(app.clone(), v);
        }
    }
    out
}

/// Finds a Proton executable (`.../proton`) matching `preferred_tool` (e.g.
/// `"proton_experimental"`, `"GE-Proton9-20"`, `"proton_9"`), or picks the newest
/// installed Proton across Steam libraries and `compatibilitytools.d`.
pub fn find_proton(
    steam_root: &Path,
    libraries: &[PathBuf],
    preferred_tool: Option<&str>,
) -> Option<(PathBuf, String)> {
    find_proton_in_roots(&[steam_root.to_path_buf()], libraries, preferred_tool)
}

/// Merges colon-separated `STEAM_COMPAT_MOUNTS` entries, preserving existing order and
/// deduplicating paths so host-exported or user-configured mounts are never overwritten.
pub fn merge_compat_mounts(existing: Option<&str>, extra: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    for src in existing.into_iter().chain(std::iter::once(extra)) {
        for part in src.split(':') {
            if !part.is_empty() && !out.contains(&part) {
                out.push(part);
            }
        }
    }
    out.join(":")
}

struct SteamProtonCtx<'a> {
    exe: &'a Path,
    home: &'a Path,
    data_dir: &'a Path,
    steam_root: &'a Path,
    libraries: &'a [PathBuf],
    xdg_data_home: Option<&'a Path>,
}

fn build_steam_proton_runner(
    ctx: SteamProtonCtx<'_>,
    matched: Option<(String, PathBuf, PathBuf)>,
    proton: PathBuf,
    proton_name: String,
) -> ResolvedRunner {
    let SteamProtonCtx {
        exe,
        home,
        data_dir,
        steam_root,
        libraries,
        xdg_data_home,
    } = ctx;
    let (compat_data, app_id_str, install_path, label) = if let Some((appid, lib, app_root)) =
        matched
        && is_ascii_digits_only(&appid)
    {
        let cd = lib.join("steamapps").join("compatdata").join(&appid);
        let lbl = format!("{proton_name} (Steam app {appid})");
        (cd, appid, app_root, lbl)
    } else {
        let slug = prefix_slug(exe);
        let cd = data_dir.join("prefixes").join(slug);
        let install = exe.parent().unwrap_or(exe).to_path_buf();
        let lbl = format!("{proton_name} (PeerParty prefix)");
        (cd, "0".to_string(), install, lbl)
    };
    let _ = fs::create_dir_all(&compat_data);
    let mut prefix_args: Vec<OsString> = Vec::new();
    if let Some(slr) = find_linux_runtime(libraries, home, xdg_data_home) {
        prefix_args.push(slr.into_os_string());
        prefix_args.push("--verb=waitforexitandrun".into());
        prefix_args.push("--".into());
    }
    prefix_args.push(proton.into_os_string());
    prefix_args.push("waitforexitandrun".into());

    let mut env = vec![
        (
            "STEAM_COMPAT_DATA_PATH".into(),
            compat_data.to_string_lossy().into_owned(),
        ),
        (
            "STEAM_COMPAT_CLIENT_INSTALL_PATH".into(),
            steam_root.to_string_lossy().into_owned(),
        ),
        ("STEAM_COMPAT_APP_ID".into(), app_id_str.clone()),
        (
            "STEAM_COMPAT_INSTALL_PATH".into(),
            install_path.to_string_lossy().into_owned(),
        ),
        (
            "WINEPREFIX".into(),
            compat_data.join("pfx").to_string_lossy().into_owned(),
        ),
    ];
    if let Some(lib_paths) = join_library_paths(libraries) {
        env.push(("STEAM_COMPAT_LIBRARY_PATHS".into(), lib_paths));
    }
    if let Some(mounts) = compat_mounts_for_paths(home, &[&install_path, &compat_data]) {
        env.push(("STEAM_COMPAT_MOUNTS".into(), mounts));
    }
    let mut env_remove = Vec::new();
    if app_id_str != "0" {
        env.push(("SteamAppId".into(), app_id_str.clone()));
        env.push(("SteamGameId".into(), app_id_str));
    } else {
        // Zero SteamAppId and unset SteamGameId so PeerParty's own Gaming Mode
        // shortcut ID never leaks and Proton's steam_helper skips host Steam IPC.
        env.push(("SteamAppId".into(), "0".into()));
        env_remove.push("SteamGameId".into());
    }
    // Clear SteamOverlayGameId so Gaming Mode's shortcut ID never leaks and
    // hook::ipc::foreign_overlays() does not mistake PeerParty's direct Proton
    // launch for an active Steam GameOverlayUI session.
    env.push(("SteamOverlayGameId".into(), String::new()));
    ResolvedRunner {
        prefix_args,
        env,
        env_remove,
        compat_data: Some(compat_data),
        label,
    }
}

/// Resolves the best Proton / Steam Linux Runtime / Heroic / Lutris runner for `exe`.
/// Returns `None` only when no Steam Proton, Heroic, or Lutris runner is installed.
pub fn resolve_for_exe(
    exe: &Path,
    home: &Path,
    data_dir: &Path,
    steam_roots: &[PathBuf],
) -> Option<ResolvedRunner> {
    let xdg_config_home = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let xdg_data_home = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    resolve_for_exe_with_xdg(
        exe,
        home,
        data_dir,
        steam_roots,
        xdg_config_home.as_deref(),
        xdg_data_home.as_deref(),
    )
}

fn resolve_for_exe_with_xdg(
    exe: &Path,
    home: &Path,
    data_dir: &Path,
    steam_roots: &[PathBuf],
    xdg_config_home: Option<&Path>,
    xdg_data_home: Option<&Path>,
) -> Option<ResolvedRunner> {
    let mut libraries = Vec::new();
    let mut seen_libs = Vec::new();
    for root in steam_roots {
        for lib in steam_libraries(root) {
            if !libraries.contains(&lib) {
                let canon = canonical_or_lexical(&lib);
                if !seen_libs.contains(&canon) {
                    seen_libs.push(canon);
                    libraries.push(lib);
                }
            }
        }
    }

    // Merge CompatToolMapping across all Steam roots (earlier roots win on collision)
    // so secondary roots such as Flatpak Steam still resolve when an earlier native
    // directory exists without a config.vdf.
    let mut steam_mapping: HashMap<String, String> = HashMap::new();
    let mut active_steam_root: Option<&PathBuf> = None;
    for root in steam_roots {
        if let Ok(text) = fs::read_to_string(root.join("config").join("config.vdf")) {
            if active_steam_root.is_none() {
                active_steam_root = Some(root);
            }
            for (k, v) in parse_compat_tool_mapping(&text) {
                steam_mapping.entry(k).or_insert(v);
            }
        }
    }
    let primary_steam_root = active_steam_root.or_else(|| steam_roots.first());

    // 1. Exact Steam app match across all discovered Steam roots & libraries.
    if let Some(steam_root) = primary_steam_root
        && let Some(matched) = match_steam_app_with_root(exe, &libraries)
    {
        let preferred = steam_mapping
            .get(&matched.0)
            .or_else(|| steam_mapping.get("0"))
            .map(String::as_str);
        if let Some((proton, proton_name)) =
            find_proton_in_roots(steam_roots, &libraries, preferred)
        {
            return Some(build_steam_proton_runner(
                SteamProtonCtx {
                    exe,
                    home,
                    data_dir,
                    steam_root,
                    libraries: &libraries,
                    xdg_data_home,
                },
                Some(matched),
                proton,
                proton_name,
            ));
        }
    }

    // 2. Heroic installed manifests + GamesConfig / global defaultSettings.
    if let Some(r) = resolve_heroic(
        exe,
        home,
        data_dir,
        steam_roots,
        &libraries,
        xdg_config_home,
        xdg_data_home,
    ) {
        return Some(r);
    }

    // 3. Lutris YAML runner / prefix match.
    if let Some(r) = resolve_lutris(
        exe,
        home,
        data_dir,
        steam_roots,
        &libraries,
        xdg_config_home,
        xdg_data_home,
    ) {
        return Some(r);
    }

    // 4. Generic Steam Proton fallback with an isolated PeerParty prefix.
    if let Some(steam_root) = primary_steam_root {
        let preferred = steam_mapping.get("0").map(String::as_str);
        if let Some((proton, proton_name)) =
            find_proton_in_roots(steam_roots, &libraries, preferred)
        {
            return Some(build_steam_proton_runner(
                SteamProtonCtx {
                    exe,
                    home,
                    data_dir,
                    steam_root,
                    libraries: &libraries,
                    xdg_data_home,
                },
                None,
                proton,
                proton_name,
            ));
        }
    }

    None
}

/// Searches standard Linux/SteamOS locations for the Windows `peerparty.exe` helper binary
/// used inside Proton/Wine to inject `peerparty_hook.dll`.
pub fn find_windows_exe(
    env_var: Option<PathBuf>,
    self_exe: Option<PathBuf>,
    data_dir: &Path,
) -> Option<PathBuf> {
    let mut tries = Vec::new();
    if let Some(p) = env_var {
        tries.push(p);
    }
    if let Some(me) = self_exe {
        tries.push(me.with_file_name("peerparty.exe"));
        if let Some(parent) = me.parent().and_then(Path::parent) {
            tries.push(parent.join("share/peerparty/peerparty.exe"));
        }
    }
    tries.push(data_dir.join("peerparty.exe"));
    tries.push(PathBuf::from("/usr/share/peerparty/peerparty.exe"));
    tries.into_iter().find(|p| p.is_file())
}

fn parse_vdf_quoted(chars: &mut std::str::Chars<'_>) -> Option<String> {
    let mut s = String::new();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('"') => s.push('"'),
                Some('\\') => s.push('\\'),
                Some(other) => {
                    s.push('\\');
                    s.push(other);
                }
                None => return None,
            }
        } else if ch == '"' {
            return Some(s);
        } else {
            s.push(ch);
        }
    }
    None
}

fn parse_vdf_kv(line: &str) -> Option<(String, String)> {
    let trimmed = line.trim();
    if trimmed.starts_with("//") {
        return None;
    }
    let mut first = None;
    let mut chars = trimmed.chars();
    while let Some(c) = chars.next() {
        if c == '"' {
            let val = parse_vdf_quoted(&mut chars)?;
            if let Some(k) = first {
                return Some((k, val));
            }
            first = Some(val);
        }
    }
    None
}

fn parse_vdf_single_key(line: &str) -> Option<String> {
    let trimmed = line.trim();
    if trimmed.starts_with("//") {
        return None;
    }
    let mut chars = trimmed.chars();
    while let Some(c) = chars.next() {
        if c == '"' {
            let s = parse_vdf_quoted(&mut chars)?;
            return (!chars.any(|x| x == '"')).then_some(s);
        }
    }
    None
}
