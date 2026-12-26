//! Finding installed games: Steam's app manifests (here, from wherever the system keeps
//! Steam), each store's own records (`platform::scan_installed_games`: Epic, GOG Galaxy
//! and the Xbox app on Windows, Heroic and Lutris on Linux), and the subfolders of the
//! player's game folders (`platform::default_games_dir` to begin with), whose program is
//! picked by mainexe.rs. Nothing here is specific to one PC.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;

use crate::mainexe;

/// Origin store or discovery method for a library game entry.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Source {
    /// Discovered via Steam manifests.
    Steam,
    /// Discovered via Epic Games Store or Heroic Legendary.
    Epic,
    /// Discovered via GOG Galaxy or Heroic GOG.
    Gog,
    /// Discovered via the Xbox app / Microsoft Store.
    Xbox,
    /// Discovered by scanning a configured games folder.
    Folder,
    /// Manually added by the user.
    Added,
}

/// Metadata for a discovered or manually added game.
#[derive(Clone, Debug)]
pub struct Game {
    /// Display name of the game.
    pub name: String,
    /// Path to the main game executable.
    pub exe: PathBuf,
    /// Installation directory of the game.
    pub dir: PathBuf,
    /// Store or method from which this game was discovered.
    pub source: Source,
    /// Box art (Steam's library capsule), portrait.
    pub cover: Option<PathBuf>,
    /// A picture of the game that isn't portrait (Steam's header, a folder's icon.png).
    pub art: Option<PathBuf>,
}

/// Message emitted by the background library scanner.
pub enum Found {
    /// A game entry discovered during scanning.
    Game(Game),
    /// Signals that scanning has finished.
    Done,
}

/// Folder names under a Games folder that are never games (the importer's list).
const NOT_GAME_FOLDERS: &[&str] = &[
    "artbook",
    "GamingRepair",
    "_Redist",
    "Redist",
    "redsit",
    "_redsit",
    "update_folder",
    "_CommonRedist",
    "Support",
    "__MACOSX",
    "Prefixes",
];

/// Subfolders of a Games folder that group other games rather than being a game
/// themselves (Heroic installs games under `~/Games/Heroic/<Game>`).
const CONTAINER_FOLDERS: &[&str] = &["Heroic"];

/// Returns `true` if a folder name is hidden or a known non-game directory.
pub fn is_not_game_folder(name: &str) -> bool {
    name.starts_with('.')
        || NOT_GAME_FOLDERS
            .iter()
            .any(|n| n.eq_ignore_ascii_case(name))
}

/// Steam entries that are tools, not games.
const STEAM_TOOLS: &[&str] = &[
    "Steamworks Common Redistributables",
    "Steam Linux Runtime",
    "Proton",
    "SteamVR",
    "Steam Audio",
];

/// Steamworks' sample app, which the Steam client installs for SDK testing.
const STEAMWORKS_SAMPLE: &str = "480";

/// Scans everything, sending games as they're found (the slow folders last).
pub fn scan(folders: Vec<PathBuf>, tx: Sender<Found>) {
    let send = |g: Game| {
        let _ = tx.send(Found::Game(g));
    };
    if let Some(shown) = shown_library() {
        // A recording's library: the stores and game folders of this PC would show its
        // owner's games.
        eprintln!(
            "peerparty: library: only the Steam games in {} ({}); the PC's stores and game folders aren't read",
            shown.display(),
            peerparty_protocol::env::LIBRARY
        );
        steam_games(&shown, &steam_libraries(&shown), &send);
    } else {
        let store_exes = std::cell::RefCell::new(HashSet::new());
        let store_dirs = std::cell::RefCell::new(HashSet::new());
        let record_and_send = |g: Game| {
            record_path(&mut store_exes.borrow_mut(), &g.exe);
            if !g.dir.as_os_str().is_empty() {
                record_path(&mut store_dirs.borrow_mut(), &g.dir);
            }
            send(g);
        };
        crate::scan_installed_games(&record_and_send);
        let store_exes = store_exes.into_inner();
        let store_dirs = store_dirs.into_inner();
        let shortcuts = if folders.is_empty() {
            HashSet::new()
        } else {
            crate::lnk::collect_shortcut_targets(&folders)
        };
        for root in folders {
            folder_inner(&root, &shortcuts, &store_exes, &store_dirs, false, &send);
        }
    }
    let _ = tx.send(Found::Done);
}

