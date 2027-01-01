//! Child process environment assembly, settings/screen flags, and command-line quoting.

use super::*;

/// The hook's connection to `pipe`: ours is the only one the game gets (and
/// `PEERPARTY_IPC=tcp` was a request, not an endpoint).
pub fn connect(env: &mut ChildEnv, pipe: &host::pipe::Pipe) {
    env.remove(penv::PIPE);
    env.remove(penv::IPC);
    env.set(pipe.env_key(), pipe.endpoint.to_env_string());
}

/// Whether a run plays on the official servers: the game page's switch (or `--set
/// network=official`), or `PEERPARTY_NETWORK` already set to it (a .bat's own).
pub fn official_servers(env: &ChildEnv, game: &store::GameOptions) -> bool {
    game.official_servers
        || env
            .get(penv::NETWORK)
            .is_some_and(|v| penv::official_network(&v.to_string_lossy()))
}

/// Resolves Player 1's name for `PEERPARTY_NAME`: `prefs.name` when set, else on Unix
/// the host system user name (`platform::user_name()`) so Windows games running under
/// Proton/Wine inherit the Linux user name (matching the Players UI default) instead of
/// Wine's hardcoded `USERNAME=steamuser`.
pub(super) fn resolved_default_name(
    pref: &str,
    host_user: &str,
    use_host_fallback: bool,
) -> Option<String> {
    let trimmed = pref.trim();
    if !trimmed.is_empty() {
        return Some(trimmed.to_string());
    }
    if use_host_fallback {
        let host = host_user.trim();
        if !host.is_empty() {
            return Some(host.to_string());
        }
    }
    None
}

/// The player's settings as the hook reads them, each unless the environment already
/// says (a .bat's own variables, a test's).
pub(super) fn settings_env(
    env: &mut ChildEnv,
    prefs: &Prefs,
    game: &store::GameOptions,
) -> Result<(), LaunchError> {
    screen_env(env, game);
    if official_servers(env, game) {
        return official_env(env, prefs, game);
    }
    if let Some(name) =
        resolved_default_name(&prefs.name, &crate::platform::user_name(), cfg!(unix))
    {
        env.set_default(penv::NAME, &name);
    }
    if !prefs.other_name.trim().is_empty() {
        env.set_default(penv::OTHER_NAME, prefs.other_name.trim());
    }
    // How a split-screen session shows its copies: the game's own choice, unless the
    // environment says.
    if !game.compositor.trim().is_empty() {
        env.set_default(penv::COMPOSITOR, game.compositor.trim());
    }
    env.set_default(
        penv::INVITES,
        if prefs.auto_accept { "auto" } else { "ask" },
    );
    env.set_default(penv::DRAW, &prefs.draw);
    if !prefs.voice {
        env.set_default(penv::VOICE, "0");
    }
    if !prefs.steam_saves {
        env.set_default(penv::STEAM_SAVES, "0");
    }
    if !game.game_key.is_empty() {
        env.set_default(penv::GAME, &game.game_key);
    }
    // Internet play: the room code, checked here so a typo says so at once.
    let room = prefs.room.trim();
    let room_off = room.is_empty() || room == "0" || room.eq_ignore_ascii_case("off");
    if !room_off && !env.is_set(penv::ROOM) {
        let code = peerparty_core::inet::RoomCode::parse(room)
            .ok_or_else(|| LaunchError::Room(room.to_string()))?;
        env.set(penv::ROOM, code.to_string());
        shell_note(&format!("internet play on, room {}", code.fingerprint()));
    }
    // Public sessions: anyone online with PeerParty and this game.
    if prefs.public && !env.is_set(penv::PUBLIC) {
        env.set(penv::PUBLIC, "1");
        shell_note(
            "public sessions on (anyone online playing this game through peerparty can see and join your games; IP addresses are never shown)",
        );
    }
    let public_name = prefs.public_name.trim();
    if !public_name.is_empty() {
        env.set_default(penv::PUBLIC_NAME, public_name);
    }
    // The internet switch: off keeps the room and public sessions set up (so the overlay
    // can switch them on mid-game) but starts with them off.
    if !prefs.internet
        && !env.is_set(penv::INTERNET)
        && (env.is_set(penv::ROOM) || env.is_set(penv::PUBLIC))
    {
        env.set(penv::INTERNET, "0");
        shell_note(
            "internet play switched off: local network only (switch it on in the overlay's Internet page, or Settings)",
        );
    }
    // Voice with public players: off unless turned on (an environment value wins).
    env.set_default(
        penv::PUBLIC_VOICE,
        if prefs.public_voice { "1" } else { "0" },
    );
    let relay = prefs.relay.trim();
    if !relay.is_empty()
        && relay != "0"
        && !relay.eq_ignore_ascii_case("off")
        && !env.is_set(penv::INET_RELAY)
    {
        env.set(penv::INET_RELAY, relay);
    }
    if !game.skip.is_empty() {
        let mut skip: Vec<String> =
            penv::parse_list(&env.get(penv::SKIP).unwrap_or_default().to_string_lossy())
                .into_iter()
                .map(String::from)
                .collect();
        skip.extend(game.skip.iter().cloned());
        env.set(penv::SKIP, skip.join(","));
    }
    for (sdk, _, _) in store::sdk_modes() {
        env.set_default(&penv::mode_env_key(sdk), prefs.mode(game, sdk));
    }
    Ok(())
}

