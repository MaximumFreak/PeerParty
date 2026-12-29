//! The game libraries on Linux (`platform::scan_installed_games`):
//!
//! - Steam: its folder (`~/.local/share/Steam`, `~/.steam/steam`, or Flatpak's), the
//!   libraries its `libraryfolders.vdf` lists, and Steam libraries on SD cards and other
//!   removable drives (`/run/media/...`, where SteamOS mounts them). Their app manifests
//!   are read by ui/scan.rs, as on Windows.
//! - Heroic: Epic games through its legendary configuration (`installed.json`), and
//!   its GOG games (`gog_store/installed.json`).
//! - Lutris: each game's configuration (`games/*.yml`), whose `exe` is the program.
//!
//! The parsers take text and return what they found, with tests; the scan only reads
//! files.

use std::fs;
use std::path::{Path, PathBuf};

use crate::heroic::{self, Installed};
use crate::scan::{Game, Source, acf_value, clean_name, steam_games};
use peerparty_rt::os::linux::{home, xdg_dir};

/// Steam's folder: the first of the usual places that has a `steamapps` folder.
pub fn steam_dir() -> Option<PathBuf> {
    steam_roots().into_iter().next()
}

/// Every place a Steam install may be, those that exist, each once.
fn steam_roots() -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    let candidates = [
        xdg_dir("XDG_DATA_HOME", ".local/share").map(|d| d.join("Steam")),
        home().map(|h| h.join(".steam").join("steam")),
        home().map(|h| h.join(".steam").join("root")),
        home().map(|h| h.join(".var/app/com.valvesoftware.Steam/.local/share/Steam")),
    ];
    for dir in candidates.into_iter().flatten() {
        if !dir.join("steamapps").is_dir() {
            continue;
        }
        let real = fs::canonicalize(&dir).unwrap_or(dir);
        if !out.contains(&real) {
            out.push(real);
        }
    }
    out
}

/// The libraries `libraryfolders.vdf` lists (each `"path"`), as `steamapps` folders.
pub fn library_paths(vdf: &str) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for line in vdf.lines() {
        if let Some(path) = acf_value(line, "path") {
            let lib = PathBuf::from(path).join("steamapps");
            if !out.contains(&lib) {
                out.push(lib);
            }
        }
    }
    out
}

/// Steam libraries on removable drives: `<mount>/steamapps` (or `<mount>/SteamLibrary/
/// steamapps`) for each drive under `/run/media` and `/run/media/<user>`, which Steam
/// may not list until the card has been in once.
fn removable_libraries(media: &Path) -> Vec<PathBuf> {
    let mut mounts = Vec::new();
    for e in fs::read_dir(media).into_iter().flatten().flatten() {
        let p = e.path();
        mounts.push(p.clone());
        for inner in fs::read_dir(&p).into_iter().flatten().flatten() {
            mounts.push(inner.path());
        }
    }
    mounts
        .iter()
        .flat_map(|m| {
            [
                m.join("steamapps"),
                m.join("SteamLibrary").join("steamapps"),
            ]
        })
        .filter(|l| l.is_dir())
        .collect()
}

/// Steam's libraries: its own, the listed ones and those on removable drives.
pub fn steam_libraries(steam: &Path) -> Vec<PathBuf> {
    let first = steam.join("steamapps");
    let mut canon_libs = vec![fs::canonicalize(&first).ok()];
    let mut libs = vec![first];
    let vdf =
        fs::read_to_string(steam.join("steamapps").join("libraryfolders.vdf")).unwrap_or_default();
    for lib in library_paths(&vdf)
        .into_iter()
        .chain(removable_libraries(Path::new("/run/media")))
    {
        let canon = fs::canonicalize(&lib).ok();
        let same = libs
            .iter()
            .zip(canon_libs.iter())
            .any(|(l, cl)| l == &lib || (canon.is_some() && cl == &canon));
        if !same {
            canon_libs.push(canon);
            libs.push(lib);
        }
    }
    libs
}

