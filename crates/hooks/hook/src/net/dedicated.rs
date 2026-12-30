//! Game-key derivation, dedicated-server detection, and companion-host presence helpers.

use std::sync::OnceLock;

use crate::log;

use super::{STATE, lan_if_started};

/// Peers meet peers of the same game: `PEERPARTY_GAME`, or else its exe's name, less a
/// dedicated server's "_server"-style ending or a companion wrapper suffix
/// ("-launcher", "-client", "-bridge"; e.g. mygame_server.exe, mygame-launcher.exe,
/// mygame-client.exe, and mygame.exe all meet under exe:mygame).
pub(crate) fn game_key() -> String {
    let stem = exe_stem();
    let env = crate::config::HookConfig::global().process.game.as_deref();
    let key = key_for(&stem, env);
    if env.is_none_or(|e| e.trim().is_empty())
        && key != format!("exe:{}", stem.to_ascii_lowercase())
    {
        log!("lan game key {key} (normalized from exe {stem}; PEERPARTY_GAME overrides)");
    }
    key
}

fn exe_stem() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "game".into())
}

/// Companion/wrapper suffixes stripped for `game_key()` normalization only (never treated
/// as dedicated servers by `dedicated()` / `server_exe()`).
const COMPANION_SUFFIX: &[&str] = &[
    "-launcher",
    "_launcher",
    " launcher",
    "-client",
    "_client",
    " client",
    "-bridge",
    "_bridge",
    " bridge",
];

/// The game key for exe stem `stem` and `PEERPARTY_GAME` value `env`.
pub(super) fn key_for(stem: &str, env: Option<&str>) -> String {
    if let Some(name) = env {
        let name = name.trim().trim_end_matches(".exe").to_ascii_lowercase();
        if !name.is_empty() {
            return format!("exe:{name}");
        }
    }
    let stem = stem.to_ascii_lowercase();
    match server_exe(&stem) {
        ServerExe::Of(client) => format!("exe:{client}"),
        ServerExe::Only => format!("exe:{stem}"),
        ServerExe::No => format!("exe:{}", strip_companion_suffix(&stem).unwrap_or(stem)),
    }
}

/// Strips a trailing companion suffix (`-launcher`, `_client`, ` bridge`, etc.) after
/// peeling any Unreal/architecture build tail, returning `None` if the stripped stem is
/// shorter than 3 bytes.
fn strip_companion_suffix(stem: &str) -> Option<String> {
    let (base, tail) = split_build_tail(stem);
    for suffix in COMPANION_SUFFIX {
        if let Some(before) = base.strip_suffix(suffix) {
            let client = before.trim_end_matches(SEPARATORS);
            return (client.len() >= 3).then(|| format!("{client}{tail}"));
        }
    }
    None
}

/// Peels build words off the end of a lowercase exe stem, returning `(base, kept_tail)`
/// where `-cmd` is dropped from the kept tail.
fn split_build_tail(stem: &str) -> (&str, String) {
    let mut base = stem;
    while let Some(cut) = base.rfind(SEPARATORS) {
        if !BUILD_TAIL.contains(&&base[cut + 1..]) {
            break;
        }
        base = &base[..cut];
    }
    let mut tail = String::new();
    let mut rest = &stem[base.len()..];
    while let Some(sep) = rest.chars().next() {
        let word_end = rest[1..].find(SEPARATORS).map_or(rest.len(), |i| i + 1);
        if &rest[1..word_end] != "cmd" {
            tail.push(sep);
            tail.push_str(&rest[1..word_end]);
        }
        rest = &rest[word_end..];
    }
    (base, tail)
}

/// What an exe's name says about it being a dedicated server.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ServerExe {
    /// Not a server's name.
    No,
    /// A server's, with its client's name: the server word taken out, the build tail
    /// kept (mygame_server -> mygame, MyGameServer-Win64-Shipping ->
    /// mygame-win64-shipping, MyGameServer_x64 -> mygame_x64).
    Of(String),
    /// A server's, with no client name in it (srcds, hlds, DedicatedServer).
    Only,
}

/// Build words after a name (Unreal's `-Win64-Shipping`, `-Cmd`, `_x64`,
/// `_nullrenderer`), looked past to find the server word before them.
const BUILD_TAIL: &[&str] = &[
    "win64",
    "win32",
    "x64",
    "x86",
    "shipping",
    "cmd",
    "test",
    "development",
    "debuggame",
    "debug",
    "nullrenderer",
];

/// Endings that make a name a server's, longest first.
const SERVER_WORD: &[&str] = &[
    "dedicatedserver",
    "dedicated_server",
    "dedicated-server",
    "dedicated server",
    "dedicated",
    "server",
];

