//! Automatic Proton, Steam Linux Runtime, Compatdata, Heroic, and Lutris runner
//! resolution for Linux and SteamOS.
//!
//! When PeerParty is launched via Steam (`peerparty %command%`), Steam already supplies
//! the full `reaper` / `pressure-vessel` / `proton waitforexitandrun` prefix. When a user
//! launches a Windows `.exe` directly from PeerParty's Linux/SteamOS GUI or CLI (without
//! `%command%`), this module resolves the exact Proton + Steam Linux Runtime + compatdata
//! prefix (or Heroic/Lutris runner) so the game launches cleanly without falling back to a
//! bare `wine` binary that doesn't exist on SteamOS.

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

/// Resolved compatibility runner and environment variables for a Windows `.exe` on Linux.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedRunner {
    /// Command prefix placed before `peerparty.exe --hosted <game.exe> ...`.
    /// Example: `["/.../SteamLinuxRuntime_sniper/_v2-entry-point", "--verb=waitforexitandrun", "--", "/.../Proton - Experimental/proton", "waitforexitandrun"]`.
    pub prefix_args: Vec<OsString>,
    /// Environment variables required by Proton / Wine (e.g. `STEAM_COMPAT_DATA_PATH`,
    /// `STEAM_COMPAT_CLIENT_INSTALL_PATH`, `STEAM_COMPAT_APP_ID`, `WINEPREFIX`).
    pub env: Vec<(String, String)>,
    /// Environment variables to unset in the child process unless explicitly overridden
    /// (e.g. `SteamGameId` for non-Steam Proton launches so Proton's `steam_helper` does
    /// not initialize `lsteamclient` against the host Steam client).
    pub env_remove: Vec<String>,
    /// Resolved compatdata / Wine prefix root (for save-path discovery as well).
    pub compat_data: Option<PathBuf>,
    /// Human-readable description for logs (e.g. `"Proton - Experimental (app 12345)"`).
    pub label: String,
}

/// Standard Steam root locations on Linux and SteamOS (native + Flatpak).
#[cfg_attr(not(unix), allow(dead_code))]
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
                if p.join("steamapps").is_dir() {
                    let canon = canonical_or_lexical(&p);
                    if !libs.contains(&p) && !seen_canon.contains(&canon) {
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
                && !id.is_empty()
                && !dir.is_empty()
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

fn find_proton_in_roots(
    steam_roots: &[PathBuf],
    libraries: &[PathBuf],
    preferred_tool: Option<&str>,
) -> Option<(PathBuf, String)> {
    let mut candidates: Vec<(i32, PathBuf, String)> = Vec::new();
    let pref_norm = preferred_tool.map(normalize_tool_name);

    // 1. Custom compatibility tools (GE-Proton, etc.) in compatibilitytools.d across all roots.
    let mut custom_dirs: Vec<PathBuf> = Vec::new();
    let mut seen_custom: Vec<PathBuf> = Vec::new();
    for steam_root in steam_roots {
        for dir in [
            Some(steam_root.join("compatibilitytools.d")),
            steam_root.parent().map(|p| p.join("compatibilitytools.d")),
        ]
        .into_iter()
        .flatten()
        {
            let canon = canonical_or_lexical(&dir);
            if !seen_custom.contains(&canon) {
                seen_custom.push(canon);
                custom_dirs.push(dir);
            }
        }
    }
    for dir in custom_dirs {
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for entry in rd.flatten() {
            let p = entry.path().join("proton");
            if p.is_file() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let score = tool_score(&name, pref_norm.as_deref(), true);
                candidates.push((score, p, name));
            }
        }
    }

    // 2. Official Steam Proton installations across all libraries.
    for lib in libraries {
        let common = lib.join("steamapps").join("common");
        let Ok(rd) = fs::read_dir(&common) else {
            continue;
        };
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.to_ascii_lowercase().starts_with("proton") {
                continue;
            }
            let p = entry.path().join("proton");
            if p.is_file() {
                let score = tool_score(&name, pref_norm.as_deref(), false);
                candidates.push((score, p, name));
            }
        }
    }

    candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.2.cmp(&a.2)));
    candidates.into_iter().next().map(|(_, p, n)| (p, n))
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

/// Finds Steam Linux Runtime (`sniper` > `SteamLinuxRuntime_4` > `soldier`) `_v2-entry-point`.
pub fn find_steam_linux_runtime(libraries: &[PathBuf]) -> Option<PathBuf> {
    for dir_name in [
        "SteamLinuxRuntime_sniper",
        "SteamLinuxRuntime_4",
        "SteamLinuxRuntime_soldier",
    ] {
        for lib in libraries {
            let entry = lib
                .join("steamapps")
                .join("common")
                .join(dir_name)
                .join("_v2-entry-point");
            if entry.is_file() {
                return Some(entry);
            }
        }
    }
    None
}

/// Finds UMU's own container runtime (`steamrt3` > `steamrt4`) `_v2-entry-point` under
/// `$XDG_DATA_HOME/umu` or `~/.local/share/umu` when no Steam Linux Runtime is installed.
fn find_umu_linux_runtime(home: &Path, xdg_data_home: Option<&Path>) -> Option<PathBuf> {
    let mut bases = Vec::new();
    if let Some(xdg) = xdg_data_home.filter(|p| !p.as_os_str().is_empty()) {
        bases.push(xdg.join("umu"));
    }
    let default_base = home.join(".local/share/umu");
    if !bases.contains(&default_base) {
        bases.push(default_base);
    }
    for base in bases {
        for rt in ["steamrt3", "steamrt4"] {
            let entry = base.join(rt).join("_v2-entry-point");
            if entry.is_file() {
                return Some(entry);
            }
        }
    }
    None
}

fn find_linux_runtime(
    libraries: &[PathBuf],
    home: &Path,
    xdg_data_home: Option<&Path>,
) -> Option<PathBuf> {
    find_steam_linux_runtime(libraries).or_else(|| find_umu_linux_runtime(home, xdg_data_home))
}

/// Prefixes replaced or reserved by Steam Linux Runtime's `pressure-vessel` container
/// runtime that cannot be exposed reliably via `STEAM_COMPAT_MOUNTS` or host paths.
const PV_RESERVED_PREFIXES: &[&str] = &[
    "/usr",
    "/etc",
    "/lib",
    "/lib64",
    "/bin",
    "/sbin",
    "/app",
    "/var",
    "/run/user",
];

/// Returns `true` when `path` lies under a `pressure-vessel` reserved container prefix.
#[cfg_attr(not(unix), allow(dead_code))]
pub fn is_container_reserved_path(path: &Path) -> bool {
    let s = path.to_string_lossy();
    PV_RESERVED_PREFIXES
        .iter()
        .copied()
        .any(|prefix| s == prefix || (s.starts_with(prefix) && s.as_bytes()[prefix.len()] == b'/'))
}

/// Joins unique, non-empty paths outside `home` (and outside `pressure-vessel` reserved
/// container prefixes) with `:` for `STEAM_COMPAT_MOUNTS` so Steam Linux Runtime's
/// `pressure-vessel` bind-mounts external libraries (e.g. SD cards) and symlink targets
/// outside `$HOME`.
#[cfg_attr(not(unix), allow(dead_code))]
pub fn compat_mounts_for_paths(home: &Path, paths: &[&Path]) -> Option<String> {
    let canon = |p: &Path| {
        #[cfg(unix)]
        {
            fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
        }
        #[cfg(not(unix))]
        {
            p.to_path_buf()
        }
    };
    let home_canon = if home.as_os_str().is_empty() {
        PathBuf::new()
    } else {
        canon(home)
    };
    let mut mounts: Vec<String> = Vec::new();
    for p in paths {
        if p.as_os_str().is_empty() {
            continue;
        }
        let p_canon = canon(p);
        if is_container_reserved_path(&p_canon) {
            continue;
        }
        if !home_canon.as_os_str().is_empty() && p_canon.starts_with(&home_canon) {
            continue;
        }
        let s = p_canon.to_string_lossy().into_owned();
        if !mounts.contains(&s) {
            mounts.push(s);
        }
    }
    (!mounts.is_empty()).then(|| mounts.join(":"))
}

/// Merges colon-separated `STEAM_COMPAT_MOUNTS` entries, preserving existing order and
/// deduplicating paths so host-exported or user-configured mounts are never overwritten.
#[cfg_attr(not(unix), allow(dead_code))]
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

fn join_library_paths(libraries: &[PathBuf]) -> Option<String> {
    if libraries.is_empty() {
        return None;
    }
    Some(
        libraries
            .iter()
            .map(|p| {
                let path = if p
                    .file_name()
                    .is_some_and(|n| n.eq_ignore_ascii_case("steamapps"))
                {
                    p.clone()
                } else {
                    p.join("steamapps")
                };
                path.to_string_lossy().into_owned()
            })
            .collect::<Vec<_>>()
            .join(":"),
    )
}