/// Parses a boolean `--set` value, returning a descriptive error on unrecognized values
/// instead of silently treating them as `false` or ignoring them.
fn parse_bool_flag(setting: &str, v: &str, allow_auto: bool) -> Result<bool, String> {
    match v.trim().to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "yes" => Ok(true),
        "auto" if allow_auto => Ok(true),
        "0" | "off" | "false" | "no" => Ok(false),
        _ => {
            let expected = if allow_auto {
                "on, off, or auto"
            } else {
                "on or off"
            };
            Err(format!(
                "invalid value {v:?} for --set {setting} (expected {expected})"
            ))
        }
    }
}

/// `--set screen.<id>=off|on` (`screen.all=...` for every one): split screen's way `id`
/// of fitting the game to its pane, for this run.
pub fn set_screen_method(game: &mut store::GameOptions, id: &str, v: &str) -> Result<(), String> {
    let on = parse_bool_flag(&format!("screen.{id}"), v, false)?;
    if id != "all" && !peerparty_protocol::catalog::SCREEN_METHODS.contains(&id) {
        return Err(format!(
            "unknown setting screen.{id} (one of: all, {})",
            peerparty_protocol::catalog::SCREEN_METHODS.join(", ")
        ));
    }
    let ids: Vec<&str> = if id == "all" {
        peerparty_protocol::catalog::SCREEN_METHODS.to_vec()
    } else {
        vec![id]
    };
    for id in ids {
        game.screen_off.retain(|s| !s.eq_ignore_ascii_case(id));
        if !on {
            game.screen_off.push(id.to_string());
        }
    }
    Ok(())
}

/// `--set solo_compositor=on|off`, for this run.
pub(super) fn set_solo_compositor(game: &mut store::GameOptions, v: &str) -> Result<(), String> {
    game.solo_compositor = parse_bool_flag("solo_compositor", v, false)?;
    Ok(())
}

/// The game's split-screen fitting methods turned off (`PEERPARTY_SCREEN_OFF`), added to
/// any the environment already turns off.
pub(super) fn screen_env(env: &mut ChildEnv, game: &store::GameOptions) {
    if game.screen_off.is_empty() {
        return;
    }
    let mut off: Vec<String> = penv::parse_list(
        &env.get(penv::SCREEN_OFF)
            .unwrap_or_default()
            .to_string_lossy(),
    )
    .into_iter()
    .map(String::from)
    .collect();
    for id in &game.screen_off {
        if !off.iter().any(|s| s.eq_ignore_ascii_case(id)) {
            off.push(id.clone());
        }
    }
    shell_note(&format!(
        "split screen's ways of fitting the game to its pane turned off: {}",
        off.join(", ")
    ));
    env.set(penv::SCREEN_OFF, off.join(","));
}

