//! Which SDK a module is, decided from its export names rather than its file name.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Sdk {
    SteamApi,
    SteamClient,
    Party,
    /// PlayFab Party's Xbox Live helper (PartyXboxLive.dll, GDK builds).
    PartyXbl,
    PlayFabMultiplayer,
    PlayFabCore,
    /// Epic Online Services SDK (`EOSSDK-Win64-Shipping.dll` / `EOSSDK-Win32-Shipping.dll`).
    Eos,
    /// GOG Galaxy (Galaxy64.dll / Galaxy.dll): decorated C++ exports in galaxy::api.
    Galaxy,
    /// Vivox's core SDK (vivoxsdk.dll), under Unity's Vivox package.
    Vivox,
    /// 4Players ODIN Voice native C SDK (odin.dll).
    Odin,
    /// Agora RTC Iris C API wrapper (AgoraRtcWrapper.dll).
    Agora,
    /// Gearbox SHiFT / Bifrost client SDK (bifrost.dll).
    Shift,
    /// Discord Game SDK (discord_game_sdk.dll).
    Discord,
    /// Discord Social SDK (discord_partner_sdk.dll).
    DiscordSocial,
}

pub fn label(sdk: Sdk) -> &'static str {
    match sdk {
        Sdk::SteamApi => "steamworks",
        Sdk::SteamClient => "steamclient",
        Sdk::Party => "playfab-party",
        Sdk::PartyXbl => "playfab-party-xbl",
        Sdk::PlayFabMultiplayer => "playfab-multiplayer",
        Sdk::PlayFabCore => "playfab-core",
        Sdk::Eos => "eos",
        Sdk::Galaxy => "gog-galaxy",
        Sdk::Vivox => "vivox",
        Sdk::Odin => "odin",
        Sdk::Agora => "agora",
        Sdk::Shift => "shift",
        Sdk::Discord => "discord",
        Sdk::DiscordSocial => "discord-social",
    }
}

pub fn identify<'a>(names: impl IntoIterator<Item = &'a str>) -> Option<Sdk> {
    let mut steam_api = false;
    let mut create_interface = false;
    let mut bget = false;
    let mut party = false;
    let mut party_xbl = false;
    let mut multiplayer = false;
    let mut core = false;
    let mut eos = false;
    let mut galaxy = false;
    let mut vivox = false;
    let mut odin_room = false;
    let mut odin_init = false;
    let mut agora_call = false;
    let mut agora_create = false;
    let mut shift = false;
    let mut discord = false;
    let mut discord_social_run = false;
    let mut discord_social_client = false;
    for name in names {
        if name.starts_with("?ProcessData@api@galaxy@@") {
            galaxy = true;
        }
        match name {
            "SteamAPI_Init" | "SteamAPI_InitSafe" | "SteamInternal_SteamAPI_Init" => {
                steam_api = true;
            }
            "CreateInterface" => create_interface = true,
            "Steam_BGetCallback" => bget = true,
            "PartyInitialize" => party = true,
            "PartyXblInitialize" => party_xbl = true,
            "PFMultiplayerInitialize" => multiplayer = true,
            "PFServiceConfigCreateHandle"
            | "PFInitialize"
            | "PFServicesInitialize"
            | "PFGameSaveFilesInitialize" => core = true,
            "EOS_Platform_Create" => eos = true,
            "vx_initialize3" => vivox = true,
            "odin_room_create" => odin_room = true,
            "odin_startup" | "odin_initialize" => odin_init = true,
            "CallIrisApi" => agora_call = true,
            "CreateIrisApiEngine" | "createIrisRtcEngine" => agora_create = true,
            "bifrost_session_loginLegacy" | "bifrost_messaging_isInitialized" => shift = true,
            "DiscordCreate" => discord = true,
            "Discord_RunCallbacks" => discord_social_run = true,
            "Discord_Client_Init" | "Discord_Client_Connect" => discord_social_client = true,
            _ => {}
        }
    }
    // steamclient also exports CreateInterface; the callback export is what
    // distinguishes it from a random DLL that happens to export that name.
    if bget && create_interface {
        return Some(Sdk::SteamClient);
    }
    if steam_api {
        return Some(Sdk::SteamApi);
    }
    if party {
        return Some(Sdk::Party);
    }
    if party_xbl {
        return Some(Sdk::PartyXbl);
    }
    if multiplayer {
        return Some(Sdk::PlayFabMultiplayer);
    }
    if core {
        return Some(Sdk::PlayFabCore);
    }
    if eos {
        return Some(Sdk::Eos);
    }
    if galaxy {
        return Some(Sdk::Galaxy);
    }
    if vivox {
        return Some(Sdk::Vivox);
    }
    if odin_room && odin_init {
        return Some(Sdk::Odin);
    }
    if agora_call && agora_create {
        return Some(Sdk::Agora);
    }
    if shift {
        return Some(Sdk::Shift);
    }
    if discord {
        return Some(Sdk::Discord);
    }
    if discord_social_run && discord_social_client {
        return Some(Sdk::DiscordSocial);
    }
    None
}