#[allow(clippy::too_many_arguments)]
fn build_steam_proton_runner(
    exe: &Path,
    home: &Path,
    data_dir: &Path,
    steam_root: &Path,
    libraries: &[PathBuf],
    xdg_data_home: Option<&Path>,
    matched: Option<(String, PathBuf, PathBuf)>,
    proton: PathBuf,
    proton_name: String,
) -> ResolvedRunner {
    let (compat_data, app_id_str, install_path, label) =
        if let Some((appid, lib, app_root)) = matched {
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
            let canon = canonical_or_lexical(&lib);
            if !libraries.contains(&lib) && !seen_libs.contains(&canon) {
                seen_libs.push(canon);
                libraries.push(lib);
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
                exe,
                home,
                data_dir,
                steam_root,
                &libraries,
                xdg_data_home,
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
                exe,
                home,
                data_dir,
                steam_root,
                &libraries,
                xdg_data_home,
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
#[cfg_attr(not(unix), allow(dead_code))]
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

/// Returns `true` when `found` sits under `/tmp/` (such as an AppImage FUSE mount) or a
/// `pressure-vessel` reserved container prefix where the host path is hidden or replaced
/// inside Steam Linux Runtime.
fn needs_container_staging(found: &Path) -> bool {
    let s = found.to_string_lossy();
    s.starts_with("/tmp/") || is_container_reserved_path(found)
}

/// Ensures `peerparty.exe` resides on a path visible inside Steam Linux Runtime's
/// `pressure-vessel` container. AppImage FUSE mounts under `/tmp/.mount_*` and system
/// package paths under `/usr/`, `/app/`, `/var/`, etc. are replaced or hidden inside the
/// container; copying the helper into `data_dir` (`$HOME/.local/share/peerparty/peerparty.exe`)
/// guarantees Proton can always spawn it.
#[cfg_attr(not(unix), allow(dead_code))]
pub fn stage_windows_exe_for_container(found: &Path, data_dir: &Path) -> PathBuf {
    let staged = data_dir.join("peerparty.exe");
    if !needs_container_staging(found) || found == staged {
        return found.to_path_buf();
    }
    let up_to_date = match (fs::metadata(found), fs::metadata(&staged)) {
        (Ok(src), Ok(dst)) => {
            src.len() == dst.len()
                && src
                    .modified()
                    .ok()
                    .is_some_and(|sm| dst.modified().ok().is_some_and(|dm| dm >= sm))
        }
        _ => false,
    };
    if up_to_date {
        return staged;
    }
    let _ = fs::create_dir_all(data_dir);
    let tmp = data_dir.join(format!(".peerparty.exe.tmp.{}", std::process::id()));
    match fs::copy(found, &tmp).and_then(|_| fs::rename(&tmp, &staged)) {
        Ok(()) => {
            eprintln!(
                "peerparty: staged Windows helper for Proton container: {}",
                staged.display()
            );
            staged
        }
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            eprintln!(
                "peerparty: couldn't stage {} to {}: {e}",
                found.display(),
                staged.display()
            );
            found.to_path_buf()
        }
    }
}

/// Adapts a Proton / Steam Linux Runtime command for concurrent split-screen execution.
///
/// Proton's `waitforexitandrun` verb runs `wineserver -w` before launching the target,
/// which blocks Player 2..N forever waiting for Player 1 to exit when sharing the same
/// `STEAM_COMPAT_DATA_PATH`. Rewriting `waitforexitandrun` to `run` for secondary slots
/// (and for all slots during simultaneous `--stagger 0` launches) lets every copy enter
/// the active prefix concurrently without deadlocking.
#[cfg_attr(not(unix), allow(dead_code))]
pub fn command_for_split_slot(
    command: &[OsString],
    slot: u32,
    count: u32,
    simultaneous: bool,
) -> Vec<OsString> {
    if count <= 1 || (slot == 0 && !simultaneous) {
        return command.to_vec();
    }
    let mut out = Vec::with_capacity(command.len());
    for arg in command {
        let s = arg.to_string_lossy();
        if s == "--verb=waitforexitandrun" {
            out.push(OsString::from("--verb=run"));
        } else if s == "waitforexitandrun" {
            out.push(OsString::from("run"));
        } else {
            out.push(arg.clone());
        }
    }
    out
}

/// Returns an isolated per-slot `(STEAM_COMPAT_DATA_PATH, WINEPREFIX)` pair for secondary
/// Proton split-screen copies (`slot > 0`).
///
/// Steam Linux Runtime (`pressure-vessel`) places each launched copy in its own PID
/// namespace. Sharing one `WINEPREFIX` across containers makes Player 2's Wine connect to
/// Player 1's `wineserver` in Container 1, where cross-namespace `WriteProcessMemory`
/// during DLL injection fails with `ERROR_ACCESS_DENIED` (`os error 5`). Giving each
/// secondary slot its own compatdata directory under `data_dir/prefixes/` gives every
/// container its own in-namespace `wineserver` without touching Steam's `compatdata/`.
#[cfg_attr(not(unix), allow(dead_code))]
pub fn compat_data_for_split_slot(
    exe: &Path,
    data_dir: &Path,
    slot: u32,
    count: u32,
    has_compat_data: bool,
) -> Option<(PathBuf, PathBuf)> {
    if count <= 1 || slot == 0 || !has_compat_data {
        return None;
    }
    let slug = prefix_slug(exe);
    let compat = data_dir
        .join("prefixes")
        .join(format!("{slug}-p{}", slot + 1));
    let pfx = compat.join("pfx");
    Some((compat, pfx))
}

/// Returns the per-game shared shader cache root (`data_dir/shader-cache/<slug>`) so
/// isolated split-screen Proton prefixes reuse compiled DXVK, VKD3D-Proton, and Mesa
/// shader caches across all player slots instead of recompiling per prefix.
#[cfg_attr(not(unix), allow(dead_code))]
pub fn shared_shader_cache_dir(exe: &Path, data_dir: &Path) -> PathBuf {
    data_dir.join("shader-cache").join(prefix_slug(exe))
}

/// Returns the per-slot `PROTON_LOG_DIR` subdirectory so `PROTON_LOG=1` writes
/// `steam-$SteamGameId.log` to distinct folders per split-screen player instead of
/// unlinking earlier slots' logs on startup.
#[cfg_attr(not(unix), allow(dead_code))]
pub fn proton_log_dir_for_slot(
    base_dir: Option<&Path>,
    home: Option<&Path>,
    data_dir: &Path,
    slot: u32,
) -> PathBuf {
    let base = base_dir
        .or(home)
        .map(Path::to_path_buf)
        .unwrap_or_else(|| data_dir.join("logs"));
    base.join(format!("peerparty-p{}", slot + 1))
}

/// Environment variable names and per-backend cache directories under the shared
/// split-screen shader cache root for `exe`.
///
/// `VKD3D_SHADER_CACHE_PATH` is isolated per slot for `slot >= 1` because `vkd3d-proton`
/// opens `<cache>.write` with `O_CREAT | O_EXCL` and unlinks it during startup merge, so
/// concurrent split-screen instances sharing one directory would race on or delete each
/// other's active `.write` file. Call [`seed_vkd3d_slot_cache`] to warm secondary slots
/// from slot 0's merged `*.cache` files.
#[cfg_attr(not(unix), allow(dead_code))]
pub fn shared_shader_cache_env(
    exe: &Path,
    data_dir: &Path,
    slot: u32,
) -> [(&'static str, PathBuf); 3] {
    let root = shared_shader_cache_dir(exe, data_dir);
    let dxvk = root.join("dxvk");
    let vkd3d = if slot == 0 {
        root.join("vkd3d")
    } else {
        root.join(format!("vkd3d-slot-{slot}"))
    };
    [
        ("DXVK_STATE_CACHE_PATH", dxvk),
        ("VKD3D_SHADER_CACHE_PATH", vkd3d),
        ("MESA_SHADER_CACHE_DIR", root.join("mesa")),
    ]
}

/// Seeds a secondary split-screen slot's isolated `vkd3d-proton` cache directory from
/// slot 0's already-merged `*.cache` files (never copying in-flight `*.cache.write`
/// files) when the slot directory does not already contain a `.cache` file.
#[cfg_attr(not(unix), allow(dead_code))]
pub fn seed_vkd3d_slot_cache(exe: &Path, data_dir: &Path, slot: u32) {
    if slot == 0 {
        return;
    }
    let root = shared_shader_cache_dir(exe, data_dir);
    let src_dir = root.join("vkd3d");
    let dst_dir = root.join(format!("vkd3d-slot-{slot}"));
    if fs::create_dir_all(&dst_dir).is_err() {
        return;
    }
    let already_seeded = fs::read_dir(&dst_dir)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .any(|e| e.path().extension().and_then(|s| s.to_str()) == Some("cache"));
    if already_seeded {
        return;
    }
    let Ok(rd) = fs::read_dir(&src_dir) else {
        return;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        if path.is_file() && path.extension().and_then(|s| s.to_str()) == Some("cache") {
            let file_name = entry.file_name();
            let dst = dst_dir.join(&file_name);
            if !dst.exists() {
                let mut tmp_name = file_name;
                tmp_name.push(format!(".tmp.{}", std::process::id()));
                let tmp = dst_dir.join(tmp_name);
                if fs::copy(&path, &tmp).is_ok() {
                    if fs::rename(&tmp, &dst).is_err() {
                        let _ = fs::remove_file(&tmp);
                    }
                } else {
                    let _ = fs::remove_file(&tmp);
                }
            }
        }
    }
}

fn expand_tilde(raw: &str, home: &Path) -> PathBuf {
    if raw == "~" {
        home.to_path_buf()
    } else if let Some(rest) = raw.strip_prefix("~/") {
        home.join(rest)
    } else {
        PathBuf::from(raw)
    }
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => match out.components().next_back() {
                Some(std::path::Component::Normal(_)) => {
                    out.pop();
                }
                Some(std::path::Component::RootDir | std::path::Component::Prefix(_)) => {}
                _ => out.push(comp.as_os_str()),
            },
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn has_normal_component(path: &Path) -> bool {
    path.components()
        .any(|c| matches!(c, std::path::Component::Normal(_)))
}

fn canonical_or_lexical(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| lexical_normalize(path))
}

fn exe_is_in_dir(exe: &Path, dir: &Path) -> bool {
    let norm_dir = lexical_normalize(dir);
    if !has_normal_component(&norm_dir) {
        return false;
    }
    let canon_dir = canonical_or_lexical(dir);
    (has_normal_component(&canon_dir) && canonical_or_lexical(exe).starts_with(&canon_dir))
        || lexical_normalize(exe).starts_with(&norm_dir)
}

fn path_matches_exe(exe: &Path, candidate: &Path) -> bool {
    if candidate.as_os_str().is_empty() {
        return false;
    }
    canonical_or_lexical(exe) == canonical_or_lexical(candidate)
        || lexical_normalize(exe) == lexical_normalize(candidate)
}

fn is_safe_heroic_app_name(app_name: &str) -> bool {
    !app_name.is_empty()
        && app_name != "."
        && app_name != ".."
        && !app_name.contains(['/', '\\', '\0'])
}

fn heroic_config_dirs(home: &Path, xdg_config_home: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(xdg) = xdg_config_home.filter(|p| !p.as_os_str().is_empty()) {
        dirs.push(xdg.join("heroic"));
    }
    for cand in [
        home.join(".config/heroic"),
        home.join(".var/app/com.heroicgameslauncher.hgl/config/heroic"),
    ] {
        if !dirs.contains(&cand) {
            dirs.push(cand);
        }
    }
    dirs
}

struct HeroicAppMatch {
    app_name: String,
    install_path: Option<PathBuf>,
    config_path: Option<PathBuf>,
}

fn record_heroic_dir_match(
    best: &mut Option<(usize, HeroicAppMatch)>,
    exe: &Path,
    home: &Path,
    app_name: &str,
    raw_install_path: &str,
) {
    let app_name = app_name.trim();
    let raw_install_path = raw_install_path.trim();
    if app_name.is_empty() || raw_install_path.is_empty() {
        return;
    }
    let install_dir = expand_tilde(raw_install_path, home);
    if !exe_is_in_dir(exe, &install_dir) {
        return;
    }
    let depth = lexical_normalize(&install_dir).components().count();
    if best.as_ref().is_none_or(|(prev, _)| depth > *prev) {
        *best = Some((
            depth,
            HeroicAppMatch {
                app_name: app_name.to_string(),
                install_path: Some(install_dir),
                config_path: None,
            },
        ));
    }
}

fn find_heroic_app_by_target_exe(
    exe: &Path,
    home: &Path,
    heroic_dir: &Path,
) -> Option<HeroicAppMatch> {
    let games_cfg = heroic_dir.join("GamesConfig");
    let Ok(rd) = fs::read_dir(&games_cfg) else {
        return None;
    };
    for entry in rd.flatten() {
        let entry_path = entry.path();
        if entry_path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(text) = fs::read_to_string(&entry_path) else {
            continue;
        };
        let Some(json) = peerparty_protocol::Json::parse(&text) else {
            continue;
        };
        for (app_name, val) in json.as_obj() {
            if let Some(target) = val.get_str("targetExe").filter(|s| !s.trim().is_empty())
                && path_matches_exe(exe, &expand_tilde(target.trim(), home))
            {
                return Some(HeroicAppMatch {
                    app_name: app_name.clone(),
                    install_path: None,
                    config_path: Some(entry_path),
                });
            }
        }
    }
    None
}

fn find_heroic_app(exe: &Path, home: &Path, heroic_dir: &Path) -> Option<HeroicAppMatch> {
    // 1. Explicit per-game `targetExe` override in `GamesConfig/<appName>.json`.
    if let Some(matched) = find_heroic_app_by_target_exe(exe, home, heroic_dir) {
        return Some(matched);
    }

    let mut best_exact: Option<HeroicAppMatch> = None;
    let mut best_dir: Option<(usize, HeroicAppMatch)> = None;

    // 2. Legendary (`legendaryConfig/legendary/installed.json`): object keyed by `appName`.
    if let Ok(text) =
        fs::read_to_string(heroic_dir.join("legendaryConfig/legendary/installed.json"))
        && let Some(json) = peerparty_protocol::Json::parse(&text)
    {
        for (app_name, val) in json.as_obj() {
            if let Some(install_path) = val.get_str("install_path") {
                record_heroic_dir_match(&mut best_dir, exe, home, app_name, install_path);
            }
        }
    }

    // 3. GOG (`gog_store/installed.json`): `{ "installed": [{ "appName", "install_path" }] }`.
    if let Ok(text) = fs::read_to_string(heroic_dir.join("gog_store/installed.json"))
        && let Some(json) = peerparty_protocol::Json::parse(&text)
    {
        for item in json.get("installed").as_arr() {
            if let (Some(app_name), Some(install_path)) = (
                item.get_str("appName").or_else(|| item.get_str("app_name")),
                item.get_str("install_path"),
            ) {
                record_heroic_dir_match(&mut best_dir, exe, home, app_name, install_path);
            }
        }
    }

    // 4. Nile (`nile_config/nile/installed.json`): `{ "installed": [{ "appName", "install_path" }] }`.
    if let Ok(text) = fs::read_to_string(heroic_dir.join("nile_config/nile/installed.json"))
        && let Some(json) = peerparty_protocol::Json::parse(&text)
    {
        let installed = json.get("installed").as_arr();
        let items = if !installed.is_empty() {
            installed
        } else {
            json.as_arr()
        };
        for item in items {
            if let (Some(app_name), Some(install_path)) = (
                item.get_str("appName")
                    .or_else(|| item.get_str("app_name"))
                    .or_else(|| item.get_str("id")),
                item.get_str("install_path")
                    .or_else(|| item.get_str("path")),
            ) {
                record_heroic_dir_match(&mut best_dir, exe, home, app_name, install_path);
            }
        }
    }

    // 5. Sideload (`sideload_apps/library.json`): `{ "apps": [{ "app_name", "folder_name", "install": { "executable" } }] }`.
    if let Ok(text) = fs::read_to_string(heroic_dir.join("sideload_apps/library.json"))
        && let Some(json) = peerparty_protocol::Json::parse(&text)
    {
        for item in json.get("apps").as_arr() {
            let Some(app_name) = item
                .get_str("app_name")
                .or_else(|| item.get_str("appName"))
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let folder = item
                .get_str("folder_name")
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(exec_raw) = item
                .get("install")
                .get_str("executable")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                && path_matches_exe(exe, &expand_tilde(exec_raw, home))
            {
                best_exact = Some(HeroicAppMatch {
                    app_name: app_name.to_string(),
                    install_path: folder.map(|f| expand_tilde(f, home)),
                    config_path: None,
                });
                break;
            }
            if let Some(folder_raw) = folder {
                record_heroic_dir_match(&mut best_dir, exe, home, app_name, folder_raw);
            }
        }
    }

    best_exact.or_else(|| best_dir.map(|(_, m)| m))
}

fn heroic_game_config_entry<'a>(
    json: &'a peerparty_protocol::Json,
    app_name: &str,
) -> Option<&'a peerparty_protocol::Json> {
    let direct = json.get(app_name);
    if !direct.as_obj().is_empty() {
        return Some(direct);
    }
    json.as_obj()
        .iter()
        .find(|(_, v)| !v.as_obj().is_empty())
        .map(|(_, v)| v)
}

fn resolve_heroic_wine_version(
    wv: &peerparty_protocol::Json,
    home: &Path,
) -> Option<(PathBuf, String)> {
    let bin_raw = wv.get_str("bin").map(str::trim).filter(|s| !s.is_empty())?;
    let bin = expand_tilde(bin_raw, home);
    if !bin.is_file() {
        return None;
    }
    let kind = wv
        .get_str("type")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            if bin
                .file_name()
                .is_some_and(|n| n.eq_ignore_ascii_case("proton"))
            {
                "proton".to_string()
            } else {
                "wine".to_string()
            }
        });
    Some((bin, kind))
}

fn is_heroic_proton(bin: &Path, kind: &str) -> bool {
    kind.to_ascii_lowercase().contains("proton")
        || bin
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case("proton"))
}

