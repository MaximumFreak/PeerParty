//! Finding installed games: Steam's app manifests (here, from wherever the system keeps
//! Steam), each store's own records (`crate::scan_installed_games`: Epic, GOG Galaxy
//! and the Xbox app on Windows, Heroic and Lutris on Linux), and the subfolders of the
//! player's game folders (`peerparty_rt::os::default_games_dir` to begin with), whose
//! program is picked by mainexe.rs. Nothing here is specific to one PC.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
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
    scan_with(folders, |f| {
        let _ = tx.send(f);
    });
}

/// Scans everything, invoking `emit` for each game as it is found and once with
/// `Found::Done` when finished.
pub fn scan_with(folders: Vec<PathBuf>, emit: impl Fn(Found)) {
    let send = |g: Game| {
        emit(Found::Game(g));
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
        let shortcuts = if cfg!(windows) && !folders.is_empty() {
            std::thread::scope(|s| {
                let lnk = s.spawn(|| crate::lnk::collect_shortcut_targets(&folders));
                crate::scan_installed_games(&record_and_send);
                lnk.join().unwrap_or_default()
            })
        } else {
            crate::scan_installed_games(&record_and_send);
            HashSet::new()
        };
        let (store_exes, store_dirs) = (store_exes.into_inner(), store_dirs.into_inner());
        for root in folders {
            folder_inner(&root, &shortcuts, &store_exes, &store_dirs, false, &send);
        }
    }
    emit(Found::Done);
}

/// `PEERPARTY_LIBRARY`'s folder, when it names one.
fn shown_library() -> Option<PathBuf> {
    std::env::var_os(peerparty_protocol::env::LIBRARY)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute() && p.is_dir())
}

pub use crate::mainexe::clean_name;

// ---- Steam ----

/// Steam's own folder, where the system keeps it (`platform::steam_dir`).
pub fn steam_dir() -> Option<PathBuf> {
    crate::steam_dir()
}

/// Extracts the next double-quoted VDF token from `s`, borrowing when it contains no `\`.
pub(crate) fn take_vdf_quoted(s: &str) -> Option<(Cow<'_, str>, &str)> {
    let start = s.find('"')?;
    let rest = s.get(start + 1..)?;
    for (i, &b) in rest.as_bytes().iter().enumerate() {
        match b {
            b'"' => return Some((Cow::Borrowed(rest.get(..i)?), rest.get(i + 1..)?)),
            b'\\' => return take_vdf_quoted_escaped(rest, i),
            _ => {}
        }
    }
    None
}

/// Unescapes `\"` and `\\` starting at byte index `first_bs` inside a quoted VDF token.
fn take_vdf_quoted_escaped(rest: &str, first_bs: usize) -> Option<(Cow<'_, str>, &str)> {
    let mut out = String::with_capacity(rest.len());
    out.push_str(&rest[..first_bs]);
    let mut chars = rest[first_bs..].chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => return None,
            }
        } else if ch == '"' {
            return Some((Cow::Owned(out), chars.as_str()));
        } else {
            out.push(ch);
        }
    }
    None
}

/// Core metadata extracted in one pass from a Steam `appmanifest_*.acf` file.
#[derive(Default)]
struct AcfFields<'a> {
    appid: Option<Cow<'a, str>>,
    name: Option<Cow<'a, str>>,
    installdir: Option<Cow<'a, str>>,
    state_flags: Option<Cow<'a, str>>,
}

/// Extracts `appid`, `name`, `installdir`, and `StateFlags` in a single pass with
/// first-match semantics (non-empty value, case-insensitive key) and early exit.
fn extract_acf_fields(text: &str) -> AcfFields<'_> {
    let mut fields = AcfFields::default();
    let mut found = 0u8;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("//") {
            continue;
        }
        let Some((key, rest)) = take_vdf_quoted(trimmed) else {
            continue;
        };
        let slot = if key.eq_ignore_ascii_case("appid") {
            &mut fields.appid
        } else if key.eq_ignore_ascii_case("name") {
            &mut fields.name
        } else if key.eq_ignore_ascii_case("installdir") {
            &mut fields.installdir
        } else if key.eq_ignore_ascii_case("StateFlags") {
            &mut fields.state_flags
        } else {
            continue;
        };
        if slot.is_some() {
            continue;
        }
        let Some((val, _)) = take_vdf_quoted(rest) else {
            continue;
        };
        if !val.is_empty() {
            *slot = Some(val);
            found += 1;
            if found == 4 {
                break;
            }
        }
    }
    fields
}

