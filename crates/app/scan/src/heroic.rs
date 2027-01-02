//! Cross-platform Heroic Games Launcher library discovery (Epic/Legendary, GOG,
//! Amazon/Nile, and sideloaded Windows games), plus canonical title lookup from
//! `store_cache/` and `targetExe` overrides from `GamesConfig/<appName>.json`.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::mainexe;
use crate::scan::{Game, Source, clean_name};
use peerparty_rt::store::key_of;

/// One installed Heroic game entry before executable resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    /// Store or Heroic app identifier, if present in the manifest.
    pub app_name: Option<String>,
    /// Display title of the game.
    pub title: String,
    /// Installation directory of the game.
    pub dir: PathBuf,
    /// The program, relative to `dir` or absolute (may be empty: found by mainexe.rs then).
    pub exe: String,
}

/// Tracks already-emitted executables and game folders so multiple Heroic config
/// roots, store manifests, and folder fallbacks never emit duplicate games.
#[derive(Default)]
pub struct Seen {
    exes: HashSet<String>,
    dir_set: HashSet<PathBuf>,
    ancestors: HashSet<PathBuf>,
}

impl Seen {
    /// Returns `true` if `exe` (or its canonical target) was already recorded.
    pub fn has_exe(&self, exe: &Path) -> bool {
        crate::scan::has_path(&self.exes, exe)
    }

    /// Records `exe` (and its canonical target, if different) as seen.
    pub fn record_exe(&mut self, exe: &Path) {
        self.exes.insert(key_of(exe));
        if let Ok(real) = fs::canonicalize(exe)
            && real != exe
        {
            self.exes.insert(key_of(&real));
        }
    }

    /// Records `dir` (canonicalized when possible) as a seen game folder.
    pub fn record_dir(&mut self, dir: &Path) {
        let key = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
        self.record_canon_dir(key);
    }

    /// Records an already-canonicalized game folder without calling `fs::canonicalize()`.
    pub fn record_canon_dir(&mut self, canon: PathBuf) {
        if self.dir_set.insert(canon.clone()) {
            for anc in canon.ancestors().skip(1) {
                if !self.ancestors.insert(anc.to_path_buf()) {
                    break;
                }
            }
        }
    }

    /// Returns `true` if the already-canonicalized path `canon` or any subdirectory
    /// beneath it was already recorded, without calling `fs::canonicalize()`.
    pub fn has_canon_dir_or_child(&self, canon: &Path) -> bool {
        self.dir_set.contains(canon) || self.ancestors.contains(canon)
    }

    /// Returns `true` if `dir` or any subdirectory beneath it was already recorded.
    pub fn has_dir_or_child(&self, dir: &Path) -> bool {
        if self.dir_set.is_empty() {
            return false;
        }
        if self.has_canon_dir_or_child(dir) {
            return true;
        }
        let Ok(real) = fs::canonicalize(dir) else {
            return false;
        };
        if real == dir {
            return false;
        }
        self.has_canon_dir_or_child(&real)
    }
}

/// Checks whether a manifest path string is absolute on either Unix or Windows.
fn is_abs_path_str(p: &str) -> bool {
    let win_drive = matches!(
        p.as_bytes(),
        [drive, b':', b'\\' | b'/', ..] if drive.is_ascii_alphabetic()
    );
    p.starts_with('/') || win_drive || Path::new(p).is_absolute()
}

fn safe_app_name(app_name: &str) -> bool {
    !app_name.is_empty()
        && !app_name.contains('/')
        && !app_name.contains('\\')
        && !app_name.contains(':')
        && !app_name.contains('\0')
        && app_name != "."
        && app_name != ".."
}

/// Expands a leading `~/` when a Unix home directory is provided.
pub fn expand_tilde(path: &str, home: Option<&Path>) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/")
        && let Some(h) = home
    {
        return h.join(rest);
    }
    PathBuf::from(path)
}

/// Extracts `app_name -> title` mappings from Heroic's `store_cache/gog_library.json`
/// (`{"games": [...]}`) or `store_cache/nile_library.json` (`{"library": [...]}`).
pub fn store_cache_titles(text: &str) -> HashMap<String, String> {
    store_cache_titles_inner(text, None)
}

