//! Static multiplayer SDK detection shared by the game library scanner, UI, and hook
//! crates (no filesystem or OS dependencies).

/// A multiplayer SDK that PeerParty carries, identified from shipped module filenames.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Hash)]
pub enum DetectedSdk {
    /// Valve Steamworks (`steam_api*.dll`).
    Steamworks,
    /// Epic Online Services.
    Eos,
    /// Microsoft PlayFab.
    PlayFab,
    /// GOG Galaxy.
    Galaxy,
    /// Discord Game SDK / Social SDK.
    Discord,
    /// Exit Games Photon.
    Photon,
    /// Unity Gaming Services.
    Ugs,
    /// Unity Vivox voice.
    Vivox,
    /// 4Players ODIN Voice.
    Odin,
    /// Games for Windows Live.
    Gfwl,
    /// RallyHere.
    RallyHere,
    /// Heroic Labs Nakama.
    Nakama,
    /// AccelByte Gaming Services.
    AccelByte,
    /// Prism Ray Online Services (PROS).
    Pros,
    /// coherence Cloud.
    Coherence,
    /// LootLocker Game API.
    LootLocker,
    /// Beamable.
    Beamable,
    /// Normal Normcore.
    Normcore,
    /// Colyseus.
    Colyseus,
    /// Pragma Engine.
    Pragma,
    /// brainCloud.
    BrainCloud,
    /// WB Games Hydra.
    Hydra,
    /// Ubisoft Connect.
    Ubisoft,
}

impl DetectedSdk {
    /// All detectable SDK variants in canonical declaration order.
    pub const ALL: &[DetectedSdk] = &[
        DetectedSdk::Steamworks,
        DetectedSdk::Eos,
        DetectedSdk::PlayFab,
        DetectedSdk::Galaxy,
        DetectedSdk::Discord,
        DetectedSdk::Photon,
        DetectedSdk::Ugs,
        DetectedSdk::Vivox,
        DetectedSdk::Odin,
        DetectedSdk::Gfwl,
        DetectedSdk::RallyHere,
        DetectedSdk::Nakama,
        DetectedSdk::AccelByte,
        DetectedSdk::Pros,
        DetectedSdk::Coherence,
        DetectedSdk::LootLocker,
        DetectedSdk::Beamable,
        DetectedSdk::Normcore,
        DetectedSdk::Colyseus,
        DetectedSdk::Pragma,
        DetectedSdk::BrainCloud,
        DetectedSdk::Hydra,
        DetectedSdk::Ubisoft,
    ];

    /// Short player-facing name for the game panel's metadata line.
    pub fn label(self) -> &'static str {
        match self {
            DetectedSdk::Steamworks => "Steamworks",
            DetectedSdk::Eos => "EOS",
            DetectedSdk::PlayFab => "PlayFab",
            DetectedSdk::Galaxy => "GOG Galaxy",
            DetectedSdk::Discord => "Discord",
            DetectedSdk::Photon => "Photon",
            DetectedSdk::Ugs => "Unity Gaming Services",
            DetectedSdk::Vivox => "Vivox",
            DetectedSdk::Odin => "ODIN Voice",
            DetectedSdk::Gfwl => "GFWL",
            DetectedSdk::RallyHere => "RallyHere",
            DetectedSdk::Nakama => "Nakama",
            DetectedSdk::AccelByte => "AccelByte",
            DetectedSdk::Pros => "PROS",
            DetectedSdk::Coherence => "coherence",
            DetectedSdk::LootLocker => "LootLocker",
            DetectedSdk::Beamable => "Beamable",
            DetectedSdk::Normcore => "Normcore",
            DetectedSdk::Colyseus => "Colyseus",
            DetectedSdk::Pragma => "Pragma Engine",
            DetectedSdk::BrainCloud => "brainCloud",
            DetectedSdk::Hydra => "WB Hydra",
            DetectedSdk::Ubisoft => "Ubisoft Connect",
        }
    }

    /// Corresponding layer id in `crate::catalog::LAYERS`.
    pub fn layer(self) -> &'static str {
        match self {
            DetectedSdk::Steamworks => "steam",
            DetectedSdk::Eos => "eos",
            DetectedSdk::PlayFab => "playfab",
            DetectedSdk::Galaxy => "galaxy",
            DetectedSdk::Discord => "discord",
            DetectedSdk::Photon => "photon",
            DetectedSdk::Ugs => "ugs",
            DetectedSdk::Vivox => "vivox",
            DetectedSdk::Odin => "odin",
            DetectedSdk::Gfwl => "gfwl",
            DetectedSdk::RallyHere => "rallyhere",
            DetectedSdk::Nakama => "nakama",
            DetectedSdk::AccelByte => "accelbyte",
            DetectedSdk::Pros => "pros",
            DetectedSdk::Coherence => "coherence",
            DetectedSdk::LootLocker => "lootlocker",
            DetectedSdk::Beamable => "beamable",
            DetectedSdk::Normcore => "normcore",
            DetectedSdk::Colyseus => "colyseus",
            DetectedSdk::Pragma => "pragma",
            DetectedSdk::BrainCloud => "braincloud",
            DetectedSdk::Hydra => "hydra",
            DetectedSdk::Ubisoft => "ubisoft",
        }
    }
}