/// `settings_env` for Official Servers: the game talks to its own online services
/// untouched. Every networking layer is off and every service set to its official
/// servers (set, not defaulted: the switch is the one control here, over the game's
/// Advanced services and parts and any such variable), with no internet play and no
/// voice. What only this PC needs is kept: names, the overlay, saves, split screen.
/// The hook does the same from `PEERPARTY_NETWORK` alone (hook/src/config/mod.rs).
pub(super) fn official_env(
    env: &mut ChildEnv,
    prefs: &Prefs,
    game: &store::GameOptions,
) -> Result<(), LaunchError> {
    env.set(penv::NETWORK, "official");
    shell_note(
        "Official Servers: peerparty's networking is off for this game, which uses its own online servers (split screen, controllers, saves and the overlay still work)",
    );
    if let Some(name) =
        resolved_default_name(&prefs.name, &crate::platform::user_name(), cfg!(unix))
    {
        env.set_default(penv::NAME, &name);
    }
    if !prefs.other_name.trim().is_empty() {
        env.set_default(penv::OTHER_NAME, prefs.other_name.trim());
    }
    if !game.compositor.trim().is_empty() {
        env.set_default(penv::COMPOSITOR, game.compositor.trim());
    }
    env.set_default(penv::DRAW, &prefs.draw);
    if !prefs.steam_saves {
        env.set_default(penv::STEAM_SAVES, "0");
    }
    env.set(penv::INVITES, "ask");
    env.set(penv::VOICE, "0");
    env.set(penv::PUBLIC_VOICE, "0");
    for k in [
        penv::ROOM,
        penv::PUBLIC,
        penv::INTERNET,
        penv::PUBLIC_NAME,
        penv::INET_RELAY,
    ] {
        env.remove(k);
    }
    // The game's own parts turned off (the local ones still count), then every
    // networking layer.
    let mut skip: Vec<String> =
        penv::parse_list(&env.get(penv::SKIP).unwrap_or_default().to_string_lossy())
            .into_iter()
            .map(String::from)
            .collect();
    for id in game
        .skip
        .iter()
        .map(String::as_str)
        .chain(peerparty_protocol::catalog::network_layers().map(|l| l.id))
    {
        if !skip.iter().any(|s| s.eq_ignore_ascii_case(id)) {
            skip.push(id.to_string());
        }
    }
    env.set(penv::SKIP, skip.join(","));
    for (sdk, _, _) in store::sdk_modes() {
        env.set(&penv::mode_env_key(sdk), "official");
    }
    Ok(())
}

/// Keeps `prefs.auto_accept` aligned with the effective `PEERPARTY_INVITES` value that the
/// child hook starts with, so `SessionHost::send_settings` does not overwrite an env override
/// (e.g. `PEERPARTY_INVITES=auto` in tests or user launch scripts) on first IPC connect.
pub(super) fn sync_auto_accept_from_env(prefs: &mut Prefs, env: &ChildEnv) {
    if let Some(v) = env.get(penv::INVITES) {
        prefs.auto_accept = matches!(
            v.to_string_lossy().trim().to_ascii_lowercase().as_str(),
            "auto" | "accept" | "on" | "1" | "lan"
        );
    }
}

