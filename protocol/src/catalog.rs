//! What PeerParty knows about each online service and each of its own layers, in one
//! place: the launcher's settings and game page, the hook's mode checks, the overlay's
//! notes and the anti-cheat check all read these tables.

use crate::env::{self, SdkMode};

/// How an `auto` service is checked for an answer, once per run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutoProbe {
    /// Not checked: `auto` acts as LAN.
    None,
    /// A short TCP connect to the service's host.
    Tcp { host: &'static str, port: u16 },
    /// Whether this user's Steam client is running.
    SteamClient,
    /// Whether a process of this exe name is running.
    Process(&'static str),
}

/// A service that can be answered by PeerParty (LAN) or by its own servers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SdkEntry {
    /// Its id: in `PEERPARTY_MODE_<ID>`, the settings' mode map and the overlay's state.
    pub id: &'static str,
    /// Its name for players (the overlay's "goes through ...'s own servers").
    pub label: &'static str,
    /// `PEERPARTY_MODE_<ID>` (`env::mode_env_key`).
    pub env_key: &'static str,
    pub auto_probe: AutoProbe,
    /// PeerParty's own HTTPS server answers it: the certificate check is hooked while
    /// any such service is on.
    pub uses_https: bool,
    /// Its mode can be set (lan, auto, official).
    pub has_mode_toggle: bool,
    /// What its mode is unless set.
    pub default_mode: SdkMode,
    /// The layer (`LAYERS`) that turns PeerParty's handling of it off, if any.
    pub layer: Option<&'static str>,
    /// Its lobbies carry PeerParty's invites (hook/src/invite.rs `CARRIERS`).
    pub is_lobby_carrier: bool,
    /// An online service. False for a setting that only borrows the mode switch (the
    /// Steam player ID).
    pub is_service: bool,
}

impl SdkEntry {
    pub fn auto_probe_host(&self) -> Option<&'static str> {
        match self.auto_probe {
            AutoProbe::Tcp { host, .. } => Some(host),
            _ => None,
        }
    }

    pub fn auto_probe_port(&self) -> Option<u16> {
        match self.auto_probe {
            AutoProbe::Tcp { port, .. } => Some(port),
            _ => None,
        }
    }

    /// Whether the launcher's game page can turn its layer off.
    pub fn has_skip_toggle(&self) -> bool {
        self.layer.and_then(layer).is_some_and(|l| l.on_game_page)
    }
}

const fn sdk(
    id: &'static str,
    label: &'static str,
    env_key: &'static str,
    auto_probe: AutoProbe,
) -> SdkEntry {
    SdkEntry {
        id,
        label,
        env_key,
        auto_probe,
        uses_https: false,
        has_mode_toggle: true,
        default_mode: SdkMode::Lan,
        layer: None,
        is_lobby_carrier: false,
        is_service: true,
    }
}

