use super::path::{is_peerparty, long_path_name, norm_path};
use super::state::{STATE, follow_all};
use super::types::is_bridge_launcher;

/// Programs a game starts beside itself that are never the game: crash reporters and
/// Epic's helper. Following one gave it the overlay (a game can start its crash
/// reporter before it has a window), and some games end themselves when their crash
/// reporter is interfered with.
const NOT_GAMES: [&str; 17] = [
    "crashreportclient",
    "unitycrashhandler",
    "crashpad_handler",
    "epiconlineservices",
    "crashreporter",
    "crashsender",
    "crashhandler",
    "crashrpt",
    "bssndrpt",
    "bugsplat",
    "sentry_",
    "werfault",
    "steamerrorreporter",
    "backtrace",
    "bugreporter",
    "errorreporter",
    "minidump",
];

/// Programs that only show a page or a store inside a game (embedded browsers, store
/// and launcher helpers): a window of theirs can be game-sized, so following one could
/// hand it the overlay.
const HELPERS: [&str; 11] = [
    "cefsharp.browsersubprocess",
    "cefprocess",
    "epicwebhelper",
    "qtwebengineprocess",
    "msedgewebview2",
    "steamwebhelper",
    "upc.exe",
    "uplaywebcore",
    "ubisoftconnect",
    "eaconnect",
    "eabackgroundservice",
];

/// Installers of what a game needs (run on its first start by some stores and
/// starters), and uninstallers.
const INSTALLERS: [&str; 16] = [
    "vcredist",
    "vc_redist",
    "dxsetup",
    "dxwebsetup",
    "dotnetfx",
    "ndp4",
    "windowsdesktop-runtime",
    "dotnet-runtime",
    "physx",
    "oalinst",
    "ue4prereqsetup",
    "ue5prereqsetup",
    "ueprereqsetup",
    "ue3redist",
    "unins",
    "setup",
];

/// Folders inside a game's that hold installers or anti-cheat, never the game.
const NOT_GAME_DIRS: [&str; 15] = [
    "\\_commonredist\\",
    "\\redist\\",
    "\\redistributables\\",
    "\\directx\\",
    "\\prerequisites\\",
    "\\prereqs\\",
    "\\__installer\\",
    "\\easyanticheat\\",
    "\\battleye\\",
    "\\eaanticheat\\",
    "\\gameguard\\",
    "\\xigncode\\",
    "\\punkbuster\\",
    "\\denuvo-anti-cheat\\",
    "\\crashreporter\\",
];

/// Java runtime launchers (`javaw.exe`, `java.exe`) spawned by third-party game
/// launchers or wrapper scripts commonly live outside `PEERPARTY_GAME_ROOT` (for example
/// under a system JRE/JDK or shared runtime cache). Follow them automatically before a
/// game SDK has loaded so users don't need to set `PEERPARTY_FOLLOW=1` manually.
fn is_java_runtime(path: &str) -> bool {
    let file = path.rsplit('\\').next().unwrap_or(path);
    file == "javaw.exe" || file == "java.exe"
}

/// Why a program is never followed, whatever folder it is in. `path` is `norm_path`'s.
fn never_followed(path: &str) -> Option<&'static str> {
    let file = path.rsplit('\\').next().unwrap_or(path);
    if NOT_GAMES.iter().any(|n| file.starts_with(n)) {
        return Some("a crash reporter or Epic's helper");
    }
    if HELPERS.iter().any(|n| file.starts_with(n)) {
        return Some("a browser or store helper");
    }
    if peerparty_protocol::catalog::is_anticheat_name(file) {
        return Some("anti-cheat");
    }
    if INSTALLERS.iter().any(|n| file.starts_with(n)) {
        return Some("an installer");
    }
    if NOT_GAME_DIRS.iter().any(|d| path.contains(d)) {
        return Some("in a folder of installers or anti-cheat");
    }
    None
}