/// Extracts `app_name -> title` mappings only for apps present in `needed`, avoiding
/// allocating catalog entries for uninstalled games.
pub fn store_cache_titles_for(text: &str, needed: &HashSet<&str>) -> HashMap<String, String> {
    if needed.is_empty() {
        return HashMap::new();
    }
    store_cache_titles_inner(text, Some(needed))
}

mod store_cache;
use store_cache::store_cache_titles_inner;

/// Reads the optional `targetExe` override for `app_name` from `GamesConfig/<appName>.json`.
pub fn game_config_target_exe(text: &str, app_name: &str) -> Option<String> {
    let v = serde_json::from_str::<serde_json::Value>(text).ok()?;
    let target = v
        .get(app_name)
        .and_then(|c| c.get("targetExe"))
        .or_else(|| v.get("targetExe"))
        .and_then(|t| t.as_str())
        .map(str::trim)?;
    (!target.is_empty()).then(|| target.to_string())
}

fn resolve_exe_path(raw: &str, game_dir: &Path, home: Option<&Path>) -> Option<PathBuf> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let expanded = expand_tilde(raw, home);
    let candidate = if expanded.is_absolute() {
        expanded
    } else {
        game_dir.join(expanded)
    };
    if candidate.is_file() {
        return Some(candidate);
    }
    if cfg!(unix) && raw.contains('\\') && !is_abs_path_str(raw) {
        let normalized = game_dir.join(raw.replace('\\', "/"));
        if normalized.is_file() {
            return Some(normalized);
        }
    }
    None
}

fn resolve_target_exe(
    heroic_dir: &Path,
    app_name: &str,
    game_dir: &Path,
    home: Option<&Path>,
) -> Option<PathBuf> {
    if !safe_app_name(app_name) {
        return None;
    }
    let cfg_path = heroic_dir
        .join("GamesConfig")
        .join(format!("{app_name}.json"));
    let text = crate::read_to_string_bounded(&cfg_path, crate::MAX_SCAN_FILE_BYTES).ok()?;
    let raw = game_config_target_exe(&text, app_name)?;
    resolve_exe_path(&raw, game_dir, home)
}

/// legendary's `installed.json`: `{ "<app>": { "app_name", "title", "install_path",
/// "executable", "is_dlc", ... } }`. DLC isn't a game of its own.
pub fn legendary_installed(text: &str) -> Vec<Installed> {
    let Ok(serde_json::Value::Object(apps)) = serde_json::from_str::<serde_json::Value>(text)
    else {
        return Vec::new();
    };
    let mut out: Vec<Installed> = apps
        .iter()
        .filter(|(_, a)| a.get("is_dlc").and_then(|v| v.as_bool()) != Some(true))
        .filter_map(|(key, a)| {
            let s = |k: &str| {
                a.get(k)
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .trim()
                    .to_string()
            };
            let (title, dir) = (s("title"), s("install_path"));
            if title.is_empty() || dir.is_empty() {
                return None;
            }
            let app_name = {
                let v = s("app_name");
                if !v.is_empty() {
                    Some(v)
                } else if !key.trim().is_empty() {
                    Some(key.trim().to_string())
                } else {
                    None
                }
            };
            Some(Installed {
                app_name,
                title,
                dir: PathBuf::from(dir),
                exe: s("executable"),
            })
        })
        .collect();
    out.sort_by(|a, b| a.title.cmp(&b.title));
    out
}

fn resolve_store_title(
    app_name: Option<&str>,
    dir: &Path,
    titles: &HashMap<String, String>,
) -> Option<String> {
    app_name
        .and_then(|id| titles.get(id))
        .filter(|t| !t.is_empty())
        .cloned()
        .or_else(|| dir.file_name().map(|n| clean_name(&n.to_string_lossy())))
        .filter(|t| !t.is_empty())
}