/// `--set key=value`: one setting for this run (`auto_accept=on`, `overlay=off`,
/// `voice=off`, `steam_saves=off`, `public_voice=off`, `internet=off`,
/// `language=de`, `effects=off`, `draw=auto|window|ingame`, `mode.photon=official`, ...).
pub fn apply_set(p: &mut Prefs, k: &str, v: &str) -> Result<(), String> {
    match k {
        "name" => p.name = v.to_string(),
        "other_name" => p.other_name = v.to_string(),
        "third_name" => p.third_name = v.to_string(),
        "fourth_name" => p.fourth_name = v.to_string(),
        k if k.starts_with("player_name.") || k.starts_with("name.") => {
            let suffix = k.split_once('.').map_or("", |(_, s)| s);
            if let Ok(n) = suffix.parse::<u32>()
                && (1..=peerparty_protocol::saves::MAX_PLAYERS).contains(&n)
            {
                p.set_local_name(n - 1, v.to_string());
            } else {
                return Err(format!(
                    "unknown setting {k} (expected player index 1..={})",
                    peerparty_protocol::saves::MAX_PLAYERS
                ));
            }
        }
        "auto_accept" | "invites" => p.auto_accept = parse_bool_flag(k, v, true)?,
        "overlay" => p.overlay = parse_bool_flag(k, v, true)?,
        "voice" => p.voice = parse_bool_flag(k, v, true)?,
        "steam_saves" => p.steam_saves = parse_bool_flag(k, v, true)?,
        "toasts" => p.ui.toasts = parse_bool_flag(k, v, true)?,
        "draw" => {
            let mode = v.trim().to_ascii_lowercase();
            match mode.as_str() {
                "auto" | "window" | "ingame" => p.draw = mode,
                _ => {
                    return Err(format!(
                        "invalid value {v:?} for --set draw (expected auto, window, or ingame)"
                    ));
                }
            }
        }
        "room" => p.room = v.to_string(),
        "relay" => p.relay = v.to_string(),
        "public" => p.public = parse_bool_flag(k, v, true)?,
        "public_name" => p.public_name = v.to_string(),
        "public_voice" => p.public_voice = parse_bool_flag(k, v, true)?,
        "internet" => p.internet = parse_bool_flag(k, v, true)?,
        "language" => p.language = v.to_string(),
        "effects" => p.ui.effects = parse_bool_flag(k, v, true)?,
        _ => {
            if let Some(sdk) = k.strip_prefix("mode.") {
                let sdk_lc = sdk.trim().to_ascii_lowercase();
                let known: Vec<&str> = store::sdk_modes().map(|(id, _, _)| id).collect();
                if !known.iter().any(|&id| id == sdk_lc) {
                    return Err(format!(
                        "unknown SDK {sdk:?} for --set mode.{sdk} (one of: {})",
                        known.join(", ")
                    ));
                }
                let Some(mode) = penv::try_parse_mode(v) else {
                    return Err(format!(
                        "invalid mode {v:?} for --set mode.{sdk} (expected lan, official, online, or auto)"
                    ));
                };
                p.modes.insert(sdk_lc, mode.as_str().to_string());
            } else {
                return Err(format!("unknown setting {k}"));
            }
        }
    }
    Ok(())
}

/// Variables stripped from a companion dedicated server's environment so it runs headless
/// without inheriting overlay IPC, split-screen viewport/input, or player-save isolation.
const COMPANION_STRIP_VARS: &[&str] = &[
    penv::PIPE,
    penv::IPC,
    penv::FRAME,
    penv::DRAW,
    penv::VOICE,
    penv::VOICE_AEC,
    penv::INSTANCE,
    penv::INPUT_SHM,
    penv::PLAYER_SLOT,
    penv::MULTI_INSTANCE,
    penv::COPY_SAVES,
    penv::SAVE_WATCH,
    penv::SAVE_GAME,
    penv::SAVE_SEED,
    penv::SEPARATE_SAVES,
    penv::SAVE_PATHS,
    penv::SHARED_SAVE_PATHS,
    penv::VRAM_SHARE,
    penv::CPU_CORES,
    penv::SCREEN_OFF,
    penv::COMPOSITOR,
    penv::DXVK,
    penv::D3D9ON12,
    penv::DMABUF_SOCK,
    penv::VK_LAYER,
    penv::GL_LAYER,
    penv::GL_SKIP_SWAP,
    penv::VK_VIRTUAL_SWAPCHAIN,
    penv::DXGI_VIRTUAL_SWAPCHAIN,
    penv::PAD_STANDBY,
    penv::FOLLOW,
    penv::GAME_ROOT,
    penv::PUBLIC,
    penv::PUBLIC_PORT,
    penv::INET_PORT,
    penv::COMPANION_OF,
    penv::COMPANION_SLOT,
];

