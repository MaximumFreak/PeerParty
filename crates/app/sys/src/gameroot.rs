//! The game's install folder, for following the programs a game starts (the hook's
//! child.rs, through `PEERPARTY_GAME_ROOT`): a starter in it hands PeerParty on to the
//! game it starts, and anything outside it (a store's client, a browser, a system tool)
//! is left alone.
//!
//! Where it comes from, first match wins:
//! 1. A Steam library: `<library>\steamapps\common\<game>`.
//! 2. Epic's install list (its manifests' `InstallLocation`).
//! 3. One of the window's game folders (Settings, `C:\Games` to begin with): the folder
//!    under it that holds the game.
//! 4. Unreal's layout, `<root>\<Project>\Binaries\<Platform>\` with `<root>\Engine`.
//! 5. The program's folder, climbing out of folders named like a build's
//!    (`bin`, `Binaries`, `Win64`, `x64`, ...).
//!
//! Never a drive's root, Windows, Program Files, the user's folder or a library's own
//! root: a folder that wide would follow programs that aren't the game's.

use std::path::{Component, Path, PathBuf};

/// Folder names a game's program sits in below the game's own folder.
const BUILD_DIRS: [&str; 18] = [
    "bin",
    "bin32",
    "bin64",
    "binaries",
    "win32",
    "win64",
    "x64",
    "x86",
    "x86_64",
    "compat",
    "game",
    "content",
    "wingdk",
    "shipping",
    "release",
    "retail",
    "windows",
    "windowsnoeditor",
];

fn lower(p: &Path) -> String {
    let mut s = p.to_string_lossy().replace('/', "\\");
    s.truncate(s.trim_end_matches('\\').len());
    s.make_ascii_lowercase();
    s
}

fn name_of(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

fn wide_env_dirs() -> &'static [String] {
    static WIDE_ENV_DIRS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    WIDE_ENV_DIRS.get_or_init(|| {
        [
            "SystemRoot",
            "ProgramFiles",
            "ProgramFiles(x86)",
            "ProgramW6432",
            "ProgramData",
            "USERPROFILE",
            "LOCALAPPDATA",
            "APPDATA",
            "HOME",
            "XDG_DATA_HOME",
        ]
        .into_iter()
        .filter_map(|k| std::env::var_os(k).map(|v| lower(Path::new(&v))))
        .collect()
    })
}

/// Folders too wide to be one game's.
fn too_wide(dir: &Path) -> bool {
    let d = lower(dir);
    if wide_env_dirs().iter().any(|w| *w == d) {
        return true;
    }
    // A drive's root, or a folder libraries are made of.
    let parts = dir
        .components()
        .filter(|c| !matches!(c, Component::RootDir))
        .count();
    if parts <= 1 {
        return true;
    }
    matches!(
        name_of(dir).as_str(),
        "games"
            | "common"
            | "steamapps"
            | "steamlibrary"
            | "steam"
            | "epic games"
            | "gog games"
            | "gog galaxy"
            | "xboxgames"
            | "program files"
            | "program files (x86)"
            | "users"
            | "home"
    )
}

/// The game's folder for the program `exe` (a full path), and how it was found.
pub fn find(exe: &Path, folders: &[PathBuf]) -> Option<(PathBuf, &'static str)> {
    let dir = exe.parent()?;
    let found = steam(dir)
        .map(|r| (r, "its Steam library folder"))
        .or_else(|| epic(dir).map(|r| (r, "Epic's install list")))
        .or_else(|| under_folders(dir, folders).map(|r| (r, "one of your game folders")))
        .or_else(|| unreal(dir).map(|r| (r, "Unreal's folder layout")))
        .unwrap_or_else(|| (climb(dir), "the program's folder"));
    (!too_wide(&found.0)).then_some(found)
}

/// `<library>\steamapps\common\<game>`.
fn steam(dir: &Path) -> Option<PathBuf> {
    dir.ancestors()
        .find(|a| {
            a.parent().is_some_and(|p| {
                name_of(p) == "common" && p.parent().is_some_and(|s| name_of(s) == "steamapps")
            })
        })
        .map(Path::to_path_buf)
}

fn skip_ws(bytes: &[u8], mut i: usize) -> usize {
    while bytes.get(i).is_some_and(u8::is_ascii_whitespace) {
        i += 1;
    }
    i
}

