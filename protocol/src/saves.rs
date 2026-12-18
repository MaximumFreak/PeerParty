//! Where players 2–16 keep their saves on this PC, as the launcher (which copies, backs up
//! and lists them) and the hook (which sends the game there) both see it.
//!
//! Player 1 keeps the real folders, registry and Steam Cloud, so playing alone and
//! playing as player 1 are the same saves. Every later player has a folder of its own in
//! PeerParty's data folder, and nothing of theirs is ever written beside player 1's:
//!
//! ```text
//! <data>\saves\<game-id>\
//!   manifest.json          the game, written by the launcher
//!   player-1\discovered.txt where player 1's saves were seen (the hook, slot 0)
//!   player-1\backups\      player 1's saves as they were before something replaced them
//!   player-2\fs\<Zone>\... player 2's copy of each folder (`Zone`)
//!   player-2\steam-remote\ player 2's Steam Remote Storage files
//!   player-2\whiteouts.txt files in the game's folder player 2 deleted
//!   player-2\backups\
//! ```
//!
//! A path the game uses falls in a zone (`classify`): one of Windows' folders for
//! programs' data (`AppData\LocalLow`, `Local`, `Roaming`, `Documents`, `Saved Games`),
//! the game's own folder, Steam's `userdata` for one game, or a folder the player named.
//! Below the zone's root (and past the folders every program shares, `EXCLUDED`), a later
//! player's path is the same path in its own `fs\<Zone>` folder. The game's own folder is
//! read through: a later player reads the game's files there until it writes one, and
//! its writes go to its own folder (`GameDir`).
//!
//! Its registry keys under `HKCU\Software\<vendor>` are under `registry_key` instead.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

/// The most players a game's saves are kept for (player 1 included).
pub const MAX_PLAYERS: u32 = 16;
/// The folder of every game's saves, in PeerParty's data folder.
pub const SAVES_DIR: &str = "saves";
/// In a game's folder: what the launcher knows of the game.
pub const MANIFEST: &str = "manifest.json";
/// In player 1's folder: where its saves were seen, one per line (`Discovered`).
pub const DISCOVERED: &str = "discovered.txt";
/// In a later player's folder: paths in the game's folder it deleted, one per line.
pub const WHITEOUTS: &str = "whiteouts.txt";
/// In a later player's folder: its Steam Remote Storage files.
pub const STEAM_REMOTE: &str = "steam-remote";
/// In a player's folder: its earlier saves.
pub const BACKUPS: &str = "backups";
/// The most lines `discovered.txt` keeps (a game writing files all over its folder).
pub const MAX_DISCOVERED: usize = 512;

/// A game's id for its saves: its exe's name, then 8 hex digits of its path (`key`, the
/// launcher's key for the game, or the exe's full path), so two games named alike keep
/// theirs apart.
pub fn game_id(key: &str) -> String {
    let norm = key.trim().replace('/', "\\").to_lowercase();
    let stem = norm.rsplit('\\').next().unwrap_or("");
    let stem = stem.rsplit_once('.').map_or(stem, |(s, _)| s);
    let mut slug: String = stem
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    while slug.contains("--") {
        slug = slug.replace("--", "-");
    }
    let mut slug: String = slug.trim_matches('-').chars().take(32).collect();
    if slug.is_empty() {
        slug.push_str("game");
    }
    // FNV-1a: the same in every build, and no dependency.
    let mut h: u32 = 0x811c_9dc5;
    for b in norm.as_bytes() {
        h ^= u32::from(*b);
        h = h.wrapping_mul(0x0100_0193);
    }
    format!("{}-{h:08x}", slug.trim_end_matches('-'))
}

/// Whether `id` is one `game_id` could make (a folder name, from the command line too).
pub fn valid_game_id(id: &str) -> bool {
    let Some((slug, hash)) = id.rsplit_once('-') else {
        return false;
    };
    !slug.is_empty()
        && slug.len() <= 32
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && hash.len() == 8
        && hash.bytes().all(|b| b.is_ascii_hexdigit())
}

/// `<data>\saves\<id>`.
pub fn game_dir(data: &Path, id: &str) -> PathBuf {
    data.join(SAVES_DIR).join(id)
}

/// `<data>\saves\<id>\player-<slot + 1>`.
pub fn player_dir(data: &Path, id: &str, slot: u32) -> PathBuf {
    game_dir(data, id).join(format!("player-{}", slot + 1))
}

/// A later player's copies of the zones' folders.
pub fn fs_dir(data: &Path, id: &str, slot: u32) -> PathBuf {
    player_dir(data, id, slot).join("fs")
}

/// Where a later player's `HKCU\Software\<vendor>\...` keys are, under `HKCU`.
pub fn registry_key(id: &str, slot: u32) -> String {
    format!("Software\\PeerParty\\Saves\\{id}\\p{}", slot + 1)
}

/// One kind of place saves are kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Zone {
    /// `%USERPROFILE%\AppData\LocalLow` (Unity's `persistentDataPath`).
    LocalLow,
    /// `%LOCALAPPDATA%` (Unreal's `Saved`).
    Local,
    /// `%APPDATA%` (Godot's `app_userdata`).
    Roaming,
    /// The Documents folder, wherever it was moved (`My Games\<game>`).
    Documents,
    /// `%USERPROFILE%\Saved Games`.
    SavedGames,
    /// The game's own folder: read through until written.
    GameDir,
    /// Steam's `userdata\<account>\<app id>`.
    SteamUserdata,
    /// A folder the player named for the game.
    Other,
}

impl Zone {
    pub const ALL: [Zone; 8] = [
        Zone::LocalLow,
        Zone::Local,
        Zone::Roaming,
        Zone::Documents,
        Zone::SavedGames,
        Zone::GameDir,
        Zone::SteamUserdata,
        Zone::Other,
    ];

    /// Its folder's name in a player's `fs` folder.
    pub fn dir_name(self) -> &'static str {
        match self {
            Zone::LocalLow => "LocalLow",
            Zone::Local => "Local",
            Zone::Roaming => "Roaming",
            Zone::Documents => "Documents",
            Zone::SavedGames => "SavedGames",
            Zone::GameDir => "GameDir",
            Zone::SteamUserdata => "SteamUserdata",
            Zone::Other => "Other",
        }
    }

    pub fn from_dir_name(name: &str) -> Option<Zone> {
        Zone::ALL
            .into_iter()
            .find(|z| z.dir_name().eq_ignore_ascii_case(name))
    }

    /// How many components below the zone's root make one game's saves (what player 1's
    /// saves are copied as, and recorded as): `Company\Product` for Unity's LocalLow,
    /// `My Games\<game>` in Documents, `<account>\<app id>` in Steam's userdata, else the
    /// first folder.
    pub fn seed_depth(self, rel: &str) -> usize {
        match self {
            Zone::LocalLow | Zone::SteamUserdata => 2,
            Zone::Documents if first(rel).is_some_and(|f| f.eq_ignore_ascii_case("my games")) => 2,
            Zone::Other => 2,
            _ => 1,
        }
    }
}

/// A path's first component.
fn first(rel: &str) -> Option<&str> {
    rel.split('\\').find(|c| !c.is_empty())
}

