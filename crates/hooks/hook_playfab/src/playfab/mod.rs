//! A local stand-in for PlayFab's web API, for games whose PlayFab servers are offline
//! or gone, or that authenticate through PeerParty's LAN layers. On for games that ship
//! or load PlayFab's native or managed SDKs (PlayFab Party, PlayFab Multiplayer, PlayFab
//! Core/Services/GameSave, or managed PlayFab C# assemblies), and for any other game
//! whenever PlayFab can't be reached (no internet, or the title's servers are gone).
//!
//! The game's own PlayFab SDK keeps running. Lookups of `<title>.playfabapi.com` resolve
//! to a loopback address of this process (127.80.x.y, from the process id), where
//! PeerParty answers HTTPS (https/) with PlayFab's JSON (api.rs): sign-in, entity
//! tokens, title data, profiles, CloudScript and telemetry succeed locally, and
//! matchmaking tickets are matched between copies of the game on the LAN.
//!
//! References: PlayFab's REST API documentation and its open-source C# SDK
//! (github.com/PlayFab/CSharpSDK), whose request and result models a game ships.
//!
//! PlayFab's newer C SDK (`PlayFabCore.*.dll`, github.com/PlayFab/PlayFabCSdk) signs in
//! through this service too: it is flat C over libHttpClient,
//! whose Win32 build sends the same REST calls through WinHTTP, so its own code runs
//! unchanged and only the host and the certificate check are PeerParty's. Its login
//! result needs `PlayFabId`, `NewlyCreated` and an `EntityToken` object
//! (Source/PlayFabCore/Source/Authentication/CombinedLoginResult.cpp,
//! Generated/AuthenticationTypes.cpp `LoginResult::FromJson`), which api.rs sends. Loading
//! PlayFabCore turns the service on, as Party does.
//!
//! The same HTTPS server (https/) answers the other web stand-ins (ugs/, demonware/,
//! xboxlive/); requests are routed by their Host header, and PlayFab's API takes any
//! request no other service claims.
//!
//! - api.rs: the web API.
//! - party/: PlayFab Party (networks, chat, Xbox Live chat permissions).
//! - mp/: PlayFab Multiplayer's Lobby & Matchmaking.

pub(crate) mod api;
pub(crate) mod common;
pub(crate) mod mp;
pub(crate) mod party;
pub(crate) mod tickets;

pub use common::{core_loaded, entity_id, entity_of};

use std::cell::Cell;
use std::net::ToSocketAddrs;
use std::sync::OnceLock;
use std::sync::atomic::Ordering;

use crate::log;

/// Domain suffix matching PlayFab API hosts.
pub const HOST_SUFFIX: &str = ".playfabapi.com";

/// Whether `host` (a lookup or a Host header, port and case aside) is PlayFab's.
pub fn is_host(host: &str) -> bool {
    let h = crate::util::baas::normalize_host(host);
    h.ends_with(HOST_SUFFIX) || h == "playfabapi.com"
}

/// Whether lookups of `host` come here. `PEERPARTY_PLAYFAB=0` turns it off, `=1` on
/// for any game; otherwise it's on when the game ships or has loaded PlayFab Party,
/// Lobby & Matchmaking or the C SDK, or when the real host doesn't resolve.
pub fn wanted(host: &str) -> bool {
    game_wants().unwrap_or_else(|| unreachable(host))
}

/// Whether the setting or the game's PlayFab SDKs decide that lookups come here; None
/// leaves it to whether the real host answers. `PEERPARTY_SKIP=playfab` turns it off.
pub fn game_wants() -> Option<bool> {
    if !crate::net::enabled() || crate::net::skip("playfab") || crate::modes::official("playfab") {
        return Some(false);
    }
    match crate::config::HookConfig::global().sdk.playfab {
        Some(on) => Some(on),
        None => (crate::playfab::party::loaded()
            || common::MP_LOADED.load(Ordering::Relaxed)
            || common::CORE.load(Ordering::Relaxed)
            || ships_sdk())
        .then_some(true),
    }
}

/// Whether the game's folder holds a PlayFab native or managed SDK (checked once).
/// Games sign in before loading native modules, and UnityTls reads the ROOT store early,
/// so detecting managed PlayFab assemblies (Mono `Managed/`, IL2CPP
/// `ScriptingAssemblies.json`, or `global-metadata.dat`) ensures sign-in and TLS trust
/// are routed to PeerParty before the first request.
fn ships_sdk() -> bool {
    static FOUND: OnceLock<bool> = OnceLock::new();
    *FOUND.get_or_init(|| {
        let Ok(exe) = std::env::current_exe() else {
            return false;
        };
        let (Some(dir), Some(stem)) = (exe.parent(), exe.file_stem()) else {
            return false;
        };
        let stem = stem.to_string_lossy();
        if let Some(found) = detect_sdk_in(dir, &stem) {
            log!("playfab: the game ships {found}: PlayFab's web API comes to peerparty");
            return true;
        }
        false
    })
}