fn strip_yaml_inline_comment(raw: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut prev_ws = true;
    let mut chars = raw.char_indices().peekable();
    while let Some((idx, ch)) = chars.next() {
        if in_double {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
            prev_ws = false;
            continue;
        }
        if in_single {
            if ch == '\'' {
                if chars.peek().is_some_and(|&(_, next)| next == '\'') {
                    let _ = chars.next();
                } else {
                    in_single = false;
                }
            }
            prev_ws = false;
            continue;
        }
        match ch {
            '\'' => in_single = true,
            '"' => in_double = true,
            '#' if prev_ws => return &raw[..idx],
            _ => {}
        }
        prev_ws = ch.is_ascii_whitespace();
    }
    raw
}

fn unquote_yaml_scalar(raw: &str) -> &str {
    let v = strip_yaml_inline_comment(raw).trim();
    if v.len() >= 2
        && ((v.starts_with('"') && v.ends_with('"')) || (v.starts_with('\'') && v.ends_with('\'')))
    {
        &v[1..v.len() - 1]
    } else {
        v
    }
}

fn lutris_game_field(yml: &str, field: &str) -> Option<String> {
    let mut in_game = false;
    for line in yml.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if !line.starts_with([' ', '\t']) {
            in_game = strip_yaml_inline_comment(trimmed).trim() == "game:";
            continue;
        }
        if in_game && let Some(v) = trimmed.strip_prefix(field) {
            let v = unquote_yaml_scalar(v);
            return (!v.is_empty()).then(|| v.to_string());
        }
    }
    None
}

/// A Lutris game's configuration (YAML): the `exe` in its `game:` section, without its
/// quotes. Only that one value is needed, so this reads just that shape.
pub fn lutris_exe(yml: &str) -> Option<String> {
    lutris_game_field(yml, "exe:")
}

fn lutris_working_dir(yml: &str) -> Option<String> {
    lutris_game_field(yml, "working_dir:")
}

/// A Lutris configuration's file name as a name: `some-game-1712345678.yml` is
/// "Some Game" (the slug, without the time Lutris adds).
pub fn lutris_name(file_stem: &str) -> String {
    let slug = match file_stem.rsplit_once('-') {
        Some((head, tail))
            if !head.is_empty() && tail.len() >= 6 && tail.bytes().all(|b| b.is_ascii_digit()) =>
        {
            head
        }
        _ => file_stem,
    };
    slug.split(['-', '_'])
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut c = w.chars();
            c.next()
                .map(|f| f.to_uppercase().chain(c).collect::<String>())
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Every library's games, sent as they're found.
pub fn scan_installed_games(send: &dyn Fn(Game)) {
    if let Some(steam) = steam_dir() {
        steam_games(&steam, &steam_libraries(&steam), send);
    }
    heroic(send);
    lutris(send);
}

fn config_dirs() -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut push_unique = |dir: PathBuf| {
        if !out.contains(&dir) {
            out.push(dir);
        }
    };
    if let Some(c) = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    {
        push_unique(c);
    }
    if let Some(h) = home() {
        push_unique(h.join(".config"));
        push_unique(h.join(".var/app/com.heroicgameslauncher.hgl/config"));
    }
    out
}

fn heroic(send: &dyn Fn(Game)) {
    let home_dir = home();
    let mut seen = heroic::Seen::default();
    for config in config_dirs() {
        heroic::scan_heroic_dir(&config.join("heroic"), home_dir.as_deref(), &mut seen, send);
        let standalone_legendary = config.join("legendary/installed.json");
        for g in heroic::legendary_installed(
            &fs::read_to_string(&standalone_legendary).unwrap_or_default(),
        ) {
            heroic::emit_installed(g, Source::Epic, None, home_dir.as_deref(), &mut seen, send);
        }
    }
    if let Some(h) = home_dir {
        heroic_games_folder(&h.join("Games/Heroic"), &mut seen, send);
    }
}