/// A top-level `"key"  "value"` from a single line of a Steam .acf / .vdf file.
fn acf_line_value<'a>(line: &'a str, key: &str) -> Option<std::borrow::Cow<'a, str>> {
    let trimmed = line.trim();
    let (k, rest) = (!trimmed.starts_with("//")).then(|| take_vdf_quoted(trimmed))??;
    let (v, _) = k
        .eq_ignore_ascii_case(key)
        .then(|| take_vdf_quoted(rest))??;
    (!v.is_empty()).then_some(v)
}

/// A top-level `"key"  "value"` from a Steam .acf / .vdf (KeyValues) file.
pub fn acf_value(text: &str, key: &str) -> Option<String> {
    text.lines()
        .find_map(|line| acf_line_value(line, key).map(std::borrow::Cow::into_owned))
}

/// Returns all `steamapps` library directories referenced by `steam`'s `libraryfolders.vdf`.
pub fn steam_libraries(steam: &Path) -> Vec<PathBuf> {
    let first = steam.join("steamapps");
    let mut libs = vec![first.clone()];
    if let Ok(vdf) = crate::read_to_string_bounded(
        &first.join("libraryfolders.vdf"),
        crate::MAX_SCAN_FILE_BYTES,
    ) {
        let mut seen_lower = HashSet::new();
        seen_lower.insert(first.as_os_str().as_encoded_bytes().to_ascii_lowercase());
        let mut seen_canon = HashSet::new();
        let mut initial_canon_checked = false;
        for line in vdf.lines() {
            if let Some(path) = acf_line_value(line, "path") {
                let lib = PathBuf::from(path.as_ref()).join("steamapps");
                let lib_lower = lib.as_os_str().as_encoded_bytes().to_ascii_lowercase();
                if !seen_lower.insert(lib_lower) {
                    continue;
                }
                if let Ok(canon) = fs::canonicalize(&lib) {
                    if !initial_canon_checked {
                        initial_canon_checked = true;
                        if let Ok(ic) = fs::canonicalize(&first) {
                            seen_canon.insert(ic);
                        }
                    }
                    if !seen_canon.insert(canon) {
                        continue;
                    }
                }
                libs.push(lib);
            }
        }
    }
    libs
}

/// Steam's cached library art for an app: (portrait capsule, landscape header).
fn steam_art(
    cache: &Path,
    cache_entries: &HashMap<OsString, Option<bool>>,
    id: &str,
) -> (Option<PathBuf>, Option<PathBuf>) {
    if cache_entries.is_empty() {
        return (None, None);
    }
    const COVER_NAME: &str = "library_600x900.jpg";
    const HEADER_NAME: &str = "header.jpg";
    let flat_file = |name: &str| match cache_entries.get(OsStr::new(name))? {
        Some(true) => Some(cache.join(name)),
        Some(false) => None,
        None => Some(cache.join(name)).filter(|p| p.is_file()),
    };
    let mut name_buf = String::with_capacity(id.len() + 1 + COVER_NAME.len());
    name_buf.push_str(id);
    name_buf.push('_');
    name_buf.push_str(COVER_NAME);
    let mut cover = flat_file(&name_buf);
    name_buf.truncate(id.len() + 1);
    name_buf.push_str(HEADER_NAME);
    let mut header = flat_file(&name_buf);
    if (cover.is_some() && header.is_some())
        || !matches!(cache_entries.get(OsStr::new(id)), Some(Some(false) | None))
    {
        return (cover, header);
    }
    let dir = cache.join(id);
    let (mut cover_top, mut header_top) = (cover.is_some(), header.is_some());
    if (!cover_top || !header_top)
        && let Ok(entries) = fs::read_dir(&dir)
    {
        for e in entries.flatten() {
            let Ok(ft) = e.file_type() else { continue };
            let name = e.file_name();
            let is_cover = !cover_top && name == COVER_NAME;
            let is_art = is_cover || (!header_top && name == HEADER_NAME);
            if !ft.is_dir() && !ft.is_symlink() && !is_art {
                continue;
            }
            let p = e.path();
            if ft.is_dir() || (ft.is_symlink() && p.is_dir()) {
                cover = cover.or_else(|| Some(p.join(COVER_NAME)).filter(|c| c.is_file()));
                header = header.or_else(|| Some(p.join(HEADER_NAME)).filter(|c| c.is_file()));
            } else if is_art && (ft.is_file() || (ft.is_symlink() && p.is_file())) {
                if is_cover {
                    (cover, cover_top) = (Some(p), true);
                } else {
                    (header, header_top) = (Some(p), true);
                }
            }
            if cover_top && header_top {
                break;
            }
        }
    }
    (cover, header)
}