fn scan_json_string_end(bytes: &[u8], start: usize) -> Option<usize> {
    if bytes.get(start) != Some(&b'"') {
        return None;
    }
    let mut i = start + 1;
    while let Some(&b) = bytes.get(i) {
        if b == b'\\' {
            i += 2;
            continue;
        }
        if b == b'"' {
            return Some(i + 1);
        }
        i += 1;
    }
    None
}

fn skip_json_value(bytes: &[u8], start: usize) -> Option<usize> {
    let i = skip_ws(bytes, start);
    let &first = bytes.get(i)?;
    if first == b'"' {
        return scan_json_string_end(bytes, i);
    }
    if first == b'{' || first == b'[' {
        let mut depth = 0usize;
        let mut pos = i;
        while let Some(&b) = bytes.get(pos) {
            match b {
                b'"' => pos = scan_json_string_end(bytes, pos)?,
                b'{' | b'[' => {
                    depth += 1;
                    pos += 1;
                }
                b'}' | b']' => {
                    depth = depth.checked_sub(1)?;
                    pos += 1;
                    if depth == 0 {
                        return Some(pos);
                    }
                }
                _ => pos += 1,
            }
        }
        return None;
    }
    let mut pos = i;
    while let Some(&b) = bytes.get(pos) {
        if matches!(b, b',' | b'}' | b']') || b.is_ascii_whitespace() {
            break;
        }
        pos += 1;
    }
    (pos > i).then_some(pos)
}

/// Extracts top-level `"InstallLocation"` from an Epic `.item` manifest without building
/// a full `serde_json::Value` DOM tree.
fn epic_install_location(text: &str) -> Option<String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let bytes = text.as_bytes();
    let mut i = skip_ws(bytes, 0);
    if bytes.get(i) != Some(&b'{') {
        return None;
    }
    i = skip_ws(bytes, i + 1);
    if bytes.get(i) == Some(&b'}') {
        return None;
    }
    loop {
        let k_end = scan_json_string_end(bytes, i)?;
        let raw_key = text.get(i + 1..k_end - 1)?;
        let is_install_loc = if raw_key.contains('\\') {
            serde_json::from_str::<String>(text.get(i..k_end)?)
                .ok()
                .is_some_and(|k| k == "InstallLocation")
        } else {
            raw_key == "InstallLocation"
        };
        i = skip_ws(bytes, k_end);
        if bytes.get(i) != Some(&b':') {
            return None;
        }
        i = skip_ws(bytes, i + 1);
        if is_install_loc {
            let v_end = scan_json_string_end(bytes, i)?;
            return serde_json::from_str::<String>(text.get(i..v_end)?).ok();
        }
        i = skip_ws(bytes, skip_json_value(bytes, i)?);
        match bytes.get(i) {
            Some(b',') => i = skip_ws(bytes, i + 1),
            _ => return None,
        }
    }
}

/// The install folder from Epic's manifests that holds `dir`.
fn epic(dir: &Path) -> Option<PathBuf> {
    let data = std::env::var_os("ProgramData")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
    let manifests = data.join(r"Epic\EpicGamesLauncher\Data\Manifests");
    let d = lower(dir) + "\\";
    std::fs::read_dir(manifests)
        .ok()?
        .flatten()
        .filter(|e| {
            e.path()
                .extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("item"))
        })
        .filter_map(|e| std::fs::read_to_string(e.path()).ok())
        .filter_map(|t| {
            let p = PathBuf::from(epic_install_location(&t)?);
            let low = lower(&p);
            d.strip_prefix(&low)
                .is_some_and(|rest| rest.starts_with('\\'))
                .then_some((p, low.len()))
        })
        .max_by_key(|(_, len)| *len)
        .map(|(p, _)| p)
}

/// The folder right below one of `folders` that holds `dir`.
fn under_folders(dir: &Path, folders: &[PathBuf]) -> Option<PathBuf> {
    let d = lower(dir);
    let f = folders
        .iter()
        .filter(|f| !f.as_os_str().is_empty())
        .filter_map(|f| {
            let low = lower(f);
            d.strip_prefix(&low)
                .is_some_and(|rest| rest.starts_with('\\'))
                .then_some(low)
        })
        .max_by_key(String::len)?;
    dir.ancestors()
        .find(|a| a.parent().is_some_and(|p| lower(p) == f))
        .map(Path::to_path_buf)
}

/// `<root>\<Project>\Binaries\<Platform>` with `<root>\Engine` beside the project.
fn unreal(dir: &Path) -> Option<PathBuf> {
    let binaries = dir.parent()?;
    if name_of(binaries) != "binaries" {
        return None;
    }
    let root = binaries.parent()?.parent()?;
    root.join("Engine").is_dir().then(|| root.to_path_buf())
}

