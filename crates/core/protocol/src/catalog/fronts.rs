//! Front-end catalog entries and anti-cheat filename matching.

/// One of the hook's front ends: where a service's events come from (hook/src/net.rs
/// `Front`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrontEntry {
    /// Its name in the overlay state's `sdks` list.
    pub name: &'static str,
    /// Its name for players.
    pub label: &'static str,
    /// The layer it belongs to.
    pub layer: &'static str,
    /// Invites can travel through its lobbies (hook/src/invite.rs `CARRIERS`).
    pub invite_carrier: bool,
}

/// All hook front ends in canonical declaration order.
pub const FRONTS: &[FrontEntry] = &[
    FrontEntry {
        name: "Eos",
        label: "Epic Online Services",
        layer: "eos",
        invite_carrier: true,
    },
    FrontEntry {
        name: "Steam",
        label: "Steam",
        layer: "steam",
        invite_carrier: true,
    },
    FrontEntry {
        name: "Party",
        label: "PlayFab Party",
        layer: "party",
        invite_carrier: false,
    },
    FrontEntry {
        name: "PlayFab",
        label: "PlayFab matchmaking",
        layer: "playfab",
        invite_carrier: false,
    },
    FrontEntry {
        name: "PfLobby",
        label: "PlayFab Lobby",
        layer: "pfmp",
        invite_carrier: true,
    },
    FrontEntry {
        name: "Galaxy",
        label: "GOG Galaxy",
        layer: "galaxy",
        invite_carrier: true,
    },
    FrontEntry {
        name: "Discord",
        label: "Discord",
        layer: "discord",
        invite_carrier: true,
    },
    FrontEntry {
        name: "Ugs",
        label: "Unity Gaming Services",
        layer: "ugs",
        invite_carrier: false,
    },
    FrontEntry {
        name: "RallyHere",
        label: "RallyHere",
        layer: "rallyhere",
        invite_carrier: false,
    },
    FrontEntry {
        name: "Nakama",
        label: "Nakama",
        layer: "nakama",
        invite_carrier: false,
    },
    FrontEntry {
        name: "AccelByte",
        label: "AccelByte",
        layer: "accelbyte",
        invite_carrier: false,
    },
    FrontEntry {
        name: "Pros",
        label: "PROS",
        layer: "pros",
        invite_carrier: false,
    },
    FrontEntry {
        name: "Coherence",
        label: "coherence",
        layer: "coherence",
        invite_carrier: false,
    },
    FrontEntry {
        name: "LootLocker",
        label: "LootLocker",
        layer: "lootlocker",
        invite_carrier: false,
    },
    FrontEntry {
        name: "Beamable",
        label: "Beamable",
        layer: "beamable",
        invite_carrier: false,
    },
    FrontEntry {
        name: "Normcore",
        label: "Normcore",
        layer: "normcore",
        invite_carrier: false,
    },
    FrontEntry {
        name: "Colyseus",
        label: "Colyseus",
        layer: "colyseus",
        invite_carrier: false,
    },
    FrontEntry {
        name: "Pragma",
        label: "Pragma Engine",
        layer: "pragma",
        invite_carrier: false,
    },
    FrontEntry {
        name: "BrainCloud",
        label: "brainCloud",
        layer: "braincloud",
        invite_carrier: false,
    },
    FrontEntry {
        name: "Hydra",
        label: "WB Hydra",
        layer: "hydra",
        invite_carrier: false,
    },
    FrontEntry {
        name: "Bethesda",
        label: "Bethesda.net",
        layer: "bethesda",
        invite_carrier: false,
    },
    FrontEntry {
        name: "Vivox",
        label: "Vivox",
        layer: "vivox",
        invite_carrier: false,
    },
    FrontEntry {
        name: "Odin",
        label: "ODIN Voice",
        layer: "odin",
        invite_carrier: false,
    },
    FrontEntry {
        name: "Agora",
        label: "Agora RTC",
        layer: "agora",
        invite_carrier: false,
    },
    FrontEntry {
        name: "Gfwl",
        label: "Games for Windows Live",
        layer: "gfwl",
        invite_carrier: false,
    },
    FrontEntry {
        name: "Shift",
        label: "Gearbox SHiFT",
        layer: "shift",
        invite_carrier: false,
    },
    FrontEntry {
        name: "Blaze",
        label: "EA Blaze",
        layer: "blaze",
        invite_carrier: false,
    },
    FrontEntry {
        name: "Ubisoft",
        label: "Ubisoft Connect",
        layer: "ubisoft",
        invite_carrier: true,
    },
    FrontEntry {
        name: "GameSpy",
        label: "GameSpy",
        layer: "gamespy",
        invite_carrier: false,
    },
    FrontEntry {
        name: "XboxLive",
        label: "Xbox Live",
        layer: "xboxlive",
        invite_carrier: false,
    },
];