/// Result of a static compatibility scan for one installed game.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CompatInfo {
    /// Supported multiplayer SDKs found in the game's folder, in deterministic order.
    pub sdks: Vec<DetectedSdk>,
    /// Anti-cheat starter or beside-exe module name, if detected.
    pub anticheat: Option<String>,
}

impl CompatInfo {
    /// True when at least one supported multiplayer SDK was detected and no anti-cheat
    /// blocks PeerParty from starting the game.
    pub fn is_multiplayer_ready(&self) -> bool {
        self.anticheat.is_none() && !self.sdks.is_empty()
    }

    /// Compact dot-separated list of detected SDKs (e.g. `"Steamworks · Photon"`).
    pub fn sdk_summary(&self) -> String {
        let mut out = String::new();
        for (i, sdk) in self.sdks.iter().enumerate() {
            if i > 0 {
                out.push_str(" \u{00B7} ");
            }
            out.push_str(sdk.label());
        }
        out
    }
}

#[inline]
fn eq_ci(bytes: &[u8], lower_ascii: &[u8]) -> bool {
    bytes.eq_ignore_ascii_case(lower_ascii)
}

#[inline]
fn starts_ci(bytes: &[u8], lower_prefix: &[u8]) -> bool {
    bytes
        .get(..lower_prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(lower_prefix))
}

#[inline]
fn ends_ci(bytes: &[u8], lower_suffix: &[u8]) -> bool {
    let Some(start) = bytes.len().checked_sub(lower_suffix.len()) else {
        return false;
    };
    bytes
        .get(start..)
        .is_some_and(|tail| tail.eq_ignore_ascii_case(lower_suffix))
}

