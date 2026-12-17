use super::path::{is_peerparty, long_path_name, norm_path};
use super::state::{STATE, follow_all};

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
const HELPERS: [&str; 10] = [
    "cefsharp.browsersubprocess",
    "cefprocess",
    "qtwebengineprocess",
    "msedgewebview2",
    "steamwebhelper",
    "upc.exe",
    "uplaywebcore",
    "ubisoftconnect",
    "eaconnect",
    "eabackgroundservice",
];

/// Anti-cheat starters: the game refuses anti-cheat (watch.rs), and touching these is
/// what gets a player flagged.
const ANTICHEAT: [&str; 14] = [
    "start_protected_game",
    "easyanticheat",
    "eac_launcher",
    "battleye",
    "beservice",
    "beclient",
    "eac_",
    "gameguard",
    "gamemon",
    "xigncode",
    "xxd-",
    "vgc.exe",
    "vgtray",
    "ace-",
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
const NOT_GAME_DIRS: [&str; 12] = [
    "\\_commonredist\\",
    "\\redist\\",
    "\\redistributables\\",
    "\\directx\\",
    "\\prerequisites\\",
    "\\prereqs\\",
    "\\__installer\\",
    "\\easyanticheat\\",
    "\\battleye\\",
    "\\gameguard\\",
    "\\xigncode\\",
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
    if ANTICHEAT.iter().any(|n| file.starts_with(n)) || file.ends_with("_be.exe") {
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
    /// A running game launching a sidecar server (e.g. TerrariaServer.exe): the parent
    /// keeps the overlay, split-screen pane, and player slot while the child joins the
    /// same LAN mesh as a dedicated companion server.
    CompanionServer,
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
    verdict(
        &path,
        cmdline,
        self_path.as_deref(),
        follow_all(),
        STATE.package_roots(),
        STATE.game_root().or(STATE.unreal_root()),
        STATE.temp_roots(),
        STATE.sdk_seen(),
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn verdict(
    path: &str,
    cmdline: &str,
    self_path: Option<&str>,
    all: bool,
    packages: &[String],
    root: Option<&str>,
    temps: &[String],
    sdk_seen: bool,
) -> Result<Follow, &'static str> {
    if let Some(why) = never_followed(path) {
        return Err(why);
    }
    let mode = if sdk_seen && is_companion_server(path, cmdline, self_path) {
        Follow::CompanionServer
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
            if !sdk_seen {
                Ok(Follow::HandOver)
            } else if mode == Follow::CompanionServer {
                Ok(Follow::CompanionServer)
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
