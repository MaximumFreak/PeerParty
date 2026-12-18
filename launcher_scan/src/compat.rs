//! Fast, bounded static inspection of a game's install folder: detects supported
//! multiplayer SDK modules and anti-cheat before launch, off the UI thread.

use std::collections::{BTreeSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};

/// Maximum subfolder depth walked from a game's root folder (reaches Unreal's
/// `Engine/Binaries/ThirdParty/Steamworks/<ver>/Win64` at depth 5).
const MAX_DEPTH: usize = 5;

/// Cap on directory entries visited per game so huge asset trees never stall scanning.
const MAX_ENTRIES: usize = 4000;

/// Subfolder names skipped during static SDK scanning (redistributables, media, caches).
const SKIP_DIRS: &[&str] = &[
    "_commonredist",
    "redist",
    "directx",
    "vcredist",
    "dotnet",
    "shaders",
    "shadercache",
    "movies",
    "videos",
    "cutscenes",
    "audio",
    "sounds",
    "music",
    "soundtrack",
    "textures",
    "models",
    "maps",
    "levels",
    "localization",
    "locales",
    "artbook",
    "logs",
    "crashdumps",
    "saves",
    ".git",
];

/// A multiplayer SDK that PeerParty carries, identified from shipped module filenames.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Hash)]
pub enum DetectedSdk {
    Steamworks,
    Eos,
    PlayFab,
    Galaxy,
    Photon,
    Ugs,
    Vivox,
}

impl DetectedSdk {
    /// Short player-facing name for the game panel's metadata line.
    pub fn label(self) -> &'static str {
        match self {
            DetectedSdk::Steamworks => "Steamworks",
            DetectedSdk::Eos => "EOS",
            DetectedSdk::PlayFab => "PlayFab",
            DetectedSdk::Galaxy => "GOG Galaxy",
            DetectedSdk::Photon => "Photon",
            DetectedSdk::Ugs => "Unity Gaming Services",
            DetectedSdk::Vivox => "Vivox",
        }
    }
}

/// Result of a static compatibility scan for one installed game.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CompatInfo {
    /// Supported multiplayer SDKs found in the game's folder, in deterministic order.
    pub sdks: Vec<DetectedSdk>,
    /// Anti-cheat starter or beside-exe module name, from `peerparty_launcher_sys::anticheat::refuse`.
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
pub fn classify_filename(name: &str) -> Option<DetectedSdk> {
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
    None
}