/// IL2CPP metadata markers used only as a fallback when PlayFab's C# SDK source was
/// compiled directly into `Assembly-CSharp` without a separate `PlayFab*.dll` assembly.
const IL2CPP_MARKERS: &[&[u8]] = &[
    b"PlayFabClientAPI",
    b"PlayFabMultiplayerAPI",
    b"PlayFabAuthenticationAPI",
];

fn detect_sdk_in(dir: &std::path::Path, stem: &str) -> Option<String> {
    let data = dir.join(format!("{stem}_Data"));
    let plugins = data.join("Plugins");

    // 1. Native PlayFab DLLs (Party, Multiplayer, Core/Services/GameSave) or side-by-side
    //    managed `PlayFab*.dll` assemblies in the exe or Unity Plugins directories.
    for d in [
        dir.to_path_buf(),
        plugins.join("x86_64"),
        plugins.join("x86"),
        plugins,
    ] {
        let Ok(entries) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in entries.flatten() {
            let fname = e.file_name();
            let orig = fname.to_string_lossy();
            let b = orig.as_bytes();
            let is_dll = b
                .get(b.len().saturating_sub(4)..)
                .is_some_and(|s| s.eq_ignore_ascii_case(b".dll"));
            let sdk = is_dll
                && (b.get(..5).is_some_and(|p| p.eq_ignore_ascii_case(b"party"))
                    || b.get(..7)
                        .is_some_and(|p| p.eq_ignore_ascii_case(b"playfab")));
            if sdk {
                return Some(orig.into_owned());
            }
        }
    }

    // 2. Unity Mono managed assemblies (`<stem>_Data/Managed/PlayFab*.dll`).
    //    Do not match `party*.dll` here to avoid false positives on unrelated managed DLLs.
    let managed = data.join("Managed");
    if let Ok(entries) = std::fs::read_dir(&managed) {
        for e in entries.flatten() {
            let fname = e.file_name();
            let orig = fname.to_string_lossy();
            let b = orig.as_bytes();
            let is_dll = b
                .get(b.len().saturating_sub(4)..)
                .is_some_and(|s| s.eq_ignore_ascii_case(b".dll"));
            if is_dll
                && b.get(..7)
                    .is_some_and(|p| p.eq_ignore_ascii_case(b"playfab"))
            {
                return Some(orig.into_owned());
            }
        }
    }

    // 3. Unity IL2CPP `ScriptingAssemblies.json` (tiny JSON manifest of compiled assemblies).
    if let Ok(text) = std::fs::read_to_string(data.join("ScriptingAssemblies.json"))
        && let Some(json) = crate::util::json::Json::parse(&text)
    {
        for entry in json.get("names").as_arr() {
            if let Some(orig) = entry.as_str() {
                let b = orig.as_bytes();
                let is_dll = b
                    .get(b.len().saturating_sub(4)..)
                    .is_some_and(|s| s.eq_ignore_ascii_case(b".dll"));
                if is_dll
                    && b.get(..7)
                        .is_some_and(|p| p.eq_ignore_ascii_case(b"playfab"))
                {
                    return Some(orig.to_string());
                }
            }
        }
    }

    // 4. Unity IL2CPP `global-metadata.dat` fallback when PlayFab C# SDK source files were
    //    compiled directly into `Assembly-CSharp` without an assembly definition.
    let meta = data
        .join("il2cpp_data")
        .join("Metadata")
        .join("global-metadata.dat");
    if let Some(marker) = scan_file_for_markers(&meta, IL2CPP_MARKERS) {
        return Some(format!(
            "IL2CPP metadata ({})",
            String::from_utf8_lossy(marker)
        ));
    }

    None
}

/// Scans `path` for any byte slice in `markers` in a single pass using a fixed 64 KiB
/// streaming buffer (with overlap so markers straddling chunk boundaries still match).
fn scan_file_for_markers<'a>(path: &std::path::Path, markers: &[&'a [u8]]) -> Option<&'a [u8]> {
    use std::io::Read;
    let max_len = markers.iter().map(|m| m.len()).max().unwrap_or(0);
    if max_len == 0 {
        return None;
    }
    let mut file = std::fs::File::open(path).ok()?;
    let overlap = max_len.saturating_sub(1);
    let mut buf = vec![0u8; 64 * 1024 + overlap];
    let mut carry = 0usize;
    while let Some(dst) = buf.get_mut(carry..) {
        let n = match file.read(dst) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        };
        let total = carry + n;
        if let Some(found) = buf.get(..total).and_then(|s| find_any_marker(s, markers)) {
            return Some(found);
        }
        carry = total.min(overlap);
        buf.copy_within(total - carry..total, 0);
    }
    None
}

fn find_any_marker<'a>(hay: &[u8], markers: &[&'a [u8]]) -> Option<&'a [u8]> {
    for (i, &b) in hay.iter().enumerate() {
        for &marker in markers {
            if marker.first() == Some(&b) && hay.get(i..).is_some_and(|s| s.starts_with(marker)) {
                return Some(marker);
            }
        }
    }
    None
}

thread_local! {
    /// Set while PeerParty looks up the real host itself, so that lookup isn't redirected.
    static PROBING: Cell<bool> = const { Cell::new(false) };
}

