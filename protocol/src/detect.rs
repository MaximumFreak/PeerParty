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

/// Classifies a single file name into a supported multiplayer SDK, if recognised.
pub fn classify_sdk_filename(name: &str) -> Option<DetectedSdk> {
    let lower = name.to_ascii_lowercase();
    let is_dll = lower.ends_with(".dll");
    let is_so = lower.ends_with(".so");
    if !is_dll && !is_so {
        return None;
    }
    if lower == "steam_api.dll" || lower == "steam_api64.dll" || lower == "libsteam_api.so" {
        return Some(DetectedSdk::Steamworks);
    }
    if lower.starts_with("eossdk") || lower.starts_with("libeossdk") {
        return Some(DetectedSdk::Eos);
    }
    if lower == "galaxy.dll" || lower == "galaxy64.dll" || lower == "galaxycsharpglue.dll" {
        return Some(DetectedSdk::Galaxy);
    }
    if matches!(
        lower.as_str(),
        "discord_game_sdk.dll"
            | "discord_partner_sdk.dll"
            | "libdiscord_game_sdk.so"
            | "libdiscord_partner_sdk.so"
    ) {
        return Some(DetectedSdk::Discord);
    }
    if is_dll
        && (lower.starts_with("playfab")
            || lower == "partywin.dll"
            || lower == "partywin7.dll"
            || lower == "partywin32.dll"
            || lower == "partyxboxlive.dll"
            || lower == "partyxboxlivewin32.dll")
    {
        return Some(DetectedSdk::PlayFab);
    }
    if is_dll
        && (lower.starts_with("photon")
            || lower == "fusion.runtime.dll"
            || lower.starts_with("quantum.")
            || lower == "bolt.dll"
            || lower == "udpkit.platform.photon.dll")
    {
        return Some(DetectedSdk::Photon);
    }
    if lower.starts_with("vivoxsdk")
        || lower.starts_with("libvivoxsdk")
        || lower == "unity.services.vivox.dll"
    {
        return Some(DetectedSdk::Vivox);
    }
    if is_dll
        && (lower == "unity.services.relay.dll"
            || lower == "unity.services.lobby.dll"
            || lower == "unity.services.multiplayer.dll"
            || lower == "unity.services.matchmaker.dll"
            || lower == "unity.services.qos.dll")
    {
        return Some(DetectedSdk::Ugs);
    }
    if lower == "odin.dll" || lower == "libodin.so" {
        return Some(DetectedSdk::Odin);
    }
    if lower == "xlive.dll" {
        return Some(DetectedSdk::Gfwl);
    }
    if is_dll && lower.starts_with("rallyhere") {
        return Some(DetectedSdk::RallyHere);
    }
    if matches!(
        lower.as_str(),
        "nakama.dll"
            | "nakamaprotobuf.dll"
            | "heroiclabs.nakama.dll"
            | "nakama-sdk.dll"
            | "libnakama-sdk.dll"
            | "libnakama-sdk.so"
    ) {
        return Some(DetectedSdk::Nakama);
    }
    if lower.starts_with("accelbyte")
        || lower.starts_with("onlinesubsystemaccelbyte")
        || lower.starts_with("libaccelbyte")
    {
        return Some(DetectedSdk::AccelByte);
    }
    if is_dll
        && (lower.starts_with("pros.sdk")
            || lower.starts_with("prossdk")
            || lower.starts_with("hydra5")
            || lower.starts_with("redstonesocket"))
    {
        return Some(DetectedSdk::Pros);
    }
    if is_dll
        && (lower == "coherence.dll"
            || lower.starts_with("coherence.runtime")
            || lower.starts_with("coherence.brisk")
            || lower.starts_with("coherence.cloud")
            || lower.starts_with("coherence.common"))
    {
        return Some(DetectedSdk::Coherence);
    }
    if is_dll && (lower.starts_with("lootlocker") || lower.starts_with("lootlockersdk")) {
        return Some(DetectedSdk::LootLocker);
    }
    if is_dll
        && (lower == "beamable.dll"
            || lower.starts_with("beamable.runtime")
            || lower.starts_with("beamable.common")
            || lower.starts_with("beamable.platform")
            || lower.starts_with("beamablecore")
            || lower.starts_with("unrealengine-beamable"))
    {
        return Some(DetectedSdk::Beamable);
    }
    if lower.starts_with("normal.realtime")
        || lower.starts_with("normal.utility")
        || lower.starts_with("normcore")
        || lower.starts_with("normalvr")
    {
        return Some(DetectedSdk::Normcore);
    }
    if is_dll && lower.starts_with("colyseus") {
        return Some(DetectedSdk::Colyseus);
    }
    if is_dll
        && (lower.starts_with("pragmasdk")
            || lower.starts_with("pragma.core")
            || lower.starts_with("pragma.runtime")
            || lower.starts_with("pragmaruntime")
            || lower.starts_with("unrealeditor-pragmasdk")
            || lower.starts_with("pragmacore"))
    {
        return Some(DetectedSdk::Pragma);
    }
    if lower.starts_with("braincloud")
        || lower.starts_with("libbraincloud")
        || (is_dll && (lower.starts_with("bcclient") || lower.starts_with("unrealeditor-bcclient")))
    {
        return Some(DetectedSdk::BrainCloud);
    }
    if is_dll
        && (lower.starts_with("hydrasdk")
            || lower.starts_with("wbhydra")
            || lower.starts_with("wbgames"))
    {
        return Some(DetectedSdk::Hydra);
    }
    if is_dll
        && matches!(
            lower.as_str(),
            "uplay_r1.dll"
                | "uplay_r1_loader.dll"
                | "uplay_r1_loader64.dll"
                | "uplay_r2.dll"
                | "uplay_r2_loader.dll"
                | "uplay_r2_loader64.dll"
                | "upc_r2_loader.dll"
                | "upc_r2_loader64.dll"
        )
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
