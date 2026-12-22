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
        invite_carrier: false,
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

/// How an anti-cheat file name is recognized (lowercased).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NamePattern {
    /// Matches when the lowercased filename contains the substring.
    Contains(&'static str),
    /// Matches when the lowercased filename starts with the prefix.
    StartsWith(&'static str),
}

/// Anti-cheat programs and modules, by file name. PeerParty isn't for games with
/// anti-cheat (LEGAL.md): the launcher won't start one of these or a game with one
/// beside it, and the hook stops a game in which one loads. Names only: the shipping
/// EOS SDK exports its anti-cheat functions even when a game never calls them.
pub const ANTICHEAT_PATTERNS: &[NamePattern] = &[
    NamePattern::Contains("easyanticheat"),
    NamePattern::Contains("start_protected_game"),
    NamePattern::Contains("battleye"),
    NamePattern::StartsWith("beclient"),
    NamePattern::StartsWith("beservice"),
    NamePattern::StartsWith("bedaisy"),
    NamePattern::StartsWith("eac_launcher"),
];

/// Whether a file (a name, or a path: its last part is what counts) is anti-cheat.
pub fn is_anticheat_name(file: &str) -> bool {
    let file = file
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(file)
        .to_ascii_lowercase();
    ANTICHEAT_PATTERNS.iter().any(|p| match p {
        NamePattern::Contains(s) => file.contains(s),
        NamePattern::StartsWith(s) => file.starts_with(s),
    })
}