fn proton_compat_root(prefix: &Path) -> PathBuf {
    let norm = lexical_normalize(prefix);
    if norm.file_name().is_some_and(|n| n == "pfx")
        && let Some(parent) = norm.parent()
        && has_normal_component(parent)
    {
        return parent.to_path_buf();
    }
    norm
}

fn resolve_heroic(
    exe: &Path,
    home: &Path,
    data_dir: &Path,
    steam_roots: &[PathBuf],
    libraries: &[PathBuf],
    xdg_config_home: Option<&Path>,
    xdg_data_home: Option<&Path>,
) -> Option<ResolvedRunner> {
    for heroic_dir in heroic_config_dirs(home, xdg_config_home) {
        let Some(app_match) = find_heroic_app(exe, home, &heroic_dir) else {
            continue;
        };

        let config_path = app_match.config_path.or_else(|| {
            is_safe_heroic_app_name(&app_match.app_name).then(|| {
                heroic_dir
                    .join("GamesConfig")
                    .join(format!("{}.json", app_match.app_name))
            })
        });
        let game_json = config_path
            .and_then(|p| fs::read_to_string(p).ok())
            .and_then(|t| peerparty_protocol::Json::parse(&t));
        let game_cfg = game_json
            .as_ref()
            .and_then(|j| heroic_game_config_entry(j, &app_match.app_name));

        let global_json = fs::read_to_string(heroic_dir.join("config.json"))
            .ok()
            .and_then(|t| peerparty_protocol::Json::parse(&t));
        let default_settings = global_json
            .as_ref()
            .map(|j| j.get("defaultSettings"))
            .filter(|d| !d.as_obj().is_empty());

        let prefix = game_cfg
            .and_then(|c| c.get_str("winePrefix"))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                default_settings
                    .and_then(|d| {
                        d.get_str("winePrefix")
                            .or_else(|| d.get_str("defaultWinePrefix"))
                    })
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .map(|p| expand_tilde(p, home));

        let wine_version = game_cfg
            .and_then(|c| resolve_heroic_wine_version(c.get("wineVersion"), home))
            .or_else(|| {
                default_settings
                    .and_then(|d| resolve_heroic_wine_version(d.get("wineVersion"), home))
            });

        let Some((bin, kind)) = wine_version else {
            continue;
        };

        let is_proton = is_heroic_proton(&bin, &kind);
        let mut prefix_args: Vec<OsString> = Vec::new();
        if is_proton && let Some(slr) = find_linux_runtime(libraries, home, xdg_data_home) {
            prefix_args.push(slr.into_os_string());
            prefix_args.push("--verb=waitforexitandrun".into());
            prefix_args.push("--".into());
        }
        prefix_args.push(bin.into_os_string());
        if is_proton {
            prefix_args.push("waitforexitandrun".into());
        }
        let mut env = Vec::new();
        let mut env_remove = Vec::new();
        let compat_data = if is_proton {
            let client_install = steam_roots
                .first()
                .cloned()
                .unwrap_or_else(|| home.join(".local/share/Steam"));
            let install_path = app_match
                .install_path
                .unwrap_or_else(|| exe.parent().unwrap_or(exe).to_path_buf());
            let compat = prefix
                .as_deref()
                .map(proton_compat_root)
                .unwrap_or_else(|| data_dir.join("prefixes").join(prefix_slug(exe)));
            let _ = fs::create_dir_all(&compat);
            env.push((
                "STEAM_COMPAT_CLIENT_INSTALL_PATH".into(),
                client_install.to_string_lossy().into_owned(),
            ));
            env.push(("STEAM_COMPAT_APP_ID".into(), "0".into()));
            env.push((
                "STEAM_COMPAT_INSTALL_PATH".into(),
                install_path.to_string_lossy().into_owned(),
            ));
            if let Some(lib_paths) = join_library_paths(libraries) {
                env.push(("STEAM_COMPAT_LIBRARY_PATHS".into(), lib_paths));
            }
            env.push((
                "STEAM_COMPAT_DATA_PATH".into(),
                compat.to_string_lossy().into_owned(),
            ));
            env.push((
                "WINEPREFIX".into(),
                compat.join("pfx").to_string_lossy().into_owned(),
            ));
            if let Some(mounts) =
                compat_mounts_for_paths(home, &[install_path.as_path(), compat.as_path()])
            {
                env.push(("STEAM_COMPAT_MOUNTS".into(), mounts));
            }
            env.push(("SteamAppId".into(), "0".into()));
            env_remove.push("SteamGameId".into());
            env.push(("SteamOverlayGameId".into(), String::new()));
            Some(compat)
        } else {
            if let Some(p) = &prefix {
                env.push(("WINEPREFIX".into(), p.to_string_lossy().into_owned()));
            }
            prefix
        };
        return Some(ResolvedRunner {
            prefix_args,
            env,
            env_remove,
            compat_data,
            label: format!("Heroic ({kind})"),
        });
    }
    None
}

#[derive(Default)]
struct LutrisYaml {
    exe: Option<String>,
    prefix: Option<String>,
    working_dir: Option<String>,
    arch: Option<String>,
    wine_version: Option<String>,
    custom_wine_path: Option<String>,
    esync: Option<bool>,
    fsync: Option<bool>,
    overrides: BTreeMap<String, String>,
    env: BTreeMap<String, String>,
}

impl LutrisYaml {
    fn merge_from(&mut self, other: Self) {
        if other.exe.is_some() {
            self.exe = other.exe;
        }
        if other.prefix.is_some() {
            self.prefix = other.prefix;
        }
        if other.working_dir.is_some() {
            self.working_dir = other.working_dir;
        }
        if other.arch.is_some() {
            self.arch = other.arch;
        }
        if other.wine_version.is_some() {
            self.wine_version = other.wine_version;
        }
        if other.custom_wine_path.is_some() {
            self.custom_wine_path = other.custom_wine_path;
        }
        if other.esync.is_some() {
            self.esync = other.esync;
        }
        if other.fsync.is_some() {
            self.fsync = other.fsync;
        }
        self.overrides.extend(other.overrides);
        self.env.extend(other.env);
    }
}

fn strip_yaml_inline_comment(raw: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let mut prev_ws = true;
    for (idx, ch) in raw.char_indices() {
        match ch {
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            '#' if !in_single && !in_double && prev_ws => return &raw[..idx],
            _ => {}
        }
        prev_ws = ch.is_ascii_whitespace();
    }
    raw
}

fn strip_yaml_scalar(raw: &str) -> String {
    let v = strip_yaml_inline_comment(raw).trim();
    if v.len() >= 2
        && ((v.starts_with('"') && v.ends_with('"')) || (v.starts_with('\'') && v.ends_with('\'')))
    {
        v[1..v.len() - 1].to_string()
    } else {
        v.to_string()
    }
}

fn parse_yaml_bool(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "yes" | "1" | "on" => Some(true),
        "false" | "no" | "0" | "off" => Some(false),
        _ => None,
    }
}

fn parse_lutris_yaml(text: &str) -> LutrisYaml {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Section {
        None,
        Game,
        Wine,
        System,
    }
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum SubMap {
        None,
        WineOverrides,
        SystemEnv,
    }

    let mut out = LutrisYaml::default();
    let mut section = Section::None;
    let mut submap = SubMap::None;
    let mut submap_indent: usize = 0;

    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = line
            .bytes()
            .take_while(|&b| b == b' ' || b == b'\t')
            .count();
        if indent == 0 {
            submap = SubMap::None;
            section = match strip_yaml_inline_comment(trimmed).trim() {
                "game:" => Section::Game,
                "wine:" => Section::Wine,
                "system:" => Section::System,
                _ => Section::None,
            };
            continue;
        }

        if submap != SubMap::None && indent <= submap_indent {
            submap = SubMap::None;
        }

        let Some((raw_key, raw_val)) = trimmed.split_once(':') else {
            continue;
        };
        let key = strip_yaml_scalar(raw_key);
        let val = strip_yaml_scalar(raw_val);

        if submap != SubMap::None {
            if !key.is_empty() {
                match submap {
                    SubMap::WineOverrides => {
                        out.overrides.insert(key, val);
                    }
                    SubMap::SystemEnv => {
                        out.env.insert(key, val);
                    }
                    SubMap::None => {}
                }
            }
            continue;
        }

        match section {
            Section::Game => match key.as_str() {
                "exe" if !val.is_empty() => out.exe = Some(val),
                "prefix" if !val.is_empty() => out.prefix = Some(val),
                "working_dir" if !val.is_empty() => out.working_dir = Some(val),
                "arch" if !val.is_empty() => out.arch = Some(val),
                _ => {}
            },
            Section::Wine => match key.as_str() {
                "version" if !val.is_empty() => out.wine_version = Some(val),
                "custom_wine_path" if !val.is_empty() => out.custom_wine_path = Some(val),
                "esync" => out.esync = parse_yaml_bool(&val),
                "fsync" => out.fsync = parse_yaml_bool(&val),
                "overrides" if val.is_empty() => {
                    submap = SubMap::WineOverrides;
                    submap_indent = indent;
                }
                _ => {}
            },
            Section::System => {
                if key == "env" && val.is_empty() {
                    submap = SubMap::SystemEnv;
                    submap_indent = indent;
                }
            }
            Section::None => {}
        }
    }
    out
}

fn parse_lutris_conf_runner_dir(conf: &str, home: &Path) -> Option<PathBuf> {
    let mut in_lutris = false;
    for line in conf.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_lutris = trimmed.eq_ignore_ascii_case("[lutris]");
            continue;
        }
        if in_lutris
            && let Some((k, v)) = trimmed.split_once('=')
            && k.trim().eq_ignore_ascii_case("runner_dir")
        {
            let val = strip_yaml_scalar(v);
            if !val.is_empty() {
                return Some(expand_tilde(&val.replace('\\', "/"), home));
            }
        }
    }
    None
}

fn lutris_dirs(
    home: &Path,
    xdg_config_home: Option<&Path>,
    xdg_data_home: Option<&Path>,
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut config_dirs = Vec::new();
    let mut push_cfg = |dir: PathBuf| {
        if !config_dirs.contains(&dir) {
            config_dirs.push(dir);
        }
    };
    if let Some(d) = xdg_data_home {
        push_cfg(d.join("lutris"));
    }
    if let Some(c) = xdg_config_home {
        push_cfg(c.join("lutris"));
    }
    push_cfg(home.join(".local/share/lutris"));
    push_cfg(home.join(".config/lutris"));
    push_cfg(home.join(".var/app/net.lutris.Lutris/data/lutris"));
    push_cfg(home.join(".var/app/net.lutris.Lutris/config/lutris"));

    let mut runner_dirs = Vec::new();
    let mut push_runner = |dir: PathBuf| {
        if !runner_dirs.contains(&dir) {
            runner_dirs.push(dir);
        }
    };
    for cfg_dir in &config_dirs {
        if let Ok(conf) = fs::read_to_string(cfg_dir.join("lutris.conf"))
            && let Some(rd) = parse_lutris_conf_runner_dir(&conf, home)
        {
            push_runner(rd);
        }
    }
    if let Some(d) = xdg_data_home {
        push_runner(d.join("lutris/runners"));
    }
    push_runner(home.join(".local/share/lutris/runners"));
    push_runner(home.join(".var/app/net.lutris.Lutris/data/lutris/runners"));

    (config_dirs, runner_dirs)
}

fn expand_lutris_path(raw: &str, home: &Path) -> PathBuf {
    expand_tilde(&raw.replace('\\', "/"), home)
}

fn is_proton_binary(path: &Path) -> bool {
    path.file_name().is_some_and(|n| n == "proton")
}

fn find_lutris_wine_in_dir(wine_dir: &Path, version: &str) -> Option<(PathBuf, bool, String)> {
    let mut candidates = vec![version.to_string()];
    if !version.ends_with("-x86_64") {
        candidates.push(format!("{version}-x86_64"));
    }
    for cand_ver in candidates {
        let base = wine_dir.join(&cand_ver);
        let proton = base.join("proton");
        if proton.is_file() {
            return Some((proton, true, format!("Lutris ({cand_ver})")));
        }
        let wine = base.join("bin/wine");
        if wine.is_file() {
            return Some((wine, false, format!("Lutris Wine ({cand_ver})")));
        }
        let proton_wine = base.join("files/bin/wine");
        if proton_wine.is_file() {
            return Some((proton_wine, false, format!("Lutris Wine ({cand_ver})")));
        }
    }
    None
}