/// The real folders zones start at, as each side finds them (the hook in the game, the
/// launcher for copying); all full paths, any case.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Roots {
    pub local_low: Option<String>,
    pub local: Option<String>,
    pub roaming: Option<String>,
    pub documents: Option<String>,
    pub saved_games: Option<String>,
    /// The game's folder (`PEERPARTY_GAME_ROOT`, else the exe's).
    pub game_dir: Option<String>,
    /// Folders the player named as the game's saves (`PEERPARTY_SAVE_PATHS`).
    pub extra: Vec<String>,
    /// Folders every player shares (`PEERPARTY_SHARED_SAVE_PATHS`, PeerParty's own
    /// folder, the temp folder): never anyone's own.
    pub shared: Vec<String>,
}

/// First components below Windows' data folders that every program shares, never one
/// game's saves: Windows' and runtimes' own, graphics drivers' shader caches, stores'
/// and overlays' folders, and PeerParty's.
pub const EXCLUDED: &[&str] = &[
    // Windows, its runtimes and its caches.
    "microsoft",
    "windows",
    "temp",
    "tmp",
    "crashdumps",
    "packages",
    "connecteddevicesplatform",
    "comms",
    "peerdistrepub",
    "diagnostics",
    "fontcache",
    "programs",
    "virtualstore",
    "d3dscache",
    "squirreltemp",
    ".dotnet",
    "nuget",
    "assembly",
    "desktop.ini",
    "thumbs.db",
    "elevateddiagnostics",
    // Graphics drivers and APIs: shader caches every game shares.
    "nvidia",
    "nvidia corporation",
    "amd",
    "ati",
    "intel",
    "vulkan",
    "khronos",
    "mesa",
    "mesa_shader_cache",
    "shadercache",
    "openal",
    // Engines' shared caches.
    "unrealengine",
    "unrealenginelauncher",
    // Stores, launchers and overlays (their own data, not this game's).
    "steam",
    "valve",
    "epicgameslauncher",
    "epic",
    "epic games",
    "gog.com",
    "galaxyclient",
    "origin",
    "electronic arts",
    "ea desktop",
    "ubisoft game launcher",
    "battle.net",
    "blizzard entertainment",
    "discord",
    "overwolf",
    "rivatuner",
    "razer",
    "logitech",
    "lghub",
    "corsair",
    // PeerParty's own.
    "peerparty",
    "peerparty-data",
];
/// First components of Documents that are the player's own files.
const EXCLUDED_DOCUMENTS: &[&str] = &[
    "my music",
    "my pictures",
    "my videos",
    "music",
    "pictures",
    "videos",
    "downloads",
    "windowspowershell",
    "powershell",
];
/// Folders of the game's own folder whose files are a player's saves: never read
/// through to player 1's.
pub const STRICT_GAME_DIR: &[&str] = &[
    "save",
    "saves",
    "savegame",
    "savegames",
    "save games",
    "savedata",
    "saved",
    "savedgames",
    "profile",
    "profiles",
    "userdata",
    "steamdata",
];

/// Whether a path tail after the drive prefix is already normalized (no leading/trailing
/// `\`, no empty segments, and no `.` or `..` segments).
fn is_clean_rest(rest: &str) -> bool {
    let b = rest.as_bytes();
    if b.is_empty() {
        return true;
    }
    if b[0] == b'\\' || b[b.len() - 1] == b'\\' {
        return false;
    }
    let mut seg_start = 0usize;
    for (i, c) in b.iter().enumerate() {
        if *c == b'\\' {
            let seg = &b[seg_start..i];
            if seg.is_empty() || seg == b"." || seg == b".." {
                return false;
            }
            seg_start = i + 1;
        }
    }
    let last = &b[seg_start..];
    !last.is_empty() && last != b"." && last != b".."
}

fn normalize_slow(path: &str) -> String {
    let p = path.replace('/', "\\");
    let p = match p.strip_prefix(r"\\?\") {
        Some(rest)
            if !rest
                .get(..4)
                .is_some_and(|u| u.eq_ignore_ascii_case(r"UNC\")) =>
        {
            rest
        }
        _ => p.as_str(),
    };
    if p.starts_with(r"\\") {
        return p.to_string();
    }
    let bytes = p.as_bytes();
    let (prefix, rest) = if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        if bytes.get(2) == Some(&b'\\') {
            (&p[..3], &p[3..])
        } else {
            (&p[..2], &p[2..])
        }
    } else {
        ("", p)
    };
    let mut stack: Vec<&str> = Vec::new();
    for comp in rest.split('\\') {
        match comp {
            "" | "." => {}
            ".." => {
                stack.pop();
            }
            c => stack.push(c),
        }
    }
    if stack.is_empty() {
        prefix.to_string()
    } else if prefix.is_empty() || prefix.ends_with('\\') {
        format!("{prefix}{}", stack.join("\\"))
    } else {
        format!("{prefix}\\{}", stack.join("\\"))
    }
}

/// Zero-allocation fast path for [`normalize`]: borrows `path` (or its suffix after
/// `\\?\`) when it already has no `/`, no duplicate/trailing `\`, and no `.`/`..`
/// segments, allocating only on the slow path.
pub fn normalize_cow(path: &str) -> Cow<'_, str> {
    if !path.as_bytes().contains(&b'/') {
        let p = match path.strip_prefix(r"\\?\") {
            Some(rest)
                if !rest
                    .get(..4)
                    .is_some_and(|u| u.eq_ignore_ascii_case(r"UNC\")) =>
            {
                rest
            }
            _ => path,
        };
        if p.starts_with(r"\\") {
            return Cow::Borrowed(p);
        }
        let bytes = p.as_bytes();
        let (prefix, rest) =
            if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
                if bytes.get(2) == Some(&b'\\') {
                    (&p[..3], &p[3..])
                } else {
                    (&p[..2], &p[2..])
                }
            } else {
                ("", p)
            };
        if (rest.is_empty() || prefix.is_empty() || prefix.ends_with('\\')) && is_clean_rest(rest) {
            return Cow::Borrowed(p);
        }
    }
    Cow::Owned(normalize_slow(path))
}

/// Strips a Win32 long-path prefix (`\\?\C:\`, not a UNC one's), turns `/` into `\`,
/// and lexically resolves `.` and `..` segments on non-UNC paths.
pub fn normalize(path: &str) -> String {
    normalize_cow(path).into_owned()
}

/// `path` relative to `root` (both full), when it's inside it; "" for the root itself.
fn under<'a>(path: &'a str, root: &str) -> Option<&'a str> {
    let root = root.trim_end_matches('\\');
    if root.is_empty()
        || path.len() < root.len()
        || !path.is_char_boundary(root.len())
        || !path[..root.len()].eq_ignore_ascii_case(root)
    {
        return None;
    }
    match &path[root.len()..] {
        "" => Some(""),
        rest => rest.strip_prefix('\\').map(|r| r.trim_end_matches('\\')),
    }
}

/// Pre-normalized [`Roots`] for zero-allocation repeated classification on hot file-hook
/// paths: normalizes `shared`, `game_dir` (pre-checked for plausibility), `extra`, and
/// the five Windows shell roots once, sorting shell roots longest-first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CompiledRoots {
    shared: Vec<String>,
    game_dir: Option<String>,
    extra: Vec<(usize, String)>,
    shell: Vec<(Zone, String)>,
}