/// `identify` for a loaded module, by its file name as well as its exports: a module
/// named `steam_api*` that exports `SteamAPI_Init` is the game's steam_api, which
/// PeerParty hooks, whatever else it exports. steamclient stays untouched.
pub fn identify_module(file: &str, names: &[&str]) -> Option<Sdk> {
    let kind = identify(names.iter().copied());
    let api = || {
        names.iter().any(|n| {
            matches!(
                *n,
                "SteamAPI_Init" | "SteamAPI_InitSafe" | "SteamInternal_SteamAPI_Init"
            )
        })
    };
    if kind == Some(Sdk::SteamClient)
        && file
            .as_bytes()
            .get(..9)
            .is_some_and(|p| p.eq_ignore_ascii_case(b"steam_api"))
        && api()
    {
        return Some(Sdk::SteamApi);
    }
    kind
}

/// Loaded modules that mean the game is using anti-cheat, by file name: the catalog's
/// list (protocol/src/catalog.rs), the one the launcher checks too. The shipping EOS SDK
/// exports `EOS_AntiCheat*` even when the game never calls them, so those names are not
/// a reason to refuse.
pub fn is_anticheat(path: &str) -> bool {
    peerparty_protocol::catalog::is_anticheat_name(path)
}

/// Whether a named Win32 kernel sync object identifies an active anti-cheat runtime
/// (`protocol::catalog::ANTICHEAT_SYNC_PATTERNS`, case-insensitive after stripping an
/// optional `Global\` or `Local\` namespace prefix).
pub(crate) fn is_anticheat_sync(name: &str) -> bool {
    peerparty_protocol::catalog::is_anticheat_sync_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifies_each_sdk_and_prefers_steamclient() {
        assert_eq!(
            identify(["SteamAPI_Init", "SteamInternal_CreateInterface"]),
            Some(Sdk::SteamApi)
        );
        assert_eq!(
            identify(["CreateInterface", "Steam_BGetCallback"]),
            Some(Sdk::SteamClient)
        );
        assert_eq!(
            identify(["CreateInterface", "Steam_BGetCallback", "SteamAPI_Init"]),
            Some(Sdk::SteamClient)
        );
        // The file name decides when the exports fit both: steam_api's name is steam_api.
        let both = ["CreateInterface", "Steam_BGetCallback", "SteamAPI_Init"];
        assert_eq!(identify_module("steam_api.dll", &both), Some(Sdk::SteamApi));
        assert_eq!(
            identify_module("steamclient.dll", &both),
            Some(Sdk::SteamClient)
        );
        assert_eq!(
            identify_module("steam_api.dll", &both[..2]),
            Some(Sdk::SteamClient)
        );
        // Zero-alloc ASCII byte prefix check matches to_ascii_lowercase().starts_with().
        for name in [
            "steam_api",
            "STEAM_API64.dll",
            "Steam_Api.dll",
            "steam_apié.dll",
            "steam_ap\u{00e9}.dll",
            "ésteam_api.dll",
            "日本語.dll",
            "steam_ap",
            "steam",
            "",
        ] {
            let expected = if name.to_ascii_lowercase().starts_with("steam_api") {
                Some(Sdk::SteamApi)
            } else {
                Some(Sdk::SteamClient)
            };
            assert_eq!(identify_module(name, &both), expected, "{name}");
        }
        assert_eq!(
            identify(["PartyInitialize", "PartyCreateNewNetwork"]),
            Some(Sdk::Party)
        );
        assert_eq!(
            identify(["PFMultiplayerInitialize"]),
            Some(Sdk::PlayFabMultiplayer)
        );
        assert_eq!(
            identify(["PFServiceConfigCreateHandle"]),
            Some(Sdk::PlayFabCore)
        );
        assert_eq!(
            identify(["EOS_Platform_Create", "EOS_AntiCheatClient_BeginSession"]),
            Some(Sdk::Eos)
        );
        assert_eq!(
            identify([
                "?ProcessData@api@galaxy@@YAXXZ",
                "?User@api@galaxy@@YAPEAVIUser@12@XZ"
            ]),
            Some(Sdk::Galaxy)
        );
        assert_eq!(identify(["bifrost_session_loginLegacy"]), Some(Sdk::Shift));
        assert_eq!(
            identify(["bifrost_messaging_isInitialized"]),
            Some(Sdk::Shift)
        );
        assert_eq!(label(Sdk::Shift), "shift");
        assert_eq!(identify(["DiscordCreate"]), Some(Sdk::Discord));
        assert_eq!(
            identify(["Discord_RunCallbacks", "Discord_Client_Init"]),
            Some(Sdk::DiscordSocial)
        );
        assert_eq!(label(Sdk::DiscordSocial), "discord-social");
        assert_eq!(
            identify(["odin_startup", "odin_room_create"]),
            Some(Sdk::Odin)
        );
        assert_eq!(
            identify(["odin_initialize", "odin_room_create"]),
            Some(Sdk::Odin)
        );
        assert_eq!(label(Sdk::Odin), "odin");
        assert_eq!(
            identify(["CreateIrisApiEngine", "CallIrisApi"]),
            Some(Sdk::Agora)
        );
        assert_eq!(
            identify(["createIrisRtcEngine", "CallIrisApi"]),
            Some(Sdk::Agora)
        );
        assert_eq!(label(Sdk::Agora), "agora");
        assert_eq!(identify(["GetProcAddress"]), None);
    }

    #[test]
    fn anticheat_is_the_module_name() {
        assert!(is_anticheat(r"C:\Games\Foo\EasyAntiCheat_x64.dll"));
        assert!(is_anticheat("start_protected_game.exe"));
        assert!(is_anticheat("BEClient_x64.dll"));
        assert!(is_anticheat("BEDaisy.sys"));
        assert!(is_anticheat(r"C:\Games\Foo\EAC_Launcher.exe"));
        assert!(!is_anticheat(r"C:\Games\Foo\EOSSDK-Win64-Shipping.dll"));
        assert!(!is_anticheat(r"C:\Games\Foo\steam_api64.dll"));
    }

    #[test]
    fn anticheat_sync_object_matches_eac_eos_runtime() {
        assert!(is_anticheat_sync("EasyAntiCheatLauncherSemaphore"));
        assert!(is_anticheat_sync("Global\\EasyAntiCheatLauncherSemaphore"));
        assert!(is_anticheat_sync("Local\\EasyAntiCheatLauncherSemaphore"));
        assert!(is_anticheat_sync("easyanticheatlaunchersemaphore"));
        assert!(is_anticheat_sync("GLOBAL\\EASYANTICHEATLAUNCHERSemaphore"));
        assert!(is_anticheat_sync("Global\\EasyAntiCheat_EOSEventModule"));
        assert!(is_anticheat_sync("Global\\EasyAntiCheat_EOSEventDriver"));
        assert!(is_anticheat_sync("Global\\EasyAntiCheat_EOSEventGame"));
        assert!(is_anticheat_sync("Global\\EasyAntiCheat_EOSBin"));
        assert!(is_anticheat_sync("Local\\EasyAntiCheat_EOSEventModule"));
        assert!(is_anticheat_sync("EasyAntiCheat_EOSEventModule"));
        assert!(is_anticheat_sync("local\\easyanticheat_eos_custom"));

        assert!(!is_anticheat_sync("Local\\EOSOverlayInstance"));
        assert!(!is_anticheat_sync("Global\\SingleInstanceMutex"));
        assert!(!is_anticheat_sync("EasyAntiCheatLauncher"));
        assert!(!is_anticheat_sync("EasyAntiCheatLauncherSemaphore2"));
        assert!(!is_anticheat_sync("Global\\SomeGame_EasyAntiCheat_EOS"));
        assert!(!is_anticheat_sync(
            "Session\\1\\EasyAntiCheat_EOSEventModule"
        ));
        assert!(!is_anticheat_sync("Local\\RenderLock"));
        assert!(!is_anticheat_sync(""));
    }
}
