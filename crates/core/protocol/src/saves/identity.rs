//! Save-file discovery entries, registry key filtering, and player-ID token remapping.

use std::collections::HashSet;

/// The most lines `discovered.txt` keeps (a game writing files all over its folder).
pub const MAX_DISCOVERED: usize = 512;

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
    rel.split(['\\', '/']).find(|c| !c.is_empty())
}

/// Whether `rel` is a safe relative path below a zone root (no traversal, root, drive, or NUL).
pub(super) fn is_safe_rel(rel: &str) -> bool {
    !rel.is_empty()
        && !rel.contains('\0')
        && !rel.starts_with(['\\', '/'])
        && rel
            .split(['\\', '/'])
            .all(|c| !c.is_empty() && c != "." && c != ".." && !c.contains(':'))
}

/// One line of `discovered.txt`: where player 1's saves were seen.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Discovered {
    /// A game's saves in a zone (`seed_root`), and the real path it was seen at.
    Files {
        /// Save zone where the files were observed.
        zone: Zone,
        /// Path relative to the zone root.
        rel: String,
        /// Full real filesystem path where the files were observed.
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
    /// Serializes this entry as one tab-separated `discovered.txt` line.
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

    /// Parses one tab-separated line from `discovered.txt`.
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
        const HASH_THRESHOLD: usize = 16;
        let mut out: Vec<Discovered> = Vec::new();
        let mut seen: Option<HashSet<Discovered>> = None;
        for d in text.lines().filter_map(Discovered::from_line) {
            if out.len() >= MAX_DISCOVERED {
                break;
            }
            if let Some(set) = &mut seen {
                if !set.contains(&d) {
                    set.insert(d.clone());
                    out.push(d);
                }
            } else if !out.contains(&d) {
                out.push(d);
                if out.len() == HASH_THRESHOLD {
                    seen = Some(out.iter().cloned().collect());
                }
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
    (!SHARED_VENDORS
        .iter()
        .any(|v| v.eq_ignore_ascii_case(vendor)))
    .then_some(rest)
}

const HEX_UPPER: &[u8; 16] = b"0123456789ABCDEF";

/// The tokens one player's ids appear as in save paths, from its 16-byte peer id and its
/// Steam id: the peer id's hex, the PlayFab entity id the hook gives it, the SteamID in
/// decimal, 16-digit hex and unpadded hex, its account id, and its synthetic GFWL XUID.
pub fn id_tokens(peer: &[u8; 16], steam: u64) -> Vec<String> {
    let hex = crate::encode_hex(peer, crate::HEX_LOWER);
    let entity = crate::encode_hex(&peer[..8], HEX_UPPER);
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

fn find_ci_ascii(hay: &str, needle: &str, from: usize) -> Option<usize> {
    let h = hay.as_bytes();
    let n = needle.as_bytes();
    let nlen = n.len();
    let &n0 = n.first()?;
    let n0_lo = n0.to_ascii_lowercase();
    let n0_hi = n0.to_ascii_uppercase();
    let limit = h.len().checked_sub(nlen)?;
    let mut i = from;
    while i <= limit {
        if let Some(&b) = h.get(i)
            && (b == n0_lo || b == n0_hi)
            && h.get(i..i + nlen)
                .is_some_and(|s| s.eq_ignore_ascii_case(n))
        {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// `name` with each of `from`'s tokens that stands as a whole token (no letter or digit
/// either side) replaced by `to`'s at the same place; None when nothing matched.
pub fn remap_name(name: &str, from: &[String], to: &[String]) -> Option<String> {
    let edge = |c: Option<char>| c.is_none_or(|c| !c.is_ascii_alphanumeric());
    let mut out: Option<(String, String)> = None;
    for (f, t) in from.iter().zip(to) {
        if f.is_empty() || f.eq_ignore_ascii_case(t) {
            continue;
        }
        if out.is_none() && f.is_ascii() && name.len() < f.len() {
            continue;
        }
        let mut at = 0;
        if out.is_none() && f.is_ascii() {
            while let Some(i) = find_ci_ascii(name, f, at) {
                let end = i + f.len();
                if edge(name.get(..i).and_then(|s| s.chars().next_back()))
                    && edge(name.get(end..).and_then(|s| s.chars().next()))
                {
                    let mut o = name.to_string();
                    let mut ol = name.to_ascii_lowercase();
                    let tl = t.to_ascii_lowercase();
                    o.replace_range(i..end, t);
                    ol.replace_range(i..end, &tl);
                    out = Some((o, ol));
                    at = i + t.len();
                    break;
                }
                at = end;
            }
            if out.is_none() {
                continue;
            }
        }
        let (o, ol) = out.get_or_insert_with(|| (name.to_string(), name.to_ascii_lowercase()));
        let f_low = f.to_ascii_lowercase();
        let mut t_low: Option<String> = None;
        while let Some(i) = ol.get(at..).and_then(|s| s.find(&f_low)).map(|i| i + at) {
            let end = i + f.len();
            if edge(o.get(..i).and_then(|s| s.chars().next_back()))
                && edge(o.get(end..).and_then(|s| s.chars().next()))
            {
                let tl = t_low.get_or_insert_with(|| t.to_ascii_lowercase());
                o.replace_range(i..end, t);
                ol.replace_range(i..end, tl);
                at = i + t.len();
            } else {
                at = end;
            }
        }
    }
    out.map(|(o, _)| o)
}