#[path = "scan_par.rs"]
mod scan_par;
pub(crate) use scan_par::par_filter_map;

pub(crate) fn is_appmanifest_acf(name: &OsStr) -> bool {
    const PREFIX: &[u8] = b"appmanifest_";
    const SUFFIX: &[u8] = b".acf";
    let bytes = name.as_encoded_bytes();
    let Some(head) = bytes.get(..PREFIX.len()) else {
        return false;
    };
    let Some(tail_start) = bytes.len().checked_sub(SUFFIX.len()) else {
        return false;
    };
    if tail_start < PREFIX.len() || !head.eq_ignore_ascii_case(PREFIX) {
        return false;
    }
    bytes
        .get(tail_start..)
        .is_some_and(|tail| tail.eq_ignore_ascii_case(SUFFIX))
}

fn scan_steam_manifest(
    cache: &Path,
    cache_entries: &HashMap<OsString, Option<bool>>,
    lib: &Path,
    manifest: &Path,
) -> Option<Game> {
    let text = crate::read_to_string_bounded(manifest, crate::MAX_SCAN_FILE_BYTES).ok()?;
    let fields = extract_acf_fields(&text);
    let (Some(id), Some(name), Some(installdir)) = (fields.appid, fields.name, fields.installdir)
    else {
        return None;
    };
    if id == STEAMWORKS_SAMPLE || STEAM_TOOLS.iter().any(|t| name.starts_with(t)) {
        return None;
    }
    // Skip manifests that explicitly mark the app as not fully installed (e.g.
    // queued/paused initial download) or currently uninstalling. Synthetic
    // manifests that omit `StateFlags` are still accepted.
    if let Some(flags) = fields.state_flags.and_then(|v| v.parse::<u32>().ok())
        && ((flags & 4) == 0 || (flags & 2048) != 0)
    {
        return None;
    }
    let name = name.into_owned();
    // A full path stays as it is (`join` replaces): a recording's library
    // (PEERPARTY_LIBRARY) lists a game installed in the real one that way.
    let dir = lib.join("common").join(installdir.as_ref());
    let exe = mainexe::find(&dir)?;
    let (cover, art) = steam_art(cache, cache_entries, &id);
    Some(Game {
        name,
        exe,
        dir,
        source: Source::Steam,
        cover,
        art,
    })
}

/// The games in Steam's libraries `libs` (`steam`: Steam's own folder, for the art).
pub fn steam_games(steam: &Path, libs: &[PathBuf], send: &dyn Fn(Game)) {
    let mut manifests = Vec::new();
    for lib in libs {
        let Ok(entries) = fs::read_dir(lib) else {
            continue;
        };
        for e in entries.flatten() {
            if is_appmanifest_acf(&e.file_name()) {
                manifests.push((lib.as_path(), e.path()));
            }
        }
    }
    let cache = steam.join("appcache").join("librarycache");
    let cache_entries: HashMap<OsString, Option<bool>> = fs::read_dir(&cache)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name();
            let b = name.as_encoded_bytes();
            let keep = b.ends_with(b"_library_600x900.jpg") || b.ends_with(b"_header.jpg");
            if !keep && (b.is_empty() || !b.iter().all(u8::is_ascii_digit)) {
                return None;
            }
            let f = e.file_type().ok().filter(|f| !f.is_symlink());
            Some((name, f.map(|f| f.is_file())))
        })
        .collect();
    for game in par_filter_map(&manifests, |(lib, path)| {
        scan_steam_manifest(&cache, &cache_entries, lib, path)
    }) {
        send(game);
    }
}