/// Resolves the `PEERPARTY_GAME` key shared between a game and its companion server.
/// Prefers an explicit `PEERPARTY_GAME` already set in `parent_env`, then `game.game_key`,
/// then the game executable's file stem (without `.exe`, lowercased, with companion
/// wrapper suffixes like `-launcher`, `_client`, and `-bridge` stripped to match the
/// hook's `game_key()` normalization).
pub(super) fn companion_game_key(
    game_exe: &Path,
    game: &store::GameOptions,
    parent_env: &ChildEnv,
) -> Option<String> {
    if let Some(raw) = parent_env.get(penv::GAME) {
        let lower = raw.to_string_lossy().trim().to_ascii_lowercase();
        let trimmed = lower.trim_end_matches(".exe");
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    let configured = game.game_key.trim().to_ascii_lowercase();
    let configured = configured.trim_end_matches(".exe");
    if !configured.is_empty() {
        return Some(configured.to_string());
    }
    game_exe
        .file_stem()
        .map(|s| s.to_string_lossy().trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .map(|stem| peerparty_protocol::game_key::strip_companion_suffix(&stem).unwrap_or(stem))
}

fn companion_exe_stem(exe: &Path) -> String {
    exe.file_stem()
        .map(|s| s.to_string_lossy().trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "companion".to_string())
}

/// Builds a collision-free display name (`PEERPARTY_NAME`, max 32 chars) for companion
/// `index` when multiple companion executables are configured.
///
/// For a single companion, keeps `base_name` unchanged so the identity crate formats
/// `<name>'s server` just as before. When multiple companions run together, appends
/// `(<stem>)` (or `(<stem> N)` when stems collide) while preserving the suffix even if
/// `base_name` must be truncated to fit the 32-character limit.
pub(super) fn companion_display_label(
    base_name: &str,
    exe: &Path,
    index: usize,
    all_exes: &[PathBuf],
) -> String {
    let base = base_name.trim();
    let base = if base.is_empty() { "Player" } else { base };
    if all_exes.len() <= 1 {
        return base.chars().take(32).collect();
    }
    let stem = companion_exe_stem(exe);
    let same_stem_count = all_exes
        .iter()
        .filter(|p| companion_exe_stem(p).eq_ignore_ascii_case(&stem))
        .count();
    let tag = if same_stem_count > 1 {
        let occ = all_exes
            .iter()
            .take(index + 1)
            .filter(|p| companion_exe_stem(p).eq_ignore_ascii_case(&stem))
            .count();
        format!(" ({stem} {occ})")
    } else {
        format!(" ({stem})")
    };
    let tag_len = tag.chars().count();
    if tag_len >= 32 {
        return tag.trim_start().chars().take(32).collect();
    }
    let max_base = 32 - tag_len;
    let short_base: String = base.chars().take(max_base).collect();
    format!("{}{tag}", short_base.trim_end())
}

/// Derives the `ChildEnv` for a user-configured companion executable at `index` launched
/// alongside `game_exe`. Returns `None` when the launch should not spawn a companion
/// (hosted inner launch, already dedicated, official servers, invalid index, or empty list).
pub(super) fn companion_server_env_at(
    game_exe: &Path,
    game: &store::GameOptions,
    parent_env: &ChildEnv,
    hosted: bool,
    index: usize,
    server_exe: &Path,
    all_exes: &[PathBuf],
) -> Option<ChildEnv> {
    if hosted || official_servers(parent_env, game) || parent_env.is_set(penv::DEDICATED) {
        return None;
    }
    if index >= store::MAX_COMPANION_SERVERS || index >= all_exes.len() {
        return None;
    }
    if server_exe.as_os_str().is_empty() {
        return None;
    }
    let mut env = parent_env.clone();
    for key in COMPANION_STRIP_VARS {
        env.remove(key);
    }
    env.set(penv::DEDICATED, "1");
    env.set(penv::COMPANION_SLOT, index.to_string());
    if let Some(key) = companion_game_key(game_exe, game, parent_env) {
        env.set(penv::GAME, key);
    }
    if all_exes.len() > 1 {
        let base_name = parent_env
            .get(penv::NAME)
            .map(|v| v.to_string_lossy().into_owned())
            .unwrap_or_default();
        env.set(
            penv::NAME,
            companion_display_label(&base_name, server_exe, index, all_exes),
        );
    }
    env.set(penv::VOICE, "0");
    env.set(penv::ACTIVE, "1");
    Some(env)
}

/// Derives the `ChildEnv` for the first user-configured companion executable launched
/// alongside `game_exe`. Returns `None` when the launch should not spawn a companion
/// server (hosted inner launch, already dedicated, official servers, or empty path).
#[cfg(test)]
pub(super) fn companion_server_env(
    game_exe: &Path,
    game: &store::GameOptions,
    parent_env: &ChildEnv,
    hosted: bool,
) -> Option<ChildEnv> {
    let all_exes: Vec<PathBuf> = game
        .effective_companion_servers()
        .into_iter()
        .map(PathBuf::from)
        .collect();
    let first = all_exes.first()?;
    companion_server_env_at(game_exe, game, parent_env, hosted, 0, first, &all_exes)
}

/// `s` in quotes as the C runtime reads them back: a `"` inside is `\"`, and the
/// backslashes before a quote (the closing one too) are doubled.
pub fn crt_quote(s: &str) -> String {
    let mut out = String::from("\"");
    let mut backslashes = 0;
    for c in s.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                out.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            }
            _ => {
                out.extend(std::iter::repeat_n('\\', backslashes));
                out.push(c);
                backslashes = 0;
            }
        }
    }
    out.extend(std::iter::repeat_n('\\', backslashes * 2));
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn companion_game_key_strips_wrapper_suffixes() {
        let parent = ChildEnv::default();
        let game = store::GameOptions::default();
        for (exe, expected) in [
            ("/games/alpha/foo-launcher.exe", "foo"),
            ("/games/alpha/Foo_Client.exe", "foo"),
            ("/games/alpha/foo-bridge.exe", "foo"),
            (
                "/games/alpha/mygame-launcher-Win64-Shipping.exe",
                "mygame-win64-shipping",
            ),
            ("/games/alpha/ab-launcher.exe", "ab-launcher"),
        ] {
            assert_eq!(
                companion_game_key(Path::new(exe), &game, &parent).as_deref(),
                Some(expected),
                "exe={exe}"
            );
        }

        // Explicit PEERPARTY_GAME override and configured game_key remain verbatim.
        let mut with_env = ChildEnv::default();
        with_env.set(penv::GAME, "foo-launcher.EXE");
        assert_eq!(
            companion_game_key(Path::new("/games/alpha/foo-launcher.exe"), &game, &with_env)
                .as_deref(),
            Some("foo-launcher")
        );
        let with_cfg = store::GameOptions {
            game_key: "foo_client.exe".into(),
            ..store::GameOptions::default()
        };
        assert_eq!(
            companion_game_key(
                Path::new("/games/alpha/foo-launcher.exe"),
                &with_cfg,
                &parent
            )
            .as_deref(),
            Some("foo_client")
        );
    }

    #[test]
    fn apply_set_rejects_invalid_keys_and_values() {
        let mut p = Prefs::default();
        // Invalid / unknown keys
        assert!(apply_set(&mut p, "bogus_key", "1").is_err());
        assert!(apply_set(&mut p, "player_name.0", "A").is_err());
        assert!(apply_set(&mut p, "player_name.17", "A").is_err());
        assert!(apply_set(&mut p, "name.abc", "A").is_err());
        // Invalid booleans
        assert!(apply_set(&mut p, "voice", "maybe").is_err());
        assert!(apply_set(&mut p, "internet", "2").is_err());
        // draw
        assert!(apply_set(&mut p, "draw", "window").is_ok());
        assert_eq!(p.draw, "window");
        assert!(apply_set(&mut p, "draw", "INGAME").is_ok());
        assert_eq!(p.draw, "ingame");
        assert!(apply_set(&mut p, "draw", " auto ").is_ok());
        assert_eq!(p.draw, "auto");
        assert!(apply_set(&mut p, "draw", "fullscreen").is_err());
        // mode.<sdk>
        assert!(apply_set(&mut p, "mode.unknown_sdk", "lan").is_err());
        assert!(apply_set(&mut p, "mode.photon", "invalid_mode").is_err());
        assert!(apply_set(&mut p, "mode.photon", "official").is_ok());
        assert_eq!(p.modes.get("photon").map(String::as_str), Some("official"));
        assert!(apply_set(&mut p, "mode.photon", "online").is_ok());
        assert_eq!(p.modes.get("photon").map(String::as_str), Some("official"));
        assert!(apply_set(&mut p, "mode.photon", "lan").is_ok());
        assert!(apply_set(&mut p, "mode.photon", "auto").is_ok());
    }
}