impl CompiledRoots {
    pub fn new(roots: &Roots) -> Self {
        let shared = roots
            .shared
            .iter()
            .filter_map(|s| {
                let norm = normalize_cow(s);
                let trimmed = norm.trim_end_matches('\\');
                (!trimmed.is_empty()).then(|| trimmed.to_owned())
            })
            .collect();
        let mut shell: Vec<(Zone, String)> = [
            (Zone::LocalLow, &roots.local_low),
            (Zone::Local, &roots.local),
            (Zone::Roaming, &roots.roaming),
            (Zone::Documents, &roots.documents),
            (Zone::SavedGames, &roots.saved_games),
        ]
        .into_iter()
        .filter_map(|(zone, root)| {
            let norm = normalize_cow(root.as_deref()?);
            let trimmed = norm.trim_end_matches('\\');
            (!trimmed.is_empty()).then(|| (zone, trimmed.to_owned()))
        })
        .collect();
        // Stable descending sort by length: the first `under()` hit is the longest root,
        // preserving Zone declaration order on equal-length ties.
        shell.sort_by_key(|a| std::cmp::Reverse(a.1.len()));
        let game_dir = roots.game_dir.as_deref().and_then(|g| {
            let norm = normalize_cow(g);
            let d = norm.trim_end_matches('\\');
            let parts = d.split('\\').filter(|c| !c.is_empty()).count();
            let plausible = parts >= 2 && shell.iter().all(|(_, r)| under(r, d).is_none());
            plausible.then(|| d.to_owned())
        });
        let extra = roots
            .extra
            .iter()
            .enumerate()
            .filter_map(|(i, e)| {
                let norm = normalize_cow(e);
                let trimmed = norm.trim_end_matches('\\');
                (!trimmed.is_empty()).then(|| (i, trimmed.to_owned()))
            })
            .collect();
        Self {
            shared,
            game_dir,
            extra,
            shell,
        }
    }

    fn classify_normalized<'a>(&self, p: &'a str) -> Option<(Zone, Cow<'a, str>)> {
        if p.starts_with(r"\\") {
            return None;
        }
        if self.shared.iter().any(|s| under(p, s).is_some()) {
            return None;
        }
        // The game's own folder first: a game kept inside AppData is still its folder.
        if let Some(g) = self.game_dir.as_deref()
            && let Some(rel) = under(p, g)
        {
            return (!rel.is_empty()).then_some((Zone::GameDir, Cow::Borrowed(rel)));
        }
        for (i, extra) in &self.extra {
            if let Some(rel) = under(p, extra) {
                return Some((
                    Zone::Other,
                    Cow::Owned(if rel.is_empty() {
                        i.to_string()
                    } else {
                        format!("{i}\\{rel}")
                    }),
                ));
            }
        }
        if let Some(rel) = steam_userdata_ref(p) {
            return Some((Zone::SteamUserdata, Cow::Borrowed(rel)));
        }
        // `self.shell` is sorted longest-first, so the first match is the longest root.
        let (zone, rel) = self
            .shell
            .iter()
            .find_map(|(zone, root)| under(p, root).map(|rel| (*zone, rel)))?;
        let mut parts = rel.split('\\').filter(|c| !c.is_empty());
        let head = parts.next()?;
        // A listing of the zone's root (`LocalLow\*`) is of every program's folders.
        let wild = |c: &str| c.contains(['*', '?']);
        if EXCLUDED.iter().any(|e| e.eq_ignore_ascii_case(head))
            || head
                .get(..7)
                .is_some_and(|h| h.eq_ignore_ascii_case("ntuser."))
            || wild(head)
        {
            return None;
        }
        if zone == Zone::Documents {
            if EXCLUDED_DOCUMENTS
                .iter()
                .any(|e| e.eq_ignore_ascii_case(head))
            {
                return None;
            }
            // `My Games` holds every game's: only a game's folder in it is its own.
            if head.eq_ignore_ascii_case("my games") && parts.next().is_none_or(wild) {
                return None;
            }
        }
        Some((zone, Cow::Borrowed(rel)))
    }

    /// Zero-allocation classification for already-normalized paths (borrows the relative
    /// tail directly from `path` whenever possible).
    pub fn classify_cow<'a>(&self, path: &'a str) -> Option<(Zone, Cow<'a, str>)> {
        match normalize_cow(path) {
            Cow::Borrowed(p) => self.classify_normalized(p),
            Cow::Owned(p) => self
                .classify_normalized(&p)
                .map(|(z, rel)| (z, Cow::Owned(rel.into_owned()))),
        }
    }

    /// Owned equivalent of [`CompiledRoots::classify_cow`].
    pub fn classify(&self, path: &str) -> Option<(Zone, String)> {
        self.classify_cow(path)
            .map(|(z, rel)| (z, rel.into_owned()))
    }
}

/// The zone `path` (a full path, as the game passed it or `normalize`d) falls in, and the
/// part of it below the zone's root (its own case kept); None for a path every player
/// shares. The zone's root itself is shared too (only what's inside it is a player's).
pub fn classify(roots: &Roots, path: &str) -> Option<(Zone, String)> {
    CompiledRoots::new(roots).classify(path)
}

/// `...\userdata\<account>\<app id>\...` (Steam's folder for one game's files of one
/// account): `<account>\<app id>\...`. The account's folder and its `config` are shared.
fn steam_userdata_ref(p: &str) -> Option<&str> {
    let bytes = p.as_bytes();
    let digits = |c: &str| !c.is_empty() && c.len() <= 20 && c.bytes().all(|b| b.is_ascii_digit());
    let mut end = bytes.len();
    loop {
        let sep = bytes[..end].iter().rposition(|b| *b == b'\\')?;
        let comp = &p[sep + 1..end];
        if comp.eq_ignore_ascii_case("userdata") {
            let tail = p.get(end + 1..).unwrap_or("");
            let mut it = tail.split('\\');
            let matched = matches!(
                (it.next(), it.next()),
                (Some(acct), Some(app)) if digits(acct) && digits(app)
            );
            if matched {
                // Steam's own folder holds `steam.exe`'s neighbours; any `userdata` with
                // two numbers under it is taken as Steam's.
                return Some(tail.trim_end_matches('\\'));
            }
        }
        end = sep;
    }
}

/// Whether `rel` is a safe relative path below a zone root (no traversal, root, drive, or NUL).
fn is_safe_rel(rel: &str) -> bool {
    !rel.is_empty()
        && !rel.contains('\0')
        && !rel.starts_with(['\\', '/'])
        && rel
            .split(['\\', '/'])
            .all(|c| !c.is_empty() && c != "." && c != ".." && !c.contains(':'))
}

/// Normalizes a POSIX absolute path (`/a/b/../c/` -> `/a/c`), preserving the leading `/`.
fn normalize_posix(path: &str) -> String {
    let mut stack: Vec<&str> = Vec::new();
    for comp in path.split(['/', '\\']) {
        match comp {
            "" | "." => {}
            ".." => {
                stack.pop();
            }
            c => stack.push(c),
        }
    }
    if stack.is_empty() {
        "/".to_string()
    } else {
        format!("/{}", stack.join("/"))
    }
}

/// Joins a normalized zone root with a safe relative path, preserving POSIX `/` paths on
/// Unix (e.g., Wine/Proton prefix paths) and `\` paths on Windows.
fn join_root(root: &str, rel: &str) -> String {
    if root.starts_with('/') && !root.starts_with("//") && !root.starts_with("/\\") {
        let base = normalize_posix(root);
        if rel.is_empty() {
            return base;
        }
        let tail = rel.replace('\\', "/");
        let tail = tail.trim_matches('/');
        if base == "/" {
            format!("/{tail}")
        } else {
            format!("{base}/{tail}")
        }
    } else {
        let base = normalize(root);
        if rel.is_empty() {
            base
        } else {
            let tail = rel.replace('/', "\\");
            format!(
                "{}\\{}",
                base.trim_end_matches('\\'),
                tail.trim_matches('\\')
            )
        }
    }
}

