//! Fast, bounded static inspection of a game's install folder: detects supported
//! multiplayer SDK modules and anti-cheat before launch, off the UI thread.

use std::collections::{BTreeSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};

pub use peerparty_protocol::detect::{
    CompatInfo, DetectedSdk, classify_sdk_filename as classify_filename,
};

/// Maximum subfolder depth walked from a game's root folder (reaches Unreal's
/// `Engine/Binaries/ThirdParty/Steamworks/<ver>/Win64` at depth 5 and plugin SDK
/// binaries such as `Game/Plugins/<Sdk>/Binaries/ThirdParty/<Lib>/Win64/Release`
/// at depth 7).
const MAX_DEPTH: usize = 7;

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

/// Statically inspects `exe` and its game root `dir` for anti-cheat and multiplayer SDKs.
pub fn inspect(exe: &Path, dir: &Path) -> CompatInfo {
    let anticheat = peerparty_sys::anticheat::refuse(exe);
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
    let skip_dir = exe
        .parent()
        .filter(|p| !p.as_os_str().is_empty() && p.is_dir() && *p != root);
    if let Some(parent) = skip_dir {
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
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_dir() {
                if depth < MAX_DEPTH {
                    let name = entry.file_name();
                    let name_str = name.to_string_lossy();
                    if !name_str.starts_with('.')
                        && !SKIP_DIRS.iter().any(|s| name_str.eq_ignore_ascii_case(s))
                    {
                        let child = entry.path();
                        if skip_dir != Some(child.as_path()) {
                            queue.push_back((child, depth + 1));
                        }
                    }
                }
            } else if ft.is_file() || ft.is_symlink() {
                let name = entry.file_name();
                if has_sdk_lib_ext(name.as_encoded_bytes()) {
                    let name_str = name.to_string_lossy();
                    if let Some(sdk) = classify_filename(&name_str)
                        && (ft.is_file() || entry.path().is_file())
                    {
                        found.insert(sdk);
                    }
                }
            }
        }
    }

    CompatInfo {
        sdks: found.into_iter().collect(),
        anticheat,
    }
}

fn has_sdk_lib_ext(name: &[u8]) -> bool {
    let ends_ci = |suffix: &[u8]| {
        name.len()
            .checked_sub(suffix.len())
            .and_then(|start| name.get(start..))
            .is_some_and(|tail| tail.eq_ignore_ascii_case(suffix))
    };
    ends_ci(b".dll") || ends_ci(b".so")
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
        // Depth 7 is within MAX_DEPTH (7) and must be discovered.
        let at_limit = root
            .join("a")
            .join("b")
            .join("c")
            .join("d")
            .join("e")
            .join("f")
            .join("g");
        // Depth 8 exceeds MAX_DEPTH (7) and must be skipped.
        let beyond = at_limit.join("h");
        fs::create_dir_all(&beyond).unwrap();
        fs::write(beyond.join("EOSSDK-Win64-Shipping.dll"), b"").unwrap();

        let info = inspect(&exe, &root);
        assert!(info.sdks.is_empty());
        assert!(!info.is_multiplayer_ready());

        fs::write(at_limit.join("steam_api64.dll"), b"").unwrap();
        let info = inspect(&exe, &root);
        assert_eq!(info.sdks, vec![DetectedSdk::Steamworks]);
        assert!(info.is_multiplayer_ready());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn nested_exe_does_not_double_traverse_parent() -> std::io::Result<()> {
        let root = temp_root("no-double-parent");
        let parent = root.join("Win64");
        let other = root.join("Other").join("Sub");
        fs::create_dir_all(&parent)?;
        fs::create_dir_all(&other)?;
        let exe = parent.join("SampleGame.exe");
        fs::write(&exe, b"MZ")?;
        // Half of MAX_ENTRIES plus margin: double-traversing `parent` would exhaust
        // MAX_ENTRIES before BFS reaches `Other/Sub`.
        for i in 0..2050usize {
            fs::write(parent.join(format!("filler_{i:04}.dat")), b"")?;
        }
        fs::write(other.join("EOSSDK-Win64-Shipping.dll"), b"")?;

        let info = inspect(&exe, &root);
        assert_eq!(info.sdks, vec![DetectedSdk::Eos]);
        let _ = fs::remove_dir_all(&root);
        Ok(())
    }
}