/// Every service, in the order the launcher lists their modes.
pub const SDKS: &[SdkEntry] = &[
    // Its wss:// servers end their TLS on the HTTPS server (hook/src/photon/wss.rs).
    SdkEntry {
        layer: Some("photon"),
        uses_https: true,
        ..sdk(
            "photon",
            "Photon",
            env::MODE_PHOTON,
            AutoProbe::Tcp {
                host: "ns.photonengine.io",
                port: 4533,
            },
        )
    },
    SdkEntry {
        layer: Some("eos"),
        is_lobby_carrier: true,
        ..sdk(
            "eos",
            "Epic Online Services",
            env::MODE_EOS,
            AutoProbe::Tcp {
                host: "api.epicgames.dev",
                port: 443,
            },
        )
    },
    SdkEntry {
        layer: Some("ugs"),
        uses_https: true,
        ..sdk(
            "ugs",
            "Unity Gaming Services",
            env::MODE_UGS,
            AutoProbe::Tcp {
                host: "player-auth.services.api.unity.com",
                port: 443,
            },
        )
    },
    SdkEntry {
        layer: Some("playfab"),
        uses_https: true,
        ..sdk(
            "playfab",
            "PlayFab",
            env::MODE_PLAYFAB,
            AutoProbe::Tcp {
                host: "1.playfabapi.com",
                port: 443,
            },
        )
    },
    // Each title has its own API host, known only from its config (hook_rallyhere/): nothing to probe.
    SdkEntry {
        layer: Some("rallyhere"),
        uses_https: true,
        ..sdk(
            "rallyhere",
            "RallyHere",
            env::MODE_RALLYHERE,
            AutoProbe::None,
        )
    },
    // Nakama servers can be Heroic Cloud (*.heroiclabs.com) or self-hosted per title (hook_nakama/).
    SdkEntry {
        layer: Some("nakama"),
        uses_https: true,
        ..sdk("nakama", "Nakama", env::MODE_NAKAMA, AutoProbe::None)
    },
    // AccelByte Gaming Services (*.accelbyte.io) or private-cloud hosts per title (hook_accelbyte/).
    SdkEntry {
        layer: Some("accelbyte"),
        uses_https: true,
        ..sdk(
            "accelbyte",
            "AccelByte",
            env::MODE_ACCELBYTE,
            AutoProbe::None,
        )
    },
    // Prism Ray Online Services (*.prismray.io, *.hydrapi.net) or custom hosts (hook_pros/).
    SdkEntry {
        layer: Some("pros"),
        uses_https: true,
        ..sdk("pros", "PROS", env::MODE_PROS, AutoProbe::None)
    },
    // coherence 2.0 Cloud (*.coherence.io) or custom hosts and local Replication Server (hook_coherence/).
    SdkEntry {
        layer: Some("coherence"),
        uses_https: true,
        ..sdk(
            "coherence",
            "coherence",
            env::MODE_COHERENCE,
            AutoProbe::None,
        )
    },
    // LootLocker Game API (*.lootlocker.io) or custom hosts (hook_lootlocker/).
    SdkEntry {
        layer: Some("lootlocker"),
        uses_https: true,
        ..sdk(
            "lootlocker",
            "LootLocker",
            env::MODE_LOOTLOCKER,
            AutoProbe::None,
        )
    },
    // Beamable Cloud (*.beamable.com) or custom hosts REST + WebSocket stand-in (hook_beamable/).
    SdkEntry {
        layer: Some("beamable"),
        uses_https: true,
        ..sdk("beamable", "Beamable", env::MODE_BEAMABLE, AutoProbe::None)
    },
    // Normcore (*.normcore.io) or custom hosts Matcher + LAN room stand-in (hook_normcore/).
    SdkEntry {
        layer: Some("normcore"),
        uses_https: true,
        ..sdk("normcore", "Normcore", env::MODE_NORMCORE, AutoProbe::None)
    },
    // Colyseus (*.colyseus.cloud, *.colyseus.dev) or custom hosts HTTP matchmaker + WebSocket relay (hook_colyseus/).
    SdkEntry {
        layer: Some("colyseus"),
        uses_https: true,
        ..sdk("colyseus", "Colyseus", env::MODE_COLYSEUS, AutoProbe::None)
    },
    // Pragma Engine (*.pragma.gg / *.pragmaplatform.com) or custom hosts stand-in (hook_pragma/).
    SdkEntry {
        layer: Some("pragma"),
        uses_https: true,
        ..sdk("pragma", "Pragma Engine", env::MODE_PRAGMA, AutoProbe::None)
    },
    // brainCloud (*.braincloudservers.com) or custom hosts stand-in (hook_braincloud/).
    SdkEntry {
        layer: Some("braincloud"),
        uses_https: true,
        ..sdk(
            "braincloud",
            "brainCloud",
            env::MODE_BRAINCLOUD,
            AutoProbe::None,
        )
    },
    // WB Games Hydra (*.wbgames.com) or custom hosts stand-in (hook_hydra/).
    SdkEntry {
        layer: Some("hydra"),
        uses_https: true,
        ..sdk("hydra", "WB Hydra", env::MODE_HYDRA, AutoProbe::None)
    },
    // Bethesda.net (*.bethesda.net) local LAN stand-in (hook/src/bethesda/).
    SdkEntry {
        layer: Some("bethesda"),
        uses_https: true,
        ..sdk(
            "bethesda",
            "Bethesda.net",
            env::MODE_BETHESDA,
            AutoProbe::None,
        )
    },
    // Its sign-in hosts are each title's own: the domain answering stands in for them.
    SdkEntry {
        layer: Some("demonware"),
        uses_https: true,
        ..sdk(
            "demonware",
            "Demonware",
            env::MODE_DEMONWARE,
            AutoProbe::Tcp {
                host: "demonware.net",
                port: 443,
            },
        )
    },
    SdkEntry {
        layer: Some("shift"),
        uses_https: true,
        ..sdk(
            "shift",
            "Gearbox SHiFT",
            env::MODE_SHIFT,
            AutoProbe::Tcp {
                host: "discovery.services.gearboxsoftware.com",
                port: 443,
            },
        )
    },
    SdkEntry {
        layer: Some("blaze"),
        uses_https: true,
        ..sdk(
            "blaze",
            "EA Blaze",
            env::MODE_BLAZE,
            AutoProbe::Tcp {
                host: "gosredirector.ea.com",
                port: 42127,
            },
        )
    },
    SdkEntry {
        layer: Some("ubisoft"),
        uses_https: true,
        ..sdk(
            "ubisoft",
            "Ubisoft Connect",
            env::MODE_UBISOFT,
            AutoProbe::Tcp {
                host: "public-ubiservices.ubi.com",
                port: 443,
            },
        )
    },
    SdkEntry {
        layer: Some("gamespy"),
        uses_https: true,
        ..sdk("gamespy", "GameSpy", env::MODE_GAMESPY, AutoProbe::None)
    },
    // Its Web API host's liveness check is answered on the HTTPS server (hook/src/steam/web.rs).
    SdkEntry {
        layer: Some("steam"),
        is_lobby_carrier: true,
        uses_https: true,
        ..sdk("steam", "Steam", env::MODE_STEAM, AutoProbe::SteamClient)
    },
    SdkEntry {
        layer: Some("galaxy"),
        is_lobby_carrier: true,
        ..sdk(
            "galaxy",
            "GOG Galaxy",
            env::MODE_GALAXY,
            AutoProbe::Process("galaxyclient.exe"),
        )
    },
    SdkEntry {
        layer: Some("discord"),
        is_lobby_carrier: true,
        ..sdk(
            "discord",
            "Discord",
            env::MODE_DISCORD,
            AutoProbe::Process("discord.exe"),
        )
    },
    // Always PeerParty's while its layer is on: there is no mode to read.
    SdkEntry {
        layer: Some("xboxlive"),
        uses_https: true,
        has_mode_toggle: false,
        ..sdk("xboxlive", "Xbox Live", env::MODE_XBOXLIVE, AutoProbe::None)
    },
    // Whether the game gets a SteamID of its own for this PC (lan), keeps steam_api's
    // (official), or the first unless the Steam client runs the game (auto).
    SdkEntry {
        default_mode: SdkMode::Auto,
        is_service: false,
        ..sdk(
            "steamid",
            "Steam player ID",
            env::MODE_STEAMID,
            AutoProbe::None,
        )
    },
];