/// Classifies a single file name into a supported multiplayer SDK, if recognised.
pub fn classify_sdk_filename(name: &str) -> Option<DetectedSdk> {
    let b = name.as_bytes();
    let is_dll = ends_ci(b, b".dll");
    let is_so = !is_dll && ends_ci(b, b".so");
    if !is_dll && !is_so {
        return None;
    }
    if eq_ci(b, b"steam_api.dll") || eq_ci(b, b"steam_api64.dll") || eq_ci(b, b"libsteam_api.so") {
        return Some(DetectedSdk::Steamworks);
    }
    if starts_ci(b, b"eossdk") || starts_ci(b, b"libeossdk") {
        return Some(DetectedSdk::Eos);
    }
    if eq_ci(b, b"galaxy.dll") || eq_ci(b, b"galaxy64.dll") || eq_ci(b, b"galaxycsharpglue.dll") {
        return Some(DetectedSdk::Galaxy);
    }
    if eq_ci(b, b"discord_game_sdk.dll")
        || eq_ci(b, b"discord_partner_sdk.dll")
        || eq_ci(b, b"libdiscord_game_sdk.so")
        || eq_ci(b, b"libdiscord_partner_sdk.so")
    {
        return Some(DetectedSdk::Discord);
    }
    if is_dll
        && (starts_ci(b, b"playfab")
            || eq_ci(b, b"partywin.dll")
            || eq_ci(b, b"partywin7.dll")
            || eq_ci(b, b"partywin32.dll")
            || eq_ci(b, b"partyxboxlive.dll")
            || eq_ci(b, b"partyxboxlivewin32.dll"))
    {
        return Some(DetectedSdk::PlayFab);
    }
    if is_dll
        && (starts_ci(b, b"photon")
            || eq_ci(b, b"fusion.runtime.dll")
            || starts_ci(b, b"quantum.")
            || eq_ci(b, b"bolt.dll")
            || eq_ci(b, b"udpkit.platform.photon.dll"))
    {
        return Some(DetectedSdk::Photon);
    }
    if starts_ci(b, b"vivoxsdk")
        || starts_ci(b, b"libvivoxsdk")
        || eq_ci(b, b"unity.services.vivox.dll")
    {
        return Some(DetectedSdk::Vivox);
    }
    if is_dll
        && (eq_ci(b, b"unity.services.relay.dll")
            || eq_ci(b, b"unity.services.lobby.dll")
            || eq_ci(b, b"unity.services.multiplayer.dll")
            || eq_ci(b, b"unity.services.matchmaker.dll")
            || eq_ci(b, b"unity.services.qos.dll"))
    {
        return Some(DetectedSdk::Ugs);
    }
    if eq_ci(b, b"odin.dll") || eq_ci(b, b"libodin.so") {
        return Some(DetectedSdk::Odin);
    }
    if eq_ci(b, b"xlive.dll") {
        return Some(DetectedSdk::Gfwl);
    }
    if is_dll && starts_ci(b, b"rallyhere") {
        return Some(DetectedSdk::RallyHere);
    }
    if eq_ci(b, b"nakama.dll")
        || eq_ci(b, b"nakamaprotobuf.dll")
        || eq_ci(b, b"heroiclabs.nakama.dll")
        || eq_ci(b, b"nakama-sdk.dll")
        || eq_ci(b, b"libnakama-sdk.dll")
        || eq_ci(b, b"libnakama-sdk.so")
    {
        return Some(DetectedSdk::Nakama);
    }
    if starts_ci(b, b"accelbyte")
        || starts_ci(b, b"onlinesubsystemaccelbyte")
        || starts_ci(b, b"libaccelbyte")
    {
        return Some(DetectedSdk::AccelByte);
    }
    if is_dll
        && (starts_ci(b, b"pros.sdk")
            || starts_ci(b, b"prossdk")
            || starts_ci(b, b"hydra5")
            || starts_ci(b, b"redstonesocket"))
    {
        return Some(DetectedSdk::Pros);
    }
    if is_dll
        && (eq_ci(b, b"coherence.dll")
            || starts_ci(b, b"coherence.runtime")
            || starts_ci(b, b"coherence.brisk")
            || starts_ci(b, b"coherence.cloud")
            || starts_ci(b, b"coherence.common"))
    {
        return Some(DetectedSdk::Coherence);
    }
    if is_dll && (starts_ci(b, b"lootlocker") || starts_ci(b, b"lootlockersdk")) {
        return Some(DetectedSdk::LootLocker);
    }
    if is_dll
        && (eq_ci(b, b"beamable.dll")
            || starts_ci(b, b"beamable.runtime")
            || starts_ci(b, b"beamable.common")
            || starts_ci(b, b"beamable.platform")
            || starts_ci(b, b"beamablecore")
            || starts_ci(b, b"unrealengine-beamable"))
    {
        return Some(DetectedSdk::Beamable);
    }
    if starts_ci(b, b"normal.realtime")
        || starts_ci(b, b"normal.utility")
        || starts_ci(b, b"normcore")
        || starts_ci(b, b"normalvr")
    {
        return Some(DetectedSdk::Normcore);
    }
    if is_dll && starts_ci(b, b"colyseus") {
        return Some(DetectedSdk::Colyseus);
    }
    if is_dll
        && (starts_ci(b, b"pragmasdk")
            || starts_ci(b, b"pragma.core")
            || starts_ci(b, b"pragma.runtime")
            || starts_ci(b, b"pragmaruntime")
            || starts_ci(b, b"unrealeditor-pragmasdk")
            || starts_ci(b, b"pragmacore"))
    {
        return Some(DetectedSdk::Pragma);
    }
    if starts_ci(b, b"braincloud")
        || starts_ci(b, b"libbraincloud")
        || (is_dll && (starts_ci(b, b"bcclient") || starts_ci(b, b"unrealeditor-bcclient")))
    {
        return Some(DetectedSdk::BrainCloud);
    }
    if is_dll
        && (starts_ci(b, b"hydrasdk")
            || starts_ci(b, b"wbhydra")
            || starts_ci(b, b"wbgames"))
    {
        return Some(DetectedSdk::Hydra);
    }
    if is_dll
        && (eq_ci(b, b"uplay_r1.dll")
            || eq_ci(b, b"uplay_r1_loader.dll")
            || eq_ci(b, b"uplay_r1_loader64.dll")
            || eq_ci(b, b"uplay_r2.dll")
            || eq_ci(b, b"uplay_r2_loader.dll")
            || eq_ci(b, b"uplay_r2_loader64.dll")
            || eq_ci(b, b"upc_r2_loader.dll")
            || eq_ci(b, b"upc_r2_loader64.dll"))
    {
        return Some(DetectedSdk::Ubisoft);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_detected_sdk_has_label_and_catalog_layer() {
        for &sdk in DetectedSdk::ALL {
            assert!(!sdk.label().is_empty(), "{sdk:?}");
            assert!(
                crate::catalog::layer(sdk.layer()).is_some(),
                "{sdk:?} layer {} missing from catalog::LAYERS",
                sdk.layer()
            );
        }
        assert_eq!(DetectedSdk::ALL.len(), 23);
    }

    #[test]
    fn classifies_all_supported_sdk_filenames() {
        let cases = [
            ("steam_api64.dll", Some(DetectedSdk::Steamworks)),
            ("libsteam_api.so", Some(DetectedSdk::Steamworks)),
            ("EOSSDK-Win64-Shipping.dll", Some(DetectedSdk::Eos)),
            ("PlayFabMultiplayerWin.dll", Some(DetectedSdk::PlayFab)),
            ("Galaxy64.dll", Some(DetectedSdk::Galaxy)),
            ("discord_game_sdk.dll", Some(DetectedSdk::Discord)),
            ("libdiscord_partner_sdk.so", Some(DetectedSdk::Discord)),
            ("Photon3Unity3D.dll", Some(DetectedSdk::Photon)),
            ("Unity.Services.Relay.dll", Some(DetectedSdk::Ugs)),
            ("Unity.Services.Vivox.dll", Some(DetectedSdk::Vivox)),
            ("libodin.so", Some(DetectedSdk::Odin)),
            ("xlive.dll", Some(DetectedSdk::Gfwl)),
            ("RallyHereIntegration.dll", Some(DetectedSdk::RallyHere)),
            ("Nakama.dll", Some(DetectedSdk::Nakama)),
            ("libnakama-sdk.so", Some(DetectedSdk::Nakama)),
            ("OnlineSubsystemAccelByte.dll", Some(DetectedSdk::AccelByte)),
            ("hydra5.dll", Some(DetectedSdk::Pros)),
            ("Pros.Sdk.dll", Some(DetectedSdk::Pros)),
            ("coherence.Runtime.dll", Some(DetectedSdk::Coherence)),
            ("LootLockerSDK.dll", Some(DetectedSdk::LootLocker)),
            ("Beamable.Runtime.dll", Some(DetectedSdk::Beamable)),
            ("Normal.Realtime.dll", Some(DetectedSdk::Normcore)),
            ("Colyseus.dll", Some(DetectedSdk::Colyseus)),
            ("PragmaSDK.dll", Some(DetectedSdk::Pragma)),
            ("brainCloud.dll", Some(DetectedSdk::BrainCloud)),
            ("HydraSdk.dll", Some(DetectedSdk::Hydra)),
            ("uplay_r1_loader64.dll", Some(DetectedSdk::Ubisoft)),
            ("kernel32.dll", None),
            ("steam_api64.txt", None),
        ];
        for (file, want) in cases {
            assert_eq!(classify_sdk_filename(file), want, "{file}");
        }
    }

    #[test]
    fn classifies_mixed_case_and_edge_filenames() {
        let cases = [
            // Mixed-case hits across all 23 SDK branches
            ("STEAM_API.DLL", Some(DetectedSdk::Steamworks)),
            ("StEaM_ApI64.dLl", Some(DetectedSdk::Steamworks)),
            ("LIBSTEAM_API.SO", Some(DetectedSdk::Steamworks)),
            ("libEOSSDK-Linux-Shipping.so", Some(DetectedSdk::Eos)),
            ("GALAXY.DLL", Some(DetectedSdk::Galaxy)),
            ("GalaxyCSharpGlue.DLL", Some(DetectedSdk::Galaxy)),
            ("Discord_Partner_SDK.DLL", Some(DetectedSdk::Discord)),
            ("LIBDISCORD_GAME_SDK.SO", Some(DetectedSdk::Discord)),
            ("PARTYWIN32.DLL", Some(DetectedSdk::PlayFab)),
            ("PartyXboxLiveWin32.dll", Some(DetectedSdk::PlayFab)),
            ("FUSION.RUNTIME.DLL", Some(DetectedSdk::Photon)),
            ("Quantum.Simulation.DLL", Some(DetectedSdk::Photon)),
            ("Bolt.DLL", Some(DetectedSdk::Photon)),
            ("UdpKit.Platform.Photon.dll", Some(DetectedSdk::Photon)),
            ("VIVOXSDK.DLL", Some(DetectedSdk::Vivox)),
            ("libVivoxSdk.SO", Some(DetectedSdk::Vivox)),
            ("UNITY.SERVICES.MATCHMAKER.DLL", Some(DetectedSdk::Ugs)),
            ("Unity.Services.QoS.dll", Some(DetectedSdk::Ugs)),
            ("ODIN.DLL", Some(DetectedSdk::Odin)),
            ("XLIVE.DLL", Some(DetectedSdk::Gfwl)),
            ("RALLYHERESDK.DLL", Some(DetectedSdk::RallyHere)),
            ("HeroicLabs.Nakama.DLL", Some(DetectedSdk::Nakama)),
            ("LIBNAKAMA-SDK.DLL", Some(DetectedSdk::Nakama)),
            ("LIBACCELBYTE.SO", Some(DetectedSdk::AccelByte)),
            ("PROSSDK.DLL", Some(DetectedSdk::Pros)),
            ("RedstoneSocket.dll", Some(DetectedSdk::Pros)),
            ("COHERENCE.DLL", Some(DetectedSdk::Coherence)),
            ("Coherence.Cloud.DLL", Some(DetectedSdk::Coherence)),
            ("LOOTLOCKER.DLL", Some(DetectedSdk::LootLocker)),
            ("BEAMABLE.DLL", Some(DetectedSdk::Beamable)),
            ("UnrealEngine-Beamable.dll", Some(DetectedSdk::Beamable)),
            ("NORMCORE.SO", Some(DetectedSdk::Normcore)),
            ("NormalVR.DLL", Some(DetectedSdk::Normcore)),
            ("COLYSEUS_RUNTIME.DLL", Some(DetectedSdk::Colyseus)),
            ("UnrealEditor-PragmaSDK.DLL", Some(DetectedSdk::Pragma)),
            ("PragmaCore.dll", Some(DetectedSdk::Pragma)),
            ("LIBBRAINCLOUD.SO", Some(DetectedSdk::BrainCloud)),
            ("BCClient.DLL", Some(DetectedSdk::BrainCloud)),
            ("WBHYDRA.DLL", Some(DetectedSdk::Hydra)),
            ("WBGames.Online.dll", Some(DetectedSdk::Hydra)),
            ("UPLAY_R2_LOADER64.DLL", Some(DetectedSdk::Ubisoft)),
            ("UPC_R2_LOADER.DLL", Some(DetectedSdk::Ubisoft)),
            // DLL-only rules do not match .so files
            ("photon.so", None),
            ("playfab.so", None),
            ("rallyhere.so", None),
            ("uplay_r1_loader64.so", None),
            ("bcclient.so", None),
            ("hydrasdk.so", None),
            // Non-DLL / non-SO and unknown libraries
            ("textures_environment_042.pak", None),
            ("AudioMiddlewareRuntime64.dll", None),
            ("libcustom.so", None),
            ("libsteam_api.so.1", None),
            // Short and empty strings
            ("", None),
            (".dll", None),
            (".so", None),
            ("a.so", None),
            ("ab", None),
            // Non-ASCII filenames
            ("st\u{00E9}am_api64.dll", None),
            ("\u{00E9}ossdk.dll", None),
            ("caf\u{00E9}.dll", None),
            ("STEAM_API64.\u{FF24}\u{FF2C}\u{FF2C}", None),
        ];
        for (file, want) in cases {
            assert_eq!(classify_sdk_filename(file), want, "{file}");
        }
    }

    #[test]
    fn compat_info_summary_and_readiness() {
        let ready = CompatInfo {
            sdks: vec![DetectedSdk::Steamworks, DetectedSdk::Photon],
            anticheat: None,
        };
        assert!(ready.is_multiplayer_ready());
        assert_eq!(ready.sdk_summary(), "Steamworks \u{00B7} Photon");

        let blocked = CompatInfo {
            sdks: vec![DetectedSdk::Steamworks],
            anticheat: Some("BEClient_x64.dll".into()),
        };
        assert!(!blocked.is_multiplayer_ready());

        let empty = CompatInfo::default();
        assert!(!empty.is_multiplayer_ready());
        assert_eq!(empty.sdk_summary(), "");
    }
}