/// Scans Heroic's default games directory (`~/Games/Heroic/<Game>`) for any game
/// subfolders not already discovered through Heroic's store manifests, skipping
/// `Prefixes` and other non-game folders.
fn heroic_games_folder(root: &Path, seen: &mut heroic::Seen, send: &dyn Fn(Game)) {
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
        let name = dir.file_name().unwrap_or_default().to_string_lossy();
        if crate::scan::is_not_game_folder(&name) {
            continue;
        }
        if seen.has_dir_or_child(&dir) {
            continue;
        }
        heroic::emit_installed(
            Installed {
                app_name: None,
                title: clean_name(&name),
                dir,
                exe: String::new(),
            },
            Source::Folder,
            None,
            None,
            seen,
            send,
        );
    }
}

fn expand_lutris_path(raw: &str, home: Option<&Path>) -> PathBuf {
    let normalized = raw.replace('\\', "/");
    if let Some(h) = home {
        if normalized == "~" {
            return h.to_path_buf();
        }
        if let Some(rest) = normalized.strip_prefix("~/") {
            return h.join(rest);
        }
    }
    PathBuf::from(normalized)
}

fn lutris(send: &dyn Fn(Game)) {
    let home_dir = home();
    let mut dirs = Vec::new();
    let mut push_unique = |dir: PathBuf| {
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    };
    if let Some(d) = xdg_dir("XDG_DATA_HOME", ".local/share") {
        push_unique(d.join("lutris/games"));
    }
    if let Some(d) = xdg_dir("XDG_CONFIG_HOME", ".config") {
        push_unique(d.join("lutris/games"));
    }
    if let Some(h) = &home_dir {
        push_unique(h.join(".local/share/lutris/games"));
        push_unique(h.join(".config/lutris/games"));
        push_unique(h.join(".var/app/net.lutris.Lutris/data/lutris/games"));
        push_unique(h.join(".var/app/net.lutris.Lutris/config/lutris/games"));
    }
    let mut seen = heroic::Seen::default();
    for dir in dirs {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut files: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "yml"))
            .collect();
        files.sort();
        for file in files {
            let Ok(text) = fs::read_to_string(&file) else {
                continue;
            };
            let Some(raw_exe) = lutris_exe(&text) else {
                continue;
            };
            let mut exe = expand_lutris_path(&raw_exe, home_dir.as_deref());
            if exe.is_relative()
                && let Some(wd) = lutris_working_dir(&text)
            {
                exe = expand_lutris_path(&wd, home_dir.as_deref()).join(exe);
            }
            if !exe.is_file() {
                continue;
            }
            let stem = file
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            let dir = exe.parent().unwrap_or(Path::new("/")).to_path_buf();
            // Lutris keeps no store of its own here: its games show among the folders'.
            heroic::emit_installed(
                Installed {
                    app_name: None,
                    title: lutris_name(&stem),
                    dir,
                    exe: exe.to_string_lossy().into_owned(),
                },
                Source::Folder,
                None,
                None,
                &mut seen,
                send,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steam_lists_its_libraries() {
        let vdf = r#""libraryfolders"
{
	"0"
	{
		"path"		"/home/player/.local/share/Steam"
		"label"		""
		"apps"
		{
			"1234570"		"123456789"
		}
	}
	"1"
	{
		"path"		"/run/media/mmcblk0p1"
	}
	"2"
	{
		"path"		"/run/media/mmcblk0p1"
	}
}"#;
        assert_eq!(
            library_paths(vdf),
            [
                PathBuf::from("/home/player/.local/share/Steam/steamapps"),
                PathBuf::from("/run/media/mmcblk0p1/steamapps")
            ]
        );
        assert!(library_paths("").is_empty());
    }

    #[test]
    fn removable_drives_with_a_library_are_found() {
        let media =
            std::env::temp_dir().join(format!("peerparty-media-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&media);
        fs::create_dir_all(media.join("card/steamapps")).unwrap();
        fs::create_dir_all(media.join("player/usb/SteamLibrary/steamapps")).unwrap();
        fs::create_dir_all(media.join("photos")).unwrap();
        let mut got = removable_libraries(&media);
        got.sort();
        assert_eq!(
            got,
            [
                media.join("card/steamapps"),
                media.join("player/usb/SteamLibrary/steamapps")
            ]
        );
        let _ = fs::remove_dir_all(&media);
    }

    #[test]
    fn heroics_games_folder_scans_subfolders_and_skips_prefixes_and_seen() {
        let root =
            std::env::temp_dir().join(format!("peerparty-heroic-dir-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("Starlight")).unwrap();
        fs::create_dir_all(root.join("AlreadySeen")).unwrap();
        fs::create_dir_all(root.join("Prefixes/default/drive_c")).unwrap();
        fs::write(root.join("Starlight/Starlight.exe"), "MZ").unwrap();
        fs::write(root.join("AlreadySeen/Seen.exe"), "MZ").unwrap();
        fs::write(root.join("Prefixes/default/drive_c/Tool.exe"), "MZ").unwrap();

        let mut seen = heroic::Seen::default();
        seen.record_dir(&root.join("AlreadySeen"));
        let out = std::cell::RefCell::new(Vec::new());
        heroic_games_folder(&root, &mut seen, &|g| out.borrow_mut().push(g));
        let names: Vec<String> = out.into_inner().into_iter().map(|g| g.name).collect();
        assert_eq!(names, ["Starlight"]);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn lutris_configurations_name_their_program() {
        let yml = "game:\n  exe: \"/home/player/Games/tidewatch/drive_c/Tidewatch/Tidewatch.exe\"\n  prefix: /home/player/Games/tidewatch\nsystem: {}\nwine:\n  exe: /not/this\n";
        assert_eq!(
            lutris_exe(yml).as_deref(),
            Some("/home/player/Games/tidewatch/drive_c/Tidewatch/Tidewatch.exe")
        );
        assert_eq!(
            expand_lutris_path(
                "~/Games\\tidewatch\\drive_c\\Tidewatch.exe",
                Some(Path::new("/home/player"))
            ),
            PathBuf::from("/home/player/Games/tidewatch/drive_c/Tidewatch.exe")
        );
        assert_eq!(
            expand_lutris_path("/opt/games\\App.exe", Some(Path::new("/home/player"))),
            PathBuf::from("/opt/games/App.exe")
        );
        assert_eq!(
            lutris_exe("system:\n  exe: /x\n"),
            None,
            "only the game section's"
        );
        assert_eq!(
            lutris_exe("game:\n  # exe: commented\n  exe: /g/x.exe\n").as_deref(),
            Some("/g/x.exe")
        );
        assert_eq!(
            lutris_exe("game: # inline comment\n  exe: \"/g/x.exe\" # note\n").as_deref(),
            Some("/g/x.exe")
        );
        assert_eq!(
            lutris_exe("game:\n  exe: \"/g/mismatched'\n").as_deref(),
            Some("\"/g/mismatched'")
        );
        assert_eq!(
            lutris_working_dir("game:\n  exe: bin/app.exe\n  working_dir: ~/Games/demo # dir\n")
                .as_deref(),
            Some("~/Games/demo")
        );
        assert_eq!(lutris_exe("game:\n  exe:\n"), None);
        assert_eq!(
            lutris_name("night-market-heist-1712345678"),
            "Night Market Heist"
        );
        assert_eq!(lutris_name("tidewatch"), "Tidewatch");
        assert_eq!(
            lutris_name("orbit-couriers-2"),
            "Orbit Couriers 2",
            "a short number is the name's own"
        );
    }

    #[test]
    fn strip_yaml_inline_comment_handles_escaped_quotes() {
        assert_eq!(
            strip_yaml_inline_comment("\"foo \\\"bar\\\" #1/app.exe\" # real comment"),
            "\"foo \\\"bar\\\" #1/app.exe\" "
        );
        assert_eq!(
            strip_yaml_inline_comment("\"dir\\\\\" # after escaped backslash"),
            "\"dir\\\\\" "
        );
        assert_eq!(
            strip_yaml_inline_comment("'it''s #1/app.exe' # real comment"),
            "'it''s #1/app.exe' "
        );
        assert_eq!(
            strip_yaml_inline_comment("\"foo\"#not-a-comment"),
            "\"foo\"#not-a-comment"
        );
        assert_eq!(
            strip_yaml_inline_comment("plain/path.exe # tail"),
            "plain/path.exe "
        );
    }
}