/// A service by its id (any case).
pub fn sdk_entry(id: &str) -> Option<&'static SdkEntry> {
    SDKS.iter().find(|s| s.id.eq_ignore_ascii_case(id))
}

/// The services whose mode can be set, in the launcher's order.
pub fn mode_sdks() -> impl Iterator<Item = &'static SdkEntry> {
    SDKS.iter().filter(|s| s.has_mode_toggle)
}

/// A service's name for players; "an online service" for an id that isn't one.
pub fn sdk_label(id: &str) -> &'static str {
    sdk_entry(id).map_or("an online service", |s| s.label)
}

/// What a layer is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayerKind {
    /// One service's stand-in (it matters once the game uses that service).
    Service,
    /// Something that touches every game.
    General,
    /// Diagnostics only.
    Diagnostic,
}

/// A part of PeerParty a game can turn off (`PEERPARTY_SKIP`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LayerEntry {
    /// Its id in `PEERPARTY_SKIP` and the launcher's `layer.<id>` / `off.<id>` texts.
    pub id: &'static str,
    pub kind: LayerKind,
    /// The launcher's game page lists it (it has `layer.<id>` and `off.<id>` texts).
    pub on_game_page: bool,
    /// The overlay says so whenever it's off (hook/src/net.rs `GENERAL_LAYERS`); a
    /// service layer only once the game used the service.
    pub always_reported: bool,
    /// Lobbies and invites travel through it: with it off, there's nothing to invite to
    /// (hook/src/invite.rs `LOBBY_LAYERS`).
    pub carries_lobbies: bool,
}