/// `PEERPARTY_LIBRARY`'s folder, when it names one.
fn shown_library() -> Option<PathBuf> {
    std::env::var_os(peerparty_protocol::env::LIBRARY)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute() && p.is_dir())
}

/// Strips `(v1.2)` and `[GOG]` style tags from a folder name.
pub fn clean_name(folder: &str) -> String {
    let mut out = String::new();
    let mut depth = 0;
    for c in folder.chars() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' if depth > 0 => depth -= 1,
            c if depth == 0 => out.push(c),
            _ => {}
        }
    }
    let out = out.split_whitespace().collect::<Vec<_>>().join(" ");
    if out.is_empty() {
        folder.to_string()
    } else {
        out
    }
}

// ---- Steam ----

/// Steam's own folder, where the system keeps it (`platform::steam_dir`).
pub fn steam_dir() -> Option<PathBuf> {
    crate::steam_dir()
}

/// Parses a `"key" "value"` pair from one VDF/ACF line, unescaping `\"` and `\\`.
fn parse_vdf_kv_line(line: &str) -> Option<(String, String)> {
    let trimmed = line.trim();
    if trimmed.starts_with("//") {
        return None;
    }
    let mut parts = Vec::with_capacity(2);
    let mut chars = trimmed.chars();
    while let Some(c) = chars.next() {
        if c == '"' {
            let mut s = String::new();
            let mut closed = false;
            while let Some(ch) = chars.next() {
                if ch == '\\' {
                    match chars.next() {
                        Some('"') => s.push('"'),
                        Some('\\') => s.push('\\'),
                        Some(other) => {
                            s.push('\\');
                            s.push(other);
                        }
                        None => break,
                    }
                } else if ch == '"' {
                    closed = true;
                    break;
                } else {
                    s.push(ch);
                }
            }
            if !closed {
                return None;
            }
            parts.push(s);
            if parts.len() == 2 {
                return Some((parts.remove(0), parts.remove(0)));
            }
        }
    }
    None
}

/// A top-level `"key"  "value"` from a Steam .acf / .vdf (KeyValues) file.
pub fn acf_value(text: &str, key: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let (k, v) = parse_vdf_kv_line(line)?;
        (k.eq_ignore_ascii_case(key) && !v.is_empty()).then_some(v)
    })
}

/// Returns all `steamapps` library directories referenced by `steam`'s `libraryfolders.vdf`.
pub fn steam_libraries(steam: &Path) -> Vec<PathBuf> {
    let mut libs = vec![steam.join("steamapps")];
    if let Ok(vdf) = fs::read_to_string(steam.join("steamapps").join("libraryfolders.vdf")) {
        let mut seen_lower = HashSet::new();
        seen_lower.insert(libs[0].as_os_str().as_encoded_bytes().to_ascii_lowercase());
        let mut seen_canon = HashSet::new();
        let mut initial_canon_checked = false;
        for line in vdf.lines() {
            if let Some(path) = acf_value(line, "path") {
                let lib = PathBuf::from(path).join("steamapps");
                let lib_lower = lib.as_os_str().as_encoded_bytes().to_ascii_lowercase();
                if seen_lower.contains(&lib_lower) {
                    continue;
                }
                if let Ok(canon) = fs::canonicalize(&lib) {
                    if !initial_canon_checked {
                        initial_canon_checked = true;
                        if let Ok(ic) = fs::canonicalize(&libs[0]) {
                            seen_canon.insert(ic);
                        }
                    }
                    if !seen_canon.insert(canon) {
                        seen_lower.insert(lib_lower);
                        continue;
                    }
                }
                seen_lower.insert(lib_lower);
                libs.push(lib);
            }
        }
    }
    libs
}