/// Names that are a dedicated server's whole: Valve's Source and GoldSrc servers, and
/// servers named only for what they are.
const SERVER_ONLY: &[&str] = &[
    "srcds",
    "hlds",
    "server",
    "dedicated",
    "dedicatedserver",
    "dedicated_server",
    "dedicated server",
];

const SEPARATORS: [char; 4] = ['_', '-', ' ', '.'];

/// Reads a lowercase exe stem: the build tail is looked past, then a server word (or a
/// whole server name) decides. Too little left before the word (xserver, observer)
/// isn't a client's name, so not a server's either.
pub(crate) fn server_exe(stem: &str) -> ServerExe {
    // Peel build words off the end ("mygameserver-win64-shipping-cmd").
    let (base, tail) = split_build_tail(stem);
    if SERVER_ONLY.contains(&base) {
        return ServerExe::Only;
    }
    for word in SERVER_WORD {
        if let Some(before) = base.strip_suffix(word) {
            let client = before.trim_end_matches(SEPARATORS);
            return if client.len() >= 3 {
                ServerExe::Of(format!("{client}{tail}"))
            } else {
                ServerExe::No
            };
        }
    }
    ServerExe::No
}

/// The presence key a dedicated server says so in ("1"): the overlay shows it as a
/// server, not a player, and doesn't compare its build with a client's.
pub const SERVER_KEY: &str = "peerparty:server";

/// The presence key a game server's host names it in (its advertised name), which the
/// overlay shows in place of the host's player name for a dedicated server.
pub const SERVER_NAME_KEY: &str = "peerparty:server_name";

/// The presence key a companion server child publishes its parent player's PeerId (hex) in,
/// so the parent can bridge invites to lobbies or game servers the companion hosts.
pub const HOST_KEY: &str = "peerparty:host";

/// Whether this process is a dedicated server, decided when the LAN starts:
/// `PEERPARTY_DEDICATED` (1 or 0) says so; else it started a Steam game server without
/// starting Steam's client API (what a Steam dedicated server is, whatever its exe is
/// called: some games run their own exe as one, with a switch); else its exe's name does
/// (`server_exe`). A server takes a server identity slot, never a player's (core's
/// `Identity::claim_server`).
pub fn dedicated() -> bool {
    *STATE.dedicated.get_or_init(|| {
        let stem = exe_stem();
        let env = crate::config::HookConfig::global()
            .process
            .dedicated
            .clone();
        let steam_alone = crate::steam::gs::server_started() && !crate::steam::client_started();
        let (on, why) = dedicated_for(&stem, env.as_deref(), steam_alone);
        log!(
            "lan: {} ({why})",
            if on {
                "a dedicated server"
            } else {
                "a player's copy"
            }
        );
        on
    })
}

/// Non-latching early dedicated-server check used before game SDKs initialize (e.g., at
/// `ws2_32.dll` attach time in `vlan::init()`). Checks `STATE.dedicated` if already set,
/// otherwise evaluates `PEERPARTY_DEDICATED` and the executable name without latching
/// `STATE.dedicated`, so a client executable running as a Steam dedicated server (via
/// `SteamGameServer_Init` without `SteamAPI_Init`) can still be detected later when the
/// LAN starts.
pub fn dedicated_by_process() -> bool {
    let stem = exe_stem();
    let env = crate::config::HookConfig::global()
        .process
        .dedicated
        .clone();
    dedicated_early_from(&STATE.dedicated, &stem, env.as_deref())
}

pub(super) fn dedicated_early_from(cell: &OnceLock<bool>, stem: &str, env: Option<&str>) -> bool {
    if let Some(d) = cell.get().copied() {
        return d;
    }
    dedicated_for(stem, env, false).0
}

pub(super) fn dedicated_for(
    stem: &str,
    env: Option<&str>,
    steam_alone: bool,
) -> (bool, &'static str) {
    match env.map(str::trim) {
        Some("1") => return (true, "PEERPARTY_DEDICATED=1"),
        Some("0") => return (false, "PEERPARTY_DEDICATED=0"),
        _ => {}
    }
    if steam_alone {
        return (true, "it started a Steam game server and no Steam client");
    }
    match server_exe(&stem.to_ascii_lowercase()) {
        ServerExe::No => (
            false,
            "neither its exe's name nor a Steam game server says server",
        ),
        _ => (true, "its exe's name is a dedicated server's"),
    }
}

/// Whether a LAN peer is a dedicated server (its presence says so).
pub fn is_server_peer(peer: peerparty_core::PeerId) -> bool {
    lan_if_started().is_some_and(|l| l.presence_value(peer, SERVER_KEY).as_deref() == Some("1"))
}

/// The host peer id (hex) a companion server advertises in `peerparty:host`, if any.
pub fn companion_host(peer: peerparty_core::PeerId) -> Option<String> {
    lan_if_started()?
        .presence_value(peer, HOST_KEY)
        .map(|v| v.trim().to_ascii_lowercase())
        .filter(|v| !v.is_empty())
}