/// The real path for `rel` in `zone` (None for Steam's userdata, whose folder only a
/// recorded path knows, and a zone whose root isn't known).
pub fn real_path(roots: &Roots, zone: Zone, rel: &str) -> Option<String> {
    if !rel.is_empty() && !is_safe_rel(rel) {
        return None;
    }
    let root = match zone {
        Zone::LocalLow => roots.local_low.clone(),
        Zone::Local => roots.local.clone(),
        Zone::Roaming => roots.roaming.clone(),
        Zone::Documents => roots.documents.clone(),
        Zone::SavedGames => roots.saved_games.clone(),
        Zone::GameDir => roots.game_dir.clone(),
        Zone::Other => {
            let (i, rest) = rel.split_once(['\\', '/']).unwrap_or((rel, ""));
            let base = roots.extra.get(i.parse::<usize>().ok()?)?;
            return Some(join_root(base, rest));
        }
        Zone::SteamUserdata => None,
    }?;
    Some(join_root(&root, rel))
}

/// A later player's path for `rel` in `zone`.
pub fn sandbox_path(fs: &Path, zone: Zone, rel: &str) -> PathBuf {
    let mut p = fs.join(zone.dir_name());
    for c in rel
        .split(['\\', '/'])
        .filter(|c| !c.is_empty() && *c != "." && *c != ".." && !c.contains([':', '\0']))
    {
        p.push(c);
    }
    p
}

/// The part of `rel` that is one game's saves (`Zone::seed_depth`), None when `rel` is
/// above that (the vendor's folder alone).
pub fn seed_root(zone: Zone, rel: &str) -> Option<String> {
    let comps: Vec<&str> = rel.split('\\').filter(|c| !c.is_empty()).collect();
    let n = zone.seed_depth(rel);
    (comps.len() >= n).then(|| comps[..n].join("\\"))
}

/// Whether a path in the game's folder is in a folder of saves (`STRICT_GAME_DIR`): a
/// later player never reads player 1's there.
pub fn strict_in_game_dir(rel: &str) -> bool {
    let mut it = rel.split('\\').filter(|c| !c.is_empty());
    let Some(mut prev) = it.next() else {
        return false;
    };
    for next in it {
        if STRICT_GAME_DIR.iter().any(|s| s.eq_ignore_ascii_case(prev)) {
            return true;
        }
        prev = next;
    }
    false
}

/// Folders in the game's own folder whose files are logs and caches, never saves.
const NOISE_GAME_DIR: &[&str] = &[
    "log",
    "logs",
    "cache",
    "caches",
    "crashes",
    "crashdumps",
    "crashreports",
    "shadercache",
];
/// Extensions of files in the game's own folder that are logs and leftovers, never saves.
const NOISE_EXTENSIONS: &[&str] = &["log", "tmp", "dmp"];

/// Whether a file the game wrote in its own folder is a log, cache or crash dump (a mod
/// loader's log, say) rather than a save: the save manager doesn't list or copy it.
pub fn noise_in_game_dir(rel: &str) -> bool {
    let comps: Vec<String> = rel
        .split('\\')
        .filter(|c| !c.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    let Some((name, dirs)) = comps.split_last() else {
        return false;
    };
    dirs.iter().any(|c| NOISE_GAME_DIR.contains(&c.as_str()))
        || name
            .rsplit_once('.')
            .is_some_and(|(_, ext)| NOISE_EXTENSIONS.contains(&ext))
}

/// One line of `discovered.txt`: where player 1's saves were seen.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Discovered {
    /// A game's saves in a zone (`seed_root`), and the real path it was seen at.
    Files {
        zone: Zone,
        rel: String,
        real: String,
    },
    /// A registry key under `HKCU`, `Software\<vendor>\<product>`.
    Registry(String),
    /// The game's Steam account (steam_api's SteamID), for its saves keyed by it.
    SteamId(u64),
    /// The game used Steam Remote Storage.
    SteamRemote,
}

impl Discovered {
    pub fn to_line(&self) -> String {
        let clean = |s: &str| s.replace(['\t', '\r', '\n'], " ");
        match self {
            Discovered::Files { zone, rel, real } => format!(
                "files\t{}\t{}\t{}",
                zone.dir_name(),
                clean(rel),
                clean(real)
            ),
            Discovered::Registry(k) => format!("registry\t{}", clean(k)),
            Discovered::SteamId(id) => format!("steamid\t{id}"),
            Discovered::SteamRemote => "steam-remote".to_string(),
        }
    }

    pub fn from_line(line: &str) -> Option<Discovered> {
        let mut f = line.trim_end_matches(['\r', '\n']).split('\t');
        Some(match f.next()? {
            "files" => {
                let zone = Zone::from_dir_name(f.next()?)?;
                let rel = f.next()?.to_string();
                let real = f.next()?.to_string();
                if !is_safe_rel(&rel) || real.is_empty() {
                    return None;
                }
                Discovered::Files { zone, rel, real }
            }
            "registry" => {
                let k = f.next()?.to_string();
                game_registry_key(&k)?;
                Discovered::Registry(k)
            }
            "steamid" => Discovered::SteamId(f.next()?.parse().ok().filter(|v| *v != 0)?),
            "steam-remote" => Discovered::SteamRemote,
            _ => return None,
        })
    }

    /// `discovered.txt`'s lines, each once, at most `MAX_DISCOVERED`.
    pub fn parse_all(text: &str) -> Vec<Discovered> {
        let mut out: Vec<Discovered> = Vec::new();
        for d in text.lines().filter_map(Discovered::from_line) {
            if !out.contains(&d) && out.len() < MAX_DISCOVERED {
                out.push(d);
            }
        }
        out
    }
}

/// `HKCU\Software\<vendor>\...` that's a game's own (not Windows', a driver's or a
/// store's): `<vendor>\<rest>` with the vendor's case kept. None for anything else.
pub fn game_registry_key(subkey: &str) -> Option<&str> {
    if subkey.contains('\0') {
        return None;
    }
    let s = subkey.trim_start_matches('\\');
    let rest = s
        .get(..9)
        .filter(|h| h.eq_ignore_ascii_case("software\\"))
        .map(|_| &s[9..])?;
    let vendor = rest.split('\\').next().filter(|v| !v.is_empty())?;
    const SHARED_VENDORS: &[&str] = &[
        "microsoft",
        "classes",
        "policies",
        "registeredapplications",
        "clients",
        "odbc",
        "valve",
        "epic games",
        "gog.com",
        "nvidia corporation",
        "nvidia",
        "amd",
        "ati",
        "ati technologies",
        "intel",
        "khronos",
        "vulkan",
        "directx",
        "wine",
        "peerparty",
        "wow6432node",
        "google",
        "mozilla",
        "discord",
        "overwolf",
        "razer",
        "logitech",
    ];
    (!SHARED_VENDORS.contains(&vendor.to_ascii_lowercase().as_str())).then_some(rest)
}