// ---- folders of games ----

fn record_path(set: &mut HashSet<String>, path: &Path) {
    set.insert(peerparty_rt::store::key_of(path));
    if let Ok(real) = fs::canonicalize(path)
        && real != path
    {
        set.insert(peerparty_rt::store::key_of(&real));
    }
}

pub(crate) fn has_path(set: &HashSet<String>, path: &Path) -> bool {
    if set.is_empty() {
        return false;
    }
    set.contains(&peerparty_rt::store::key_of(path))
        || fs::canonicalize(path)
            .ok()
            .is_some_and(|real| real != path && set.contains(&peerparty_rt::store::key_of(&real)))
}

fn scan_folder_entry(
    dir: &Path,
    name: &str,
    shortcuts: &HashSet<String>,
    store_exes: &HashSet<String>,
    in_container: bool,
) -> Option<Game> {
    let exe = mainexe::find_with_shortcuts(dir, Some(shortcuts))?;
    if in_container && has_path(store_exes, &exe) {
        return None;
    }
    let icon = dir.join("icon.png");
    Some(Game {
        name: clean_name(name),
        exe,
        source: Source::Folder,
        cover: None,
        art: icon.is_file().then_some(icon),
        dir: dir.to_path_buf(),
    })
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
        .filter_map(|e| {
            let ft = e.file_type().ok()?;
            if ft.is_dir() {
                Some(e.path())
            } else if ft.is_symlink() {
                let path = e.path();
                path.is_dir().then_some(path)
            } else {
                None
            }
        })
        .collect();
    dirs.sort();
    let mut containers = Vec::new();
    let mut game_dirs = Vec::with_capacity(dirs.len());
    for dir in dirs {
        let name = dir.file_name().unwrap_or_default().to_string_lossy();
        if is_not_game_folder(&name) {
            continue;
        }
        if !in_container
            && CONTAINER_FOLDERS
                .iter()
                .any(|n| n.eq_ignore_ascii_case(&name))
        {
            containers.push(dir);
            continue;
        }
        if in_container && has_path(store_dirs, &dir) {
            continue;
        }
        let name = name.into_owned();
        game_dirs.push((dir, name));
    }
    for dir in containers {
        folder_inner(&dir, shortcuts, store_exes, store_dirs, true, send);
    }
    for game in par_filter_map(&game_dirs, |(dir, name)| {
        scan_folder_entry(dir, name, shortcuts, store_exes, in_container)
    }) {
        send(game);
    }
}