/// Companion server peers spawned by `host` that are currently on the LAN.
pub fn companions_of(host: peerparty_core::PeerId) -> Vec<peerparty_core::PeerId> {
    let Some(lan) = lan_if_started() else {
        return Vec::new();
    };
    lan.peers_matching_presence_ci(HOST_KEY, &host.hex())
}

/// Companion server peers spawned by this process that are currently on the LAN.
pub fn my_companions() -> Vec<peerparty_core::PeerId> {
    let Some(lan) = lan_if_started() else {
        return Vec::new();
    };
    companions_of(lan.me())
}

pub(super) fn parse_host_id(host: &str) -> Option<peerparty_core::PeerId> {
    if host.len() != 32 {
        return None;
    }
    peerparty_core::PeerId::from_hex(host)
}

/// Whether `peer` is a companion server whose host player (`peerparty:host`) is this
/// process or another live peer on the LAN.
pub fn has_live_host(peer: peerparty_core::PeerId) -> bool {
    let Some(lan) = lan_if_started() else {
        return false;
    };
    let Some(host) = companion_host(peer).and_then(|h| parse_host_id(&h)) else {
        return false;
    };
    lan.has_peer(host)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn companion_wrapper_suffixes_normalize_to_base_game_key() {
        for stem in [
            "foo",
            "foo-server",
            "foo_server",
            "foo server",
            "foo-launcher",
            "foo_launcher",
            "foo launcher",
            "foo-client",
            "foo_client",
            "foo client",
            "foo-bridge",
            "foo_bridge",
            "foo bridge",
            "Foo-Launcher",
            "FOO_CLIENT",
            "Foo Bridge",
        ] {
            assert_eq!(key_for(stem, None), "exe:foo", "stem={stem}");
        }
    }

    #[test]
    fn companion_wrapper_suffixes_preserve_build_tails() {
        assert_eq!(
            key_for("mygame-launcher-Win64-Shipping", None),
            "exe:mygame-win64-shipping"
        );
        assert_eq!(key_for("mygame_client_x64", None), "exe:mygame_x64");
        assert_eq!(
            key_for("mygame-bridge-Win64-Shipping-Cmd", None),
            "exe:mygame-win64-shipping"
        );
        assert_eq!(
            key_for("mygame-server-Win64-Shipping", None),
            "exe:mygame-win64-shipping"
        );
        assert_eq!(
            key_for("mygame-Win64-Shipping", None),
            "exe:mygame-win64-shipping"
        );
    }

    #[test]
    fn short_stems_before_companion_suffix_are_not_stripped() {
        assert_eq!(key_for("ab-launcher", None), "exe:ab-launcher");
        assert_eq!(key_for("ab_client", None), "exe:ab_client");
        assert_eq!(key_for("x bridge", None), "exe:x bridge");
        assert_eq!(key_for("launcher", None), "exe:launcher");
        assert_eq!(key_for("client", None), "exe:client");
        assert_eq!(key_for("bridge", None), "exe:bridge");
    }

    #[test]
    fn repeated_separators_and_env_override_behave_cleanly() {
        assert_eq!(key_for("foo--launcher", None), "exe:foo");
        assert_eq!(key_for("foo__client", None), "exe:foo");
        assert_eq!(key_for("foo-launcher", Some("custom.exe")), "exe:custom");
        assert_eq!(key_for("foo-client", Some("  ")), "exe:foo");
        // No separator before suffix: untouched.
        assert_eq!(key_for("IronClient", None), "exe:ironclient");
        assert_eq!(key_for("GameLauncher", None), "exe:gamelauncher");
        assert_eq!(key_for("NetBridge", None), "exe:netbridge");
    }

    #[test]
    fn companion_wrappers_are_never_classified_as_dedicated_servers() {
        for stem in [
            "foo-launcher",
            "foo_launcher",
            "foo launcher",
            "foo-client",
            "foo_client",
            "foo client",
            "foo-bridge",
            "foo_bridge",
            "foo bridge",
            "mygame-launcher-Win64-Shipping",
            "mygame_client_x64",
        ] {
            assert_eq!(
                server_exe(&stem.to_ascii_lowercase()),
                ServerExe::No,
                "stem={stem} must not be ServerExe"
            );
            assert!(
                !dedicated_for(stem, None, false).0,
                "stem={stem} must not report dedicated() == true"
            );
        }
        // Server exes continue to report dedicated() == true.
        for stem in ["foo-server", "foo_server", "foo server"] {
            assert_ne!(server_exe(&stem.to_ascii_lowercase()), ServerExe::No);
            assert!(dedicated_for(stem, None, false).0);
        }
    }
}