/// How a followed child process relates to this one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Follow {
    /// A starter launching the real game: the child may claim the overlay and LAN slot.
    HandOver,
    /// A running game launching a sidecar server (e.g. a dedicated server exe): the
    /// parent keeps the overlay, split-screen pane, and player slot while the child
    /// joins the same LAN mesh as a dedicated companion server.
    CompanionServer,
    /// A running game launching a co-located SDK helper inside its install tree (e.g.
    /// a voice, social, or matchmaking helper beside a game SDK DLL): the parent keeps
    /// the overlay, split-screen pane, and player slot while the helper keeps the room
    /// environment without `PEERPARTY_DEDICATED=1`.
    SdkHelper,
    /// An external wrapper/bridge launcher spawning the rendered game inside a separate
    /// game library folder: the parent keeps its network/LAN/inet/DNS/ipfwd hooks and
    /// continues sending live peer/room state, while the child claims the overlay, focus
    /// tracking, viewport, audio, and updated `PEERPARTY_GAME_ROOT`.
    Share,
}

/// Whether `path` (normalized) is a wrapper or bridge launcher executable whose stem
/// carries a companion suffix recognized by `strip_companion_suffix` (e.g.
/// `*-launcher.exe`, `*_bridge.exe`, `*-client.exe`).
pub(super) fn is_wrapper_launcher(path: &str) -> bool {
    let file = path.rsplit('\\').next().unwrap_or(path);
    let stem = file.strip_suffix(".exe").unwrap_or(file);
    peerparty_protocol::game_key::strip_companion_suffix(stem).is_some()
}

/// When `path` (normalized, lowercase, backslashes) lives inside a game library
/// folder matching `\steamapps\common\<Dir>\<...>`, returns `<prefix>\steamapps\common\<Dir>\`.
pub(super) fn game_library_root(path: &str) -> Option<String> {
    const MARKER: &str = "\\steamapps\\common\\";
    let idx = path.find(MARKER)?;
    let after = path.get(idx + MARKER.len()..)?;
    let slash = after.find('\\')?;
    if slash == 0 {
        return None;
    }
    let end = idx + MARKER.len() + slash;
    path.get(..end).map(|s| format!("{s}\\"))
}

/// SDK DLL filename prefixes whose presence beside a child executable marks it as a
/// co-located SDK helper that should still be followed after the parent loads an SDK.
const SDK_DLL_PREFIXES: &[&str] = &[
    "discord_partner_sdk",
    "discord_game_sdk",
    "eossdk-",
    "steam_api",
    "playfab",
    "galaxy",
    "vivoxsdk",
    "xlive",
    "nakama",
    "photon",
];

fn is_sdk_dll_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".dll") && SDK_DLL_PREFIXES.iter().any(|p| lower.starts_with(p))
}

/// Whether the directory holding `path` contains a known game/social/voice SDK DLL.
pub(super) fn dir_has_sdk_dll(path: &str) -> bool {
    let Some(dir) = std::path::Path::new(path).parent() else {
        return false;
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries
        .flatten()
        .any(|entry| entry.file_name().to_str().is_some_and(is_sdk_dll_name))
}

/// Command-line flags indicating a game is re-executing its own binary as a server.
const SERVER_ARGS: &[&str] = &[
    "-server",
    "--server",
    "-dedicated",
    "--dedicated",
    "-headless",
    "--headless",
    "-batchmode",
    "-nographics",
];

/// Whether `cmdline` contains a standalone server-mode flag.
pub(super) fn has_server_arg(cmdline: &str) -> bool {
    cmdline.split_whitespace().any(|tok| {
        let t = tok.trim_matches('"').to_ascii_lowercase();
        SERVER_ARGS.contains(&t.as_str())
    })
}

/// Whether `path` (normalized) is a companion server child: either its exe name looks
/// like a dedicated server (`net::server_exe`, e.g. `TerrariaServer.exe`), or the game
/// is re-executing its own binary with server-mode flags.
fn is_companion_server(path: &str, cmdline: &str, self_path: Option<&str>) -> bool {
    let file = path.rsplit('\\').next().unwrap_or(path);
    let stem = file.strip_suffix(".exe").unwrap_or(file);
    if crate::net::server_exe(stem) != crate::net::ServerExe::No {
        return true;
    }
    self_path.is_some_and(|me| me == path) && has_server_arg(cmdline)
}

/// Whether a child started as `image` gets the hook, and if not, why.
pub(super) fn follow_verdict(image: &str, cmdline: &str) -> Result<Follow, &'static str> {
    let mut path = norm_path(image);
    // Resolve 8.3 short names (common in IExpress and older SFX wrappers) so both
    // `never_followed` and folder prefix checks see the real path.
    if path.contains('~')
        && let Some(long) = long_path_name(image.trim().trim_matches('"'))
    {
        path = norm_path(&long);
    }
    if is_peerparty(
        &path,
        crate::config::HookConfig::global()
            .process
            .exe
            .as_deref()
            .map(norm_path)
            .as_deref(),
    ) {
        return Err("PeerParty itself");
    }
    let self_path = std::env::current_exe()
        .ok()
        .map(|p| norm_path(&p.to_string_lossy()));
    let sdk_seen = STATE.sdk_seen();
    let packages = STATE.package_roots();
    let root = STATE.game_root().or(STATE.unreal_root());
    let in_tree =
        root.is_some_and(|r| path.starts_with(r)) || packages.iter().any(|r| path.starts_with(r));
    let colocated_sdk = sdk_seen
        && in_tree
        && never_followed(&path).is_none()
        && self_path.as_deref() != Some(path.as_str())
        && !is_companion_server(&path, cmdline, self_path.as_deref())
        && dir_has_sdk_dll(&path);
    verdict(
        &path,
        cmdline,
        self_path.as_deref(),
        follow_all(),
        (packages, root, STATE.temp_roots()),
        (sdk_seen, colocated_sdk),
    )
}