/// Heroic's `gog_store/installed.json`: `{ "installed": [ { "appName", "install_path",
/// "platform", ... } ] }`, Windows builds only (the ones PeerParty can start). Resolves
/// canonical titles from `store_cache/gog_library.json` when available, falling back to
/// the cleaned install folder name.
pub fn heroic_gog_installed(text: &str, titles: &HashMap<String, String>) -> Vec<Installed> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(text) else {
        return Vec::new();
    };
    let Some(list) = v.get("installed").and_then(|l| l.as_array()) else {
        return Vec::new();
    };
    list.iter()
        .filter(|g| g.get("is_dlc").and_then(|v| v.as_bool()) != Some(true))
        .filter(|g| {
            g.get("platform")
                .and_then(|p| p.as_str())
                .is_none_or(|p| p.eq_ignore_ascii_case("windows"))
        })
        .filter_map(|g| {
            let dir_str = g.get("install_path")?.as_str()?.trim();
            if dir_str.is_empty() {
                return None;
            }
            let dir = PathBuf::from(dir_str);
            let app_name = g
                .get("appName")
                .or_else(|| g.get("app_name"))
                .and_then(|a| a.as_str())
                .map(str::trim)
                .filter(|a| !a.is_empty())
                .map(str::to_string);
            let title = resolve_store_title(app_name.as_deref(), &dir, titles)?;
            Some(Installed {
                app_name,
                title,
                dir,
                exe: String::new(),
            })
        })
        .collect()
}

/// Heroic's `nile_config/nile/installed.json` (Amazon Games): `[ { "id", "path", ... } ]`.
/// Resolves canonical titles from `store_cache/nile_library.json` when available, falling
/// back to the cleaned install folder name.
pub fn heroic_nile_installed(text: &str, titles: &HashMap<String, String>) -> Vec<Installed> {
    let Ok(serde_json::Value::Array(list)) = serde_json::from_str::<serde_json::Value>(text) else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|g| {
            let dir_str = g.get("path")?.as_str()?.trim();
            if dir_str.is_empty() {
                return None;
            }
            let dir = PathBuf::from(dir_str);
            let app_name = g
                .get("id")
                .or_else(|| g.get("app_name"))
                .or_else(|| g.get("appName"))
                .and_then(|a| a.as_str())
                .map(str::trim)
                .filter(|a| !a.is_empty())
                .map(str::to_string);
            let title = resolve_store_title(app_name.as_deref(), &dir, titles)?;
            Some(Installed {
                app_name,
                title,
                dir,
                exe: String::new(),
            })
        })
        .collect()
}

/// Heroic's `sideload_apps/library.json`: `{ "games": [ { "app_name", "title", "install": {
/// "executable", "platform" }, "folder_name", "is_installed" } ] }`, Windows builds only.
pub fn heroic_sideload_installed(text: &str) -> Vec<Installed> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(text) else {
        return Vec::new();
    };
    let Some(list) = v.get("games").and_then(|l| l.as_array()) else {
        return Vec::new();
    };
    list.iter()
        .filter(|g| g.get("is_installed").and_then(|b| b.as_bool()) != Some(false))
        .filter(|g| {
            g.get("install")
                .and_then(|i| i.get("platform"))
                .and_then(|p| p.as_str())
                .is_none_or(|p| p.eq_ignore_ascii_case("windows"))
        })
        .filter_map(|g| {
            let exe = g.get("install")?.get("executable")?.as_str()?.trim();
            if exe.is_empty() {
                return None;
            }
            let exe_path = Path::new(exe);
            let dir = g
                .get("folder_name")
                .and_then(|f| f.as_str())
                .map(str::trim)
                .filter(|f| !f.is_empty() && is_abs_path_str(f))
                .map(PathBuf::from)
                .or_else(|| {
                    is_abs_path_str(exe)
                        .then(|| exe_path.parent())
                        .flatten()
                        .filter(|p| !p.as_os_str().is_empty())
                        .map(Path::to_path_buf)
                })?;
            if !is_abs_path_str(exe) && !is_abs_path_str(&dir.to_string_lossy()) {
                return None;
            }
            let app_name = g
                .get("app_name")
                .or_else(|| g.get("appName"))
                .and_then(|a| a.as_str())
                .map(str::trim)
                .filter(|a| !a.is_empty())
                .map(str::to_string);
            let title = g
                .get("title")
                .and_then(|t| t.as_str())
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_string)
                .or_else(|| dir.file_name().map(|n| clean_name(&n.to_string_lossy())))?;
            Some(Installed {
                app_name,
                title,
                dir,
                exe: exe.to_string(),
            })
        })
        .collect()
}