/// Steam's cached library art for an app: (portrait capsule, landscape header).
fn steam_art(steam: &Path, id: &str) -> (Option<PathBuf>, Option<PathBuf>) {
    let cache = steam.join("appcache").join("librarycache");
    let mut cover = None;
    let mut header = None;
    for (name, slot) in [
        ("library_600x900.jpg", &mut cover),
        ("header.jpg", &mut header),
    ] {
        let flat = cache.join(format!("{id}_{name}"));
        if flat.is_file() {
            *slot = Some(flat);
            continue;
        }
        // Newer Steam: librarycache\<id>\<name>, or one folder further down.
        let dir = cache.join(id);
        let direct = dir.join(name);
        if direct.is_file() {
            *slot = Some(direct);
            continue;
        }
        if let Ok(entries) = fs::read_dir(&dir) {
            *slot = entries
                .flatten()
                .map(|e| e.path().join(name))
                .find(|p| p.is_file());
        }
    }
    (cover, header)
}

/// The games in Steam's libraries `libs` (`steam`: Steam's own folder, for the art).
pub fn steam_games(steam: &Path, libs: &[PathBuf], send: &dyn Fn(Game)) {
    for lib in libs {
        let Ok(entries) = fs::read_dir(lib) else {
            continue;
        };
        for e in entries.flatten() {
            let file = e.file_name().to_string_lossy().to_lowercase();
            if !(file.starts_with("appmanifest_") && file.ends_with(".acf")) {
                continue;
            }
            let Ok(text) = fs::read_to_string(e.path()) else {
                continue;
            };
            let (Some(id), Some(name), Some(installdir)) = (
                acf_value(&text, "appid"),
                acf_value(&text, "name"),
                acf_value(&text, "installdir"),
            ) else {
                continue;
            };
            if id == STEAMWORKS_SAMPLE || STEAM_TOOLS.iter().any(|t| name.starts_with(t)) {
                continue;
            }
            // Skip manifests that explicitly mark the app as not fully installed (e.g.
            // queued/paused initial download) or currently uninstalling. Synthetic
            // manifests that omit `StateFlags` are still accepted.
            if let Some(flags) = acf_value(&text, "StateFlags").and_then(|v| v.parse::<u32>().ok())
                && ((flags & 4) == 0 || (flags & 2048) != 0)
            {
                continue;
            }
            // A full path stays as it is (`join` replaces): a recording's library
            // (PEERPARTY_LIBRARY) lists a game installed in the real one that way.
            let dir = lib.join("common").join(&installdir);
            let Some(exe) = mainexe::find(&dir) else {
                continue;
            };
            let (cover, art) = steam_art(steam, &id);
            send(Game {
                name,
                exe,
                dir,
                source: Source::Steam,
                cover,
                art,
            });
        }
    }
}

// ---- folders of games ----

fn record_path(set: &mut HashSet<String>, path: &Path) {
    set.insert(peerparty_rt::store::key_of(path));
    if let Ok(real) = fs::canonicalize(path) {
        set.insert(peerparty_rt::store::key_of(&real));
    }
}

fn has_path(set: &HashSet<String>, path: &Path) -> bool {
    set.contains(&peerparty_rt::store::key_of(path))
        || fs::canonicalize(path)
            .ok()
            .is_some_and(|real| set.contains(&peerparty_rt::store::key_of(&real)))
}

fn folder_inner(
    root: &Path,
    shortcuts: &HashSet<String>,
    store_exes: &HashSet<String>,
    store_dirs: &HashSet<String>,
    in_container: bool,
    send: &dyn Fn(Game),
) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    for dir in dirs {
        let name = dir
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        if is_not_game_folder(&name) {
            continue;
        }
        if !in_container
            && CONTAINER_FOLDERS
                .iter()
                .any(|n| n.eq_ignore_ascii_case(&name))
        {
            folder_inner(&dir, shortcuts, store_exes, store_dirs, true, send);
            continue;
        }
        if in_container && has_path(store_dirs, &dir) {
            continue;
        }
        let Some(exe) = mainexe::find_with_shortcuts(&dir, Some(shortcuts)) else {
            continue;
        };
        if in_container && has_path(store_exes, &exe) {
            continue;
        }
        let icon = dir.join("icon.png");
        send(Game {
            name: clean_name(&name),
            exe,
            source: Source::Folder,
            cover: None,
            art: icon.is_file().then_some(icon),
            dir,
        });
    }
}