const fn service(id: &'static str, carries_lobbies: bool) -> LayerEntry {
    LayerEntry {
        id,
        kind: LayerKind::Service,
        on_game_page: true,
        always_reported: false,
        carries_lobbies,
    }
}

const fn general(id: &'static str) -> LayerEntry {
    LayerEntry {
        id,
        kind: LayerKind::General,
        on_game_page: true,
        always_reported: true,
        carries_lobbies: false,
    }
}

/// Every layer, in the game page's order, then the ones only `PEERPARTY_SKIP` reaches.
pub const LAYERS: &[LayerEntry] = &[
    service("steam", true),
    service("eos", true),
    service("party", true),
    service("pfmp", true),
    service("playfab", true),
    service("galaxy", true),
    LayerEntry {
        on_game_page: false,
        ..service("discord", true)
    },
    service("photon", true),
    service("ugs", true),
    service("rallyhere", true),
    service("vivox", false),
    service("xboxlive", false),
    service("xgameui", false),
    general("invite"),
    general("padblock"),
    general("present"),
    general("ipfwd"),
    general("vlan"),
    general("swap"),
    general("dns"),
    // Not on the game page yet (no texts for it).
    LayerEntry {
        on_game_page: false,
        ..service("demonware", false)
    },
    LayerEntry {
        on_game_page: false,
        ..service("shift", false)
    },
    LayerEntry {
        on_game_page: false,
        ..service("blaze", true)
    },
    LayerEntry {
        on_game_page: false,
        ..service("ubisoft", true)
    },
    LayerEntry {
        on_game_page: false,
        ..service("gamespy", true)
    },
    LayerEntry {
        on_game_page: false,
        ..service("nakama", true)
    },
    LayerEntry {
        on_game_page: false,
        ..service("accelbyte", true)
    },
    LayerEntry {
        on_game_page: false,
        ..service("pros", true)
    },
    LayerEntry {
        on_game_page: false,
        ..service("coherence", true)
    },
    LayerEntry {
        on_game_page: false,
        ..service("lootlocker", false)
    },
    LayerEntry {
        on_game_page: false,
        ..service("beamable", true)
    },
    LayerEntry {
        on_game_page: false,
        ..service("normcore", true)
    },
    LayerEntry {
        on_game_page: false,
        ..service("colyseus", true)
    },
    LayerEntry {
        on_game_page: false,
        ..service("pragma", true)
    },
    LayerEntry {
        on_game_page: false,
        ..service("braincloud", true)
    },
    LayerEntry {
        on_game_page: false,
        ..service("odin", false)
    },
    LayerEntry {
        on_game_page: false,
        ..service("agora", false)
    },
    LayerEntry {
        on_game_page: false,
        ..service("hydra", true)
    },
    LayerEntry {
        on_game_page: false,
        ..service("bethesda", false)
    },
    LayerEntry {
        on_game_page: false,
        ..service("gfwl", false)
    },
    // The game's own SteamID for this PC (hook/src/steamown.rs).
    LayerEntry {
        on_game_page: false,
        ..service("steamown", false)
    },
    // The call-logging hooks on SDK exports.
    LayerEntry {
        id: "calls",
        kind: LayerKind::Diagnostic,
        on_game_page: false,
        always_reported: false,
        carries_lobbies: false,
    },
    // The hooks on the game's own libcurl (hook/src/curl/).
    LayerEntry {
        id: "curl",
        kind: LayerKind::General,
        on_game_page: false,
        always_reported: false,
        carries_lobbies: false,
    },
];

/// A layer by its id (any case).
pub fn layer(id: &str) -> Option<&'static LayerEntry> {
    LAYERS.iter().find(|l| l.id.eq_ignore_ascii_case(id))
}

/// The layers that stay on with Official Servers (`env::NETWORK`): they only touch this
/// PC (the overlay drawn in the game, controllers held while it shows, and local virtual
/// LAN isolation between copies on this PC). Every other layer is part of PeerParty's
/// networking, or hooks an online SDK, and is off then.
pub const LOCAL_LAYERS: &[&str] = &["padblock", "present", "vlan"];