pub(super) fn verdict(
    path: &str,
    cmdline: &str,
    self_path: Option<&str>,
    all: bool,
    (packages, root, temps): (&[String], Option<&str>, &[String]),
    (sdk_seen, colocated_sdk): (bool, bool),
) -> Result<Follow, &'static str> {
    if let Some(why) = never_followed(path) {
        return Err(why);
    }
    if is_bridge_launcher(path) {
        return Ok(Follow::HandOver);
    }
    let child_in_tree = root.is_some_and(|r| path.starts_with(r))
        || packages.iter().any(|r| path.starts_with(r.as_str()));
    // An external starter or bridge launcher (outside the game's install tree/package,
    // and not a running game hosted by a shared Java runtime or temp SFX folder)
    // spawning an executable inside the game tree is launching the real game, not a
    // co-located SDK helper — always hand over the split-screen/IPC/input session even
    // if the launcher itself loaded a store SDK DLL.
    let external_parent_to_game = child_in_tree
        && self_path.is_some_and(|me| {
            !root.is_some_and(|r| me.starts_with(r))
                && !packages.iter().any(|r| me.starts_with(r.as_str()))
                && !temps.iter().any(|t| me.starts_with(t.as_str()))
                && !is_java_runtime(me)
        });
    let mode = if sdk_seen && is_companion_server(path, cmdline, self_path) {
        Follow::CompanionServer
    } else if external_parent_to_game {
        Follow::HandOver
    } else if sdk_seen && colocated_sdk {
        Follow::SdkHelper
    } else {
        Follow::HandOver
    };
    if all {
        return Ok(mode);
    }
    if packages.iter().any(|r| path.starts_with(r.as_str())) {
        return Ok(mode);
    }
    let in_temp = temps.iter().any(|t| path.starts_with(t.as_str()));
    let java_runtime = is_java_runtime(path);
    match root {
        Some(root) if path.starts_with(root) => {
            if !sdk_seen
                || external_parent_to_game
                || matches!(mode, Follow::CompanionServer | Follow::SdkHelper)
            {
                Ok(mode)
            } else {
                Err("this process is the game (a game SDK loaded), so what it starts isn't")
            }
        }
        Some(_) if in_temp || java_runtime => {
            if !sdk_seen {
                Ok(Follow::HandOver)
            } else {
                Err("this process is the game (a game SDK loaded), so what it starts isn't")
            }
        }
        Some(_)
            if self_path.is_some_and(|me| {
                is_wrapper_launcher(me)
                    && game_library_root(path).is_some_and(|lib| !me.starts_with(lib.as_str()))
            }) =>
        {
            Ok(Follow::Share)
        }
        Some(_) => Err("outside the game's folder"),
        None if (!packages.is_empty() && in_temp) || java_runtime => {
            if !sdk_seen {
                Ok(Follow::HandOver)
            } else {
                Err("this process is the game (a game SDK loaded), so what it starts isn't")
            }
        }
        None => Err("not part of the game"),
    }
}