/// A front end by its name.
pub fn front(name: &str) -> Option<&'static FrontEntry> {
    FRONTS.iter().find(|f| f.name == name)
}

/// How an anti-cheat file or sync-object name is recognized (lowercased).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NamePattern {
    /// Matches when the lowercased name equals the string exactly.
    Exact(&'static str),
    /// Matches when the lowercased name contains the substring.
    Contains(&'static str),
    /// Matches when the lowercased name starts with the prefix.
    StartsWith(&'static str),
    /// Matches when the lowercased name ends with the suffix.
    EndsWith(&'static str),
}

impl NamePattern {
    fn matches(self, name: &str) -> bool {
        match self {
            NamePattern::Exact(s) => name.eq_ignore_ascii_case(s),
            NamePattern::Contains(s) => {
                s.is_empty()
                    || name
                        .as_bytes()
                        .windows(s.len())
                        .any(|w| w.eq_ignore_ascii_case(s.as_bytes()))
            }
            NamePattern::StartsWith(s) => name
                .as_bytes()
                .get(..s.len())
                .is_some_and(|p| p.eq_ignore_ascii_case(s.as_bytes())),
            NamePattern::EndsWith(s) => {
                let n = name.as_bytes();
                n.len()
                    .checked_sub(s.len())
                    .and_then(|start| n.get(start..))
                    .is_some_and(|t| t.eq_ignore_ascii_case(s.as_bytes()))
            }
        }
    }
}

/// Anti-cheat programs and modules, by file name. PeerParty isn't for games with
/// anti-cheat (LEGAL.md): the launcher won't start one of these or a game with one
/// beside it, the hook stops a game in which one loads, and child-process following
/// never attaches to one. Names are kept specific to real anti-cheat binaries so
/// generic words (like "vanguard", "ricochet", "ace", "denuvo", or "anticheat")
/// never false-positive on ordinary games or engine stubs, and subfolder files alone
/// never trigger pre-launch refusal.
pub const ANTICHEAT_PATTERNS: &[NamePattern] = &[
    // EasyAntiCheat / EAC EOS
    NamePattern::Contains("easyanticheat"),
    NamePattern::Contains("start_protected_game"),
    NamePattern::StartsWith("eac_launcher"),
    NamePattern::StartsWith("eac_usermode"),
    NamePattern::StartsWith("eac_client"),
    NamePattern::StartsWith("eac_server"),
    // BattlEye
    NamePattern::Contains("battleye"),
    NamePattern::StartsWith("beclient"),
    NamePattern::StartsWith("beservice"),
    NamePattern::StartsWith("bedaisy"),
    NamePattern::StartsWith("belauncher"),
    NamePattern::EndsWith("_be.exe"),
    // EA AntiCheat / Javelin
    NamePattern::Contains("eaanticheat"),
    // nProtect GameGuard
    NamePattern::Contains("gameguard"),
    NamePattern::StartsWith("gamemon."),
    NamePattern::StartsWith("gamemon64."),
    NamePattern::StartsWith("npgg"),
    // XIGNCODE3
    NamePattern::Contains("xigncode"),
    NamePattern::StartsWith("xxd-"),
    NamePattern::StartsWith("xcorona"),
    NamePattern::StartsWith("xhunter"),
    // Riot Vanguard (exact/specific names only; avoids ordinary titles containing "vanguard")
    NamePattern::Exact("vgk.sys"),
    NamePattern::Exact("vgc.exe"),
    NamePattern::StartsWith("vgtray"),
    // Tencent Anti-Cheat Expert (ACE)
    NamePattern::Contains("anticheatexpert"),
    NamePattern::StartsWith("ace-"),
    NamePattern::StartsWith("sguard"),
    // Denuvo Anti-Cheat (distinct from Denuvo Anti-Tamper DRM)
    NamePattern::Contains("denuvo-anti-cheat"),
    NamePattern::Contains("denuvoanticheat"),
    // PunkBuster
    NamePattern::Contains("punkbuster"),
    NamePattern::StartsWith("pnkbstr"),
    NamePattern::Exact("pbcl.dll"),
    NamePattern::Exact("pbsv.dll"),
    NamePattern::Exact("pbag.dll"),
    // EQU8
    NamePattern::StartsWith("equ8"),
    NamePattern::Contains(".equ8."),
    // Ricochet (driver name only; avoids ordinary titles containing "ricochet")
    NamePattern::Exact("randgrid.sys"),
    // Nexon Game Security / BlackCipher
    NamePattern::Contains("nexongamesecurity"),
    NamePattern::StartsWith("blackcipher"),
    // mhyprot / HoYoKProtect
    NamePattern::StartsWith("mhyprot"),
    NamePattern::StartsWith("hoyokprotect"),
    // Byfron / Hyperion
    NamePattern::Contains("byfron"),
];

/// Named Win32 kernel sync objects (mutexes, events, semaphores, file mappings) that
/// uniquely identify an active anti-cheat bootstrapper or runtime after stripping an
/// optional `Global\` or `Local\` namespace prefix.
pub const ANTICHEAT_SYNC_PATTERNS: &[NamePattern] = &[
    NamePattern::Exact("easyanticheatlaunchersemaphore"),
    NamePattern::StartsWith("easyanticheat_eos"),
    NamePattern::StartsWith("eaanticheat"),
    NamePattern::StartsWith("battleye"),
    NamePattern::StartsWith("pnkbstr"),
    NamePattern::StartsWith("denuvo-anti-cheat"),
    NamePattern::StartsWith("anticheatexpert"),
];

/// Whether a file (a name, or a path: its last part is what counts) is anti-cheat.
pub fn is_anticheat_name(file: &str) -> bool {
    let file = file.rsplit(['\\', '/']).next().unwrap_or(file);
    ANTICHEAT_PATTERNS.iter().any(|p| p.matches(file))
}

/// Whether a named Win32 kernel sync object identifies an active anti-cheat runtime
/// (case-insensitive after stripping an optional `Global\` or `Local\` namespace prefix).
pub fn is_anticheat_sync_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    let bare = if bytes
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"global\\"))
    {
        &name[7..]
    } else if bytes
        .get(..6)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"local\\"))
    {
        &name[6..]
    } else {
        name
    };
    ANTICHEAT_SYNC_PATTERNS.iter().any(|p| p.matches(bare))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_anticheat_name_handles_case_paths_and_utf8() {
        assert!(is_anticheat_name("C:\\Games\\Foo\\EasyAntiCheat_EOS.exe"));
        assert!(is_anticheat_name("/opt/foo/GAME_BE.EXE"));
        assert!(is_anticheat_name("VGK.SYS"));
        assert!(is_anticheat_name("é_BattlEye.dll"));
        assert!(!is_anticheat_name("café.exe"));
        assert!(!is_anticheat_name("short"));
        assert!(!is_anticheat_name(""));
    }

    #[test]
    fn is_anticheat_sync_name_strips_namespace_case_insensitively() {
        assert!(is_anticheat_sync_name(
            "GLOBAL\\EasyAntiCheatLauncherSemaphore"
        ));
        assert!(is_anticheat_sync_name("Local\\battleye_mutex"));
        assert!(is_anticheat_sync_name("PnKbStR_01"));
        assert!(!is_anticheat_sync_name("Global\\é_benign"));
        assert!(!is_anticheat_sync_name("loc"));
        assert!(!is_anticheat_sync_name(""));
    }
}