/// `dir`, climbing out of build-named folders.
fn climb(dir: &Path) -> PathBuf {
    let mut d = dir;
    while BUILD_DIRS.contains(&name_of(d).as_str()) {
        match d.parent() {
            Some(p) if !too_wide(p) => d = p,
            _ => break,
        }
    }
    d.to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[cfg(windows)]
    #[test]
    fn steam_and_game_folders() {
        let p = Path::new(r"D:\SteamLibrary\steamapps\common\Some Game\Binaries\Win64");
        assert_eq!(
            steam(p).unwrap(),
            Path::new(r"D:\SteamLibrary\steamapps\common\Some Game")
        );
        assert!(steam(Path::new(r"D:\Games\Some Game")).is_none());
        let folders = [PathBuf::from(r"C:\Games"), PathBuf::from(r"D:\Games\")];
        assert_eq!(
            under_folders(Path::new(r"c:\games\Some Game\bin"), &folders).unwrap(),
            Path::new(r"c:\games\Some Game")
        );
        assert_eq!(
            under_folders(Path::new(r"D:\Games\Other\x64\Release"), &folders).unwrap(),
            Path::new(r"D:\Games\Other")
        );
        assert!(under_folders(Path::new(r"C:\Games"), &folders).is_none());
        assert!(under_folders(Path::new(r"C:\Gamesish\X"), &folders).is_none());
    }

    #[cfg(windows)]
    #[test]
    fn climbs_out_of_build_folders_but_not_too_far() {
        assert_eq!(
            climb(Path::new(r"E:\Stuff\Some Game\bin\x64")),
            Path::new(r"E:\Stuff\Some Game")
        );
        assert_eq!(
            climb(Path::new(r"E:\Stuff\Some Game")),
            Path::new(r"E:\Stuff\Some Game")
        );
        // A drive's root is never the game's folder.
        assert_eq!(climb(Path::new(r"E:\bin")), Path::new(r"E:\bin"));
        assert_eq!(
            find(Path::new(r"E:\bin\game.exe"), &[]).unwrap().0,
            Path::new(r"E:\bin")
        );
        assert!(find(Path::new(r"E:\game.exe"), &[]).is_none());
        assert!(too_wide(Path::new(r"D:\SteamLibrary\steamapps\common")));
        assert!(too_wide(Path::new(r"C:\Games")));
        assert!(!too_wide(Path::new(r"C:\Games\Some Game")));
    }

    #[test]
    fn finds_unreal_layouts() {
        let base = std::env::temp_dir().join(format!("peerparty-root-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("Some Game");
        let bin = root.join("Proj").join("Binaries").join("Win64");
        fs::create_dir_all(&bin).unwrap();
        assert!(unreal(&bin).is_none(), "no Engine folder yet");
        fs::create_dir_all(root.join("Engine")).unwrap();
        assert_eq!(unreal(&bin).unwrap(), root);
        let (found, _) = find(&bin.join("Proj-Win64-Shipping.exe"), &[]).unwrap();
        assert_eq!(found, root);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn rejects_home_directory_as_too_wide() {
        assert!(too_wide(Path::new("/home")));
        if let Some(home) = std::env::var_os("HOME") {
            let home_path = PathBuf::from(home);
            assert!(too_wide(&home_path));
            assert!(find(&home_path.join("game.exe"), &[]).is_none());
        }
    }

    #[test]
    fn epic_install_location_extracts_top_level_field_only() {
        let manifest = r#"{
            "Nested": { "InstallLocation": "C:\\Wrong\\Path" },
            "List": [1, "two", { "a": "b]c" }],
            "Flag": true,
            "InstallLocation": "D:\\Epic Games\\SampleGame",
            "Trailing": 42
        }"#;
        assert_eq!(
            epic_install_location(manifest).as_deref(),
            Some(r"D:\Epic Games\SampleGame")
        );
        assert_eq!(
            epic_install_location("\u{feff}{\"Install\\u004cocation\":\"C:\\\\Game\"}").as_deref(),
            Some(r"C:\Game")
        );
        assert_eq!(epic_install_location(r#"{"InstallLocation": null}"#), None);
        assert_eq!(epic_install_location(r#"{"Other": 1}"#), None);
        assert_eq!(epic_install_location("[]"), None);
    }
}
