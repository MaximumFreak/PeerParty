//! Heroic Games Launcher (Legendary, GOG, Nile, Sideload) runner resolution.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use super::{
    ResolvedRunner, compat_mounts_for_paths, exe_is_in_dir, expand_tilde, find_linux_runtime,
    has_normal_component, join_library_paths, lexical_normalize, path_matches_exe, prefix_slug,
};

pub(super) fn is_safe_heroic_app_name(app_name: &str) -> bool {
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

pub(super) fn proton_compat_root(prefix: &Path) -> PathBuf {
    let norm = lexical_normalize(prefix);
    if norm.file_name().is_some_and(|n| n == "pfx")
        && let Some(parent) = norm.parent()
        && has_normal_component(parent)
    {
        return parent.to_path_buf();
    }
    norm
}

pub(super) fn resolve_heroic(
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