/// Sends a game whose `dir` (with optional pre-canonicalized `canon_dir`) and `exe`
/// have already been resolved and verified on disk, avoiding redundant canonicalize
/// and `is_file()` checks.
pub fn emit_resolved(
    title: String,
    dir: PathBuf,
    canon_dir: Option<PathBuf>,
    exe: PathBuf,
    source: Source,
    seen: &mut Seen,
    send: &dyn Fn(Game),
) {
    if seen.has_exe(&exe) {
        return;
    }
    seen.record_exe(&exe);
    if let Some(canon) = canon_dir {
        seen.record_canon_dir(canon);
    } else {
        seen.record_dir(&dir);
    }
    let icon = dir.join("icon.png");
    let art = (source == Source::Folder && icon.is_file()).then_some(icon);
    send(Game {
        name: title,
        exe,
        dir,
        source,
        cover: None,
        art,
    });
}

/// Sends an installed game whose executable exists on disk, preferring any
/// `GamesConfig/<appName>.json` `targetExe` override, then the manifest executable,
/// then `mainexe::find`.
pub fn emit_installed(
    g: Installed,
    source: Source,
    heroic_dir: Option<&Path>,
    home: Option<&Path>,
    seen: &mut Seen,
    send: &dyn Fn(Game),
) {
    let target_exe = heroic_dir
        .zip(g.app_name.as_deref())
        .and_then(|(cfg, app)| resolve_target_exe(cfg, app, &g.dir, home));
    let Some(exe) = target_exe
        .or_else(|| resolve_exe_path(&g.exe, &g.dir, home))
        .or_else(|| mainexe::find(&g.dir))
    else {
        return;
    };
    emit_resolved(g.title, g.dir, None, exe, source, seen, send);
}

fn emit_batch(
    games: Vec<Installed>,
    source: Source,
    heroic_dir: &Path,
    home: Option<&Path>,
    seen: &mut Seen,
    send: &dyn Fn(Game),
) {
    let indices: Vec<usize> = (0..games.len()).collect();
    let resolved = crate::scan::par_filter_map(&indices, |&i| {
        let g = games.get(i)?;
        let target_exe = g
            .app_name
            .as_deref()
            .and_then(|app| resolve_target_exe(heroic_dir, app, &g.dir, home));
        let exe = target_exe
            .or_else(|| resolve_exe_path(&g.exe, &g.dir, home))
            .or_else(|| mainexe::find(&g.dir))?;
        Some((i, exe))
    });
    let mut slots: Vec<Option<Installed>> = games.into_iter().map(Some).collect();
    for (i, exe) in resolved {
        let Some(g) = slots.get_mut(i).and_then(Option::take) else {
            continue;
        };
        emit_resolved(g.title, g.dir, None, exe, source, seen, send);
    }
}