/// Whether a layer is part of PeerParty's networking (off with Official Servers). An id
/// that isn't a layer (`input`, `video`, which only `PEERPARTY_SKIP` names) isn't.
pub fn is_network_layer(id: &str) -> bool {
    layer(id).is_some_and(|l| !LOCAL_LAYERS.contains(&l.id))
}

/// Every networking layer (`is_network_layer`), in `LAYERS`' order.
pub fn network_layers() -> impl Iterator<Item = &'static LayerEntry> {
    LAYERS.iter().filter(|l| is_network_layer(l.id))
}

/// The layers the launcher's game page lists, in its order.
pub fn game_page_layers() -> impl Iterator<Item = &'static LayerEntry> {
    LAYERS.iter().filter(|l| l.on_game_page)
}

/// Split screen's ways of making a game's resolution, window and mouse fit its pane,
/// in the game page's order. Each is on unless `env::SCREEN_OFF` names it (or `all`);
/// turning them off one by one is for finding which a game needs.
///
/// - `guess`: a saved resolution recognised in a settings file or registry value the
///   game reads, on its first run (hook/src/saves/screen_learn.rs).
/// - `learned`: places learned from the size the game drew at in an earlier run.
/// - `unity`: Unity's saved screen values in the registry (hook/src/screen_prefs.rs).
/// - `unity_setres`: Unity's `Screen.SetResolution` asked for the pane's size.
/// - `unreal`: Unreal's `GameUserSettings.ini` (hook/src/saves/screen_ini.rs).
/// - `options_txt`: `Settings\options.txt` of one engine (screen_ini.rs).
/// - `modes`: the display modes listed (DXGI, Direct3D 9, user32) are the pane's size.
/// - `screen_size`: the screen's size reads as the pane's (system metrics, monitor
///   info, the current display mode, DXGI's output bounds).
/// - `windowed`: exclusive fullscreen and display mode changes are kept windowed.
/// - `swapchain_fit`: the game's window takes the size of the swap chain or device it
///   makes, from its first frame (hook/src/video/fullscreen.rs).
/// - `exclusive_fit`: the window takes an exclusive-fullscreen swap chain's size.
/// - `frame_fit`: the window takes the size of frames stretched into it for 2.5 s.
/// - `display_change`: `WM_DISPLAYCHANGE` at the pane's size when the pane is resized.
/// - `dpi`: the game is made DPI-aware, so its window isn't scaled by Windows.
pub const SCREEN_METHODS: &[&str] = &[
    "guess",
    "learned",
    "unity",
    "unity_setres",
    "unreal",
    "options_txt",
    "modes",
    "screen_size",
    "windowed",
    "swapchain_fit",
    "exclusive_fit",
    "frame_fit",
    "display_change",
    "dpi",
];

/// The layers the overlay mentions whenever they're off.
pub fn always_reported_layers() -> impl Iterator<Item = &'static LayerEntry> {
    LAYERS.iter().filter(|l| l.always_reported)
}

/// Whether a layer carries lobbies and invites.
pub fn carries_lobbies(id: &str) -> bool {
    layer(id).is_some_and(|l| l.carries_lobbies)
}

