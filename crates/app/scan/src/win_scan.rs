//! The game libraries Windows keeps: Steam's folder (the registry says where), Epic's
//! launcher manifests, GOG Galaxy's registry entries and the Xbox app's packages
//! (`crate::scan_installed_games`; `crate::scan` reads Steam's manifests and the
//! player's own folders).

use std::fs;
use std::path::{Path, PathBuf};

use crate::scan::{Game, Source, steam_games, steam_libraries};
use peerparty_sys::win_reg::{Hive, RegKey, reg_string, reg_subkeys};

/// Steam's folder, from the registry (or where its installer puts it).
pub fn steam_dir() -> Option<PathBuf> {
    reg_string(Hive::User, r"Software\Valve\Steam", "SteamPath")
        .map(|p| PathBuf::from(p.replace('/', "\\")))
        .filter(|p| p.is_dir())
        .or_else(|| {
            let d = PathBuf::from(r"C:\Program Files (x86)\Steam");
            d.is_dir().then_some(d)
        })
}

fn collect_games(f: impl FnOnce(&dyn Fn(Game))) -> Vec<Game> {
    let out = std::cell::RefCell::new(Vec::new());
    f(&|g| out.borrow_mut().push(g));
    out.into_inner()
}

/// Every store's installed games, scanned concurrently across stores and emitted
/// in deterministic store order: Steam's, Epic's, GOG Galaxy's, the Xbox app's
/// and Heroic's.
pub fn scan_installed_games(send: &dyn Fn(Game)) {
    let (steam, epic_games, gog_games, xbox_games, heroic_games) = std::thread::scope(|s| {
        let steam = s.spawn(|| {
            collect_games(|emit| {
                if let Some(steam) = steam_dir() {
                    steam_games(&steam, &steam_libraries(&steam), emit);
                }
            })
        });
        let epic_h = s.spawn(|| collect_games(epic));
        let gog_h = s.spawn(|| collect_games(gog));
        let xbox_h = s.spawn(|| collect_games(xbox));
        let heroic_h = s.spawn(|| collect_games(heroic));
        (
            steam.join().unwrap_or_default(),
            epic_h.join().unwrap_or_default(),
            gog_h.join().unwrap_or_default(),
            xbox_h.join().unwrap_or_default(),
            heroic_h.join().unwrap_or_default(),
        )
    });
    for g in steam
        .into_iter()
        .chain(epic_games)
        .chain(gog_games)
        .chain(xbox_games)
        .chain(heroic_games)
    {
        send(g);
    }
}

// ---- Heroic Games Launcher ----

fn heroic(send: &dyn Fn(Game)) {
    let Some(appdata) = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
    else {
        return;
    };
    let mut seen = crate::heroic::Seen::default();
    crate::heroic::scan_heroic_dir(&appdata.join("heroic"), None, &mut seen, send);
}

// ---- Epic ----

#[derive(serde::Deserialize)]
struct EpicManifest {
    #[serde(rename = "bIsIncompleteInstall")]
    incomplete: Option<bool>,
    #[serde(rename = "DisplayName")]
    display_name: Option<String>,
    #[serde(rename = "InstallLocation")]
    install_location: Option<String>,
    #[serde(rename = "LaunchExecutable")]
    launch_executable: Option<String>,
}

fn epic(send: &dyn Fn(Game)) {
    let data = reg_string(
        Hive::Machine,
        r"SOFTWARE\Epic Games\EpicGamesLauncher",
        "AppDataPath",
    )
    .map(PathBuf::from)
    .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData\Epic\EpicGamesLauncher\Data"));
    let Ok(entries) = fs::read_dir(data.join("Manifests")) else {
        return;
    };
    let manifests: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| {
            let name = e.file_name();
            let b = name.as_encoded_bytes();
            b.len() >= 5
                && b.get(b.len() - 5..)
                    .is_some_and(|s| s.eq_ignore_ascii_case(b".item"))
        })
        .map(|e| e.path())
        .collect();
    let games = crate::scan::par_filter_map(&manifests, |path| {
        let text = crate::read_to_string_bounded(path, crate::MAX_SCAN_FILE_BYTES).ok()?;
        let m: EpicManifest = serde_json::from_str(&text).ok()?;
        if m.incomplete == Some(true) {
            return None;
        }
        let name = m.display_name.unwrap_or_default();
        let location = m.install_location.unwrap_or_default();
        let launch = m.launch_executable.unwrap_or_default();
        if name.is_empty() || location.is_empty() || launch.is_empty() {
            return None;
        }
        let dir = PathBuf::from(location);
        let exe = if launch.contains('/') {
            dir.join(launch.replace('/', "\\"))
        } else {
            dir.join(launch)
        };
        if !exe.is_file() {
            return None;
        }
        Some(Game {
            name,
            exe,
            dir,
            source: Source::Epic,
            cover: None,
            art: None,
        })
    });
    for g in games {
        send(g);
    }
}