/// Whether PlayFab's real host can't be found (checked once a run).
fn unreachable(host: &str) -> bool {
    static GONE: OnceLock<bool> = OnceLock::new();
    *GONE.get_or_init(|| {
        PROBING.with(|p| p.set(true));
        let found = (host, 443)
            .to_socket_addrs()
            .is_ok_and(|mut a| a.next().is_some());
        PROBING.with(|p| p.set(false));
        if !found {
            log!("playfab {host} doesn't resolve: answering PlayFab locally");
        }
        !found
    })
}

/// The address a lookup of `host` should resolve to instead, as text, or None to
/// leave the lookup alone.
pub fn redirect(host: &str) -> Option<String> {
    if !is_host(host) || PROBING.with(|p| p.get()) {
        return None;
    }
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    if !wanted(&h) {
        return None;
    }
    let ip = crate::https::server()?;
    crate::log::throttled_key(("playfab redirect", &h), 2, |n| {
        log!("playfab {h} -> {ip} (PeerParty's PlayFab service) n={n}");
    });
    Some(ip.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_sdk_in_covers_native_mono_and_il2cpp_layouts() {
        let base = std::env::temp_dir().join(format!("pp-playfab-detect-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);

        // Native PlayFab DLL in Plugins/x86_64.
        let native = base.join("native");
        std::fs::create_dir_all(native.join("game_Data/Plugins/x86_64")).unwrap();
        std::fs::write(native.join("game_Data/Plugins/x86_64/PartyWin.dll"), b"").unwrap();
        assert_eq!(
            detect_sdk_in(&native, "game").as_deref(),
            Some("PartyWin.dll")
        );

        // Managed-only Unity Mono assembly in Managed/.
        let mono = base.join("mono");
        std::fs::create_dir_all(mono.join("game_Data/Managed")).unwrap();
        std::fs::write(mono.join("game_Data/Managed/PlayFab.dll"), b"").unwrap();
        assert_eq!(detect_sdk_in(&mono, "game").as_deref(), Some("PlayFab.dll"));

        // Unrelated managed Party.dll in Managed/ must not trigger.
        let non_pf_party = base.join("non_pf_party");
        std::fs::create_dir_all(non_pf_party.join("game_Data/Managed")).unwrap();
        std::fs::write(non_pf_party.join("game_Data/Managed/Party.dll"), b"").unwrap();
        assert_eq!(detect_sdk_in(&non_pf_party, "game"), None);

        // Unity IL2CPP ScriptingAssemblies.json.
        let il2cpp_json = base.join("il2cpp_json");
        std::fs::create_dir_all(il2cpp_json.join("game_Data")).unwrap();
        std::fs::write(
            il2cpp_json.join("game_Data/ScriptingAssemblies.json"),
            r#"{"names":["Assembly-CSharp.dll","PlayFab.dll"]}"#,
        )
        .unwrap();
        assert_eq!(
            detect_sdk_in(&il2cpp_json, "game").as_deref(),
            Some("PlayFab.dll")
        );

        // Unity IL2CPP global-metadata.dat fallback (SDK compiled into Assembly-CSharp).
        let il2cpp_meta = base.join("il2cpp_meta");
        std::fs::create_dir_all(il2cpp_meta.join("game_Data/il2cpp_data/Metadata")).unwrap();
        std::fs::write(
            il2cpp_meta.join("game_Data/ScriptingAssemblies.json"),
            r#"{"names":["Assembly-CSharp.dll"]}"#,
        )
        .unwrap();
        std::fs::write(
            il2cpp_meta.join("game_Data/il2cpp_data/Metadata/global-metadata.dat"),
            b"\0PlayFabClientAPI\0",
        )
        .unwrap();
        assert_eq!(
            detect_sdk_in(&il2cpp_meta, "game").as_deref(),
            Some("IL2CPP metadata (PlayFabClientAPI)")
        );

        // Unrelated game directory returns None.
        let empty = base.join("empty");
        std::fs::create_dir_all(empty.join("game_Data/Managed")).unwrap();
        std::fs::write(empty.join("game_Data/Managed/Assembly-CSharp.dll"), b"").unwrap();
        assert_eq!(detect_sdk_in(&empty, "game"), None);

        // Marker straddling the 64 KiB streaming chunk boundary must still match.
        let boundary = base.join("boundary");
        std::fs::create_dir_all(boundary.join("game_Data/il2cpp_data/Metadata")).unwrap();
        let mut payload = vec![0u8; 64 * 1024 + 64];
        let marker = b"PlayFabAuthenticationAPI";
        let start = 64 * 1024 - 6;
        payload[start..start + marker.len()].copy_from_slice(marker);
        std::fs::write(
            boundary.join("game_Data/il2cpp_data/Metadata/global-metadata.dat"),
            payload,
        )
        .unwrap();
        assert_eq!(
            detect_sdk_in(&boundary, "game").as_deref(),
            Some("IL2CPP metadata (PlayFabAuthenticationAPI)")
        );

        let _ = std::fs::remove_dir_all(&base);
    }
}