/// A game for a program that no library knows (added by hand, or only in Recent).
pub fn loose(exe: &Path, source: Source) -> Game {
    let dir = exe.parent().unwrap_or(Path::new("")).to_path_buf();
    // A program called Game.exe or Launcher.exe says less than its folder does.
    let stem = exe.file_stem().unwrap_or_default().to_string_lossy();
    let folder = dir.file_name().map(OsStr::to_string_lossy);
    let name = match folder {
        Some(f)
            if !f.eq_ignore_ascii_case("bin")
                && !f.eq_ignore_ascii_case("win64")
                && !f.eq_ignore_ascii_case("x64")
                && !f.eq_ignore_ascii_case("compat") =>
        {
            clean_name(&f)
        }
        _ => stem.into_owned(),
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
    fn clean_name_collapses_whitespace_tags_and_unicode() {
        assert_eq!(clean_name(""), "");
        assert_eq!(clean_name("   \t\n\u{00A0}  "), "   \t\n\u{00A0}  ");
        assert_eq!(
            clean_name("  (tag)  Alpha\t\n  Beta\u{3000}\u{00A0}Gamma  [v2] "),
            "Alpha Beta Gamma"
        );
        assert_eq!(clean_name("Game® (2024) [DLC]™"), "Game® ™");
        assert_eq!(clean_name("Café   du   Monde (FR)"), "Café du Monde");
        assert_eq!(clean_name("Nested ((a [b]) c) Title"), "Nested Title");
        assert_eq!(clean_name("foo(bar)baz"), "foobaz");
        assert_eq!(clean_name("foo (bar)baz"), "foo baz");
        assert_eq!(clean_name(")Unmatched] Title"), ")Unmatched] Title");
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
    fn extract_acf_fields_matches_acf_value_and_handles_edge_cases() {
        let acf = concat!(
            "\"AppState\"\n{\n",
            "\t// \"appid\" \"999999\"\n",
            "\t\"name\" \"\"\n",
            "\t\"appid\"\t\t\"424242\"\n",
            "\t\"STATEFLAGS\"\t\t\"4\"\n",
            "\t\"name\"\t\t\"Title \\\"Quoted\\\" \\\\ Path\"\n",
            "\t\"installdir\"\t\t\"D:\\\\Games\\\\Sample\"\n",
            "\t\"appid\"\t\t\"111111\"\n",
            "\t\"InstalledDepots\"\n\t{\n\t\t\"424243\"\n\t\t{\n",
            "\t\t\t\"manifest\"\t\t\"1234567890\"\n\t\t}\n\t}\n",
            "\t\"MountedDepots\"\n\t{\n\t\t\"424243\"\t\t\"1234567890\"\n\t}\n",
            "}\n",
        );
        let fields = extract_acf_fields(acf);
        assert!(matches!(fields.appid, Some(Cow::Borrowed("424242"))));
        assert!(matches!(fields.state_flags, Some(Cow::Borrowed("4"))));
        assert!(matches!(fields.name, Some(Cow::Owned(_))));
        assert!(matches!(fields.installdir, Some(Cow::Owned(_))));
        assert_eq!(fields.appid.as_deref(), acf_value(acf, "appid").as_deref());
        assert_eq!(fields.name.as_deref(), acf_value(acf, "name").as_deref());
        assert_eq!(
            fields.installdir.as_deref(),
            acf_value(acf, "installdir").as_deref()
        );
        assert_eq!(
            fields.state_flags.as_deref(),
            acf_value(acf, "StateFlags").as_deref()
        );

        let partial = concat!(
            "\"appid\" \"unterminated\n",
            "\"name\" \"trailing_bs\\\n",
            "\"installdir\"\n",
            "\"appid\" \"77\"\n",
            "\"unknown_esc\" \"\\x\"\n",
        );
        let p = extract_acf_fields(partial);
        assert_eq!(p.appid.as_deref(), Some("77"));
        assert_eq!(p.name, None);
        assert_eq!(p.installdir, None);
        assert_eq!(p.state_flags, None);
        assert_eq!(acf_value(partial, "unknown_esc").as_deref(), Some("\\x"));
        assert_eq!(extract_acf_fields("").appid, None);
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
            found.borrow_mut().push(g);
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

    #[test]
    fn is_appmanifest_acf_matches_case_insensitive_manifests_only() {
        for name in [
            "appmanifest_123456.acf",
            "AppManifest_123456.ACF",
            "APPMANIFEST_42.acf",
            "appmanifest_.acf",
            "appmanifest_日本語.acf",
        ] {
            assert!(is_appmanifest_acf(OsStr::new(name)), "{name}");
        }
        for name in [
            "common",
            "libraryfolders.vdf",
            "appmanifest_123456.acf.bak",
            "xappmanifest_123456.acf",
            "",
            ".acf",
            "appmanifest_",
            "appmanifest_.ac",
            "café_appmanifest_1.acf",
            "appmanifest_1.acé",
            "аррmanifest_1.acf",
        ] {
            assert!(!is_appmanifest_acf(OsStr::new(name)), "{name}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn is_appmanifest_acf_handles_non_utf8_bytes() {
        use std::os::unix::ffi::OsStrExt;
        assert!(is_appmanifest_acf(OsStr::from_bytes(
            b"AppManifest_\xff.ACF"
        )));
        assert!(!is_appmanifest_acf(OsStr::from_bytes(
            b"\xffappmanifest_1.acf"
        )));
        assert!(!is_appmanifest_acf(OsStr::from_bytes(
            b"appmanifest_1.ac\xff"
        )));
    }
}
