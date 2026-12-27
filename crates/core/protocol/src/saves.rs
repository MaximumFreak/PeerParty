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

mod identity;

pub use identity::{
    Discovered, LAN_ACCOUNT_BASE, game_registry_key, id_tokens, lan_gfwl_xuid, lan_steam_id,
    legacy_lan_steam_id, remap_name,
};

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
    let trimmed = key.trim();
    if !trimmed.is_ascii() {
        return game_id_unicode(trimmed);
    }
    let bytes = trimmed.as_bytes();
    // FNV-1a: the same in every build, and no dependency.
    let mut h: u32 = 0x811c_9dc5;
    let mut last_sep: Option<usize> = None;
    for (i, &b) in bytes.iter().enumerate() {
        let nb = if b == b'/' || b == b'\\' {
            last_sep = Some(i);
            b'\\'
        } else {
            b.to_ascii_lowercase()
        };
        h ^= u32::from(nb);
        h = h.wrapping_mul(0x0100_0193);
    }
    let file = match last_sep {
        Some(i) => &bytes[i + 1..],
        None => bytes,
    };
    let stem = match file.iter().rposition(|&b| b == b'.') {
        Some(dot) => &file[..dot],
        None => file,
    };
    let mut out = String::with_capacity(41);
    let mut pending_dash = false;
    for &b in stem {
        if b.is_ascii_alphanumeric() {
            if pending_dash && !out.is_empty() {
                if out.len() >= 31 {
                    break;
                }
                out.push('-');
            }
            pending_dash = false;
            if out.len() == 32 {
                break;
            }
            out.push(b.to_ascii_lowercase() as char);
        } else {
            pending_dash = true;
        }
    }
    if out.is_empty() {
        out.push_str("game");
    }
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.push('-');
    for shift in (0..32).step_by(4).rev() {
        out.push(HEX[((h >> shift) & 0xf) as usize] as char);
    }
    out
}

fn game_id_unicode(trimmed: &str) -> String {
    let norm = trimmed.replace('/', "\\").to_lowercase();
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
    /// All save zone variants.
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

    /// Parses a zone from its case-insensitive directory name.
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
    /// `%USERPROFILE%\AppData\LocalLow` root path.
    pub local_low: Option<String>,
    /// `%LOCALAPPDATA%` root path.
    pub local: Option<String>,
    /// `%APPDATA%` root path.
    pub roaming: Option<String>,
    /// Documents folder root path.
    pub documents: Option<String>,
    /// `%USERPROFILE%\Saved Games` root path.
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
    /// Pre-normalizes `roots` and sorts shell roots longest-first for repeated lookups.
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

#[cfg(test)]
mod tests;