/// The tokens one player's ids appear as in save paths, from its 16-byte peer id and its
/// Steam id: the peer id's hex, the PlayFab entity id the hook gives it, the SteamID in
/// decimal, 16-digit hex and unpadded hex, its account id, and its synthetic GFWL XUID.
pub fn id_tokens(peer: &[u8; 16], steam: u64) -> Vec<String> {
    let hex: String = peer.iter().map(|b| format!("{b:02x}")).collect();
    let entity: String = peer[..8].iter().map(|b| format!("{b:02X}")).collect();
    let xuid = lan_gfwl_xuid(peer);
    // Keep positional slots fixed (do not dedup): callers zip two players' token lists
    // element-by-element for `remap_name`, so collapsing adjacent duplicates in one
    // player's list would shift all later slots out of alignment.
    vec![
        hex,
        entity,
        steam.to_string(),
        format!("{steam:016x}"),
        format!("{steam:x}"),
        (steam as u32).to_string(),
        format!("{xuid:016x}"),
        format!("{xuid:x}"),
        xuid.to_string(),
    ]
}

/// Base of PeerParty's LAN Steam account-id range (`0x7800_0000..=0x7FFF_FFFF`):
/// above real accounts while keeping bit 31 clear (positive signed `i32`).
pub const LAN_ACCOUNT_BASE: u32 = 0x7800_0000;
const LAN_ACCOUNT_MASK: u32 = 0x07FF_FFFF;

/// The SteamID the hook gives a LAN player with peer id `peer` (hook steam/ids.rs).
pub fn lan_steam_id(peer: &[u8; 16]) -> u64 {
    let account = (u32::from_le_bytes([peer[0], peer[1], peer[2], peer[3]]) & LAN_ACCOUNT_MASK)
        | LAN_ACCOUNT_BASE;
    (1u64 << 56) | (1u64 << 52) | (1u64 << 32) | u64::from(account)
}

/// Previous `lan_steam_id` range (`0x8000_0000..=0xFFFF_FFFF`), kept only for
/// discovering and migrating saves created by earlier PeerParty builds.
pub fn legacy_lan_steam_id(peer: &[u8; 16]) -> u64 {
    let account = u32::from_le_bytes([peer[0], peer[1], peer[2], peer[3]]) | 0x8000_0000;
    (1u64 << 56) | (1u64 << 52) | (1u64 << 32) | u64::from(account)
}

/// The synthetic GFWL XUID the hook gives a LAN player with peer id `peer` (hook gfwl/state.rs).
pub fn lan_gfwl_xuid(peer: &[u8; 16]) -> u64 {
    let low = u32::from_le_bytes([peer[0], peer[1], peer[2], peer[3]]) as u64;
    0x0009_0000_0000_0000 | low.max(1)
}