/// Statically inspects `exe` and its game root `dir` for anti-cheat and multiplayer SDKs.
pub fn inspect(exe: &Path, dir: &Path) -> CompatInfo {
    let anticheat = peerparty_launcher_sys::anticheat::refuse(exe);
    let root = if !dir.as_os_str().is_empty() && dir.is_dir() {
        dir
    } else if let Some(parent) = exe
        .parent()
        .filter(|p| !p.as_os_str().is_empty() && p.is_dir())
    {
        parent
    } else {
        return CompatInfo {
            sdks: Vec::new(),
            anticheat,
        };
    };

    let mut found = BTreeSet::new();
    let mut queue: VecDeque<(PathBuf, usize)> = VecDeque::new();
    // Inspect the executable's own folder first when it lives in a subfolder so deep
    // sibling asset trees never starve the binary directory.
    if let Some(parent) = exe
        .parent()
        .filter(|p| !p.as_os_str().is_empty() && p.is_dir() && *p != root)
    {
        queue.push_back((parent.to_path_buf(), 0));
    }
    queue.push_back((root.to_path_buf(), 0));
    let mut visited: usize = 0;

    'walk: while let Some((cur, depth)) = queue.pop_front() {
        let Ok(entries) = fs::read_dir(&cur) else {
            continue;
        };
        for entry in entries.flatten() {
            visited += 1;
            if visited > MAX_ENTRIES {
                break 'walk;
            }
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_dir() {
                if depth < MAX_DEPTH {
                    let lower = name_str.to_ascii_lowercase();
                    if !lower.starts_with('.') && !SKIP_DIRS.contains(&lower.as_str()) {
                        queue.push_back((entry.path(), depth + 1));
                    }
                }
            } else if (ft.is_file() || (ft.is_symlink() && entry.path().is_file()))
                && let Some(sdk) = classify_filename(&name_str)
            {
                found.insert(sdk);
            }
        }
    }

    CompatInfo {
        sdks: found.into_iter().collect(),
        anticheat,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("peerparty-compat-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn classifies_supported_sdk_modules() {
        assert_eq!(
            classify_filename("steam_api64.dll"),
            Some(DetectedSdk::Steamworks)
        );
        assert_eq!(
            classify_filename("STEAM_API.DLL"),
            Some(DetectedSdk::Steamworks)
        );
        assert_eq!(
            classify_filename("EOSSDK-Win64-Shipping.dll"),
            Some(DetectedSdk::Eos)
        );
        assert_eq!(
            classify_filename("libEOSSDK-Linux-Shipping.so"),
            Some(DetectedSdk::Eos)
        );
        assert_eq!(
            classify_filename("PartyWin.dll"),
            Some(DetectedSdk::PlayFab)
        );
        assert_eq!(
            classify_filename("PlayFabMultiplayerWin.dll"),
            Some(DetectedSdk::PlayFab)
        );
        assert_eq!(classify_filename("Galaxy64.dll"), Some(DetectedSdk::Galaxy));
        assert_eq!(
            classify_filename("Photon3Unity3D.dll"),
            Some(DetectedSdk::Photon)
        );
        assert_eq!(
            classify_filename("Fusion.Runtime.dll"),
            Some(DetectedSdk::Photon)
        );
        assert_eq!(
            classify_filename("Quantum.Deterministic.dll"),
            Some(DetectedSdk::Photon)
        );
        assert_eq!(classify_filename("bolt.dll"), Some(DetectedSdk::Photon));
        assert_eq!(
            classify_filename("udpkit.platform.photon.dll"),
            Some(DetectedSdk::Photon)
        );
        assert_eq!(
            classify_filename("Unity.Services.Relay.dll"),
            Some(DetectedSdk::Ugs)
        );
        assert_eq!(classify_filename("vivoxsdk.dll"), Some(DetectedSdk::Vivox));
        assert_eq!(classify_filename("kernel32.dll"), None);
        assert_eq!(classify_filename("steam_api64.txt"), None);
    }

    #[test]
    fn inspects_folder_deduplicates_and_formats_summary() {
        let root = temp_root("sdks");
        let plugins = root.join("Game_Data").join("Plugins").join("x86_64");
        let managed = root.join("Game_Data").join("Managed");
        fs::create_dir_all(&plugins).unwrap();
        fs::create_dir_all(&managed).unwrap();
        let exe = root.join("SampleGame.exe");
        fs::write(&exe, b"MZ").unwrap();
        fs::write(plugins.join("steam_api64.dll"), b"").unwrap();
        fs::write(root.join("steam_api.dll"), b"").unwrap();
        fs::write(managed.join("PhotonRealtime.dll"), b"").unwrap();
        fs::write(managed.join("PhotonVoice.dll"), b"").unwrap();

        let info = inspect(&exe, &root);
        assert_eq!(info.anticheat, None);
        assert_eq!(
            info.sdks,
            vec![DetectedSdk::Steamworks, DetectedSdk::Photon]
        );
        assert!(info.is_multiplayer_ready());
        assert_eq!(info.sdk_summary(), "Steamworks \u{00B7} Photon");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn anticheat_overrides_multiplayer_ready_even_with_sdks() {
        let root = temp_root("anticheat");
        let exe = root.join("SampleGame.exe");
        fs::write(&exe, b"MZ").unwrap();
        fs::write(root.join("steam_api64.dll"), b"").unwrap();
        fs::write(root.join("BEClient_x64.dll"), b"MZ").unwrap();

        let info = inspect(&exe, &root);
        assert_eq!(info.anticheat.as_deref(), Some("BEClient_x64.dll"));
        assert_eq!(info.sdks, vec![DetectedSdk::Steamworks]);
        assert!(!info.is_multiplayer_ready());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn respects_depth_limit() {
        let root = temp_root("depth");
        let exe = root.join("SampleGame.exe");
        fs::write(&exe, b"MZ").unwrap();
        // Depth 6 exceeds MAX_DEPTH (5).
        let deep = root
            .join("a")
            .join("b")
            .join("c")
            .join("d")
            .join("e")
            .join("f");
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("steam_api64.dll"), b"").unwrap();

        let info = inspect(&exe, &root);
        assert!(info.sdks.is_empty());
        assert!(!info.is_multiplayer_ready());
        let _ = fs::remove_dir_all(&root);
    }
}