/// The layers of the services PeerParty's HTTPS server answers: its certificate check
/// is needed unless every one of them is off.
pub fn https_layers() -> impl Iterator<Item = &'static str> {
    SDKS.iter().filter(|s| s.uses_https).filter_map(|s| s.layer)
}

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
    Contains(&'static str),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_service_is_consistent() {
        for s in SDKS {
            assert_eq!(s.env_key, crate::env::mode_env_key(s.id), "{}", s.id);
            assert_eq!(s.id, s.id.to_ascii_lowercase());
            if let Some(l) = s.layer {
                assert!(layer(l).is_some(), "{}'s layer {l} is in LAYERS", s.id);
            }
            assert_eq!(s.auto_probe_host().is_some(), s.auto_probe_port().is_some());
            assert_eq!(sdk_entry(&s.id.to_ascii_uppercase()), Some(s));
        }
        let ids =
            |it: &mut dyn Iterator<Item = &'static SdkEntry>| it.map(|s| s.id).collect::<Vec<_>>();
        // The hook's auto checks (modes.rs SERVICES) and the launcher's list (store.rs
        // SDK_MODES), with demonware, which the launcher didn't offer.
        assert_eq!(
            ids(&mut mode_sdks()),
            [
                "photon",
                "eos",
                "ugs",
                "playfab",
                "rallyhere",
                "nakama",
                "accelbyte",
                "pros",
                "coherence",
                "lootlocker",
                "beamable",
                "normcore",
                "colyseus",
                "pragma",
                "braincloud",
                "hydra",
                "bethesda",
                "demonware",
                "shift",
                "blaze",
                "ubisoft",
                "gamespy",
                "steam",
                "galaxy",
                "discord",
                "steamid"
            ]
        );
        assert_eq!(
            ids(&mut SDKS.iter().filter(|s| s.uses_https)),
            [
                "photon",
                "ugs",
                "playfab",
                "rallyhere",
                "nakama",
                "accelbyte",
                "pros",
                "coherence",
                "lootlocker",
                "beamable",
                "normcore",
                "colyseus",
                "pragma",
                "braincloud",
                "hydra",
                "bethesda",
                "demonware",
                "shift",
                "blaze",
                "ubisoft",
                "gamespy",
                "steam",
                "xboxlive"
            ]
        );
        assert_eq!(
            https_layers().collect::<Vec<_>>(),
            [
                "photon",
                "ugs",
                "playfab",
                "rallyhere",
                "nakama",
                "accelbyte",
                "pros",
                "coherence",
                "lootlocker",
                "beamable",
                "normcore",
                "colyseus",
                "pragma",
                "braincloud",
                "hydra",
                "bethesda",
                "demonware",
                "shift",
                "blaze",
                "ubisoft",
                "gamespy",
                "steam",
                "xboxlive"
            ]
        );
        assert_eq!(sdk_entry("photon").unwrap().auto_probe_port(), Some(4533));
        assert_eq!(
            sdk_entry("steam").unwrap().auto_probe,
            AutoProbe::SteamClient
        );
        assert_eq!(sdk_entry("steamid").unwrap().default_mode, SdkMode::Auto);
        assert!(sdk_entry("steam").unwrap().has_skip_toggle());
        assert!(!sdk_entry("demonware").unwrap().has_skip_toggle());
        assert!(!sdk_entry("shift").unwrap().has_skip_toggle());
        assert!(!sdk_entry("steamid").unwrap().has_skip_toggle());
        // The hook's names for services left on their servers (modes.rs official_in_use).
        assert_eq!(sdk_label("ugs"), "Unity Gaming Services");
        assert_eq!(sdk_label("rallyhere"), "RallyHere");
        assert_eq!(sdk_label("shift"), "Gearbox SHiFT");
        assert_eq!(sdk_entry("rallyhere").unwrap().auto_probe, AutoProbe::None);
        assert_eq!(sdk_label("nothing"), "an online service");
    }

    #[test]
    fn official_servers_keep_only_the_local_layers() {
        let kept: Vec<&str> = LAYERS
            .iter()
            .filter(|l| !is_network_layer(l.id))
            .map(|l| l.id)
            .collect();
        assert_eq!(kept, ["padblock", "present", "vlan"]);
        for id in [
            "steam",
            "eos",
            "photon",
            "ugs",
            "playfab",
            "galaxy",
            "discord",
            "demonware",
            "shift",
            "xboxlive",
            "xgameui",
            "vivox",
            "invite",
            "ipfwd",
            "dns",
            "swap",
            "curl",
            "steamown",
            "calls",
            "PHOTON",
        ] {
            assert!(is_network_layer(id), "{id}");
        }
        // Not layers: only PEERPARTY_SKIP names them, and they're local.
        assert!(
            !is_network_layer("input")
                && !is_network_layer("video")
                && !is_network_layer("nothing")
        );
        // Every service's own layer is a networking one.
        for s in SDKS {
            if let Some(l) = s.layer {
                assert!(is_network_layer(l), "{}", s.id);
            }
        }
        assert_eq!(network_layers().count(), LAYERS.len() - LOCAL_LAYERS.len());
    }

    #[test]
    fn layers_match_the_lists_they_replace() {
        let page: Vec<&str> = game_page_layers().map(|l| l.id).collect();
        // launcher/src/ui/settings.rs layers()
        assert_eq!(
            page,
            [
                "steam",
                "eos",
                "party",
                "pfmp",
                "playfab",
                "galaxy",
                "photon",
                "ugs",
                "rallyhere",
                "vivox",
                "xboxlive",
                "xgameui",
                "invite",
                "padblock",
                "present",
                "ipfwd",
                "vlan",
                "swap",
                "dns"
            ]
        );
        // hook/src/net.rs GENERAL_LAYERS, in any order
        let mut general: Vec<&str> = always_reported_layers().map(|l| l.id).collect();
        general.sort_unstable();
        assert_eq!(
            general,
            [
                "dns", "invite", "ipfwd", "padblock", "present", "swap", "vlan"
            ]
        );
        // hook/src/invite.rs LOBBY_LAYERS
        let mut lobbies: Vec<&str> = LAYERS
            .iter()
            .filter(|l| l.carries_lobbies)
            .map(|l| l.id)
            .collect();
        lobbies.sort_unstable();
        assert_eq!(
            lobbies,
            [
                "accelbyte",
                "beamable",
                "blaze",
                "braincloud",
                "coherence",
                "colyseus",
                "discord",
                "eos",
                "galaxy",
                "gamespy",
                "hydra",
                "nakama",
                "normcore",
                "party",
                "pfmp",
                "photon",
                "playfab",
                "pragma",
                "pros",
                "rallyhere",
                "steam",
                "ubisoft",
                "ugs"
            ]
        );
        // Every layer the hook checks with skip().
        for id in [
            "steam",
            "eos",
            "party",
            "pfmp",
            "playfab",
            "galaxy",
            "discord",
            "photon",
            "ugs",
            "rallyhere",
            "vivox",
            "xboxlive",
            "xgameui",
            "demonware",
            "shift",
            "invite",
            "padblock",
            "present",
            "ipfwd",
            "vlan",
            "swap",
            "dns",
            "steamown",
            "calls",
            "curl",
        ] {
            assert!(layer(id).is_some(), "{id}");
        }
        let mut seen = std::collections::HashSet::new();
        assert!(LAYERS.iter().all(|l| seen.insert(l.id)), "no layer twice");
        assert!(
            carries_lobbies("STEAM") && !carries_lobbies("vivox") && !carries_lobbies("nothing")
        );
    }

    #[test]
    fn fronts_match_the_hook() {
        // hook/src/invite.rs CARRIERS
        let carriers: Vec<&str> = FRONTS
            .iter()
            .filter(|f| f.invite_carrier)
            .map(|f| f.name)
            .collect();
        assert_eq!(carriers, ["Eos", "Steam", "PfLobby", "Galaxy", "Discord"]);
        for f in FRONTS {
            assert!(
                layer(f.layer).is_some_and(|l| l.carries_lobbies || !f.invite_carrier),
                "{}",
                f.name
            );
        }
        assert_eq!(front("PfLobby").unwrap().label, "PlayFab Lobby");
        assert_eq!(front("nothing"), None);
    }

    #[test]
    fn anticheat_is_the_file_name() {
        assert!(is_anticheat_name(r"C:\Games\Foo\EasyAntiCheat_x64.dll"));
        assert!(is_anticheat_name("start_protected_game.exe"));
        assert!(is_anticheat_name("BEClient_x64.dll"));
        assert!(is_anticheat_name("BEService.exe"));
        assert!(is_anticheat_name("BEDaisy.sys"));
        assert!(
            !is_anticheat_name("/games/foo/BattlEye/launcher.dll"),
            "a folder's name isn't the file's"
        );
        assert!(is_anticheat_name("MyGame_BattlEye.exe"));
        assert!(is_anticheat_name(r"C:\Games\Foo\EAC_Launcher.exe"));
        assert!(!is_anticheat_name(
            r"C:\Games\Foo\EOSSDK-Win64-Shipping.dll"
        ));
        assert!(!is_anticheat_name(r"C:\Games\Foo\steam_api64.dll"));
        assert!(
            !is_anticheat_name("my_beclient.dll"),
            "a prefix only at the start"
        );
    }
}