fn resolve_lutris_wine_runner(
    cfg: &LutrisYaml,
    home: &Path,
    runner_dirs: &[PathBuf],
    steam_roots: &[PathBuf],
    libraries: &[PathBuf],
) -> Option<(PathBuf, bool, String)> {
    let version = cfg
        .wine_version
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("ge-proton");

    if version.eq_ignore_ascii_case("custom") {
        let custom = cfg
            .custom_wine_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|p| expand_lutris_path(p, home))?;
        return custom.is_file().then(|| {
            (
                custom.clone(),
                is_proton_binary(&custom),
                "Lutris Wine (custom)".into(),
            )
        });
    }

    if version.eq_ignore_ascii_case("system") {
        for cand in ["/usr/bin/wine", "/usr/local/bin/wine"] {
            let p = PathBuf::from(cand);
            if p.is_file() {
                return Some((p, false, "Lutris Wine (system)".into()));
            }
        }
        return None;
    }

    for rd in runner_dirs {
        let wine_dir = rd.join("wine");
        if let Some(found) = find_lutris_wine_in_dir(&wine_dir, version) {
            return Some(found);
        }
    }

    let wants_proton = version.eq_ignore_ascii_case("ge-proton")
        || version.to_ascii_lowercase().contains("proton");
    if wants_proton {
        // Scan Lutris wine runner dirs for GE-Proton / Proton builds when `ge-proton`
        // alias is used (Lutris's default).
        let mut best: Option<(i32, String, PathBuf, bool, String)> = None;
        let pref_norm = normalize_tool_name(version);
        for rd in runner_dirs {
            let Ok(entries) = fs::read_dir(rd.join("wine")) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_dir() {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().into_owned();
                if !name.to_ascii_lowercase().contains("proton") {
                    continue;
                }
                let score = tool_score(&name, Some(&pref_norm), true);
                let (bin, is_proton) = if path.join("proton").is_file() {
                    (path.join("proton"), true)
                } else if path.join("files/bin/wine").is_file() {
                    (path.join("files/bin/wine"), false)
                } else if path.join("bin/wine").is_file() {
                    (path.join("bin/wine"), false)
                } else {
                    continue;
                };
                if best.as_ref().is_none_or(|(b_score, b_name, _, _, _)| {
                    score > *b_score || (score == *b_score && name > *b_name)
                }) {
                    best = Some((
                        score,
                        name.clone(),
                        bin,
                        is_proton,
                        format!("Lutris ({name})"),
                    ));
                }
            }
        }
        if let Some((_, _, bin, is_proton, label)) = best {
            return Some((bin, is_proton, label));
        }

        if let Some((proton, proton_name)) =
            find_proton_in_roots(steam_roots, libraries, Some(version))
        {
            return Some((proton, true, format!("Lutris ({proton_name})")));
        }
    }

    None
}

fn lutris_companion_config_dir(
    dir: &Path,
    home: &Path,
    xdg_config_home: Option<&Path>,
    xdg_data_home: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(d) = xdg_data_home
        && dir == d.join("lutris")
    {
        return Some(
            xdg_config_home
                .map(|c| c.join("lutris"))
                .unwrap_or_else(|| home.join(".config/lutris")),
        );
    }
    if dir == home.join(".local/share/lutris") {
        return Some(home.join(".config/lutris"));
    }
    if dir == home.join(".var/app/net.lutris.Lutris/data/lutris") {
        return Some(home.join(".var/app/net.lutris.Lutris/config/lutris"));
    }
    None
}

fn is_reserved_lutris_env_key(key: &str) -> bool {
    matches!(
        key,
        "WINEPREFIX"
            | "STEAM_COMPAT_DATA_PATH"
            | "STEAM_COMPAT_CLIENT_INSTALL_PATH"
            | "STEAM_COMPAT_APP_ID"
            | "STEAM_COMPAT_INSTALL_PATH"
            | "STEAM_COMPAT_LIBRARY_PATHS"
            | "STEAM_COMPAT_MOUNTS"
            | "SteamAppId"
            | "SteamGameId"
            | "SteamOverlayGameId"
            | "WINEDLLOVERRIDES"
    )
}

fn resolve_lutris(
    exe: &Path,
    home: &Path,
    data_dir: &Path,
    steam_roots: &[PathBuf],
    libraries: &[PathBuf],
    xdg_config_home: Option<&Path>,
    xdg_data_home: Option<&Path>,
) -> Option<ResolvedRunner> {
    let (config_dirs, runner_dirs) = lutris_dirs(home, xdg_config_home, xdg_data_home);
    for cfg_dir in &config_dirs {
        let games_dir = cfg_dir.join("games");
        let Ok(rd) = fs::read_dir(&games_dir) else {
            continue;
        };
        let mut files: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "yml"))
            .collect();
        files.sort();

        for file in files {
            let Ok(text) = fs::read_to_string(&file) else {
                continue;
            };
            let game_cfg = parse_lutris_yaml(&text);
            let Some(raw_exe) = game_cfg.exe.as_deref() else {
                continue;
            };
            let mut candidate_exe = expand_lutris_path(raw_exe, home);
            if candidate_exe.is_relative()
                && let Some(wd) = game_cfg.working_dir.as_deref()
            {
                candidate_exe = expand_lutris_path(wd, home).join(candidate_exe);
            }
            if !path_matches_exe(exe, &candidate_exe) {
                continue;
            }

            // Cascade: companion config dir (when games live in a data dir) -> cfg_dir
            // for system.yml and runners/wine.yml -> games/<id>.yml.
            let mut merged = LutrisYaml::default();
            let companion =
                lutris_companion_config_dir(cfg_dir, home, xdg_config_home, xdg_data_home)
                    .filter(|c| c != cfg_dir);
            if let Some(comp) = &companion
                && let Ok(sys_text) = fs::read_to_string(comp.join("system.yml"))
            {
                merged.merge_from(parse_lutris_yaml(&sys_text));
            }
            if let Ok(sys_text) = fs::read_to_string(cfg_dir.join("system.yml")) {
                merged.merge_from(parse_lutris_yaml(&sys_text));
            }
            if let Some(comp) = &companion
                && let Ok(wine_text) = fs::read_to_string(comp.join("runners/wine.yml"))
            {
                merged.merge_from(parse_lutris_yaml(&wine_text));
            }
            if let Ok(wine_text) = fs::read_to_string(cfg_dir.join("runners/wine.yml")) {
                merged.merge_from(parse_lutris_yaml(&wine_text));
            }
            merged.merge_from(game_cfg);

            let Some((bin, is_proton, label)) =
                resolve_lutris_wine_runner(&merged, home, &runner_dirs, steam_roots, libraries)
            else {
                continue;
            };

            let prefix = merged
                .prefix
                .as_deref()
                .map(|p| expand_lutris_path(p, home));

            let mut prefix_args: Vec<OsString> = Vec::new();
            if is_proton && let Some(slr) = find_linux_runtime(libraries, home, xdg_data_home) {
                prefix_args.push(slr.into_os_string());
                prefix_args.push("--verb=waitforexitandrun".into());
                prefix_args.push("--".into());
            }
            prefix_args.push(bin.into_os_string());
            if is_proton {
                prefix_args.push("waitforexitandrun".into());
            }

            let mut env = Vec::new();
            let mut env_remove = Vec::new();
            let compat_data = if is_proton {
                let client_install = steam_roots
                    .first()
                    .cloned()
                    .unwrap_or_else(|| home.join(".local/share/Steam"));
                let install_path = exe.parent().unwrap_or(exe).to_path_buf();
                let compat = prefix
                    .as_deref()
                    .map(proton_compat_root)
                    .unwrap_or_else(|| data_dir.join("prefixes").join(prefix_slug(exe)));
                let _ = fs::create_dir_all(&compat);
                env.push((
                    "STEAM_COMPAT_CLIENT_INSTALL_PATH".into(),
                    client_install.to_string_lossy().into_owned(),
                ));
                env.push(("STEAM_COMPAT_APP_ID".into(), "0".into()));
                env.push((
                    "STEAM_COMPAT_INSTALL_PATH".into(),
                    install_path.to_string_lossy().into_owned(),
                ));
                if let Some(lib_paths) = join_library_paths(libraries) {
                    env.push(("STEAM_COMPAT_LIBRARY_PATHS".into(), lib_paths));
                }
                env.push((
                    "STEAM_COMPAT_DATA_PATH".into(),
                    compat.to_string_lossy().into_owned(),
                ));
                env.push((
                    "WINEPREFIX".into(),
                    compat.join("pfx").to_string_lossy().into_owned(),
                ));
                if let Some(mounts) =
                    compat_mounts_for_paths(home, &[install_path.as_path(), compat.as_path()])
                {
                    env.push(("STEAM_COMPAT_MOUNTS".into(), mounts));
                }
                env.push(("SteamAppId".into(), "0".into()));
                env_remove.push("SteamGameId".into());
                env.push(("SteamOverlayGameId".into(), String::new()));
                Some(compat)
            } else {
                if let Some(p) = &prefix {
                    env.push(("WINEPREFIX".into(), p.to_string_lossy().into_owned()));
                }
                prefix
            };

            if let Some(arch) = merged.arch.as_deref()
                && (arch == "win32" || arch == "win64")
            {
                env.push(("WINEARCH".into(), arch.to_string()));
            }
            if let Some(esync) = merged.esync {
                env.push(("WINEESYNC".into(), if esync { "1" } else { "0" }.into()));
            }
            if let Some(fsync) = merged.fsync {
                env.push(("WINEFSYNC".into(), if fsync { "1" } else { "0" }.into()));
            }

            let mut dll_overrides: Vec<String> = Vec::new();
            if let Some(sys_ovr) = merged.env.get("WINEDLLOVERRIDES")
                && !sys_ovr.trim().is_empty()
            {
                dll_overrides.push(sys_ovr.trim().to_string());
            }
            for (dll, mode) in &merged.overrides {
                if !dll.is_empty() {
                    dll_overrides.push(format!("{dll}={mode}"));
                }
            }
            if !dll_overrides.is_empty() {
                env.push(("WINEDLLOVERRIDES".into(), dll_overrides.join(";")));
            }
            for (k, v) in merged.env {
                if !k.is_empty() && !is_reserved_lutris_env_key(&k) {
                    env.push((k, v));
                }
            }

            return Some(ResolvedRunner {
                prefix_args,
                env,
                env_remove,
                compat_data,
                label,
            });
        }
    }
    None
}

fn prefix_slug(exe: &Path) -> String {
    let stem = exe
        .file_stem()
        .map(|s| s.to_string_lossy())
        .unwrap_or_default();
    let clean: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .take(32)
        .collect();
    let hash = fnv1a(exe.to_string_lossy().as_bytes());
    let clean = clean.trim_matches('-');
    if clean.is_empty() {
        format!("game-{hash:08x}")
    } else {
        format!("{clean}-{hash:08x}")
    }
}

fn fnv1a(bytes: &[u8]) -> u32 {
    peerparty_base::hash::fnv1a32(bytes)
}