// ---- GOG Galaxy ----

fn gog(send: &dyn Fn(Game)) {
    const KEY: &str = r"SOFTWARE\GOG.com\Games";
    let mut key_buf = String::with_capacity(KEY.len() + 32);
    let candidates: Vec<(String, PathBuf, String)> = reg_subkeys(Hive::Machine, KEY)
        .into_iter()
        .filter_map(|id| {
            key_buf.clear();
            key_buf.push_str(KEY);
            key_buf.push('\\');
            key_buf.push_str(&id);
            let rk = RegKey::open_read(Hive::Machine, &key_buf)?;
            let name = rk.get_string("gameName").unwrap_or_default();
            let exe = rk.get_string("exe").unwrap_or_default();
            if name.is_empty() || exe.is_empty() {
                return None;
            }
            let path = rk.get_string("path").unwrap_or_default();
            Some((name, PathBuf::from(exe), path))
        })
        .collect();
    let games = crate::scan::par_filter_map(&candidates, |(name, exe, path)| {
        if !exe.is_file() {
            return None;
        }
        let dir = if path.is_empty() {
            exe.parent().unwrap_or(Path::new("")).to_path_buf()
        } else {
            PathBuf::from(path)
        };
        Some(Game {
            name: name.clone(),
            exe: exe.clone(),
            dir,
            source: Source::Gog,
            cover: None,
            art: None,
        })
    });
    for g in games {
        send(g);
    }
}

// ---- Xbox app (Microsoft Store, GDK) ----

fn read_xbox_package(pkg_dir: &Path) -> Option<Game> {
    use crate::xml_config::{attr, main_program, read_config, tag};
    let content = pkg_dir.join("Content");
    let config = read_config(&content)?;
    let name = pkg_dir.file_name()?.to_string_lossy().into_owned();
    let Some(exe) = main_program(&config).map(|n| content.join(n)) else {
        eprintln!(
            "peerparty: library: Xbox app package {name} lists no program in its MicrosoftGame.config; left out"
        );
        return None;
    };
    if !exe.is_file() {
        eprintln!(
            "peerparty: library: Xbox app package {name}'s program {} isn't there (still installing?); left out",
            exe.display()
        );
        return None;
    }
    let visuals = tag(&config, "ShellVisuals").unwrap_or_default();
    let art = ["Square480x480Logo", "Square150x150Logo"]
        .iter()
        .find_map(|k| attr(visuals, k))
        .map(|p| content.join(p))
        .filter(|p| p.is_file());
    Some(Game {
        name,
        exe,
        dir: content,
        source: Source::Xbox,
        cover: None,
        art,
    })
}

/// Games the Xbox app installed: `<drive>:\XboxGames\<game>\Content`, each a package
/// (appxmanifest.xml) whose MicrosoftGame.config names the game's programs (the main one
/// is listed: packaged::main_program). They start through packaged.rs.
fn xbox(send: &dyn Fn(Game)) {
    let mask = peerparty_sys::win_shell::logical_drives();
    let mut dirs = Vec::new();
    let mut root = String::with_capacity(16);
    for drive in b'C'..=b'Z' {
        if mask != 0 && mask & (1u32 << (drive - b'A')) == 0 {
            continue;
        }
        root.clear();
        root.push(drive as char);
        root.push_str(r":\XboxGames");
        let Ok(entries) = fs::read_dir(root.as_str()) else {
            continue;
        };
        let mut drive_dirs: Vec<PathBuf> = entries
            .flatten()
            .filter_map(|e| {
                let ft = e.file_type().ok()?;
                if ft.is_dir() {
                    Some(e.path())
                } else if ft.is_symlink() {
                    let p = e.path();
                    p.is_dir().then_some(p)
                } else {
                    None
                }
            })
            .collect();
        drive_dirs.sort();
        dirs.extend(drive_dirs);
    }
    let games = crate::scan::par_filter_map(&dirs, |pkg_dir| read_xbox_package(pkg_dir));
    for g in games {
        send(g);
    }
}