/// A game for a program that no library knows (added by hand, or only in Recent).
pub fn loose(exe: &Path, source: Source) -> Game {
    let dir = exe.parent().unwrap_or(Path::new("")).to_path_buf();
    // A program called Game.exe or Launcher.exe says less than its folder does.
    let stem = exe
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    let folder = dir.file_name().map(|f| f.to_string_lossy().to_string());
    let name = match folder {
        Some(f)
            if !f.eq_ignore_ascii_case("bin")
                && !f.eq_ignore_ascii_case("win64")
                && !f.eq_ignore_ascii_case("x64")
                && !f.eq_ignore_ascii_case("compat") =>
        {
            clean_name(&f)
        }
        _ => stem,
    };
    Game {
        name,
        exe: exe.to_path_buf(),
        dir,
        source,
        cover: None,
        art: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_folder_names() {
        assert_eq!(clean_name("Cool Game (v1.2) [GOG]"), "Cool Game");
        assert_eq!(clean_name("Some Game 3"), "Some Game 3");
        assert_eq!(clean_name("(only tags)"), "(only tags)");
    }

    #[test]
    fn reads_acf_values() {
        let acf = "\"AppState\"\n{\n\t\"appid\"\t\t\"1234570\"\n\t\"name\"\t\t\"Some Game's Sequel 3\"\n\t\"installdir\"\t\t\"Some Game 3\"\n}";
        assert_eq!(acf_value(acf, "appid").as_deref(), Some("1234570"));
        assert_eq!(
            acf_value(acf, "name").as_deref(),
            Some("Some Game's Sequel 3")
        );
        assert_eq!(acf_value(acf, "path"), None);
        let escaped = concat!(
            "// \"name\" \"Ignored\"\n",
            "\"name\"\t\t\"Title \\\"Quoted\\\" Edition\"\n",
            "\"path\"\t\t\"D:\\\\Games\\\\\"\n",
            "\"empty\"\t\t\"\"\n",
        );
        assert_eq!(
            acf_value(escaped, "name").as_deref(),
            Some("Title \"Quoted\" Edition")
        );
        assert_eq!(acf_value(escaped, "path").as_deref(), Some(r"D:\Games\"));
        assert_eq!(acf_value(escaped, "empty"), None);
    }

    #[test]
    fn a_recordings_library_lists_its_own_games_and_one_installed_elsewhere() {
        let root =
            std::env::temp_dir().join(format!("peerparty-shown-library-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (shown, real) = (root.join("shown"), root.join("real").join("Lantern"));
        let apps = shown.join("steamapps");
        fs::create_dir_all(apps.join("common").join("Made Up")).unwrap();
        fs::create_dir_all(&real).unwrap();
        fs::create_dir_all(shown.join("appcache").join("librarycache")).unwrap();
        fs::write(apps.join("common").join("Made Up").join("MadeUp.exe"), "MZ").unwrap();
        fs::write(real.join("Lantern.exe"), "MZ").unwrap();
        fs::write(
            shown
                .join("appcache")
                .join("librarycache")
                .join("11_library_600x900.jpg"),
            "",
        )
        .unwrap();
        let acf = |id: &str, name: &str, dir: &str| {
            format!(
                "\"AppState\"\n{{\n\t\"appid\"\t\t\"{id}\"\n\t\"name\"\t\t\"{name}\"\n\t\"installdir\"\t\t\"{dir}\"\n}}"
            )
        };
        fs::write(
            apps.join("appmanifest_11.acf"),
            acf("11", "Made Up", "Made Up"),
        )
        .unwrap();
        fs::write(
            apps.join("appmanifest_12.acf"),
            acf(
                "12",
                "Lantern",
                &real.display().to_string().replace('\\', "\\\\"),
            ),
        )
        .unwrap();
        let found = std::cell::RefCell::new(Vec::new());
        steam_games(&shown, &steam_libraries(&shown), &|g| {
            found.borrow_mut().push(g)
        });
        let mut found = found.into_inner();
        found.sort_by(|a, b| a.name.cmp(&b.name));
        assert_eq!(
            found.iter().map(|g| g.name.as_str()).collect::<Vec<_>>(),
            ["Lantern", "Made Up"]
        );
        assert_eq!(found[0].exe, real.join("Lantern.exe"));
        assert!(found[1].cover.is_some());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn heroic_container_folder_scans_games_inside_and_never_itself() {
        let root =
            std::env::temp_dir().join(format!("peerparty-heroic-container-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let heroic = root.join("Heroic");
        fs::create_dir_all(heroic.join("Lantern")).unwrap();
        fs::create_dir_all(heroic.join("AlreadyEpic")).unwrap();
        fs::create_dir_all(heroic.join("Prefixes/default/drive_c")).unwrap();
        fs::create_dir_all(root.join("DirectGame")).unwrap();
        fs::write(heroic.join("Lantern/Lantern.exe"), "MZ").unwrap();
        fs::write(heroic.join("AlreadyEpic/Epic.exe"), "MZ").unwrap();
        fs::write(heroic.join("Prefixes/default/drive_c/Tool.exe"), "MZ").unwrap();
        fs::write(root.join("DirectGame/Direct.exe"), "MZ").unwrap();

        let mut store_exes = HashSet::new();
        let mut store_dirs = HashSet::new();
        record_path(&mut store_exes, &heroic.join("AlreadyEpic/Epic.exe"));
        record_path(&mut store_dirs, &heroic.join("AlreadyEpic"));

        let found = std::cell::RefCell::new(Vec::new());
        folder_inner(
            &root,
            &HashSet::new(),
            &store_exes,
            &store_dirs,
            false,
            &|g| found.borrow_mut().push(g),
        );
        let mut names: Vec<String> = found.into_inner().into_iter().map(|g| g.name).collect();
        names.sort();
        assert_eq!(
            names,
            ["DirectGame", "Lantern"],
            "Heroic folder itself, Prefixes, and store-claimed games must not be emitted"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn skips_uninstalled_and_uninstalling_steam_manifests() {
        let root =
            std::env::temp_dir().join(format!("peerparty-stateflags-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let apps = root.join("steamapps");
        for dir in ["Installed", "UpdateQueued", "Downloading", "Uninstalling"] {
            let d = apps.join("common").join(dir);
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join(format!("{dir}.exe")), "MZ").unwrap();
        }
        // StateFlags 4 = FullyInstalled; 6 = FullyInstalled | UpdateRequired;
        // 1026 = UpdateRequired | UpdateRunning (not installed); 2052 = FullyInstalled | Uninstalling.
        for (id, name, flags) in [
            ("101", "Installed", "4"),
            ("102", "UpdateQueued", "6"),
            ("103", "Downloading", "1026"),
            ("104", "Uninstalling", "2052"),
        ] {
            fs::write(
                apps.join(format!("appmanifest_{id}.acf")),
                format!(
                    "\"AppState\"\n{{\n\t\"appid\"\t\t\"{id}\"\n\t\"name\"\t\t\"{name}\"\n\t\"installdir\"\t\t\"{name}\"\n\t\"StateFlags\"\t\t\"{flags}\"\n}}\n"
                ),
            )
            .unwrap();
        }
        let found = std::cell::RefCell::new(Vec::new());
        steam_games(&root, &[apps], &|g| found.borrow_mut().push(g.name));
        let mut names = found.into_inner();
        names.sort();
        assert_eq!(names, ["Installed", "UpdateQueued"]);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn steam_libraries_deduplicates_32_libraries_with_duplicates_and_mixed_case() {
        let root =
            std::env::temp_dir().join(format!("peerparty-steam-libs-32-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let steam = root.join("steam");
        fs::create_dir_all(steam.join("steamapps")).unwrap();

        let mut vdf = String::from("\"libraryfolders\"\n{\n");
        let steam_upper = steam
            .display()
            .to_string()
            .to_uppercase()
            .replace('\\', "\\\\");
        vdf.push_str(&format!(
            "\t\"0\"\n\t{{\n\t\t\"path\"\t\t\"{steam_upper}\"\n\t}}\n"
        ));
        for i in 1..32 {
            let lib_root = root.join(format!("Lib_{i}"));
            fs::create_dir_all(lib_root.join("steamapps")).unwrap();
            let raw = lib_root.display().to_string();
            let escaped = raw.replace('\\', "\\\\");
            let alt_case = if i % 2 == 0 {
                raw.to_uppercase()
            } else {
                raw.to_lowercase()
            }
            .replace('\\', "\\\\");
            vdf.push_str(&format!(
                "\t\"{i}\"\n\t{{\n\t\t\"path\"\t\t\"{escaped}\"\n\t}}\n"
            ));
            // Duplicate with altered ASCII case
            vdf.push_str(&format!(
                "\t\"{i}_dup\"\n\t{{\n\t\t\"path\"\t\t\"{alt_case}\"\n\t}}\n"
            ));
        }
        vdf.push_str("}\n");
        fs::write(steam.join("steamapps").join("libraryfolders.vdf"), &vdf).unwrap();

        let libs = steam_libraries(&steam);
        assert_eq!(libs.len(), 32);
        assert_eq!(libs[0], steam.join("steamapps"));
        for (i, lib) in libs.iter().enumerate().skip(1) {
            assert_eq!(lib, &root.join(format!("Lib_{i}")).join("steamapps"));
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn steam_libraries_deduplicates_missing_paths_without_panicking() {
        let root = std::env::temp_dir().join(format!(
            "peerparty-steam-libs-missing-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let steam = root.join("steam");
        fs::create_dir_all(steam.join("steamapps")).unwrap();

        let missing_a = root.join("DoesNotExist_Alpha");
        let missing_b = root.join("DoesNotExist_Beta");
        let esc = |p: &Path| p.display().to_string().replace('\\', "\\\\");
        let vdf = format!(
            "\"libraryfolders\"\n{{\n\
            \t\"0\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t}}\n\
            \t\"1\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t}}\n\
            \t\"2\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t}}\n\
            \t\"3\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t}}\n\
            \t\"4\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t}}\n\
            }}\n",
            esc(&missing_a),
            esc(&missing_a).to_uppercase(),
            esc(&missing_b),
            esc(&missing_b).to_lowercase(),
            esc(&missing_a),
        );
        fs::write(steam.join("steamapps").join("libraryfolders.vdf"), &vdf).unwrap();

        let libs = steam_libraries(&steam);
        assert_eq!(libs.len(), 3);
        assert_eq!(libs[0], steam.join("steamapps"));
        assert_eq!(libs[1], missing_a.join("steamapps"));
        assert_eq!(libs[2], missing_b.join("steamapps"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn steam_libraries_deduplicates_linked_alias_paths() {
        let root =
            std::env::temp_dir().join(format!("peerparty-steam-libs-link-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let steam = root.join("steam");
        let real_lib = root.join("RealLib");
        let link_lib = root.join("LinkLib");
        let steam_link = root.join("SteamLink");
        fs::create_dir_all(steam.join("steamapps")).unwrap();
        fs::create_dir_all(real_lib.join("steamapps")).unwrap();

        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(&real_lib, &link_lib).is_ok()
            && std::os::unix::fs::symlink(&steam, &steam_link).is_ok();
        #[cfg(windows)]
        let linked = {
            let mk_junction = |link: &Path, target: &Path| {
                std::process::Command::new("cmd")
                    .args(["/C", "mklink", "/J"])
                    .arg(link)
                    .arg(target)
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status()
                    .is_ok_and(|s| s.success())
            };
            mk_junction(&link_lib, &real_lib) && mk_junction(&steam_link, &steam)
        };
        if !linked {
            let _ = fs::remove_dir_all(&root);
            return;
        }

        let esc = |p: &Path| p.display().to_string().replace('\\', "\\\\");
        let vdf = format!(
            "\"libraryfolders\"\n{{\n\
            \t\"0\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t}}\n\
            \t\"1\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t}}\n\
            \t\"2\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t}}\n\
            \t\"3\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t}}\n\
            }}\n",
            esc(&steam_link),
            esc(&real_lib),
            esc(&link_lib),
            esc(&link_lib).to_uppercase(),
        );
        fs::write(steam.join("steamapps").join("libraryfolders.vdf"), &vdf).unwrap();

        let libs = steam_libraries(&steam);
        assert_eq!(libs.len(), 2);
        assert_eq!(libs[0], steam.join("steamapps"));
        assert_eq!(libs[1], real_lib.join("steamapps"));
        let _ = fs::remove_dir_all(&root);
    }
}