fn normalize_tool_name(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn tool_score(dir_name: &str, preferred_norm: Option<&str>, is_custom: bool) -> i32 {
    let norm = normalize_tool_name(dir_name);
    if let Some(pref) = preferred_norm
        && (norm == pref || norm.contains(pref) || pref.contains(&norm))
    {
        return 10_000;
    }
    let mut score = if is_custom { 400 } else { 500 };
    if norm.contains("experimental") {
        score += 300;
    } else if norm.contains("hotfix") {
        score += 250;
    } else {
        // Prefer higher major Proton version (e.g. Proton 10 > Proton 9.0 > Proton 8.0).
        let ver: i32 = dir_name
            .split(|c: char| !c.is_ascii_digit())
            .find(|s| !s.is_empty())
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        score += ver * 20;
    }
    score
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
    let mut parts = Vec::with_capacity(2);
    let mut chars = trimmed.chars();
    while let Some(c) = chars.next() {
        if c == '"' {
            parts.push(parse_vdf_quoted(&mut chars)?);
            if parts.len() == 2 {
                return Some((parts.remove(0), parts.remove(0)));
            }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn mkfile(p: &Path, content: &str) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, content).unwrap();
    }

    #[test]
    fn resolves_steam_app_proton_slr_and_compatdata() {
        let root =
            std::env::temp_dir().join(format!("peerparty-proton-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let steam = root.join("Steam");
        let extra_lib = root.join("ExtraLib");
        let data_dir = root.join("data");

        mkfile(
            &steam.join("steamapps").join("libraryfolders.vdf"),
            &format!(
                "\"libraryfolders\"\n{{\n  \"0\"\n  {{\n    \"path\"\t\t\"{}\"\n  }}\n  \"1\"\n  {{\n    \"path\"\t\t\"{}\"\n  }}\n}}\n",
                steam.display(),
                extra_lib.display(),
            ),
        );
        mkfile(
            &steam.join("config/config.vdf"),
            "\"InstallConfigStore\"\n{\n  \"Software\"\n  {\n    \"Valve\"\n    {\n      \"Steam\"\n      {\n        \"CompatToolMapping\"\n        {\n          \"0\"\n          {\n            \"name\" \"proton_experimental\"\n          }\n          \"48000\"\n          {\n            \"name\" \"GE-Proton9-20\"\n          }\n        }\n      }\n    }\n  }\n}\n",
        );
        let proton_exp = steam
            .join("steamapps")
            .join("common")
            .join("Proton - Experimental")
            .join("proton");
        let proton_ge = steam
            .join("compatibilitytools.d")
            .join("GE-Proton9-20")
            .join("proton");
        let slr = steam
            .join("steamapps")
            .join("common")
            .join("SteamLinuxRuntime_sniper")
            .join("_v2-entry-point");
        mkfile(&proton_exp, "#!/bin/sh\n");
        mkfile(&proton_ge, "#!/bin/sh\n");
        mkfile(&slr, "#!/bin/sh\n");

        // Steam app 48000 installed in extra_lib, mapped to GE-Proton9-20.
        mkfile(
            &extra_lib.join("steamapps").join("appmanifest_48000.acf"),
            "\"AppState\"\n{\n  \"appid\" \"48000\"\n  \"installdir\" \"SampleCoop\"\n}\n",
        );
        let game_exe = extra_lib
            .join("steamapps")
            .join("common")
            .join("SampleCoop")
            .join("SampleCoop.exe");
        mkfile(&game_exe, "MZ");

        let resolved = resolve_for_exe(&game_exe, &root, &data_dir, std::slice::from_ref(&steam))
            .expect("resolved");
        assert_eq!(PathBuf::from(&resolved.prefix_args[0]), slr);
        assert_eq!(PathBuf::from(&resolved.prefix_args[3]), proton_ge);
        assert_eq!(resolved.prefix_args[4], "waitforexitandrun");
        assert!(resolved.label.contains("GE-Proton9-20") && resolved.label.contains("48000"));
        assert_eq!(
            resolved.compat_data,
            Some(extra_lib.join("steamapps").join("compatdata").join("48000"))
        );
        assert!(
            resolved
                .env
                .iter()
                .any(|(k, v)| k == "STEAM_COMPAT_APP_ID" && v == "48000")
        );
        assert!(resolved.env.iter().any(|(k, v)| {
            k == "STEAM_COMPAT_INSTALL_PATH"
                && Path::new(v)
                    == extra_lib
                        .join("steamapps")
                        .join("common")
                        .join("SampleCoop")
        }));
        assert!(resolved.env.iter().any(|(k, v)| {
            k == "STEAM_COMPAT_LIBRARY_PATHS"
                && v.contains(&steam.join("steamapps").to_string_lossy().into_owned())
                && v.contains(&extra_lib.join("steamapps").to_string_lossy().into_owned())
        }));
        assert!(
            resolved
                .env
                .iter()
                .any(|(k, v)| k == "SteamOverlayGameId" && v.is_empty())
        );

        // Non-Steam Windows .exe falls back to global default Proton - Experimental + PeerParty prefix,
        // zeroes SteamAppId, unsets SteamGameId (so Proton's steam_helper skips host Steam IPC),
        // clears SteamOverlayGameId, and sets STEAM_COMPAT_INSTALL_PATH.
        let non_steam = root.join("OtherGames").join("Indie").join("Indie.exe");
        mkfile(&non_steam, "MZ");
        let resolved2 = resolve_for_exe(&non_steam, &root, &data_dir, std::slice::from_ref(&steam))
            .expect("non-steam resolved");
        assert_eq!(PathBuf::from(&resolved2.prefix_args[3]), proton_exp);
        assert!(
            resolved2
                .compat_data
                .as_ref()
                .unwrap()
                .starts_with(data_dir.join("prefixes"))
        );
        assert!(
            resolved2
                .env
                .iter()
                .any(|(k, v)| k == "SteamAppId" && v == "0")
        );
        assert!(!resolved2.env.iter().any(|(k, _)| k == "SteamGameId"));
        assert!(resolved2.env_remove.iter().any(|k| k == "SteamGameId"));
        assert!(resolved2.env.iter().any(|(k, v)| {
            k == "STEAM_COMPAT_INSTALL_PATH" && Path::new(v) == non_steam.parent().unwrap()
        }));
        assert!(
            resolved2
                .env
                .iter()
                .any(|(k, v)| k == "SteamOverlayGameId" && v.is_empty())
        );

        // External library path outside `home` populates STEAM_COMPAT_MOUNTS for pressure-vessel.
        let fake_home = root.join("home_dir");
        let resolved_ext = resolve_for_exe(
            &game_exe,
            &fake_home,
            &data_dir,
            std::slice::from_ref(&steam),
        )
        .expect("external resolved");
        assert!(resolved_ext.env.iter().any(|(k, v)| {
            k == "STEAM_COMPAT_MOUNTS"
                && v.contains(
                    &extra_lib
                        .join("steamapps")
                        .join("common")
                        .join("SampleCoop")
                        .to_string_lossy()
                        .into_owned(),
                )
        }));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn resolve_heroic_proton_sets_client_install_path_and_unsets_steam_game_id() {
        let root_raw = std::env::temp_dir().join(format!(
            "peerparty-heroic-proton-test-{}",
            std::process::id()
        ));
        // Use forward slashes so JSON strings and `exe.to_string_lossy()` match cleanly
        // when this Linux-oriented unit test runs on Windows CI too.
        let slash = |p: &Path| p.to_string_lossy().replace('\\', "/");
        let root = PathBuf::from(slash(&root_raw));
        let _ = fs::remove_dir_all(&root);
        let home = PathBuf::from(slash(&root.join("home")));
        let data_dir = PathBuf::from(slash(&root.join("data")));
        let proton_bin = PathBuf::from(slash(&root.join("GE-Proton").join("proton")));
        let game_exe = PathBuf::from(slash(
            &root.join("ExternalGames").join("Coop").join("Coop.exe"),
        ));
        let prefix = PathBuf::from(slash(
            &home
                .join("Games")
                .join("Heroic")
                .join("Prefixes")
                .join("Coop"),
        ));
        mkfile(&proton_bin, "#!/bin/sh\n");
        mkfile(&game_exe, "MZ");
        mkfile(
            &home
                .join(".config/heroic/GamesConfig")
                .join("coop-app.json"),
            &format!(
                r#"{{"coop-app": {{"winePrefix": "{}", "wineVersion": {{"bin": "{}", "type": "proton"}}, "targetExe": "{}"}}}}"#,
                slash(&prefix),
                slash(&proton_bin),
                slash(&game_exe),
            ),
        );

        // Even with no discovered Steam roots, Heroic Proton must set STEAM_COMPAT_CLIENT_INSTALL_PATH
        // to avoid Proton crashing with KeyError.
        let resolved = resolve_for_exe(&game_exe, &home, &data_dir, &[]).expect("heroic proton");
        assert!(
            resolved
                .env
                .iter()
                .any(|(k, v)| k == "STEAM_COMPAT_CLIENT_INSTALL_PATH" && !v.is_empty())
        );
        assert!(
            resolved
                .env
                .iter()
                .any(|(k, v)| k == "STEAM_COMPAT_DATA_PATH" && Path::new(v) == prefix)
        );
        assert!(resolved.env.iter().any(|(k, v)| {
            k == "STEAM_COMPAT_INSTALL_PATH" && Path::new(v) == game_exe.parent().unwrap()
        }));
        assert!(resolved.env.iter().any(|(k, v)| {
            k == "STEAM_COMPAT_MOUNTS"
                && v.contains(&game_exe.parent().unwrap().to_string_lossy().into_owned())
        }));
        assert!(resolved.env_remove.iter().any(|k| k == "SteamGameId"));

        // Heroic Proton with Steam roots present wraps in Steam Linux Runtime, sets
        // STEAM_COMPAT_LIBRARY_PATHS, and falls back to a PeerParty prefix when winePrefix is omitted.
        let steam = PathBuf::from(slash(&root.join("Steam")));
        let slr = steam
            .join("steamapps")
            .join("common")
            .join("SteamLinuxRuntime_sniper")
            .join("_v2-entry-point");
        mkfile(&slr, "#!/bin/sh\n");
        let game_no_pfx = PathBuf::from(slash(
            &root.join("ExternalGames").join("NoPfx").join("NoPfx.exe"),
        ));
        mkfile(&game_no_pfx, "MZ");
        mkfile(
            &home
                .join(".config/heroic/GamesConfig")
                .join("nopfx-app.json"),
            &format!(
                r#"{{"nopfx-app": {{"wineVersion": {{"bin": "{}", "type": "proton"}}, "targetExe": "{}"}}}}"#,
                slash(&proton_bin),
                slash(&game_no_pfx),
            ),
        );
        let resolved_slr =
            resolve_for_exe(&game_no_pfx, &home, &data_dir, std::slice::from_ref(&steam))
                .expect("heroic proton with slr");
        assert_eq!(PathBuf::from(&resolved_slr.prefix_args[0]), slr);
        assert!(resolved_slr.env.iter().any(|(k, v)| {
            k == "STEAM_COMPAT_LIBRARY_PATHS"
                && v.contains(&steam.join("steamapps").to_string_lossy().into_owned())
        }));
        assert!(resolved_slr.env.iter().any(|(k, v)| {
            k == "STEAM_COMPAT_DATA_PATH" && Path::new(v).starts_with(data_dir.join("prefixes"))
        }));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn merge_compat_mounts_preserves_existing_and_deduplicates() {
        assert_eq!(
            merge_compat_mounts(Some("/mnt/a:/mnt/b:"), "/mnt/b:/mnt/c"),
            "/mnt/a:/mnt/b:/mnt/c"
        );
        assert_eq!(
            merge_compat_mounts(None, "/run/media/card"),
            "/run/media/card"
        );
    }

    #[test]
    fn proton_log_dir_isolates_per_slot() {
        let data = Path::new("/data");
        let home = Path::new("/home/player");
        let custom = Path::new("/tmp/proton-logs");
        assert_eq!(
            proton_log_dir_for_slot(Some(custom), Some(home), data, 0),
            PathBuf::from("/tmp/proton-logs/peerparty-p1")
        );
        assert_eq!(
            proton_log_dir_for_slot(None, Some(home), data, 1),
            PathBuf::from("/home/player/peerparty-p2")
        );
        assert_eq!(
            proton_log_dir_for_slot(None, None, data, 2),
            PathBuf::from("/data/logs/peerparty-p3")
        );
    }

    #[test]
    fn find_steam_linux_runtime_prefers_sniper_then_rt4_then_soldier() {
        let root = std::env::temp_dir().join(format!("peerparty-slr-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let common = root.join("steamapps").join("common");
        let libs = std::slice::from_ref(&root);

        assert_eq!(find_steam_linux_runtime(libs), None);

        let soldier = common
            .join("SteamLinuxRuntime_soldier")
            .join("_v2-entry-point");
        mkfile(&soldier, "#!/bin/sh\n");
        assert_eq!(find_steam_linux_runtime(libs), Some(soldier));

        let rt4 = common.join("SteamLinuxRuntime_4").join("_v2-entry-point");
        mkfile(&rt4, "#!/bin/sh\n");
        assert_eq!(find_steam_linux_runtime(libs), Some(rt4));

        let sniper = common
            .join("SteamLinuxRuntime_sniper")
            .join("_v2-entry-point");
        mkfile(&sniper, "#!/bin/sh\n");
        assert_eq!(find_steam_linux_runtime(libs), Some(sniper));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn split_slot_rewrites_waitforexitandrun_to_run_preventing_wineserver_deadlock() {
        let base: Vec<OsString> = vec![
            "/slr/_v2-entry-point".into(),
            "--verb=waitforexitandrun".into(),
            "--".into(),
            "/proton/proton".into(),
            "waitforexitandrun".into(),
            "peerparty.exe".into(),
            "--hosted".into(),
            "Z:\\game.exe".into(),
        ];
        // Solo launch and staggered slot 0 keep waitforexitandrun so Proton prepares the prefix cleanly.
        assert_eq!(command_for_split_slot(&base, 0, 1, false), base);
        assert_eq!(command_for_split_slot(&base, 0, 2, false), base);

        // Staggered slot 1..N rewrite waitforexitandrun -> run so Player 2+ don't block on wineserver -w.
        let slot1 = command_for_split_slot(&base, 1, 2, false);
        assert_eq!(slot1[1], "--verb=run");
        assert_eq!(slot1[4], "run");
        assert_eq!(slot1[5], "peerparty.exe");

        // Simultaneous (--stagger 0) rewrites slot 0 too so slots can't deadlock each other.
        let sim0 = command_for_split_slot(&base, 0, 2, true);
        assert_eq!(sim0[1], "--verb=run");
        assert_eq!(sim0[4], "run");

        // Split `--verb waitforexitandrun` flag form is handled as well.
        let split_flag: Vec<OsString> = vec![
            "entry".into(),
            "--verb".into(),
            "waitforexitandrun".into(),
            "proton".into(),
            "waitforexitandrun".into(),
        ];
        let rewritten = command_for_split_slot(&split_flag, 1, 2, false);
        assert_eq!(
            rewritten,
            vec![
                OsString::from("entry"),
                "--verb".into(),
                "run".into(),
                "proton".into(),
                "run".into()
            ]
        );
    }

    #[test]
    fn split_slot_isolates_proton_compatdata_for_secondary_slots() {
        let exe = Path::new("/games/SampleCoop/SampleCoop.exe");
        let data = Path::new("/home/player/.local/share/peerparty");
        assert_eq!(compat_data_for_split_slot(exe, data, 0, 1, true), None);
        assert_eq!(compat_data_for_split_slot(exe, data, 0, 2, true), None);
        assert_eq!(compat_data_for_split_slot(exe, data, 1, 2, false), None);
        let (c1, p1) =
            compat_data_for_split_slot(exe, data, 1, 2, true).expect("slot 1 compatdata");
        let (c2, p2) =
            compat_data_for_split_slot(exe, data, 2, 3, true).expect("slot 2 compatdata");
        assert!(c1.starts_with(data.join("prefixes")));
        assert!(c1.to_string_lossy().ends_with("-p2"));
        assert_eq!(p1, c1.join("pfx"));
        assert!(c2.to_string_lossy().ends_with("-p3"));
        assert_eq!(p2, c2.join("pfx"));
        assert_ne!(c1, c2);
    }

    #[test]
    fn shared_shader_cache_is_stable_per_game_and_separated_by_backend() {
        let exe_a = Path::new("/games/SampleCoop/SampleCoop.exe");
        let exe_b = Path::new("/games/OtherCoop/OtherCoop.exe");
        let data = Path::new("/home/player/.local/share/peerparty");

        let root_a = shared_shader_cache_dir(exe_a, data);
        let root_b = shared_shader_cache_dir(exe_b, data);
        assert!(root_a.starts_with(data.join("shader-cache")));
        assert_eq!(root_a, shared_shader_cache_dir(exe_a, data));
        assert_ne!(root_a, root_b);

        let env_vars = shared_shader_cache_env(exe_a, data, 0);
        assert_eq!(env_vars[0], ("DXVK_STATE_CACHE_PATH", root_a.join("dxvk")));
        assert_eq!(
            env_vars[1],
            ("VKD3D_SHADER_CACHE_PATH", root_a.join("vkd3d"))
        );
        assert_eq!(env_vars[2], ("MESA_SHADER_CACHE_DIR", root_a.join("mesa")));

        let slot1_vars = shared_shader_cache_env(exe_a, data, 1);
        assert_eq!(
            slot1_vars[1],
            ("VKD3D_SHADER_CACHE_PATH", root_a.join("vkd3d-slot-1"))
        );
        assert_eq!(slot1_vars[0], env_vars[0]);
        assert_eq!(slot1_vars[2], env_vars[2]);
    }

    #[test]
    fn seed_vkd3d_slot_cache_copies_merged_cache_only() {
        let root =
            std::env::temp_dir().join(format!("peerparty-vkd3d-seed-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let exe = Path::new("/games/SampleCoop/SampleCoop.exe");
        let cache_root = shared_shader_cache_dir(exe, &root);
        let slot0 = cache_root.join("vkd3d");
        let slot1 = cache_root.join("vkd3d-slot-1");
        mkfile(&slot0.join("vkd3d-proton.cache"), "merged-cache");
        mkfile(&slot0.join("vkd3d-proton.cache.write"), "inflight-write");

        seed_vkd3d_slot_cache(exe, &root, 1);
        assert_eq!(
            fs::read_to_string(slot1.join("vkd3d-proton.cache")).unwrap(),
            "merged-cache"
        );
        assert!(!slot1.join("vkd3d-proton.cache.write").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn finds_windows_exe_across_fallback_locations() {
        let root =
            std::env::temp_dir().join(format!("peerparty-winexe-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let data = root.join("data");
        let helper = data.join("peerparty.exe");
        mkfile(&helper, "MZ");
        assert_eq!(
            find_windows_exe(None, Some(root.join("bin/peerparty")), &data),
            Some(helper)
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn vdf_parser_handles_escapes_comments_and_empty_installdir() {
        assert_eq!(parse_vdf_kv(r#"// "appid" "123""#), None);
        assert_eq!(
            parse_vdf_kv(r#""name"	"Foo \"Bar\" \\ Baz""#),
            Some(("name".to_string(), r#"Foo "Bar" \ Baz"#.to_string()))
        );
        assert_eq!(
            parse_vdf_kv(r#""path"	"/mnt/card\\""#),
            Some(("path".to_string(), r"/mnt/card\".to_string()))
        );

        let root = std::env::temp_dir().join(format!(
            "peerparty-proton-empty-installdir-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let lib = root.join("Steam");
        mkfile(
            &lib.join("steamapps").join("appmanifest_100.acf"),
            "\"AppState\"\n{\n  \"appid\" \"100\"\n  \"installdir\" \"\"\n}\n",
        );
        let exe = lib
            .join("steamapps")
            .join("common")
            .join("OtherGame")
            .join("Other.exe");
        mkfile(&exe, "MZ");
        assert_eq!(match_steam_app(&exe, std::slice::from_ref(&lib)), None);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn join_library_paths_appends_steamapps_once() {
        assert_eq!(join_library_paths(&[]), None);
        let libs = vec![
            PathBuf::from("/home/player/.local/share/Steam"),
            PathBuf::from("/run/media/card/SteamLibrary/steamapps"),
        ];
        let joined = join_library_paths(&libs).expect("joined library paths");
        assert_eq!(
            joined,
            format!(
                "{}:{}",
                Path::new("/home/player/.local/share/Steam")
                    .join("steamapps")
                    .display(),
                Path::new("/run/media/card/SteamLibrary/steamapps").display(),
            )
        );
    }

    #[test]
    fn container_reserved_paths_and_mounts_filter_safely() {
        assert!(is_container_reserved_path(Path::new(
            "/usr/share/peerparty"
        )));
        assert!(is_container_reserved_path(Path::new("/etc/peerparty")));
        assert!(is_container_reserved_path(Path::new("/lib/peerparty")));
        assert!(is_container_reserved_path(Path::new("/lib64/peerparty")));
        assert!(is_container_reserved_path(Path::new("/bin/peerparty")));
        assert!(is_container_reserved_path(Path::new("/sbin/peerparty")));
        assert!(is_container_reserved_path(Path::new("/app/bin/peerparty")));
        assert!(is_container_reserved_path(Path::new("/var/lib/peerparty")));
        assert!(is_container_reserved_path(Path::new(
            "/run/user/1000/peerparty"
        )));
        assert!(!is_container_reserved_path(Path::new(
            "/run/media/deck/SD/Games"
        )));
        assert!(!is_container_reserved_path(Path::new(
            "/opt/peerparty/peerparty.exe"
        )));
        assert!(!is_container_reserved_path(Path::new(
            "/usrlocal/peerparty"
        )));

        assert!(needs_container_staging(Path::new(
            "/tmp/.mount_PeerParty/usr/bin/peerparty.exe"
        )));
        assert!(needs_container_staging(Path::new(
            "/usr/share/peerparty/peerparty.exe"
        )));
        assert!(needs_container_staging(Path::new("/app/bin/peerparty.exe")));
        assert!(!needs_container_staging(Path::new(
            "/opt/peerparty/peerparty.exe"
        )));
        assert!(!needs_container_staging(Path::new(
            "/home/player/.local/share/peerparty/peerparty.exe"
        )));

        let home = Path::new("/home/player");
        let mounts = compat_mounts_for_paths(
            home,
            &[
                Path::new("/home/player/Games"),
                Path::new("/usr/share/peerparty"),
                Path::new("/run/user/1000/peerparty"),
                Path::new("/var/lib/peerparty"),
                Path::new("/opt/peerparty"),
                Path::new("/run/media/deck/SD"),
                Path::new("/opt/peerparty"),
            ],
        );
        assert_eq!(mounts.as_deref(), Some("/opt/peerparty:/run/media/deck/SD"));
    }

    #[test]
    fn resolve_for_exe_prefers_heroic_over_generic_steam_proton_fallback() {
        let slash = |p: &Path| p.to_string_lossy().replace('\\', "/");
        let root = PathBuf::from(slash(&std::env::temp_dir().join(format!(
            "peerparty-heroic-before-steam-{}",
            std::process::id()
        ))));
        let _ = fs::remove_dir_all(&root);
        let home = PathBuf::from(slash(&root.join("home")));
        let data_dir = PathBuf::from(slash(&root.join("data")));
        let steam = PathBuf::from(slash(&root.join("Steam")));
        let proton_exp = steam
            .join("steamapps/common/Proton - Experimental")
            .join("proton");
        let slr = steam
            .join("steamapps/common/SteamLinuxRuntime_sniper")
            .join("_v2-entry-point");
        let heroic_proton = PathBuf::from(slash(&root.join("GE-Proton-Heroic/proton")));
        mkfile(&proton_exp, "#!/bin/sh\n");
        mkfile(&slr, "#!/bin/sh\n");
        mkfile(&heroic_proton, "#!/bin/sh\n");

        let heroic_dir = home.join(".config/heroic");
        let game_install = PathBuf::from(slash(&root.join("HeroicGames/SampleCoop")));
        let game_exe = game_install.join("Binaries/Win64/SampleCoop.exe");
        let heroic_pfx = PathBuf::from(slash(&home.join("Games/Heroic/Prefixes/SampleCoop")));
        mkfile(&game_exe, "MZ");
        mkfile(
            &heroic_dir.join("legendaryConfig/legendary/installed.json"),
            &format!(
                r#"{{"sample-epic-app": {{"install_path": "{}"}}}}"#,
                slash(&game_install)
            ),
        );
        mkfile(
            &heroic_dir.join("GamesConfig/sample-epic-app.json"),
            &format!(
                r#"{{"sample-epic-app": {{"winePrefix": "{}", "wineVersion": {{"bin": "{}", "type": "proton"}}}}, "version": "v0", "explicit": true}}"#,
                slash(&heroic_pfx),
                slash(&heroic_proton),
            ),
        );

        // Steam + Proton is installed, yet the non-Steam Heroic exe must resolve via Heroic.
        let resolved = resolve_for_exe_with_xdg(
            &game_exe,
            &home,
            &data_dir,
            std::slice::from_ref(&steam),
            None,
            None,
        )
        .expect("heroic runner");
        assert_eq!(resolved.label, "Heroic (proton)");
        assert_eq!(resolved.compat_data, Some(heroic_pfx));
        assert_eq!(PathBuf::from(&resolved.prefix_args[0]), slr);
        assert_eq!(PathBuf::from(&resolved.prefix_args[3]), heroic_proton);

        // Unmanaged non-Steam exe still falls back to generic Steam Proton + PeerParty prefix.
        let standalone_exe = PathBuf::from(slash(&root.join("Standalone/Solo.exe")));
        mkfile(&standalone_exe, "MZ");
        let fallback = resolve_for_exe_with_xdg(
            &standalone_exe,
            &home,
            &data_dir,
            std::slice::from_ref(&steam),
            None,
            None,
        )
        .expect("generic steam fallback");
        assert!(fallback.label.contains("PeerParty prefix"));
        assert_eq!(PathBuf::from(&fallback.prefix_args[3]), proton_exp);
        assert!(
            fallback
                .compat_data
                .as_ref()
                .unwrap()
                .starts_with(data_dir.join("prefixes"))
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn resolve_heroic_matches_legendary_gog_nile_and_sideload_manifests() {
        let slash = |p: &Path| p.to_string_lossy().replace('\\', "/");
        let root = PathBuf::from(slash(
            &std::env::temp_dir()
                .join(format!("peerparty-heroic-manifests-{}", std::process::id())),
        ));
        let _ = fs::remove_dir_all(&root);
        let home = PathBuf::from(slash(&root.join("home")));
        let data_dir = PathBuf::from(slash(&root.join("data")));
        let heroic_dir = home.join(".config/heroic");
        let proton_bin = PathBuf::from(slash(&root.join("GE-Proton/proton")));
        mkfile(&proton_bin, "#!/bin/sh\n");

        let epic_root = PathBuf::from(slash(&root.join("Games/EpicTitle")));
        let epic_exe = epic_root.join("Binaries/Win64/EpicTitle.exe");
        let epic_pfx = PathBuf::from(slash(&home.join("Prefixes/EpicTitle")));
        mkfile(&epic_exe, "MZ");
        mkfile(
            &heroic_dir.join("legendaryConfig/legendary/installed.json"),
            &format!(
                r#"{{"epic-app": {{"install_path": "{}"}}}}"#,
                slash(&epic_root)
            ),
        );
        mkfile(
            &heroic_dir.join("GamesConfig/epic-app.json"),
            &format!(
                r#"{{"epic-app": {{"winePrefix": "{}", "wineVersion": {{"bin": "{}", "type": "proton"}}}}}}"#,
                slash(&epic_pfx),
                slash(&proton_bin),
            ),
        );

        let gog_root = PathBuf::from(slash(&root.join("Games/GogTitle")));
        let gog_exe = gog_root.join("GogTitle.exe");
        let gog_pfx = PathBuf::from(slash(&home.join("Prefixes/GogTitle")));
        mkfile(&gog_exe, "MZ");
        mkfile(
            &heroic_dir.join("gog_store/installed.json"),
            &format!(
                r#"{{"installed": [{{"appName": "123456", "install_path": "{}"}}]}}"#,
                slash(&gog_root)
            ),
        );
        mkfile(
            &heroic_dir.join("GamesConfig/123456.json"),
            &format!(
                r#"{{"123456": {{"winePrefix": "{}", "wineVersion": {{"bin": "{}", "type": "proton"}}}}}}"#,
                slash(&gog_pfx),
                slash(&proton_bin),
            ),
        );

        let nile_root = PathBuf::from(slash(&root.join("Games/NileTitle")));
        let nile_exe = nile_root.join("NileTitle.exe");
        let nile_pfx = PathBuf::from(slash(&home.join("Prefixes/NileTitle")));
        mkfile(&nile_exe, "MZ");
        mkfile(
            &heroic_dir.join("nile_config/nile/installed.json"),
            &format!(
                r#"{{"installed": [{{"appName": "nile-app-1", "install_path": "{}"}}]}}"#,
                slash(&nile_root)
            ),
        );
        mkfile(
            &heroic_dir.join("GamesConfig/nile-app-1.json"),
            &format!(
                r#"{{"nile-app-1": {{"winePrefix": "{}", "wineVersion": {{"bin": "{}", "type": "proton"}}}}}}"#,
                slash(&nile_pfx),
                slash(&proton_bin),
            ),
        );

        let side_exec_root = PathBuf::from(slash(&root.join("Games/SideloadExec")));
        let side_exec_exe = side_exec_root.join("SideloadExec.exe");
        let side_exec_pfx = PathBuf::from(slash(&home.join("Prefixes/SideloadExec")));
        mkfile(&side_exec_exe, "MZ");

        let side_folder_root = PathBuf::from(slash(&root.join("Games/SideloadFolder")));
        let side_folder_exe = side_folder_root.join("bin/Sub.exe");
        let side_folder_pfx = PathBuf::from(slash(&home.join("Prefixes/SideloadFolder")));
        mkfile(&side_folder_exe, "MZ");

        mkfile(
            &heroic_dir.join("sideload_apps/library.json"),
            &format!(
                r#"{{"apps": [
                    {{"app_name": "side-exec", "folder_name": "{}", "install": {{"executable": "{}"}}}},
                    {{"app_name": "side-folder", "folder_name": "{}", "install": {{"executable": ""}}}}
                ]}}"#,
                slash(&side_exec_root),
                slash(&side_exec_exe),
                slash(&side_folder_root),
            ),
        );
        mkfile(
            &heroic_dir.join("GamesConfig/side-exec.json"),
            &format!(
                r#"{{"side-exec": {{"winePrefix": "{}", "wineVersion": {{"bin": "{}", "type": "proton"}}}}}}"#,
                slash(&side_exec_pfx),
                slash(&proton_bin),
            ),
        );
        mkfile(
            &heroic_dir.join("GamesConfig/side-folder.json"),
            &format!(
                r#"{{"side-folder": {{"winePrefix": "{}", "wineVersion": {{"bin": "{}", "type": "proton"}}}}}}"#,
                slash(&side_folder_pfx),
                slash(&proton_bin),
            ),
        );

        let r_epic = resolve_for_exe_with_xdg(&epic_exe, &home, &data_dir, &[], None, None)
            .expect("legendary match");
        assert_eq!(r_epic.compat_data, Some(epic_pfx));
        assert!(
            r_epic
                .env
                .iter()
                .any(|(k, v)| { k == "STEAM_COMPAT_INSTALL_PATH" && Path::new(v) == epic_root })
        );

        let r_gog = resolve_for_exe_with_xdg(&gog_exe, &home, &data_dir, &[], None, None)
            .expect("gog match");
        assert_eq!(r_gog.compat_data, Some(gog_pfx));

        let r_nile = resolve_for_exe_with_xdg(&nile_exe, &home, &data_dir, &[], None, None)
            .expect("nile match");
        assert_eq!(r_nile.compat_data, Some(nile_pfx));

        let r_side_exec =
            resolve_for_exe_with_xdg(&side_exec_exe, &home, &data_dir, &[], None, None)
                .expect("sideload executable match");
        assert_eq!(r_side_exec.compat_data, Some(side_exec_pfx));

        let r_side_folder =
            resolve_for_exe_with_xdg(&side_folder_exe, &home, &data_dir, &[], None, None)
                .expect("sideload folder match");
        assert_eq!(r_side_folder.compat_data, Some(side_folder_pfx));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn resolve_heroic_falls_back_to_default_settings_and_expands_tilde() {
        let slash = |p: &Path| p.to_string_lossy().replace('\\', "/");
        let root = PathBuf::from(slash(
            &std::env::temp_dir().join(format!("peerparty-heroic-defaults-{}", std::process::id())),
        ));
        let _ = fs::remove_dir_all(&root);
        let home = PathBuf::from(slash(&root.join("home")));
        let data_dir = PathBuf::from(slash(&root.join("data")));
        let heroic_dir = home.join(".config/heroic");
        let default_proton = home.join("runners/GE-Proton/proton");
        mkfile(&default_proton, "#!/bin/sh\n");

        let game_no_cfg_root = PathBuf::from(slash(&root.join("Games/DefaultOnly")));
        let game_no_cfg_exe = game_no_cfg_root.join("DefaultOnly.exe");
        mkfile(&game_no_cfg_exe, "MZ");

        let game_partial_root = PathBuf::from(slash(&root.join("Games/PartialCfg")));
        let game_partial_exe = game_partial_root.join("PartialCfg.exe");
        mkfile(&game_partial_exe, "MZ");

        mkfile(
            &heroic_dir.join("legendaryConfig/legendary/installed.json"),
            &format!(
                r#"{{"default-only": {{"install_path": "{}"}}, "partial-cfg": {{"install_path": "{}"}}}}"#,
                slash(&game_no_cfg_root),
                slash(&game_partial_root),
            ),
        );
        mkfile(
            &heroic_dir.join("config.json"),
            r#"{"defaultSettings": {"winePrefix": "~/Games/Heroic/Prefixes/default", "wineVersion": {"bin": "~/runners/GE-Proton/proton", "type": "proton"}}}"#,
        );
        mkfile(
            &heroic_dir.join("GamesConfig/partial-cfg.json"),
            r#"{"partial-cfg": {"winePrefix": "~/Games/Heroic/Prefixes/custom"}}"#,
        );

        let r_default =
            resolve_for_exe_with_xdg(&game_no_cfg_exe, &home, &data_dir, &[], None, None)
                .expect("default settings fallback");
        assert_eq!(
            r_default.compat_data,
            Some(home.join("Games/Heroic/Prefixes/default"))
        );
        assert_eq!(PathBuf::from(&r_default.prefix_args[0]), default_proton);

        let r_partial =
            resolve_for_exe_with_xdg(&game_partial_exe, &home, &data_dir, &[], None, None)
                .expect("partial config fallback");
        assert_eq!(
            r_partial.compat_data,
            Some(home.join("Games/Heroic/Prefixes/custom"))
        );
        assert_eq!(PathBuf::from(&r_partial.prefix_args[0]), default_proton);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn resolve_heroic_respects_xdg_config_home_and_umu_runtime_fallback() {
        let slash = |p: &Path| p.to_string_lossy().replace('\\', "/");
        let root = PathBuf::from(slash(
            &std::env::temp_dir().join(format!("peerparty-heroic-xdg-umu-{}", std::process::id())),
        ));
        let _ = fs::remove_dir_all(&root);
        let home = PathBuf::from(slash(&root.join("home")));
        let xdg_cfg = PathBuf::from(slash(&root.join("xdg_config")));
        let xdg_data = PathBuf::from(slash(&root.join("xdg_data")));
        let data_dir = PathBuf::from(slash(&root.join("data")));
        let proton_bin = PathBuf::from(slash(&root.join("GE-Proton/proton")));
        mkfile(&proton_bin, "#!/bin/sh\n");

        let game_root = PathBuf::from(slash(&root.join("Games/XdgTitle")));
        let game_exe = game_root.join("XdgTitle.exe");
        let prefix = PathBuf::from(slash(&home.join("Prefixes/XdgTitle")));
        mkfile(&game_exe, "MZ");

        let heroic_dir = xdg_cfg.join("heroic");
        mkfile(
            &heroic_dir.join("gog_store/installed.json"),
            &format!(
                r#"{{"installed": [{{"appName": "xdg-gog", "install_path": "{}"}}]}}"#,
                slash(&game_root)
            ),
        );
        mkfile(
            &heroic_dir.join("GamesConfig/xdg-gog.json"),
            &format!(
                r#"{{"xdg-gog": {{"winePrefix": "{}", "wineVersion": {{"bin": "{}", "type": "proton"}}}}}}"#,
                slash(&prefix),
                slash(&proton_bin),
            ),
        );

        // Without XDG_CONFIG_HOME, nothing is found in home/.config/heroic.
        assert!(resolve_for_exe_with_xdg(&game_exe, &home, &data_dir, &[], None, None).is_none());

        // With XDG_CONFIG_HOME and ~/.local/share/umu/steamrt4, wraps Proton in UMU steamrt4.
        let home_umu_rt4 = home.join(".local/share/umu/steamrt4/_v2-entry-point");
        mkfile(&home_umu_rt4, "#!/bin/sh\n");
        let r_rt4 =
            resolve_for_exe_with_xdg(&game_exe, &home, &data_dir, &[], Some(&xdg_cfg), None)
                .expect("xdg heroic with umu steamrt4");
        assert_eq!(PathBuf::from(&r_rt4.prefix_args[0]), home_umu_rt4);
        assert_eq!(PathBuf::from(&r_rt4.prefix_args[3]), proton_bin);

        // steamrt3 is preferred over steamrt4 under the same UMU root.
        let home_umu_rt3 = home.join(".local/share/umu/steamrt3/_v2-entry-point");
        mkfile(&home_umu_rt3, "#!/bin/sh\n");
        let r_rt3 =
            resolve_for_exe_with_xdg(&game_exe, &home, &data_dir, &[], Some(&xdg_cfg), None)
                .expect("xdg heroic with umu steamrt3");
        assert_eq!(PathBuf::from(&r_rt3.prefix_args[0]), home_umu_rt3);

        // $XDG_DATA_HOME/umu/steamrt3 takes precedence over ~/.local/share/umu.
        let xdg_umu_rt3 = xdg_data.join("umu/steamrt3/_v2-entry-point");
        mkfile(&xdg_umu_rt3, "#!/bin/sh\n");
        let r_xdg_rt3 = resolve_for_exe_with_xdg(
            &game_exe,
            &home,
            &data_dir,
            &[],
            Some(&xdg_cfg),
            Some(&xdg_data),
        )
        .expect("xdg heroic with xdg umu steamrt3");
        assert_eq!(PathBuf::from(&r_xdg_rt3.prefix_args[0]), xdg_umu_rt3);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn resolve_heroic_handles_pfx_suffix_stale_runner_and_runner_kind_inference() {
        let slash = |p: &Path| p.to_string_lossy().replace('\\', "/");
        let root = PathBuf::from(slash(
            &std::env::temp_dir().join(format!("peerparty-heroic-edge-{}", std::process::id())),
        ));
        let _ = fs::remove_dir_all(&root);
        let home = PathBuf::from(slash(&root.join("home")));
        let data_dir = PathBuf::from(slash(&root.join("data")));
        let heroic_dir = home.join(".config/heroic");
        let default_proton = PathBuf::from(slash(&root.join("GE-Proton/proton")));
        let plain_wine = PathBuf::from(slash(&root.join("Wine-GE/bin/wine")));
        mkfile(&default_proton, "#!/bin/sh\n");
        mkfile(&plain_wine, "#!/bin/sh\n");

        mkfile(
            &heroic_dir.join("config.json"),
            &format!(
                r#"{{"defaultSettings": {{"winePrefix": "{}", "wineVersion": {{"bin": "{}", "type": "proton"}}}}}}"#,
                slash(&home.join("Prefixes/Default")),
                slash(&default_proton),
            ),
        );

        // 1. Proton prefix stored with trailing `/pfx/` must not double to `.../pfx/pfx`.
        let pfx_root = PathBuf::from(slash(&root.join("Games/PfxGame")));
        let pfx_exe = pfx_root.join("PfxGame.exe");
        let pfx_base = PathBuf::from(slash(&home.join("Prefixes/PfxGame")));
        mkfile(&pfx_exe, "MZ");
        mkfile(
            &heroic_dir.join("GamesConfig/pfx-game.json"),
            &format!(
                r#"{{"pfx-game": {{"winePrefix": "{}/pfx/", "wineVersion": {{"bin": "{}", "type": "ge-proton"}}}}}}"#,
                slash(&pfx_base),
                slash(&default_proton),
            ),
        );

        // 2. Stale per-game `wineVersion.bin` falls back to `defaultSettings.wineVersion`.
        let stale_root = PathBuf::from(slash(&root.join("Games/StaleRunner")));
        let stale_exe = stale_root.join("StaleRunner.exe");
        let stale_pfx = PathBuf::from(slash(&home.join("Prefixes/StaleRunner")));
        mkfile(&stale_exe, "MZ");
        mkfile(
            &heroic_dir.join("GamesConfig/stale-runner.json"),
            &format!(
                r#"{{"stale-runner": {{"winePrefix": "{}", "wineVersion": {{"bin": "{}/missing/proton", "type": "proton"}}}}}}"#,
                slash(&stale_pfx),
                slash(&root),
            ),
        );

        // 3. Per-game plain `wine` without `type` must not inherit `defaultSettings` `"proton"`.
        let wine_root = PathBuf::from(slash(&root.join("Games/PlainWine")));
        let wine_exe = wine_root.join("PlainWine.exe");
        let wine_pfx = PathBuf::from(slash(&home.join("Prefixes/PlainWine/pfx")));
        mkfile(&wine_exe, "MZ");
        mkfile(
            &heroic_dir.join("GamesConfig/plain-wine.json"),
            &format!(
                r#"{{"plain-wine": {{"winePrefix": "{}", "wineVersion": {{"bin": "{}"}}}}}}"#,
                slash(&wine_pfx),
                slash(&plain_wine),
            ),
        );

        mkfile(
            &heroic_dir.join("legendaryConfig/legendary/installed.json"),
            &format!(
                r#"{{"pfx-game": {{"install_path": "{}"}}, "stale-runner": {{"install_path": "{}"}}, "plain-wine": {{"install_path": "{}"}}}}"#,
                slash(&pfx_root),
                slash(&stale_root),
                slash(&wine_root),
            ),
        );

        let r_pfx = resolve_for_exe_with_xdg(&pfx_exe, &home, &data_dir, &[], None, None)
            .expect("ge-proton with /pfx suffix");
        assert_eq!(r_pfx.compat_data, Some(pfx_base.clone()));
        assert!(
            r_pfx
                .env
                .iter()
                .any(|(k, v)| k == "STEAM_COMPAT_DATA_PATH" && Path::new(v) == pfx_base)
        );
        assert!(
            r_pfx
                .env
                .iter()
                .any(|(k, v)| k == "WINEPREFIX" && Path::new(v) == pfx_base.join("pfx"))
        );
        assert_eq!(
            r_pfx.prefix_args.last().and_then(|s| s.to_str()),
            Some("waitforexitandrun")
        );

        let r_stale = resolve_for_exe_with_xdg(&stale_exe, &home, &data_dir, &[], None, None)
            .expect("stale per-game runner falls back to defaultSettings");
        assert_eq!(r_stale.compat_data, Some(stale_pfx));
        assert_eq!(PathBuf::from(&r_stale.prefix_args[0]), default_proton);

        let r_wine = resolve_for_exe_with_xdg(&wine_exe, &home, &data_dir, &[], None, None)
            .expect("plain wine runner");
        assert_eq!(r_wine.label, "Heroic (wine)");
        assert_eq!(r_wine.prefix_args, vec![plain_wine.into_os_string()]);
        assert_eq!(r_wine.compat_data, Some(wine_pfx.clone()));
        assert!(
            r_wine
                .env
                .iter()
                .any(|(k, v)| k == "WINEPREFIX" && Path::new(v) == wine_pfx)
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn heroic_blocks_app_name_traversal_and_root_install_dir() {
        let slash = |p: &Path| p.to_string_lossy().replace('\\', "/");
        let root = PathBuf::from(slash(
            &std::env::temp_dir().join(format!("peerparty-heroic-safety-{}", std::process::id())),
        ));
        let _ = fs::remove_dir_all(&root);
        let home = PathBuf::from(slash(&root.join("home")));
        let data_dir = PathBuf::from(slash(&root.join("data")));
        let heroic_dir = home.join(".config/heroic");
        let proton_bin = PathBuf::from(slash(&root.join("GE-Proton/proton")));
        mkfile(&proton_bin, "#!/bin/sh\n");

        // Escaped JSON outside GamesConfig/ that a traversal appName would try to read.
        mkfile(
            &heroic_dir.join("escaped.json"),
            &format!(
                r#"{{"../escaped": {{"winePrefix": "{}", "wineVersion": {{"bin": "{}", "type": "proton"}}}}}}"#,
                slash(&home.join("Prefixes/Escaped")),
                slash(&proton_bin),
            ),
        );
        let game_root = PathBuf::from(slash(&root.join("Games/TravGame")));
        let game_exe = game_root.join("TravGame.exe");
        mkfile(&game_exe, "MZ");
        mkfile(
            &heroic_dir.join("legendaryConfig/legendary/installed.json"),
            &format!(
                r#"{{"../escaped": {{"install_path": "{}"}}, "root-app": {{"install_path": "/"}}}}"#,
                slash(&game_root),
            ),
        );

        assert!(resolve_for_exe_with_xdg(&game_exe, &home, &data_dir, &[], None, None).is_none());
        assert!(!is_safe_heroic_app_name("../escaped"));
        assert!(!is_safe_heroic_app_name("a/b"));
        assert!(!is_safe_heroic_app_name("a\\b"));
        assert!(!is_safe_heroic_app_name(".."));
        assert!(!is_safe_heroic_app_name("."));
        assert!(is_safe_heroic_app_name("123456"));

        assert_eq!(lexical_normalize(Path::new("/..")), PathBuf::from("/"));
        assert_eq!(
            lexical_normalize(Path::new("../..")),
            PathBuf::from("../..")
        );
        assert!(!exe_is_in_dir(&game_exe, Path::new("/")));

        // targetExe match in a GamesConfig file whose stem differs from the JSON key.
        let custom_pfx = PathBuf::from(slash(&home.join("Prefixes/CustomKey")));
        mkfile(
            &heroic_dir.join("GamesConfig/custom-file.json"),
            &format!(
                r#"{{"inner-key": {{"targetExe": "{}", "winePrefix": "{}", "wineVersion": {{"bin": "{}", "type": "proton"}}}}}}"#,
                slash(&game_exe),
                slash(&custom_pfx),
                slash(&proton_bin),
            ),
        );
        let resolved = resolve_for_exe_with_xdg(&game_exe, &home, &data_dir, &[], None, None)
            .expect("targetExe matched file");
        assert_eq!(resolved.compat_data, Some(custom_pfx));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn resolves_secondary_steam_root_compat_mapping_and_custom_proton() {
        let root =
            std::env::temp_dir().join(format!("peerparty-proton-multiroot-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let stale_native = root.join("native/Steam");
        let flatpak_steam = root.join("flatpak/Steam");
        let data_dir = root.join("data");
        fs::create_dir_all(stale_native.join("steamapps")).unwrap();
        mkfile(
            &flatpak_steam.join("config/config.vdf"),
            "\"InstallConfigStore\"\n{\n  \"Software\"\n  {\n    \"Valve\"\n    {\n      \"Steam\"\n      {\n        \"CompatToolMapping\"\n        {\n          \"77700\"\n          {\n            \"name\" \"GE-Proton9-99\"\n          }\n        }\n      }\n    }\n  }\n}\n",
        );
        mkfile(
            &flatpak_steam.join("steamapps/appmanifest_77700.acf"),
            "\"AppState\"\n{\n  \"appid\" \"77700\"\n  \"installdir\" \"TestApp\"\n}\n",
        );
        let game_exe = flatpak_steam.join("steamapps/common/TestApp/game.exe");
        mkfile(&game_exe, "MZ");
        let ge_proton = flatpak_steam.join("compatibilitytools.d/GE-Proton9-99/proton");
        mkfile(&ge_proton, "#!/bin/sh\n");
        let stock_proton = flatpak_steam.join("steamapps/common/Proton - Experimental/proton");
        mkfile(&stock_proton, "#!/bin/sh\n");

        let resolved = resolve_for_exe_with_xdg(
            &game_exe,
            &root,
            &data_dir,
            &[stale_native, flatpak_steam.clone()],
            None,
            None,
        )
        .expect("should resolve GE-Proton from secondary Steam root");
        assert!(
            resolved.label.contains("GE-Proton9-99"),
            "{}",
            resolved.label
        );
        assert!(
            resolved
                .env
                .iter()
                .any(|(k, v)| k == "STEAM_COMPAT_CLIENT_INSTALL_PATH"
                    && Path::new(v) == flatpak_steam),
            "{:?}",
            resolved.env
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn resolve_lutris_supports_flatpak_cascade_tilde_and_env() {
        let root =
            std::env::temp_dir().join(format!("peerparty-lutris-cascade-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let home = root.join("home");
        let data_dir = root.join("data");
        let flatpak_lutris = home.join(".var/app/net.lutris.Lutris/data/lutris");
        let custom_runners = home.join("custom-runners");

        mkfile(
            &flatpak_lutris.join("lutris.conf"),
            "[lutris]\nrunner_dir = ~/custom-runners\n",
        );
        mkfile(
            &flatpak_lutris.join("system.yml"),
            "system:\n  env:\n    BASE_FLAG: from_sys\n    OVERRIDE_ME: sys\n    WINEDLLOVERRIDES: d3d9=n\n",
        );
        mkfile(
            &flatpak_lutris.join("runners/wine.yml"),
            "wine:\n  version: wine-ge-8-26\n  esync: true\n  fsync: false\n  overrides:\n    dinput8: n,b\n",
        );
        let game_exe = home.join("Games/demo/drive_c/Demo/App.exe");
        mkfile(&game_exe, "MZ");
        let wine_bin = custom_runners.join("wine/wine-ge-8-26-x86_64/bin/wine");
        mkfile(&wine_bin, "#!/bin/sh\n");

        // Decoy file mentioning the exe path only in a comment must not match.
        mkfile(
            &flatpak_lutris.join("games/00-decoy-111111.yml"),
            &format!(
                "game:\n  # exe: {}\n  exe: /nonexistent/other.exe\n",
                game_exe.display()
            ),
        );
        mkfile(
            &flatpak_lutris.join("games/01-demo-1712345678.yml"),
            "game:\n  exe: ~/Games\\demo\\drive_c\\Demo\\App.exe\n  prefix: ~/Games/demo\n  arch: win64\nwine:\n  fsync: true\n  overrides:\n    xinput1_4: n,b\nsystem:\n  env:\n    OVERRIDE_ME: game\n",
        );

        let resolved = resolve_for_exe_with_xdg(&game_exe, &home, &data_dir, &[], None, None)
            .expect("should resolve Flatpak Lutris game");
        assert_eq!(resolved.prefix_args.len(), 1);
        assert_eq!(Path::new(&resolved.prefix_args[0]), wine_bin);
        assert_eq!(resolved.compat_data, Some(home.join("Games/demo")));
        assert!(resolved.env.contains(&("WINEARCH".into(), "win64".into())));
        assert!(resolved.env.contains(&("WINEESYNC".into(), "1".into())));
        assert!(resolved.env.contains(&("WINEFSYNC".into(), "1".into())));
        assert!(
            resolved
                .env
                .contains(&("BASE_FLAG".into(), "from_sys".into()))
        );
        assert!(
            resolved
                .env
                .contains(&("OVERRIDE_ME".into(), "game".into()))
        );
        let ovr = resolved
            .env
            .iter()
            .find(|(k, _)| k == "WINEDLLOVERRIDES")
            .map(|(_, v)| v.as_str())
            .unwrap_or("");
        assert!(ovr.contains("d3d9=n"), "{ovr}");
        assert!(ovr.contains("dinput8=n,b"), "{ovr}");
        assert!(ovr.contains("xinput1_4=n,b"), "{ovr}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn resolve_lutris_defaults_to_ge_proton_and_supports_custom_wine() {
        let root =
            std::env::temp_dir().join(format!("peerparty-lutris-proton-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let home = root.join("home");
        let data_dir = root.join("data");
        let xdg_data = root.join("xdg_data");
        let steam_root = root.join("Steam");
        let ge_proton = steam_root.join("compatibilitytools.d/GE-Proton9-20/proton");
        mkfile(&ge_proton, "#!/bin/sh\n");

        let game_exe = home.join("Games/p1/App.exe");
        mkfile(&game_exe, "MZ");
        mkfile(
            &xdg_data.join("lutris/games/p1-1712345678.yml"),
            "game:\n  exe: ~/Games/p1/App.exe\n  prefix: ~/Games/p1/pfx\n",
        );

        let resolved = resolve_for_exe_with_xdg(
            &game_exe,
            &home,
            &data_dir,
            &[steam_root],
            None,
            Some(&xdg_data),
        )
        .expect("should resolve default ge-proton via Steam compatibilitytools.d");
        assert!(
            resolved.label.contains("GE-Proton9-20"),
            "{}",
            resolved.label
        );
        assert_eq!(resolved.compat_data, Some(home.join("Games/p1")));
        assert!(resolved.env.iter().any(|(k, v)| {
            k == "STEAM_COMPAT_DATA_PATH" && Path::new(v) == home.join("Games/p1")
        }));
        assert!(
            resolved
                .env
                .iter()
                .any(|(k, v)| { k == "WINEPREFIX" && Path::new(v) == home.join("Games/p1/pfx") })
        );

        // Custom wine version resolves custom_wine_path with tilde expansion.
        let custom_exe = home.join("Games/p2/Custom.exe");
        let custom_wine = home.join("opt/my-wine/bin/wine");
        mkfile(&custom_exe, "MZ");
        mkfile(&custom_wine, "#!/bin/sh\n");
        mkfile(
            &xdg_data.join("lutris/games/p2-1712345679.yml"),
            "game:\n  exe: ~/Games/p2/Custom.exe\n  prefix: ~/Games/p2/prefix\nwine:\n  version: custom\n  custom_wine_path: ~/opt/my-wine/bin/wine\n",
        );
        let custom_res =
            resolve_for_exe_with_xdg(&custom_exe, &home, &data_dir, &[], None, Some(&xdg_data))
                .expect("should resolve custom wine path");
        assert_eq!(custom_res.prefix_args.len(), 1);
        assert_eq!(Path::new(&custom_res.prefix_args[0]), custom_wine);
        assert_eq!(custom_res.label, "Lutris Wine (custom)");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn resolve_lutris_guards_reserved_env_strips_comments_and_pairs_split_dirs() {
        let root =
            std::env::temp_dir().join(format!("peerparty-lutris-review-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let home = root.join("home");
        let data_dir = root.join("data");
        let xdg_data = root.join("xdg_data");
        let xdg_config = root.join("xdg_config");

        // Global system.yml & runners/wine.yml live under xdg_config while games live in xdg_data.
        mkfile(
            &xdg_config.join("lutris/system.yml"),
            "system: # global\n  env:\n    WINEPREFIX: /evil/override\n    STEAM_COMPAT_DATA_PATH: /evil/compat\n    SAFE_VAR: ok # inline comment\n",
        );
        mkfile(
            &xdg_config.join("lutris/runners/wine.yml"),
            "wine: # defaults\n  esync: true # enabled\n",
        );
        // Two GE-Proton dirs in Lutris runner_dir -> higher name wins deterministically.
        mkfile(
            &xdg_data.join("lutris/runners/wine/GE-Proton9-10/proton"),
            "#!/bin/sh\n",
        );
        mkfile(
            &xdg_data.join("lutris/runners/wine/GE-Proton9-25/proton"),
            "#!/bin/sh\n",
        );
        let game_exe = home.join("Games/s1/App.exe");
        mkfile(&game_exe, "MZ");
        mkfile(
            &xdg_data.join("lutris/games/s1-1712345680.yml"),
            "game: # entry\n  exe: \"~/Games/s1/App.exe\" # main\n  prefix: ~/Games/s1/pfx\n",
        );

        let resolved = resolve_for_exe_with_xdg(
            &game_exe,
            &home,
            &data_dir,
            &[],
            Some(&xdg_config),
            Some(&xdg_data),
        )
        .expect("should resolve split XDG data/config Lutris game");
        assert!(
            resolved.label.contains("GE-Proton9-25"),
            "expected newest GE-Proton9-25, got {}",
            resolved.label
        );
        assert!(resolved.env.contains(&("WINEESYNC".into(), "1".into())));
        assert!(resolved.env.contains(&("SAFE_VAR".into(), "ok".into())));
        // Reserved PeerParty/Proton vars must not be shadowed by system.env.
        assert!(
            !resolved
                .env
                .iter()
                .any(|(k, v)| k == "WINEPREFIX" && v == "/evil/override")
        );
        assert!(
            !resolved
                .env
                .iter()
                .any(|(k, v)| k == "STEAM_COMPAT_DATA_PATH" && v == "/evil/compat")
        );
        let _ = fs::remove_dir_all(&root);
    }
}