/// `name` with each of `from`'s tokens that stands as a whole token (no letter or digit
/// either side) replaced by `to`'s at the same place; None when nothing matched.
pub fn remap_name(name: &str, from: &[String], to: &[String]) -> Option<String> {
    let mut out = name.to_string();
    let mut changed = false;
    for (f, t) in from.iter().zip(to) {
        if f.is_empty() || f.eq_ignore_ascii_case(t) {
            continue;
        }
        let mut at = 0;
        while let Some(i) = out.to_ascii_lowercase()[at..]
            .find(&f.to_ascii_lowercase())
            .map(|i| i + at)
        {
            let end = i + f.len();
            let edge = |c: Option<char>| c.is_none_or(|c| !c.is_ascii_alphanumeric());
            if edge(out[..i].chars().next_back()) && edge(out[end..].chars().next()) {
                out.replace_range(i..end, t);
                changed = true;
                at = i + t.len();
            } else {
                at = end;
            }
        }
    }
    changed.then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roots() -> Roots {
        Roots {
            local_low: Some(r"C:\Users\a\AppData\LocalLow".into()),
            local: Some(r"C:\Users\a\AppData\Local".into()),
            roaming: Some(r"C:\Users\a\AppData\Roaming".into()),
            documents: Some(r"D:\Docs".into()),
            saved_games: Some(r"C:\Users\a\Saved Games".into()),
            game_dir: Some(r"D:\Games\Some Game".into()),
            extra: vec![r"E:\MySaves".into()],
            shared: vec![
                r"C:\Users\a\Tmp".into(),
                r"C:\Users\a\AppData\Local\peerparty".into(),
            ],
        }
    }

    #[test]
    fn game_ids_are_stable_and_safe() {
        let a = game_id(r"c:\games\some game\Some Game.exe");
        assert_eq!(
            a,
            game_id("C:/Games/Some Game/some game.EXE"),
            "case and slashes aside"
        );
        assert!(a.starts_with("some-game-"), "{a}");
        assert!(valid_game_id(&a), "{a}");
        assert_ne!(a, game_id(r"d:\other\some game.exe"));
        assert!(valid_game_id(&game_id("")));
        assert!(valid_game_id(&game_id(r"c:\x\---.exe")));
        assert!(valid_game_id(&game_id(r"c:\x\日本語.exe")));
        for bad in [
            "",
            "abc",
            "x-1234567",
            "../x-12345678",
            "A-12345678",
            "x-1234567g",
        ] {
            assert!(!valid_game_id(bad), "{bad}");
        }
    }

    /// Windows' data folders: a game's folder below them is a later player's own; the
    /// folders every program shares, and the roots themselves, are nobody's.
    #[test]
    fn paths_fall_in_their_zones() {
        let r = roots();
        let c = |p: &str| classify(&r, p);
        assert_eq!(
            c(r"C:\Users\a\AppData\LocalLow\Co\Game\data_full_-99.data"),
            Some((Zone::LocalLow, r"Co\Game\data_full_-99.data".into()))
        );
        assert_eq!(
            c(r"\\?\C:\USERS\A\APPDATA\LOCALLOW\Co\Game"),
            Some((Zone::LocalLow, r"Co\Game".into())),
            "long paths and any case"
        );
        assert_eq!(
            c("C:/Users/a/AppData/Local/Foo/Saved/SaveGames/slot1.sav"),
            Some((Zone::Local, r"Foo\Saved\SaveGames\slot1.sav".into()))
        );
        assert_eq!(
            c(r"C:\Users\a\AppData\Roaming\Godot\app_userdata\G\save.tres"),
            Some((Zone::Roaming, r"Godot\app_userdata\G\save.tres".into()))
        );
        assert_eq!(
            c(r"D:\Docs\My Games\Foo\slot0.sav"),
            Some((Zone::Documents, r"My Games\Foo\slot0.sav".into()))
        );
        assert_eq!(
            c(r"C:\Users\a\Saved Games\Foo\profile.bin"),
            Some((Zone::SavedGames, r"Foo\profile.bin".into()))
        );
        assert_eq!(
            c(r"C:\Users\a\AppData\LocalLow\Co\Game\"),
            Some((Zone::LocalLow, r"Co\Game".into())),
            "a trailing slash"
        );
        for shared in [
            r"C:\Users\a\AppData\LocalLow",
            r"C:\Users\a\AppData\Local\NVIDIA\DXCache\x.bin",
            r"C:\Users\a\AppData\Local\D3DSCache\x",
            r"C:\Users\a\Tmp\x.tmp",
            r"C:\Users\a\AppData\Local\peerparty\saves\x",
            r"C:\Users\a\AppData\Roaming\Microsoft\Crypto\x",
            r"C:\Users\a\AppData\LocalLow\Microsoft\CryptnetUrlCache\x",
            r"C:\Users\a\AppData\Local\UnrealEngine\Common\DerivedDataCache\x",
            r"C:\Users\a\AppData\Local\Steam\htmlcache\x",
            r"D:\Docs\My Games",
            r"D:\Docs\My Games\*",
            r"C:\Users\a\AppData\LocalLow\*",
            r"D:\Docs\My Pictures\x.png",
            r"C:\Users\a\NTUSER.DAT",
            r"C:\Windows\System32\kernel32.dll",
            r"\\.\pipe\x",
            r"\\server\share\Saves\x",
        ] {
            assert_eq!(c(shared), None, "{shared}");
        }
        assert_eq!(
            c(r"C:\Users\a\AppData\Local\Microsoftish\x"),
            Some((Zone::Local, r"Microsoftish\x".into())),
            "a whole component only"
        );
    }

    #[test]
    fn the_games_folder_steams_userdata_and_named_folders() {
        let r = roots();
        let c = |p: &str| classify(&r, p);
        assert_eq!(
            c(r"D:\Games\Some Game\SteamData\user_stats.ini"),
            Some((Zone::GameDir, r"SteamData\user_stats.ini".into()))
        );
        assert_eq!(c(r"D:\Games\Some Game"), None, "the folder itself");
        assert_eq!(c(r"D:\Games\Some Gamer\x"), None);
        assert_eq!(
            c(r"C:\Program Files (x86)\Steam\userdata\4660\123450\remote\save.dat"),
            Some((Zone::SteamUserdata, r"4660\123450\remote\save.dat".into()))
        );
        assert_eq!(
            c(r"C:\Program Files (x86)\Steam\userdata\4660\config\localconfig.vdf"),
            None,
            "the account's own files"
        );
        assert_eq!(c(r"C:\Program Files (x86)\Steam\userdata\4660"), None);
        assert_eq!(
            c(r"E:\MySaves\slot1.dat"),
            Some((Zone::Other, r"0\slot1.dat".into()))
        );
        assert_eq!(
            real_path(&r, Zone::Other, r"0\slot1.dat").as_deref(),
            Some(r"E:\MySaves\slot1.dat")
        );
        assert_eq!(
            real_path(&r, Zone::LocalLow, r"Co\Game").as_deref(),
            Some(r"C:\Users\a\AppData\LocalLow\Co\Game")
        );
        // POSIX roots (e.g., Wine/Proton prefixes on Linux) must keep leading `/` and `/`
        // separators rather than degrading into relative backslash paths.
        let posix = Roots {
            local_low: Some(
                "/home/deck/.local/share/Steam/steamapps/compatdata/48000/pfx/drive_c/users/steamuser/AppData/LocalLow/"
                    .into(),
            ),
            game_dir: Some("/home/deck/games/a/../MyGame".into()),
            extra: vec!["/mnt/saves/custom/".into()],
            ..Roots::default()
        };
        assert_eq!(
            real_path(&posix, Zone::LocalLow, r"Co\Game").as_deref(),
            Some(
                "/home/deck/.local/share/Steam/steamapps/compatdata/48000/pfx/drive_c/users/steamuser/AppData/LocalLow/Co/Game"
            )
        );
        assert_eq!(
            real_path(&posix, Zone::LocalLow, "").as_deref(),
            Some(
                "/home/deck/.local/share/Steam/steamapps/compatdata/48000/pfx/drive_c/users/steamuser/AppData/LocalLow"
            )
        );
        assert_eq!(
            real_path(&posix, Zone::GameDir, r"Saves\slot1.sav").as_deref(),
            Some("/home/deck/games/MyGame/Saves/slot1.sav")
        );
        assert_eq!(
            real_path(&posix, Zone::Other, r"0\slot1.dat").as_deref(),
            Some("/mnt/saves/custom/slot1.dat")
        );
        assert_eq!(
            real_path(&posix, Zone::Other, "0/slot1.dat").as_deref(),
            Some("/mnt/saves/custom/slot1.dat")
        );
        assert_eq!(real_path(&posix, Zone::LocalLow, r"..\escape"), None);
        // Windows UNC and `\\?\` roots must stay Windows-formatted, never classified as POSIX.
        let unc = Roots {
            local_low: Some(r"\\server\share\AppData\LocalLow".into()),
            roaming: Some("//server/share/AppData/Roaming".into()),
            documents: Some(r"/\server\share\Documents".into()),
            saved_games: Some(r"\\?\C:\Users\a\Saved Games".into()),
            game_dir: Some(r"\\?\UNC\server\share\Game".into()),
            ..Roots::default()
        };
        assert_eq!(
            real_path(&unc, Zone::LocalLow, "Co/Game").as_deref(),
            Some(r"\\server\share\AppData\LocalLow\Co\Game")
        );
        assert_eq!(
            real_path(&unc, Zone::Roaming, "Co/Game").as_deref(),
            Some(r"\\server\share\AppData\Roaming\Co\Game")
        );
        assert_eq!(
            real_path(&unc, Zone::Documents, "My Games/Game").as_deref(),
            Some(r"\\server\share\Documents\My Games\Game")
        );
        assert_eq!(
            real_path(&unc, Zone::SavedGames, "Game/slot1.sav").as_deref(),
            Some(r"C:\Users\a\Saved Games\Game\slot1.sav")
        );
        assert_eq!(
            real_path(&unc, Zone::GameDir, "Saves/slot1.sav").as_deref(),
            Some(r"\\?\UNC\server\share\Game\Saves\slot1.sav")
        );
        // A game kept in AppData is its folder, read through, not a save zone.
        let mut inside = r.clone();
        inside.game_dir = Some(r"C:\Users\a\AppData\Local\Programs\Game".into());
        assert_eq!(
            classify(&inside, r"C:\Users\a\AppData\Local\Programs\Game\data.pak"),
            Some((Zone::GameDir, "data.pak".into()))
        );
        // A "game folder" that is the profile or a drive is none.
        for bad in [r"C:\Users\a", r"D:\", "D:"] {
            let mut g = r.clone();
            g.game_dir = Some(bad.into());
            assert_eq!(
                classify(&g, r"C:\Users\a\AppData\LocalLow\Co\Game\x"),
                Some((Zone::LocalLow, r"Co\Game\x".into())),
                "{bad}"
            );
            assert_eq!(classify(&g, r"D:\x\y"), None, "{bad}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn sandbox_paths_and_seed_roots() {
        let fs = Path::new(r"C:\pp\saves\g-00000000\player-2\fs");
        assert_eq!(
            sandbox_path(fs, Zone::LocalLow, r"Co\Game\x.data"),
            Path::new(r"C:\pp\saves\g-00000000\player-2\fs\LocalLow\Co\Game\x.data")
        );
        assert_eq!(
            sandbox_path(fs, Zone::Local, r"..\..\x"),
            Path::new(r"C:\pp\saves\g-00000000\player-2\fs\Local\x"),
            "never out of it"
        );
        assert_eq!(
            seed_root(Zone::LocalLow, r"Co\Game\x.data").as_deref(),
            Some(r"Co\Game")
        );
        assert_eq!(seed_root(Zone::LocalLow, "Co"), None);
        assert_eq!(
            seed_root(Zone::Roaming, r"Godot\app_userdata\G").as_deref(),
            Some("Godot")
        );
        assert_eq!(
            seed_root(Zone::Documents, r"My Games\Foo\slot0.sav").as_deref(),
            Some(r"My Games\Foo")
        );
        assert_eq!(
            seed_root(Zone::Documents, r"Foo\slot0.sav").as_deref(),
            Some("Foo")
        );
        assert_eq!(
            seed_root(Zone::SteamUserdata, r"4660\123450\remote\a").as_deref(),
            Some(r"4660\123450")
        );
        assert!(strict_in_game_dir(r"Saves\slot1.dat"));
        assert!(strict_in_game_dir(r"data\Profile\p.bin"));
        assert!(!strict_in_game_dir(r"SteamData"), "the folder alone");
        assert!(!strict_in_game_dir(r"BepInEx\LogOutput.log"));
        for noise in [
            r"Loader\LogOutput.log",
            r"Loader\cache\types.dat",
            r"Logs\today.txt",
            r"crash.DMP",
            r"x.tmp",
        ] {
            assert!(noise_in_game_dir(noise), "{noise}");
        }
        for save in [
            r"Saves\slot1.dat",
            r"Loader\config\Loader.cfg",
            r"SteamData\user_stats.ini",
            "settings.ini",
            "logo",
        ] {
            assert!(!noise_in_game_dir(save), "{save}");
        }
        assert_eq!(
            registry_key("g-00000000", 1),
            r"Software\PeerParty\Saves\g-00000000\p2"
        );
    }

    #[test]
    fn discovered_lines_round_trip_and_read_forgivingly() {
        let all = [
            Discovered::Files {
                zone: Zone::LocalLow,
                rel: r"Co\Game".into(),
                real: r"C:\Users\a\AppData\LocalLow\Co\Game".into(),
            },
            Discovered::Registry(r"Software\Co\Game".into()),
            Discovered::SteamId(76561197960270388),
            Discovered::SteamRemote,
        ];
        let text: String = all.iter().map(|d| d.to_line() + "\r\n").collect();
        assert_eq!(
            Discovered::parse_all(&format!(
                "{text}{text}junk\nfiles\tNowhere\tx\ty\nfiles\tLocal\t..\\x\ty\nregistry\tSYSTEM\\x\nsteamid\t0\n"
            )),
            all
        );
        let many: String = (0..MAX_DISCOVERED + 10)
            .map(|i| format!("registry\tSoftware\\V{i}\n"))
            .collect();
        assert_eq!(Discovered::parse_all(&many).len(), MAX_DISCOVERED);
    }

    #[test]
    fn a_games_registry_keys_and_everyone_elses() {
        assert_eq!(game_registry_key(r"Software\Co\Game"), Some(r"Co\Game"));
        assert_eq!(game_registry_key(r"SOFTWARE\Co"), Some("Co"));
        for shared in [
            r"Software\Microsoft\Windows\CurrentVersion",
            r"Software\Valve\Steam",
            r"Software\Classes\x",
            r"Software\PeerParty\Saves\x",
            r"Software",
            r"Software\",
            "Software\\\0x",
            "Software\\Microsoft\0x",
            r"System\x",
            "Co\\Game",
        ] {
            assert_eq!(game_registry_key(shared), None, "{shared}");
        }
    }

    #[test]
    fn ids_are_remapped_as_whole_tokens() {
        let a = [0x11u8; 16];
        let b = [0x22u8; 16];
        let (sa, sb) = (lan_steam_id(&a), lan_steam_id(&b));
        let (xa, xb) = (lan_gfwl_xuid(&a), lan_gfwl_xuid(&b));
        let (from, to) = (id_tokens(&a, sa), id_tokens(&b, sb));
        assert_eq!(from.len(), to.len());
        assert_eq!(
            remap_name(&format!("{sa}"), &from, &to),
            Some(sb.to_string())
        );
        assert_eq!(
            remap_name(&format!("profile_{}.sav", sa as u32), &from, &to),
            Some(format!("profile_{}.sav", sb as u32))
        );
        assert_eq!(
            remap_name(&format!("{xa:016x}"), &from, &to),
            Some(format!("{xb:016x}"))
        );
        assert_eq!(
            remap_name(&format!("{xa:X}"), &from, &to),
            Some(format!("{xb:x}"))
        );
        assert_eq!(
            remap_name(&"11".repeat(16).to_uppercase(), &from, &to),
            Some("22".repeat(16)),
            "any case"
        );
        assert_eq!(
            remap_name(&format!("1{sa}"), &from, &to),
            None,
            "inside a longer number"
        );
        assert_eq!(remap_name("savegame.dat", &from, &to), None);
    }

    #[test]
    fn saves_paths_reject_traversal_drive_prefixes_and_dot_bypasses() {
        let fs = Path::new(r"C:\pp\saves\g-00000000\player-2\fs");
        assert_eq!(
            sandbox_path(fs, Zone::Local, "../../etc/passwd"),
            fs.join("Local").join("etc").join("passwd")
        );
        assert_eq!(
            sandbox_path(fs, Zone::Local, "/etc/passwd"),
            fs.join("Local").join("etc").join("passwd")
        );
        assert_eq!(
            sandbox_path(fs, Zone::Local, r"D:\Windows\evil"),
            fs.join("Local").join("Windows").join("evil")
        );
        assert_eq!(sandbox_path(fs, Zone::Local, "C:evil"), fs.join("Local"));

        let r = roots();
        for bad in [
            r"..\Windows",
            "../Windows",
            "/etc/passwd",
            r"C:\Windows",
            "C:evil",
        ] {
            assert_eq!(real_path(&r, Zone::Local, bad), None, "{bad}");
            assert_eq!(
                Discovered::from_line(&format!("files\tLocal\t{bad}\tC:\\x")),
                None,
                "{bad}"
            );
        }
        assert_eq!(real_path(&r, Zone::Other, r"0\..\Windows"), None);
        assert_eq!(Discovered::from_line("registry\tSoftware\\"), None);
        assert_eq!(
            Discovered::from_line("registry\tSoftware\\Microsoft\\Windows"),
            None
        );

        assert_eq!(
            classify(&r, r"C:\Users\a\AppData\Local\Foo\..\NVIDIA\DXCache\x.bin"),
            None
        );
        assert_eq!(
            classify(&r, r"C:\Users\a\AppData\Local\.\NVIDIA\DXCache\x.bin"),
            None
        );
        assert_eq!(
            classify(&r, r"C:\Users\a\AppData\Local\Foo\..\peerparty\saves\x"),
            None
        );
        assert_eq!(
            classify(
                &r,
                r"C:\Users\a\AppData\Local\Foo\..\..\..\..\Windows\System32\cmd.exe"
            ),
            None
        );
        assert_eq!(
            classify(&r, r"C:\Users\a\AppData\Local\Foo\.\Bar\save.dat"),
            Some((Zone::Local, r"Foo\Bar\save.dat".into()))
        );
    }

    #[test]
    fn normalize_cow_borrows_clean_paths_and_matches_slow_path() {
        for clean in [
            r"C:\Users\a\AppData\LocalLow\Co\Game\save.dat",
            r"C:\Users\a\.dotnet\config",
            r"C:\Users\a\foo..bar\baz.txt",
            r"C:\",
            "C:",
            "",
            r"foo\bar",
            r"\\.\pipe\x",
            r"\\server\share\Saves\x",
            r"\\?\UNC\server\share\x",
        ] {
            let got = normalize_cow(clean);
            assert!(
                matches!(got, Cow::Borrowed(_)),
                "expected Cow::Borrowed for {clean:?}"
            );
            assert_eq!(got.as_ref(), normalize_slow(clean), "{clean:?}");
        }
        // `\\?\C:\...` on an otherwise clean path also borrows without allocating.
        let ext = normalize_cow(r"\\?\C:\Users\a\AppData\Local\Co\save.dat");
        assert!(matches!(ext, Cow::Borrowed(_)));
        assert_eq!(ext.as_ref(), r"C:\Users\a\AppData\Local\Co\save.dat");

        for dirty in [
            "C:/Users/a/AppData/Local/Co/save.dat",
            r"C:\Users\a\AppData\Local\Co\save.dat\",
            r"C:\Users\a\AppData\\Local\Co\save.dat",
            r"C:\Users\a\AppData\Local\.\Co\save.dat",
            r"C:\Users\a\AppData\Local\Foo\..\Co\save.dat",
            r"C:\Users\a\.",
            r"C:\Users\a\..",
            r"\\?\C:\Users\a\..\b\save.dat",
            r"\\?\C:/Users/a/save.dat",
            "C:foo\\bar",
            r"\foo\bar",
        ] {
            let got = normalize_cow(dirty);
            assert!(
                matches!(got, Cow::Owned(_)),
                "expected Cow::Owned for {dirty:?}"
            );
            assert_eq!(got.as_ref(), normalize_slow(dirty), "{dirty:?}");
        }
    }

    #[test]
    fn compiled_roots_matches_classify_and_borrows_clean_paths() {
        let mut r = roots();
        // Mix unnormalized slashes, `\\?\`, and trailing separators in Roots itself.
        r.local = Some("C:/Users/a/AppData/Local/".into());
        r.documents = Some(r"\\?\D:\Docs\".into());
        r.game_dir = Some("D:/Games/Some Game/".into());
        r.shared.push("C:/Users/a/Tmp/".into());
        let compiled = CompiledRoots::new(&r);

        for path in [
            r"C:\Users\a\AppData\LocalLow\Co\Game\save.dat",
            r"\\?\C:\USERS\A\APPDATA\LOCALLOW\Co\Game",
            "C:/Users/a/AppData/Local/Foo/Saved/slot1.sav",
            r"C:\Users\a\AppData\Local\Foo\..\NVIDIA\DXCache\x.bin",
            r"C:\Users\a\AppData\Local\Foo\.\Bar\save.dat",
            r"C:\Users\a\AppData\Roaming\Godot\app_userdata\G\save.tres",
            r"D:\Docs\My Games\Foo\slot0.sav",
            r"D:\Docs\My Games",
            r"D:\Docs\My Games\*",
            r"D:\Docs\My Pictures\x.png",
            r"C:\Users\a\Saved Games\Foo\profile.bin",
            r"D:\Games\Some Game\assets\tex.dds",
            r"D:\Games\Some Game\Saves\slot1.dat",
            r"D:\Games\Some Game",
            r"E:\MySaves\slot1.dat",
            r"E:\MySaves",
            r"C:\Program Files (x86)\Steam\userdata\4660\123450\remote\save.dat",
            r"C:\Program Files (x86)\Steam\USERDATA\4660\123450\remote\save.dat",
            r"C:\Program Files (x86)\Steam\userdata\4660\config\localconfig.vdf",
            r"userdata\4660\123450\save.dat",
            r"C:\Users\a\Tmp\x.tmp",
            r"C:\Windows\System32\kernel32.dll",
            r"\\.\pipe\x",
        ] {
            assert_eq!(compiled.classify(path), classify(&r, path), "{path}");
        }

        // Clean paths borrow their relative tail directly without allocating.
        for clean in [
            r"D:\Games\Some Game\assets\tex.dds",
            r"C:\Users\a\AppData\LocalLow\Co\Game\save.dat",
            r"\\?\C:\Users\a\AppData\LocalLow\Co\Game\save.dat",
            r"C:\Program Files (x86)\Steam\userdata\4660\123450\remote\save.dat",
        ] {
            let (_, rel) = compiled
                .classify_cow(clean)
                .unwrap_or_else(|| panic!("expected match for {clean}"));
            assert!(
                matches!(rel, Cow::Borrowed(_)),
                "expected Cow::Borrowed rel for {clean}"
            );
        }

        // Longest-root precedence: Documents nested under Local picks Documents.
        let mut nested = roots();
        nested.documents = Some(r"C:\Users\a\AppData\Local\NestedDocs".into());
        let nested_compiled = CompiledRoots::new(&nested);
        assert_eq!(
            nested_compiled.classify(r"C:\Users\a\AppData\Local\NestedDocs\Game\save.dat"),
            Some((Zone::Documents, r"Game\save.dat".into()))
        );
    }

    #[test]
    fn strict_in_game_dir_handles_edge_cases() {
        assert!(strict_in_game_dir(r"Saves\slot1.dat"));
        assert!(strict_in_game_dir(r"data\PROFILE\p.bin"));
        assert!(strict_in_game_dir(r"a\Save Games\b\c.sav"));
        assert!(!strict_in_game_dir(""));
        assert!(!strict_in_game_dir("Saves"));
        assert!(!strict_in_game_dir(r"assets\saves"));
        assert!(!strict_in_game_dir(r"assets\textures\hero.dds"));
    }

    #[test]
    fn lan_steam_id_stays_positive_i32_and_legacy_keeps_high_bit() {
        for raw in [[0u8; 16], [0x7f; 16], [0x80; 16], [0xff; 16]] {
            let id = lan_steam_id(&raw);
            let acc = id as u32;
            assert!((LAN_ACCOUNT_BASE..=i32::MAX as u32).contains(&acc));
            assert!((acc as i32) > 0);
            let legacy = legacy_lan_steam_id(&raw);
            assert!((legacy as u32) >= 0x8000_0000);
            assert_eq!(id >> 32, legacy >> 32);
        }
    }

    #[test]
    fn steam_userdata_ref_handles_nested_userdata_subdirectory() {
        let r = roots();
        assert_eq!(
            classify(
                &r,
                r"C:\Program Files (x86)\Steam\userdata\4660\123450\remote\userdata\slot1.sav",
            ),
            Some((
                Zone::SteamUserdata,
                r"4660\123450\remote\userdata\slot1.sav".into(),
            ))
        );
        assert_eq!(
            classify(
                &r,
                r"C:\Program Files (x86)\Steam\userdata\4660\123450\remote\userdata",
            ),
            Some((Zone::SteamUserdata, r"4660\123450\remote\userdata".into()))
        );
    }

    #[test]
    fn id_tokens_keeps_positional_alignment_across_edge_steam_ids() {
        let a = [0x11u8; 16];
        let b = [0x22u8; 16];
        let from_zero = id_tokens(&a, 0);
        let from_high = id_tokens(&a, 0x1000_0000_0000_0001);
        let to = id_tokens(&b, lan_steam_id(&b));

        assert_eq!(from_zero.len(), to.len());
        assert_eq!(from_high.len(), to.len());

        let xuid_a = lan_gfwl_xuid(&a);
        let xuid_b = lan_gfwl_xuid(&b);
        assert_eq!(
            remap_name(&format!("save_{xuid_a}.bin"), &from_zero, &to),
            Some(format!("save_{xuid_b}.bin"))
        );
        assert_eq!(
            remap_name(&format!("save_{xuid_a:016x}.bin"), &from_high, &to),
            Some(format!("save_{xuid_b:016x}.bin"))
        );
    }
}