/// Scans one Heroic config directory (e.g., `%APPDATA%\heroic` on Windows or
/// `$XDG_CONFIG_HOME/heroic`, `~/.config/heroic`, or Flatpak's `config/heroic` on Linux).
pub fn scan_heroic_dir(
    heroic_dir: &Path,
    home: Option<&Path>,
    seen: &mut Seen,
    send: &dyn Fn(Game),
) {
    if !heroic_dir.is_dir() {
        return;
    }
    let read_capped =
        |p: &Path| crate::read_to_string_bounded(p, crate::MAX_SCAN_FILE_BYTES).unwrap_or_default();
    let epic_file = heroic_dir.join("legendaryConfig/legendary/installed.json");
    emit_batch(
        legendary_installed(&read_capped(&epic_file)),
        Source::Epic,
        heroic_dir,
        home,
        seen,
        send,
    );

    let gog_text = read_capped(&heroic_dir.join("gog_store/installed.json"));
    if !gog_text.is_empty() {
        let mut gog_games = heroic_gog_installed(&gog_text, &HashMap::new());
        let needed: HashSet<&str> = gog_games
            .iter()
            .filter_map(|g| g.app_name.as_deref())
            .collect();
        if !needed.is_empty() {
            let mut gog_titles = store_cache_titles_for(
                &read_capped(&heroic_dir.join("store_cache/gog_library.json")),
                &needed,
            );
            for g in &mut gog_games {
                if let Some(title) = g
                    .app_name
                    .as_deref()
                    .and_then(|id| gog_titles.remove(id))
                    .filter(|t| !t.is_empty())
                {
                    g.title = title;
                }
            }
        }
        emit_batch(gog_games, Source::Gog, heroic_dir, home, seen, send);
    }

    let nile_text = read_capped(&heroic_dir.join("nile_config/nile/installed.json"));
    if !nile_text.is_empty() {
        let mut nile_games = heroic_nile_installed(&nile_text, &HashMap::new());
        let needed: HashSet<&str> = nile_games
            .iter()
            .filter_map(|g| g.app_name.as_deref())
            .collect();
        if !needed.is_empty() {
            let mut nile_titles = store_cache_titles_for(
                &read_capped(&heroic_dir.join("store_cache/nile_library.json")),
                &needed,
            );
            for g in &mut nile_games {
                if let Some(title) = g
                    .app_name
                    .as_deref()
                    .and_then(|id| nile_titles.remove(id))
                    .filter(|t| !t.is_empty())
                {
                    g.title = title;
                }
            }
        }
        emit_batch(nile_games, Source::Folder, heroic_dir, home, seen, send);
    }

    for file in [
        heroic_dir.join("sideload_apps/library.json"),
        heroic_dir.join("store/sideload_apps/library.json"),
    ] {
        emit_batch(
            heroic_sideload_installed(&read_capped(&file)),
            Source::Folder,
            heroic_dir,
            home,
            seen,
            send,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn heroics_epic_games_are_read() {
        let json = r#"{
            "Moss": {"app_name": "Moss", "title": "Moss and Mortar", "install_path": "/home/player/Games/Heroic/MossAndMortar", "executable": "Binaries/Win64/Moss.exe", "is_dlc": false},
            "MossDLC": {"title": "Moss and Mortar: More Moss", "install_path": "/home/player/Games/Heroic/MossAndMortar", "is_dlc": true},
            "Broken": {"title": "", "install_path": "/x"}
        }"#;
        assert_eq!(
            legendary_installed(json),
            [Installed {
                app_name: Some("Moss".into()),
                title: "Moss and Mortar".into(),
                dir: "/home/player/Games/Heroic/MossAndMortar".into(),
                exe: "Binaries/Win64/Moss.exe".into(),
            }]
        );
        assert!(legendary_installed("not json").is_empty());
        assert!(legendary_installed("[]").is_empty());
    }

    #[test]
    fn heroics_gog_games_resolve_cache_titles_and_fallback() {
        let cache = r#"{"games": [
            {"app_name": "1001", "title": "Paper Comets: Definitive Edition"}
        ]}"#;
        let titles = store_cache_titles(cache);
        let json = r#"{"installed": [
            {"appName": "1001", "platform": "windows", "install_path": "/home/player/Games/Heroic/paper_comets_win"},
            {"appName": "1002", "platform": "windows", "install_path": "/home/player/Games/Heroic/Star Ferries (v1.2)"},
            {"appName": "1003", "platform": "linux", "install_path": "/home/player/Games/Heroic/Native One"}
        ]}"#;
        assert_eq!(
            heroic_gog_installed(json, &titles),
            [
                Installed {
                    app_name: Some("1001".into()),
                    title: "Paper Comets: Definitive Edition".into(),
                    dir: "/home/player/Games/Heroic/paper_comets_win".into(),
                    exe: String::new(),
                },
                Installed {
                    app_name: Some("1002".into()),
                    title: "Star Ferries".into(),
                    dir: "/home/player/Games/Heroic/Star Ferries (v1.2)".into(),
                    exe: String::new(),
                },
            ]
        );
        assert!(heroic_gog_installed("{}", &titles).is_empty());
    }

    #[test]
    fn heroics_nile_and_sideload_games_are_read() {
        let nile_cache = r#"{"library": [
            {"app_name": "amzn1", "title": "Cloud Drifters: Skyward"}
        ]}"#;
        let nile_titles = store_cache_titles(nile_cache);
        let nile = r#"[
            {"id": "amzn1", "path": "/home/player/Games/Heroic/cloud_drifters"},
            {"id": "amzn2", "path": "/home/player/Games/Heroic/Harbor Lights (v2)"}
        ]"#;
        assert_eq!(
            heroic_nile_installed(nile, &nile_titles),
            [
                Installed {
                    app_name: Some("amzn1".into()),
                    title: "Cloud Drifters: Skyward".into(),
                    dir: "/home/player/Games/Heroic/cloud_drifters".into(),
                    exe: String::new(),
                },
                Installed {
                    app_name: Some("amzn2".into()),
                    title: "Harbor Lights".into(),
                    dir: "/home/player/Games/Heroic/Harbor Lights (v2)".into(),
                    exe: String::new(),
                },
            ]
        );
        assert!(heroic_nile_installed("{}", &nile_titles).is_empty());

        let sideload = r#"{"games": [
            {"app_name": "side1", "title": "Tide Runners", "is_installed": true, "folder_name": "/home/player/Games/Heroic/TideRunners", "install": {"executable": "/home/player/Games/Heroic/TideRunners/Tide.exe", "platform": "Windows"}},
            {"app_name": "side2", "title": "Linux Tool", "is_installed": true, "folder_name": "/opt/tool", "install": {"executable": "/opt/tool/run.sh", "platform": "linux"}},
            {"app_name": "side3", "title": "Removed", "is_installed": false, "folder_name": "/x", "install": {"executable": "/x/a.exe", "platform": "Windows"}}
        ]}"#;
        assert_eq!(
            heroic_sideload_installed(sideload),
            [Installed {
                app_name: Some("side1".into()),
                title: "Tide Runners".into(),
                dir: "/home/player/Games/Heroic/TideRunners".into(),
                exe: "/home/player/Games/Heroic/TideRunners/Tide.exe".into(),
            }]
        );
        assert!(heroic_sideload_installed("{}").is_empty());
    }

    #[test]
    fn target_exe_override_tilde_expansion_and_dedup() {
        let root =
            std::env::temp_dir().join(format!("peerparty-heroic-scan-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let fake_home = root.join("home");
        let heroic_dir = root.join("heroic");
        let epic_dir = fake_home.join("Games/Heroic/MossAndMortar");
        let gog_dir = fake_home.join("Games/Heroic/paper_comets");
        let nile_dir = fake_home.join("Games/Heroic/cloud_drifters");
        let side_dir = fake_home.join("Games/Heroic/TideRunners");

        fs::create_dir_all(heroic_dir.join("legendaryConfig/legendary")).unwrap();
        fs::create_dir_all(heroic_dir.join("gog_store")).unwrap();
        fs::create_dir_all(heroic_dir.join("nile_config/nile")).unwrap();
        fs::create_dir_all(heroic_dir.join("sideload_apps")).unwrap();
        fs::create_dir_all(heroic_dir.join("store/sideload_apps")).unwrap();
        fs::create_dir_all(heroic_dir.join("store_cache")).unwrap();
        fs::create_dir_all(heroic_dir.join("GamesConfig")).unwrap();

        fs::create_dir_all(&epic_dir).unwrap();
        fs::create_dir_all(&gog_dir).unwrap();
        fs::create_dir_all(&nile_dir).unwrap();
        fs::create_dir_all(&side_dir).unwrap();

        // Epic game has a launcher exe in the manifest and a custom game exe via targetExe.
        let epic_launcher = epic_dir.join("Launcher.exe");
        let epic_real = epic_dir.join("MossReal.exe");
        fs::write(&epic_launcher, "MZ").unwrap();
        fs::write(&epic_real, "MZ").unwrap();

        // GOG game uses ~/Games/... in GamesConfig targetExe and canonical title from store_cache.
        let gog_default = gog_dir.join("Setup.exe");
        let gog_real = gog_dir.join("Comets.exe");
        fs::write(&gog_default, "MZ").unwrap();
        fs::write(&gog_real, "MZ").unwrap();

        // Nile game has a single exe found by mainexe and canonical title from store_cache.
        let nile_exe = nile_dir.join("Drifters.exe");
        fs::write(&nile_exe, "MZ").unwrap();

        // Sideload game appears in both sideload_apps/library.json and store/sideload_apps/library.json.
        let side_exe = side_dir.join("Tide.exe");
        fs::write(&side_exe, "MZ").unwrap();

        fs::write(
            heroic_dir.join("legendaryConfig/legendary/installed.json"),
            json!({
                "Moss": {
                    "app_name": "Moss",
                    "title": "Moss and Mortar",
                    "install_path": epic_dir.to_string_lossy(),
                    "executable": "Launcher.exe",
                    "is_dlc": false
                }
            })
            .to_string(),
        )
        .unwrap();

        fs::write(
            heroic_dir.join("gog_store/installed.json"),
            json!({
                "installed": [{
                    "appName": "1001",
                    "platform": "windows",
                    "install_path": gog_dir.to_string_lossy()
                }]
            })
            .to_string(),
        )
        .unwrap();

        fs::write(
            heroic_dir.join("store_cache/gog_library.json"),
            json!({
                "games": [{
                    "app_name": "1001",
                    "title": "Paper Comets: Complete"
                }]
            })
            .to_string(),
        )
        .unwrap();

        fs::write(
            heroic_dir.join("nile_config/nile/installed.json"),
            json!([{
                "id": "amzn1",
                "path": nile_dir.to_string_lossy()
            }])
            .to_string(),
        )
        .unwrap();

        fs::write(
            heroic_dir.join("store_cache/nile_library.json"),
            json!({
                "library": [{
                    "app_name": "amzn1",
                    "title": "Cloud Drifters: Skyward"
                }]
            })
            .to_string(),
        )
        .unwrap();

        let sideload_json = json!({
            "games": [{
                "app_name": "side1",
                "title": "Tide Runners",
                "is_installed": true,
                "folder_name": side_dir.to_string_lossy(),
                "install": {
                    "executable": side_exe.to_string_lossy(),
                    "platform": "Windows"
                }
            }]
        })
        .to_string();
        fs::write(
            heroic_dir.join("sideload_apps/library.json"),
            &sideload_json,
        )
        .unwrap();
        fs::write(
            heroic_dir.join("store/sideload_apps/library.json"),
            &sideload_json,
        )
        .unwrap();

        fs::write(
            heroic_dir.join("GamesConfig/Moss.json"),
            json!({
                "Moss": {
                    "targetExe": epic_real.to_string_lossy()
                }
            })
            .to_string(),
        )
        .unwrap();

        fs::write(
            heroic_dir.join("GamesConfig/1001.json"),
            json!({
                "1001": {
                    "targetExe": "~/Games/Heroic/paper_comets/Comets.exe"
                }
            })
            .to_string(),
        )
        .unwrap();

        let mut seen = Seen::default();
        let found = std::cell::RefCell::new(Vec::new());
        // Scan twice to verify cross-scan deduplication as well as intra-scan deduplication.
        scan_heroic_dir(&heroic_dir, Some(&fake_home), &mut seen, &|g| {
            found.borrow_mut().push(g);
        });
        scan_heroic_dir(&heroic_dir, Some(&fake_home), &mut seen, &|g| {
            found.borrow_mut().push(g);
        });

        let mut games = found.into_inner();
        games.sort_by(|a, b| a.name.cmp(&b.name));
        assert_eq!(games.len(), 4);

        assert_eq!(games[0].name, "Cloud Drifters: Skyward");
        assert_eq!(games[0].exe, nile_exe);
        assert_eq!(games[0].source, Source::Folder);

        assert_eq!(games[1].name, "Moss and Mortar");
        assert_eq!(games[1].exe, epic_real);
        assert_eq!(games[1].source, Source::Epic);

        assert_eq!(games[2].name, "Paper Comets: Complete");
        assert_eq!(games[2].exe, gog_real);
        assert_eq!(games[2].source, Source::Gog);

        assert_eq!(games[3].name, "Tide Runners");
        assert_eq!(games[3].exe, side_exe);
        assert_eq!(games[3].source, Source::Folder);

        assert_eq!(
            game_config_target_exe(r#"{"1001":{"targetExe":"  "}}"#, "1001"),
            None
        );
        assert_eq!(
            expand_tilde("~/Games/Foo.exe", Some(Path::new("/home/player"))),
            PathBuf::from("/home/player/Games/Foo.exe")
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn filters_gog_dlc_rejects_empty_paths_and_normalizes_relative_backslashes() {
        let gog_titles = store_cache_titles(
            r#"{"games": [
                {"app_name": "1001", "title": "Paper Comets"},
                {"app_name": "1002", "title": "Paper Comets: Soundtrack DLC"},
                {"app_name": "1003", "title": "Empty Path Game"}
            ]}"#,
        );
        let gog_json = r#"{"installed": [
            {"appName": "1002", "platform": "windows", "is_dlc": true, "install_path": "/games/paper_comets"},
            {"appName": "1003", "platform": "windows", "is_dlc": false, "install_path": "   "},
            {"appName": "1001", "platform": "windows", "is_dlc": false, "install_path": "/games/paper_comets"}
        ]}"#;
        let gog = heroic_gog_installed(gog_json, &gog_titles);
        assert_eq!(gog.len(), 1);
        assert_eq!(gog[0].app_name.as_deref(), Some("1001"));
        assert_eq!(gog[0].title, "Paper Comets");

        let nile_titles = store_cache_titles(
            r#"{"games": null, "library": [{"app_name": "a1", "title": "Sky"}]}"#,
        );
        assert_eq!(nile_titles.get("a1").map(String::as_str), Some("Sky"));
        assert!(heroic_nile_installed(r#"[{"id": "a1", "path": "  "}]"#, &nile_titles).is_empty());

        assert!(safe_app_name("amzn1.adg.product.1234"));
        assert!(!safe_app_name("C:evil"));
        assert!(!safe_app_name("../escape"));
        assert!(!safe_app_name("a/b"));
        assert!(!safe_app_name(r"a\b"));

        let root = std::env::temp_dir().join(format!(
            "peerparty-heroic-backslash-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let bin_dir = root.join("Binaries").join("Win64");
        fs::create_dir_all(&bin_dir).unwrap();
        let exe = bin_dir.join("Moss.exe");
        fs::write(&exe, "MZ").unwrap();

        let resolved = resolve_exe_path(r"Binaries\Win64\Moss.exe", &root, None);
        assert_eq!(resolved.as_deref(), Some(exe.as_path()));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn store_cache_titles_for_only_keeps_needed_apps() {
        let catalog = r#"{"games": [
            {"app_name": "keep-1", "title": "Kept One"},
            {"app_name": "skip-1", "title": "Skipped One"},
            {"app_name": "keep-2", "title": "Kept Two"}
        ]}"#;
        let needed: HashSet<&str> = ["keep-1", "keep-2"].into_iter().collect();
        let filtered = store_cache_titles_for(catalog, &needed);
        assert_eq!(filtered.len(), 2);
        assert_eq!(filtered.get("keep-1").map(String::as_str), Some("Kept One"));
        assert_eq!(filtered.get("keep-2").map(String::as_str), Some("Kept Two"));
        assert!(!filtered.contains_key("skip-1"));
        assert!(store_cache_titles_for("not-json", &HashSet::new()).is_empty());
    }

    #[test]
    fn seen_has_dir_or_child_matches_exact_and_parent_dirs() {
        let mut seen = Seen::default();
        let child = PathBuf::from("/tmp/pp-seen-root/sub/game");
        let parent = PathBuf::from("/tmp/pp-seen-root");
        let other = PathBuf::from("/tmp/pp-other-root");

        assert!(!seen.has_dir_or_child(&child));
        seen.record_dir(&child);
        seen.record_dir(&child);
        assert_eq!(seen.dir_set.len(), 1);
        assert!(seen.has_dir_or_child(&child));
        assert!(seen.has_dir_or_child(&parent));
        assert!(!seen.has_dir_or_child(&other));
    }
}
