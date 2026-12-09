//! SteamOS Gaming Mode -> Multi-Display Express Launch handoff.
//!
//! In SteamOS Gaming Mode, Gamescope holds exclusive DRM Master and exposes a single
//! virtual XWayland output even when 2+ displays are physically connected. Rather than
//! forcing players to exit PeerParty, manually switch to Desktop Mode, configure KDE
//! Display Settings with a trackpad, relaunch, and manually return afterward, this module
//! performs an atomic, passwordless, zero-root session handoff on stock SteamOS:
//!
//! 1. Writes a crash-safe, short-TTL one-shot ticket (`multidisplay-handoff.json`) in
//!    PeerParty's user data directory (`~/.local/share/peerparty`).
//! 2. Installs a hidden user-space autostart entry (`~/.config/autostart/peerparty-handoff.desktop`)
//!    running `peerparty --resume-handoff`.
//! 3. Invokes `steamos-session-select plasma` (one-shot by design on SteamOS: even a hard
//!    power-off boots back into Gaming Mode).
//! 4. On Plasma startup, `--resume-handoff` immediately deletes the autostart entry and
//!    consumes the ticket (preventing any boot loop), calls `kscreen-doctor` to enable and
//!    extend every connected physical connector in DRM order, launches the split-screen
//!    session in couch mode (`PEERPARTY_COUCH=1`), and calls `steamos-session-select gamescope`
//!    when the session finishes.
//!
//! All ticket serialization, TTL validation, `kscreen-doctor` command building, autostart
//! entry generation, and launch-trigger predicates compile and run unit tests on both
//! Windows and Linux.

#![cfg_attr(not(unix), allow(dead_code))]

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::display::DrmDisplayInfo;

/// Current on-disk handoff ticket schema version.
pub const TICKET_VERSION: u32 = 1;
/// Default ticket lifetime in seconds (stale tickets are discarded on boot).
pub const DEFAULT_TTL_SECS: u64 = 180;
/// Ticket filename under PeerParty's data directory.
pub const TICKET_FILENAME: &str = "multidisplay-handoff.json";
/// Hidden autostart desktop file written under `$XDG_CONFIG_HOME/autostart`.
pub const AUTOSTART_FILENAME: &str = "peerparty-handoff.desktop";
/// Transient tmpfs sentinel under `$XDG_RUNTIME_DIR` that activates Bare KWin Appliance mode
/// for a single multi-display handoff session (auto-clears on reboot or `ExecStopPost`).
pub const APPLIANCE_SENTINEL_FILENAME: &str = "peerparty-handoff.active";
/// Transient tmpfs signal file touched by the child session once Frame 0 is presented,
/// telling the parent handoff process to dismiss the native Wayland Launching Curtain.
pub const CURTAIN_DISMISS_FILENAME: &str = "peerparty-curtain-dismiss";
/// Runtime systemd drop-in filename written under `$XDG_RUNTIME_DIR/systemd/user/<unit>.d/`.
pub const APPLIANCE_DROPIN_NAME: &str = "99-peerparty-handoff.conf";
/// Transient runtime systemd user service that launches `--resume-handoff` right after KWin.
pub const APPLIANCE_SERVICE_NAME: &str = "peerparty-handoff.service";
/// Plasma desktop chrome units skipped via `ConditionPathExists=!%t/peerparty-handoff.active`
/// during an automated multi-display appliance handoff (never failing parent targets).
/// Suppressing `plasma-xdg-desktop-portal-kde.service` prevents Steam's Wayland ScreenCast
/// probe from popping up KDE's "Choose which screen to share" dialog over the game.
pub const APPLIANCE_SUPPRESSED_UNITS: &[&str] = &[
    "plasma-plasmashell.service",
    "plasma-ksplash.service",
    "plasma-kscreen-osd.service",
    "plasma-xdg-desktop-portal-kde.service",
    STEAM_AUTOSTART_UNIT,
];
/// Plasma user targets that pull in `peerparty-handoff.service` as soon as KWin is up.
pub const APPLIANCE_TARGET_WANTS: &[&str] = &[
    "plasma-core.target.wants",
    "plasma-workspace-wayland.target.wants",
];
/// Steam Desktop autostart systemd unit suppressed ONLY for standalone / non-Steam games
/// so Steam never hijacks `28de:1205` into Desktop Config (Steam-store games keep Steam
/// running so store DRM/DLC/entitlement checks stay with Steam).
pub const STEAM_AUTOSTART_UNIT: &str = "app-steam@autostart.service";
/// Short-lived one-shot payload consumed by `main.rs` when Steam launches PeerParty's
/// Non-Steam shortcut (`steam://rungameid/<id>`) with no CLI arguments.
pub const HANDOFF_EXEC_FILENAME: &str = "handoff-exec.json";
/// Transient tmpfs PID file written by the Steam-launched PeerParty session so
/// `--resume-handoff` knows when the session exits and can return to Gaming Mode.
pub const STEAM_SESSION_PID_FILENAME: &str = "peerparty-steam-session.pid";

fn default_true() -> bool {
    true
}

/// Physical DRM display connector targeted by a multi-display handoff.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectorTarget {
    pub name: String,
    pub width: u32,
    pub height: u32,
}

impl From<&DrmDisplayInfo> for ConnectorTarget {
    fn from(d: &DrmDisplayInfo) -> Self {
        Self { name: d.connector.clone(), width: d.width, height: d.height }
    }
}

/// One-shot launch handoff ticket passed from SteamOS Gaming Mode into Desktop Mode.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffTicket {
    pub version: u32,
    pub created_unix: u64,
    pub ttl_secs: u64,
    pub game_name: String,
    pub args: Vec<String>,
    pub connectors: Vec<ConnectorTarget>,
    pub return_to_gaming_mode: bool,
    /// True for Steam-store / official-server titles (keeps Steam running for store checks
    /// and launches via `steam://rungameid/` for automatic Gamepad Action Set). False for
    /// standalone / non-Steam titles (suppresses `app-steam@autostart.service` so PeerParty
    /// owns `28de:1205` with Lizard Mode disabled).
    #[serde(default = "default_true")]
    pub requires_steam_client: bool,
}

impl HandoffTicket {
    #[cfg(test)]
    pub fn new(game_name: String, args: Vec<String>, connectors: Vec<ConnectorTarget>, now_unix: u64) -> Self {
        Self::new_with_steam(game_name, args, connectors, now_unix, true)
    }

    pub fn new_with_steam(
        game_name: String,
        args: Vec<String>,
        connectors: Vec<ConnectorTarget>,
        now_unix: u64,
        requires_steam_client: bool,
    ) -> Self {
        Self {
            version: TICKET_VERSION,
            created_unix: now_unix,
            ttl_secs: DEFAULT_TTL_SECS,
            game_name,
            args,
            connectors,
            return_to_gaming_mode: true,
            requires_steam_client,
        }
    }

    /// Returns true if the ticket schema is valid, non-empty, and has not expired relative
    /// to `now_unix` (allowing up to 60s of backward clock skew across session switch).
    pub fn is_valid_at(&self, now_unix: u64) -> bool {
        if self.version != TICKET_VERSION || self.args.is_empty() || self.connectors.len() < 2 {
            return false;
        }
        let ttl = self.ttl_secs.clamp(30, 600);
        if now_unix + 60 < self.created_unix {
            return false;
        }
        now_unix.saturating_sub(self.created_unix) <= ttl
    }
}

/// Short-lived execution payload consumed by `main.rs` when Steam launches PeerParty's
/// Non-Steam shortcut (`steam://rungameid/<id>`) with no arguments.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffExec {
    pub created_unix: u64,
    pub ttl_secs: u64,
    pub args: Vec<String>,
    pub pid_file: Option<String>,
}

impl HandoffExec {
    pub fn is_valid_at(&self, now_unix: u64) -> bool {
        if self.args.is_empty() {
            return false;
        }
        let ttl = self.ttl_secs.clamp(10, 120);
        if now_unix + 30 < self.created_unix {
            return false;
        }
        now_unix.saturating_sub(self.created_unix) <= ttl
    }
}

/// Classifies whether a game launch requires the Steam client to remain running during a
/// SteamOS multi-display Desktop Mode handoff (preserving Steam store DRM/DLC/entitlement
/// checks). Returns `false` for standalone / non-Steam games so `app-steam@autostart.service`
/// can be cleanly skipped in tmpfs and PeerParty can own `28de:1205` directly.
pub fn game_requires_steam_client(
    is_steam_source: bool,
    matched_steam_app: bool,
    official_servers: bool,
    args: &[String],
) -> bool {
    if is_steam_source || matched_steam_app || official_servers {
        return true;
    }
    args.windows(2).any(|w| {
        w[0] == "--set"
            && (w[1].eq_ignore_ascii_case("steam=official") || w[1].eq_ignore_ascii_case("network=official"))
    })
}

/// Extra systemd user units suppressed in tmpfs for this handoff tier.
/// `STEAM_AUTOSTART_UNIT` is always suppressed in `APPLIANCE_SUPPRESSED_UNITS` so KDE
/// autostart never opens a visible Steam window in the background; when a game requires
/// Steam, PeerParty starts `steam -silent -nochatui -nofriendsui` directly instead.
pub fn extra_suppressed_units(_requires_steam_client: bool) -> &'static [&'static str] {
    &[]
}

/// Atomically writes a short-lived `HandoffExec` payload for Steam `rungameid` handoff.
pub fn write_handoff_exec(exec: &HandoffExec, path: &Path) -> Result<(), String> {
    let json = serde_json::to_string_pretty(exec).map_err(|e| format!("serialize handoff exec: {e}"))?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    fs::write(&tmp, &json).map_err(|e| format!("{}: {e}", tmp.display()))?;
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("{}: {e}", path.display())
    })
}

/// Atomically consumes a pending `HandoffExec` payload via PID-scoped rename so concurrent
/// launches can never read the same payload twice.
pub fn consume_handoff_exec(path: &Path, now_unix: u64) -> Option<HandoffExec> {
    let claimed = path.with_extension(format!("json.{}.claimed", std::process::id()));
    fs::rename(path, &claimed).ok()?;
    let raw = fs::read_to_string(&claimed).ok();
    let _ = fs::remove_file(&claimed);
    let exec: HandoffExec = serde_json::from_str(&raw?).ok()?;
    exec.is_valid_at(now_unix).then_some(exec)
}

/// Returns true when a SteamOS Bare KWin Appliance handoff session is currently active.
#[cfg(unix)]
pub fn appliance_handoff_active() -> bool {
    runtime_dir().is_some_and(|rt| rt.join(APPLIANCE_SENTINEL_FILENAME).exists())
}

/// Consumes any pending `handoff-exec.json` from PeerParty's data dir (called by `main.rs`
/// when Steam launches PeerParty's Non-Steam shortcut with no arguments).
#[cfg(unix)]
pub fn consume_pending_handoff_exec() -> Option<HandoffExec> {
    let path = crate::platform::data_dir().join(HANDOFF_EXEC_FILENAME);
    if !path.is_file() {
        return None;
    }
    consume_handoff_exec(&path, now_unix_secs())
}

/// Pure predicate deciding whether launching a split-screen session from Gaming Mode
/// should trigger a multi-display handoff into Plasma.
pub fn needs_gamescope_handoff(
    in_gamescope: bool,
    can_handoff: bool,
    split_players: u8,
    uses_multi_monitor: bool,
    connected_drm: usize,
) -> bool {
    in_gamescope && can_handoff && split_players >= 2 && uses_multi_monitor && connected_drm >= 2
}

/// Returns true if the configured split-screen layout or anchor monitor targets 2+ displays.
pub fn layout_targets_multiple_monitors(layout: &str, custom_layout: &str, split_monitor: u8, players: u8, mon_count: usize) -> bool {
    if mon_count < 2 {
        return false;
    }
    if split_monitor >= 2 || layout.eq_ignore_ascii_case("monitors") {
        return true;
    }
    if layout.eq_ignore_ascii_case("custom")
        && let Some(slots) = peerparty_protocol::session::LayoutPreset::parse_slots(custom_layout)
    {
        return slots.iter().take(usize::from(players.max(2))).any(|s| s.monitor > 0);
    }
    false
}

/// Validates a DRM connector name before passing it to `kscreen-doctor` (alphanumeric,
/// `-`, `_`, `.` only — rejects whitespace or shell/arg-injection characters).
pub fn is_safe_connector_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
}

/// Strips ANSI SGR color escape sequences from `kscreen-doctor -o` output.
fn strip_ansi_escapes(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for nc in chars.by_ref() {
                if nc.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn is_internal_connector_name(name: &str) -> bool {
    let up = name.to_ascii_uppercase();
    up.starts_with("EDP") || up.starts_with("DSI") || up.starts_with("LVDS")
}

/// Mode override chosen for an external connector during handheld multi-display handoff.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KscreenModeOverride {
    pub connector: String,
    pub mode_id: String,
    pub label: String,
    pub width: u32,
}

/// Parses `kscreen-doctor -o` output and selects a `1920x1080@~60Hz` mode for any external
/// `>1080p` connector whose active/preferred mode is capped at `<= 35 Hz` (such as a 4K TV
/// running at `3840x2160@30Hz` over a USB-C HDMI 1.4 dock). Halves display scanout latency
/// (`33 ms -> 16.6 ms`) while leaving internal panels and 60+ Hz external displays untouched.
pub fn select_preferred_60hz_modes(kscreen_output: &str, connectors: &[ConnectorTarget]) -> Vec<KscreenModeOverride> {
    let clean = strip_ansi_escapes(kscreen_output);
    let wanted: Vec<&str> = connectors
        .iter()
        .filter(|c| is_safe_connector_name(&c.name) && !is_internal_connector_name(&c.name))
        .map(|c| c.name.as_str())
        .collect();
    if wanted.is_empty() {
        return Vec::new();
    }

    let mut cur_output: Option<String> = None;
    let mut in_modes = false;
    let mut mode_entries: Vec<(String, String, u32, u32, f32, bool, bool)> = Vec::new();
    let mut overrides = Vec::new();

    let flush = |out_name: &Option<String>,
                 entries: &mut Vec<(String, String, u32, u32, f32, bool, bool)>,
                 overrides: &mut Vec<KscreenModeOverride>| {
        if let Some(name) = out_name
            && wanted.iter().any(|w| *w == name.as_str())
            && !entries.is_empty()
        {
            // Current (`*`), else preferred (`!`), else first listed mode.
            let active = entries
                .iter()
                .find(|e| e.5)
                .or_else(|| entries.iter().find(|e| e.6))
                .or_else(|| entries.first());
            if let Some((_, _, cur_w, cur_h, cur_hz, _, _)) = active
                && u64::from(*cur_w) * u64::from(*cur_h) > 1920 * 1080
                && *cur_hz <= 35.0
            {
                // Pick the 1920x1080 mode >= 55 Hz closest to 60 Hz (e.g. 60 or 59.94).
                let best = entries
                    .iter()
                    .filter(|(_, _, w, h, hz, _, _)| *w == 1920 && *h == 1080 && *hz >= 55.0)
                    .min_by(|a, b| {
                        let da = (a.4 - 60.0).abs();
                        let db = (b.4 - 60.0).abs();
                        da.total_cmp(&db)
                    });
                if let Some((id, label, w, _, _, _, _)) = best {
                    overrides.push(KscreenModeOverride {
                        connector: name.clone(),
                        mode_id: id.clone(),
                        label: label.clone(),
                        width: *w,
                    });
                }
            }
        }
        entries.clear();
    };

    for line in clean.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("Output:") {
            flush(&cur_output, &mut mode_entries, &mut overrides);
            let name = rest.split_whitespace().nth(1).map(str::to_string);
            cur_output = name;
            in_modes = false;
            continue;
        }
        let tokens_str = if let Some(rest) = trimmed.strip_prefix("Modes:") {
            in_modes = true;
            rest
        } else if in_modes && !trimmed.is_empty() && trimmed.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            trimmed
        } else {
            if !trimmed.is_empty() {
                in_modes = false;
            }
            continue;
        };
        for tok in tokens_str.split_whitespace() {
            let Some((id, spec_raw)) = tok.split_once(':') else { continue };
            if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
                continue;
            }
            let is_cur = spec_raw.contains('*');
            let is_pref = spec_raw.contains('!');
            let spec = spec_raw.trim_end_matches(|c| c == '*' || c == '!');
            let Some((wh, hz_s)) = spec.split_once('@') else { continue };
            let Some((w_s, h_s)) = wh.split_once('x') else { continue };
            let (Ok(w), Ok(h), Ok(hz)) = (w_s.parse::<u32>(), h_s.parse::<u32>(), hz_s.parse::<f32>()) else {
                continue;
            };
            if w > 0 && h > 0 && hz > 0.0 {
                mode_entries.push((id.to_string(), spec.to_string(), w, h, hz, is_cur, is_pref));
            }
        }
    }
    flush(&cur_output, &mut mode_entries, &mut overrides);
    overrides
}

/// Builds the `kscreen-doctor` argument list to enable and lay out `connectors` side by
/// side from left to right, applying any `mode_overrides` and marking `connectors[0]`
/// primary at `(0, 0)` so `--monitor` and `PaneSlot::monitor` indices match Gaming Mode.
pub fn build_kscreen_doctor_args_with_modes(
    connectors: &[ConnectorTarget],
    mode_overrides: &[KscreenModeOverride],
) -> Vec<String> {
    let mut args = Vec::new();
    let mut x = 0u32;
    let mut valid_idx = 0usize;
    for c in connectors {
        if !is_safe_connector_name(&c.name) || c.width == 0 || c.height == 0 {
            continue;
        }
        args.push(format!("output.{}.enable", c.name));
        let eff_w = if let Some(ov) = mode_overrides.iter().find(|m| m.connector == c.name) {
            args.push(format!("output.{}.mode.{}", c.name, ov.mode_id));
            ov.width
        } else {
            c.width
        };
        args.push(format!("output.{}.position.{x},0", c.name));
        if valid_idx == 0 {
            args.push(format!("output.{}.primary", c.name));
        }
        x = x.saturating_add(eff_w);
        valid_idx += 1;
    }
    args
}

/// Builds the `kscreen-doctor` argument list to enable and lay out `connectors` side by
/// side from left to right, marking `connectors[0]` primary at `(0, 0)` so `--monitor`
/// and `PaneSlot::monitor` indices match Gaming Mode's preview 1:1.
#[cfg(test)]
pub fn build_kscreen_doctor_args(connectors: &[ConnectorTarget]) -> Vec<String> {
    build_kscreen_doctor_args_with_modes(connectors, &[])
}

/// Builds the hidden XDG autostart `.desktop` entry that invokes `exe --resume-handoff`.
pub fn autostart_desktop_content(exe: &Path) -> String {
    let raw = exe.to_string_lossy();
    let escaped_pct = raw.replace('%', "%%");
    let needs_quote = escaped_pct.is_empty()
        || escaped_pct.chars().any(|c| {
            c.is_whitespace() || matches!(c, '"' | '\'' | '\\' | '>' | '<' | '~' | '|' | '&' | ';' | '$' | '*' | '?' | '#' | '(' | ')' | '`')
        });
    let exec_bin = if needs_quote {
        let mut out = String::with_capacity(escaped_pct.len() + 2);
        out.push('"');
        for c in escaped_pct.chars() {
            if matches!(c, '"' | '`' | '$' | '\\') {
                out.push('\\');
            }
            out.push(c);
        }
        out.push('"');
        out
    } else {
        escaped_pct
    };
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=PeerParty Multi-Display Handoff\n\
         Exec={exec_bin} --resume-handoff\n\
         Terminal=false\n\
         NoDisplay=true\n\
         X-KDE-autostart-phase=0\n"
    )
}

/// Formats `exe --resume-handoff` for a systemd `ExecStart=` directive (`%` escaped as `%%`,
/// quoted when the path contains whitespace or special characters).
pub fn systemd_exec_start(exe: &Path) -> String {
    let raw = exe.to_string_lossy();
    let escaped_pct = raw.replace('%', "%%");
    let needs_quote = escaped_pct.is_empty()
        || escaped_pct
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '"' | '\'' | '\\' | ';'));
    let exec_bin = if needs_quote {
        let mut out = String::with_capacity(escaped_pct.len() + 2);
        out.push('"');
        for c in escaped_pct.chars() {
            if matches!(c, '"' | '\\') {
                out.push('\\');
            }
            out.push(c);
        }
        out.push('"');
        out
    } else {
        escaped_pct
    };
    format!("{exec_bin} --resume-handoff")
}

/// Drop-in content that cleanly skips a Plasma desktop chrome unit while PeerParty's
/// tmpfs handoff sentinel exists (using `ConditionPathExists=!` so parent targets never fail).
pub fn appliance_dropin_content() -> String {
    format!("[Unit]\nConditionPathExists=!%t/{APPLIANCE_SENTINEL_FILENAME}\n")
}

/// Transient systemd user unit that runs `--resume-handoff` immediately after KWin starts.
///
/// Uses `Type=simple` (so `plasma-core.target` and `plasma-workspace-wayland.target` reach
/// `active` immediately instead of blocking session/shutdown services for the whole run) and
/// `KillMode=none` (so a `daemon-reload` or session teardown can never kill `--resume-handoff`
/// mid-return-to-Gaming-Mode).
pub fn appliance_service_content(exe: &Path) -> String {
    let exec = systemd_exec_start(exe);
    format!(
        "[Unit]\n\
         Description=PeerParty Multi-Display Appliance Handoff\n\
         After=plasma-kwin_wayland.service\n\
         ConditionPathExists=%t/{APPLIANCE_SENTINEL_FILENAME}\n\
         \n\
         [Service]\n\
         Type=simple\n\
         KillMode=none\n\
         ExecStart={exec}\n\
         ExecStopPost=-/bin/rm -f %t/{APPLIANCE_SENTINEL_FILENAME}\n"
    )
}

/// Installs transient tmpfs runtime drop-ins and `peerparty-handoff.service` under
/// `runtime_dir` (`$XDG_RUNTIME_DIR`). Returns the list of written paths for diagnostic
/// logging. Never writes outside `runtime_dir` and auto-clears on reboot.
pub fn install_appliance_runtime(runtime_dir: &Path, exe: &Path, extra_suppressed: &[&str]) -> Result<Vec<PathBuf>, String> {
    let mut created = Vec::new();
    let sentinel = runtime_dir.join(APPLIANCE_SENTINEL_FILENAME);
    fs::write(&sentinel, format!("pid={}\n", std::process::id()))
        .map_err(|e| format!("{}: {e}", sentinel.display()))?;
    created.push(sentinel);
    let _ = fs::remove_file(runtime_dir.join(CURTAIN_DISMISS_FILENAME));

    let sd_user = runtime_dir.join("systemd").join("user");
    fs::create_dir_all(&sd_user).map_err(|e| format!("{}: {e}", sd_user.display()))?;

    let dropin_body = appliance_dropin_content();
    for unit in APPLIANCE_SUPPRESSED_UNITS.iter().chain(extra_suppressed.iter()) {
        let dir = sd_user.join(format!("{unit}.d"));
        fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let conf = dir.join(APPLIANCE_DROPIN_NAME);
        fs::write(&conf, &dropin_body).map_err(|e| format!("{}: {e}", conf.display()))?;
        created.push(conf);
    }

    let svc = sd_user.join(APPLIANCE_SERVICE_NAME);
    fs::write(&svc, appliance_service_content(exe)).map_err(|e| format!("{}: {e}", svc.display()))?;
    created.push(svc);

    for wants in APPLIANCE_TARGET_WANTS {
        let wdir = sd_user.join(wants);
        fs::create_dir_all(&wdir).map_err(|e| format!("{}: {e}", wdir.display()))?;
        let link = wdir.join(APPLIANCE_SERVICE_NAME);
        let _ = fs::remove_file(&link);
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(format!("../{APPLIANCE_SERVICE_NAME}"), &link)
                .map_err(|e| format!("{}: {e}", link.display()))?;
        }
        #[cfg(not(unix))]
        {
            fs::write(&link, format!("../{APPLIANCE_SERVICE_NAME}\n"))
                .map_err(|e| format!("{}: {e}", link.display()))?;
        }
        created.push(link);
    }
    Ok(created)
}

/// Removes the transient `peerparty-handoff.service` and its `.wants/` links so it cannot
/// re-trigger while the handoff session is running.
pub fn remove_appliance_service(runtime_dir: &Path) {
    let sd_user = runtime_dir.join("systemd").join("user");
    for wants in APPLIANCE_TARGET_WANTS {
        let wdir = sd_user.join(wants);
        let _ = fs::remove_file(wdir.join(APPLIANCE_SERVICE_NAME));
        let _ = fs::remove_dir(&wdir);
    }
    let _ = fs::remove_file(sd_user.join(APPLIANCE_SERVICE_NAME));
}

/// Removes a legacy runtime `/dev/null` mask symlink for `plasma-kscreen-osd.service`
/// directly on disk without invoking `systemctl --user unmask` (which triggers an implicit
/// `daemon-reload` while `--resume-handoff` is exiting).
pub fn remove_legacy_kscreen_osd_mask(runtime_dir: &Path) -> bool {
    let mask = runtime_dir.join("systemd").join("user").join("plasma-kscreen-osd.service");
    if let Ok(target) = fs::read_link(&mask)
        && target == Path::new("/dev/null")
    {
        return fs::remove_file(&mask).is_ok();
    }
    false
}

/// Removes all transient Bare KWin Appliance tmpfs files under `runtime_dir` (sentinel,
/// curtain dismiss signal, unit drop-ins, and `peerparty-handoff.service`).
pub fn cleanup_appliance_runtime(runtime_dir: &Path, extra_suppressed: &[&str]) {
    let _ = fs::remove_file(runtime_dir.join(APPLIANCE_SENTINEL_FILENAME));
    let _ = fs::remove_file(runtime_dir.join(CURTAIN_DISMISS_FILENAME));
    remove_appliance_service(runtime_dir);
    let _ = remove_legacy_kscreen_osd_mask(runtime_dir);
    let sd_user = runtime_dir.join("systemd").join("user");
    for unit in APPLIANCE_SUPPRESSED_UNITS.iter().chain(extra_suppressed.iter()) {
        let dir = sd_user.join(format!("{unit}.d"));
        let _ = fs::remove_file(dir.join(APPLIANCE_DROPIN_NAME));
        let _ = fs::remove_dir(&dir);
    }
}

/// Resolves the executable path written into the autostart entry: prefers `$APPIMAGE` when
/// running as an AppImage (where `current_exe()` points into an ephemeral FUSE mount),
/// rejecting paths containing newlines.
pub fn handoff_exec_path(appimage_env: Option<&Path>, current_exe: Option<&Path>) -> Option<PathBuf> {
    let clean = |p: &Path| {
        let s = p.to_string_lossy();
        !s.is_empty() && !s.contains(['\r', '\n'])
    };
    appimage_env
        .filter(|p| (p.is_absolute() || p.to_string_lossy().starts_with('/')) && clean(p))
        .map(Path::to_path_buf)
        .or_else(|| current_exe.filter(|p| clean(p)).map(Path::to_path_buf))
}

/// Ordered list of `(program, arg)` session-switch commands to try.
///
/// Prefers `steamosctl` (SteamOS 3.8+/3.9+, which switches to the default Plasma Wayland
/// Desktop Mode instead of legacy X11) and falls back to `steamos-session-select` on older
/// SteamOS / handheld distros.
pub fn session_switch_commands(has_steamosctl: bool, has_session_select: bool, to_desktop: bool) -> Vec<(&'static str, &'static str)> {
    let mut cmds = Vec::with_capacity(2);
    if has_steamosctl {
        cmds.push(("steamosctl", if to_desktop { "switch-to-desktop-mode" } else { "switch-to-game-mode" }));
    }
    if has_session_select {
        cmds.push(("steamos-session-select", if to_desktop { "plasma" } else { "gamescope" }));
    }
    cmds
}

/// Atomically writes `ticket` to `ticket_path` and the hidden autostart entry to
/// `autostart_path`.
pub fn write_handoff_files(
    ticket: &HandoffTicket,
    ticket_path: &Path,
    autostart_path: &Path,
    exe: &Path,
) -> Result<(), String> {
    let json = serde_json::to_string_pretty(ticket).map_err(|e| format!("serialize handoff ticket: {e}"))?;
    if let Some(parent) = ticket_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    let tmp = ticket_path.with_extension(format!("json.{}.tmp", std::process::id()));
    fs::write(&tmp, &json).map_err(|e| format!("{}: {e}", tmp.display()))?;
    fs::rename(&tmp, ticket_path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("{}: {e}", ticket_path.display())
    })?;

    if let Some(parent) = autostart_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    let desktop = autostart_desktop_content(exe);
    let tmp_d = autostart_path.with_extension(format!("desktop.{}.tmp", std::process::id()));
    fs::write(&tmp_d, &desktop).map_err(|e| format!("{}: {e}", tmp_d.display()))?;
    fs::rename(&tmp_d, autostart_path).map_err(|e| {
        let _ = fs::remove_file(&tmp_d);
        format!("{}: {e}", autostart_path.display())
    })?;
    Ok(())
}

/// Atomically consumes a pending handoff ticket via PID-scoped rename so concurrent
/// `peerparty-handoff.service` and XDG autostart invocations can never double-launch.
/// ALWAYS removes `autostart_path` and any claimed ticket so a failed launch can never loop.
pub fn consume_handoff_files(ticket_path: &Path, autostart_path: &Path, now_unix: u64) -> Option<HandoffTicket> {
    let _ = fs::remove_file(autostart_path);
    let claimed = ticket_path.with_extension(format!("json.{}.claimed", std::process::id()));
    fs::rename(ticket_path, &claimed).ok()?;
    let raw = fs::read_to_string(&claimed).ok();
    let _ = fs::remove_file(&claimed);
    let text = raw?;
    let ticket: HandoffTicket = serde_json::from_str(&text).ok()?;
    ticket.is_valid_at(now_unix).then_some(ticket)
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Resolves the live ticket path (`<data_dir>/multidisplay-handoff.json`).
pub fn ticket_path() -> PathBuf {
    crate::platform::data_dir().join(TICKET_FILENAME)
}

/// Resolves the user's XDG autostart file (`~/.config/autostart/peerparty-handoff.desktop`).
pub fn autostart_path() -> Option<PathBuf> {
    super::xdg_dir("XDG_CONFIG_HOME", ".config").map(|c| c.join("autostart").join(AUTOSTART_FILENAME))
}

/// Resolves the user's tmpfs runtime directory (`$XDG_RUNTIME_DIR`, or `/run/user/<euid>`).
#[cfg(unix)]
pub fn runtime_dir() -> Option<PathBuf> {
    if let Some(v) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(v));
    }
    let uid = unsafe { libc::geteuid() };
    let p = PathBuf::from(format!("/run/user/{uid}"));
    p.is_dir().then_some(p)
}

/// Signals the parent `--resume-handoff` process to dismiss its native Wayland Launching
/// Curtain now that the session compositor has presented Frame 0. No-op outside an active
/// SteamOS multi-display appliance handoff.
pub fn signal_curtain_dismiss() {
    #[cfg(unix)]
    if let Some(rt) = runtime_dir()
        && rt.join(APPLIANCE_SENTINEL_FILENAME).exists()
    {
        let dismiss = rt.join(CURTAIN_DISMISS_FILENAME);
        if fs::write(&dismiss, b"ready\n").is_ok() {
            crate::launch::shell_note(&format!("curtain: signaled session-ready ({})", dismiss.display()));
        }
    }
}

/// Searches `$PATH` and standard SteamOS paths for an executable named `name`.
#[cfg(unix)]
fn find_executable(name: &str) -> Option<PathBuf> {
    for dir in ["/usr/bin", "/usr/local/bin", "/bin"] {
        let p = Path::new(dir).join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let p = dir.join(name);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

/// Returns true when this SteamOS/handheld installation has `steamosctl` or
/// `steamos-session-select` available for passwordless Gaming Mode <-> Plasma handoff.
pub fn can_handoff_to_plasma() -> bool {
    #[cfg(unix)]
    {
        find_executable("steamosctl").is_some() || find_executable("steamos-session-select").is_some()
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// Logs a handoff diagnostic line to both stderr and `peerparty-shell-*.log`.
#[cfg(unix)]
fn handoff_log(msg: &str) {
    eprintln!("peerparty: {msg}");
    crate::launch::shell_note(msg);
}

/// Runs `systemctl --user daemon-reload` and logs its exit status so `systemd --user`
/// picks up (or unloads) tmpfs runtime drop-ins, `peerparty-handoff.service`, and XDG
/// autostart entries while staying alive across Gaming Mode <-> Plasma transitions.
#[cfg(unix)]
fn reload_systemd_user(context: &str) {
    let Some(systemctl) = find_executable("systemctl") else {
        handoff_log(&format!("handoff[{context}]: systemctl not found; skipped daemon-reload"));
        return;
    };
    match std::process::Command::new(&systemctl)
        .args(["--user", "daemon-reload"])
        .stdin(std::process::Stdio::null())
        .output()
    {
        Ok(out) => {
            let err = String::from_utf8_lossy(&out.stderr);
            let detail = err.trim();
            if detail.is_empty() {
                handoff_log(&format!("handoff[{context}]: systemctl --user daemon-reload -> {}", out.status));
            } else {
                handoff_log(&format!("handoff[{context}]: systemctl --user daemon-reload -> {} ({detail})", out.status));
            }
        }
        Err(e) => handoff_log(&format!("handoff[{context}]: systemctl --user daemon-reload error: {e}")),
    }
}

/// Logs `systemctl --user is-active` states for key Plasma/Steam units for field diagnostics.
#[cfg(unix)]
fn log_systemd_unit_states(context: &str, units: &[&str]) {
    let Some(systemctl) = find_executable("systemctl") else { return };
    let mut parts = Vec::with_capacity(units.len());
    for &unit in units {
        let state = std::process::Command::new(&systemctl)
            .args(["--user", "is-active", unit])
            .stdin(std::process::Stdio::null())
            .output()
            .map(|o| {
                let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
                if s.is_empty() { format!("exit({})", o.status) } else { s }
            })
            .unwrap_or_else(|_| "err".into());
        parts.push(format!("{unit}={state}"));
    }
    handoff_log(&format!("handoff[{context}]: units: {}", parts.join(", ")));
}

#[cfg(unix)]
fn restore_plasmashell_fallback() {
    reload_systemd_user("restore-desktop");
    let Some(systemctl) = find_executable("systemctl") else { return };
    handoff_log("handoff: restoring plasma-plasmashell.service so desktop stays usable");
    match std::process::Command::new(&systemctl)
        .args(["--user", "start", "plasma-plasmashell.service"])
        .stdin(std::process::Stdio::null())
        .output()
    {
        Ok(out) => {
            let err = String::from_utf8_lossy(&out.stderr);
            handoff_log(&format!(
                "handoff: start plasma-plasmashell.service -> {} (stderr={:?})",
                out.status,
                err.trim()
            ));
        }
        Err(e) => handoff_log(&format!("handoff: start plasma-plasmashell.service error: {e}")),
    }
}

/// Fallback Plasma logout via KDE's `org.kde.Shutdown` D-Bus service (or `loginctl
/// terminate-session`) when `steamosctl switch-to-game-mode` returns 0 without tearing
/// down KWin (e.g. when `plasmashell` was suppressed during Bare KWin Appliance mode).
#[cfg(unix)]
fn kde_logout_fallback() {
    for (prog, args) in [
        ("qdbus6", &["org.kde.Shutdown", "/Shutdown", "logout"][..]),
        ("qdbus", &["org.kde.Shutdown", "/Shutdown", "org.kde.Shutdown.logout"][..]),
    ] {
        let Some(bin) = find_executable(prog) else { continue };
        handoff_log(&format!("handoff: trying KDE logout fallback: {prog} {}", args.join(" ")));
        match std::process::Command::new(&bin)
            .args(args)
            .stdin(std::process::Stdio::null())
            .output()
        {
            Ok(out) => {
                let stdout = String::from_utf8_lossy(&out.stdout);
                let stderr = String::from_utf8_lossy(&out.stderr);
                handoff_log(&format!(
                    "handoff: {prog} -> {} (stdout={:?}, stderr={:?})",
                    out.status,
                    stdout.trim(),
                    stderr.trim()
                ));
                if out.status.success() {
                    return;
                }
            }
            Err(e) => handoff_log(&format!("handoff: {prog} spawn error: {e}")),
        }
    }
    if let Some(loginctl) = find_executable("loginctl") {
        let session_id = std::env::var("XDG_SESSION_ID")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let uid = unsafe { libc::geteuid() }.to_string();
                let out = std::process::Command::new(&loginctl)
                    .args(["show-user", &uid, "-p", "Display", "--value"])
                    .stdin(std::process::Stdio::null())
                    .output()
                    .ok()?;
                if !out.status.success() {
                    return None;
                }
                let id = String::from_utf8_lossy(&out.stdout).trim().to_string();
                (!id.is_empty()).then_some(id)
            });
        if let Some(session_id) = session_id {
            handoff_log(&format!("handoff: trying loginctl terminate-session {session_id}"));
            match std::process::Command::new(&loginctl)
                .args(["terminate-session", &session_id])
                .stdin(std::process::Stdio::null())
                .output()
            {
                Ok(out) => {
                    let stderr = String::from_utf8_lossy(&out.stderr);
                    handoff_log(&format!(
                        "handoff: loginctl terminate-session -> {} (stderr={:?})",
                        out.status,
                        stderr.trim()
                    ));
                }
                Err(e) => handoff_log(&format!("handoff: loginctl terminate-session error: {e}")),
            }
        }
    }
}

/// Executes the preferred SteamOS session switcher (`steamosctl` first, falling back to
/// `steamos-session-select`).
#[cfg(unix)]
fn switch_session(to_desktop: bool) -> Result<(), String> {
    let steamosctl = find_executable("steamosctl");
    let session_select = find_executable("steamos-session-select");
    let cmds = session_switch_commands(steamosctl.is_some(), session_select.is_some(), to_desktop);
    if cmds.is_empty() {
        return Err("neither steamosctl nor steamos-session-select found".into());
    }
    let mut last_err = String::new();
    for (prog, arg) in cmds {
        let Some(bin) = (if prog == "steamosctl" { steamosctl.as_ref() } else { session_select.as_ref() }) else {
            continue;
        };
        handoff_log(&format!("handoff: running {prog} {arg}"));
        match std::process::Command::new(bin)
            .arg(arg)
            .stdin(std::process::Stdio::null())
            .output()
        {
            Ok(out) if out.status.success() => {
                let stdout = String::from_utf8_lossy(&out.stdout);
                let stderr = String::from_utf8_lossy(&out.stderr);
                handoff_log(&format!(
                    "handoff: {prog} {arg} -> {} (stdout={:?}, stderr={:?})",
                    out.status,
                    stdout.trim(),
                    stderr.trim()
                ));
                return Ok(());
            }
            Ok(out) => {
                let stdout = String::from_utf8_lossy(&out.stdout);
                let err = String::from_utf8_lossy(&out.stderr);
                let detail = err.trim();
                last_err = if detail.is_empty() {
                    format!("{prog} {arg} exited with {} (stdout={:?})", out.status, stdout.trim())
                } else {
                    format!("{prog} {arg} exited with {}: {detail}", out.status)
                };
                handoff_log(&format!("handoff: {last_err}"));
            }
            Err(e) => {
                last_err = format!("{prog} {arg} failed: {e}");
                handoff_log(&format!("handoff: {last_err}"));
            }
        }
    }
    Err(last_err)
}

/// Initiates a seamless Gaming Mode -> Plasma multi-display handoff: writes the one-shot
/// ticket + autostart hook + tmpfs Bare KWin Appliance drop-ins/unit, reloads `systemd --user`,
/// then switches to Desktop Mode (`steamosctl switch-to-desktop-mode`, falling back to
/// `steamos-session-select plasma`).
#[cfg(unix)]
pub fn initiate_handoff(game_name: &str, args: Vec<String>, requires_steam_client: bool) -> Result<(), String> {
    if !can_handoff_to_plasma() {
        return Err("neither steamosctl nor steamos-session-select found".into());
    }
    let drm = super::display::connected_drm_displays();
    if drm.len() < 2 {
        return Err(format!("expected >= 2 physically connected displays, found {}", drm.len()));
    }
    let connectors: Vec<ConnectorTarget> = drm.iter().map(ConnectorTarget::from).collect();
    let appimage = std::env::var_os("APPIMAGE").map(PathBuf::from).filter(|p| p.is_file());
    let cur_exe = std::env::current_exe().ok();
    let exe = handoff_exec_path(appimage.as_deref(), cur_exe.as_deref())
        .ok_or_else(|| "could not resolve PeerParty executable path".to_string())?;
    let t_path = ticket_path();
    let a_path = autostart_path().ok_or_else(|| "HOME / XDG_CONFIG_HOME is not set".to_string())?;
    let ticket = HandoffTicket::new_with_steam(game_name.to_string(), args, connectors, now_unix_secs(), requires_steam_client);
    write_handoff_files(&ticket, &t_path, &a_path, &exe)?;
    if requires_steam_client {
        // Ensure PeerParty's Non-Steam shortcut has AllowDesktopConfig=0 on disk BEFORE
        // Desktop Steam loads shortcuts.vdf so steam://rungameid/ engages Gamepad mode.
        let _ = crate::steamos::ensure_peerparty_gamepad_shortcut();
    }
    let extra_sup = extra_suppressed_units(requires_steam_client);
    let rt_dir = runtime_dir();
    if let Some(rt) = rt_dir.as_deref() {
        match install_appliance_runtime(rt, &exe, extra_sup) {
            Ok(paths) => {
                // Remove the XDG autostart `.desktop` entry when `peerparty-handoff.service`
                // is installed so KDE autostart cannot spawn a duplicate `--resume-handoff`
                // process seconds later while the appliance session is already running.
                let _ = fs::remove_file(&a_path);
                let list: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
                handoff_log(&format!(
                    "handoff: installed Bare KWin Appliance tmpfs files (requires_steam={requires_steam_client}, count={}): {}",
                    list.len(),
                    list.join(", ")
                ));
            }
            Err(e) => {
                handoff_log(&format!("handoff: tmpfs appliance setup failed ({e}); continuing with XDG autostart fallback"));
            }
        }
    } else {
        handoff_log("handoff: XDG_RUNTIME_DIR unavailable; continuing with XDG autostart fallback");
    }
    reload_systemd_user("initiate");

    handoff_log(&format!(
        "handoff: switching to multi-display session for {:?} across {} displays (requires_steam={requires_steam_client}, exe={})",
        ticket.game_name,
        ticket.connectors.len(),
        exe.display()
    ));
    if let Err(e) = switch_session(true) {
        let _ = fs::remove_file(&a_path);
        let _ = fs::remove_file(&t_path);
        if let Some(rt) = rt_dir.as_deref() {
            cleanup_appliance_runtime(rt, extra_sup);
        }
        reload_systemd_user("initiate-rollback");
        return Err(e);
    }
    Ok(())
}

/// Reads `/proc/<pid>/stat` and returns the process `starttime` ticks when `pid` is live
/// (rejecting zombie `Z` and dead `X` states so PID-polling cannot hang or match a reused PID).
#[cfg(target_os = "linux")]
fn proc_live_start_time(pid: u32) -> Option<u64> {
    let raw = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rparen = raw.rfind(')')?;
    let mut fields = raw[rparen + 1..].split_whitespace();
    let state = fields.next()?;
    if matches!(state, "Z" | "X" | "x") {
        return None;
    }
    // Field 3 (state) was index 0 above; field 22 (starttime) is index 19.
    fields.nth(18)?.parse::<u64>().ok()
}

#[cfg(all(unix, not(target_os = "linux")))]
fn proc_live_start_time(pid: u32) -> Option<u64> {
    PathBuf::from(format!("/proc/{pid}")).exists().then_some(1)
}

#[cfg(target_os = "linux")]
fn fifo_has_reader(path: &Path) -> bool {
    use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};
    let Ok(meta) = fs::metadata(path) else { return false };
    if !meta.file_type().is_fifo() {
        return false;
    }
    // Opening a FIFO with O_WRONLY | O_NONBLOCK succeeds iff a live reader currently has
    // it open, and fails immediately with ENXIO when the FIFO is stale on disk.
    fs::OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .is_ok()
}

#[cfg(target_os = "linux")]
fn steam_ipc_pipe_ready() -> bool {
    let Some(home) = super::home() else {
        return false;
    };
    fifo_has_reader(&home.join(".steam/steam.pipe"))
        || fifo_has_reader(&home.join(".local/share/Steam/steam.pipe"))
}

/// Returns true when a NUL-separated `/proc/<pid>/cmdline` belongs to Gaming Mode
/// Steam (`-gamepadui`, `-tenfoot`, or `-steamos3`).
#[cfg(any(target_os = "linux", test))]
fn cmdline_is_gamepadui(cmdline: &[u8]) -> bool {
    cmdline.split(|&b| b == 0).any(|arg| {
        matches!(arg, b"-gamepadui" | b"-tenfoot" | b"-steamos3")
    })
}

/// Returns true for short-lived `/usr/bin/steam` CLI wrappers (`-ifrunning`, `-shutdown`)
/// whose `/proc/<pid>/comm` is also `"steam"` but which are not a running Desktop Steam
/// client.
#[cfg(any(target_os = "linux", test))]
fn cmdline_is_transient_steam(cmdline: &[u8]) -> bool {
    cmdline
        .split(|&b| b == 0)
        .any(|arg| matches!(arg, b"-ifrunning" | b"-shutdown"))
}

/// Inspects live (non-zombie) main `steam` processes on Linux and distinguishes a
/// Desktop Steam client from a Gaming Mode (`-gamepadui`) Steam client that may still
/// be shutting down right after `steamosctl switch-to-desktop-mode`. Lingering
/// `steamwebhelper` children and transient `-ifrunning`/`-shutdown` wrappers are ignored
/// because `steam -ifrunning` cannot talk to them.
#[cfg(target_os = "linux")]
fn detect_steam_state() -> (bool, bool) {
    let mut desktop_running = false;
    let mut gamepadui_running = false;
    let Ok(rd) = fs::read_dir("/proc") else {
        return (false, false);
    };
    for entry in rd.flatten() {
        let name = entry.file_name();
        let s = name.to_string_lossy();
        if !s.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(pid) = s.parse::<u32>() else { continue };
        let Ok(comm) = fs::read_to_string(entry.path().join("comm")) else { continue };
        if comm.trim() != "steam" {
            continue;
        }
        if proc_live_start_time(pid).is_none() {
            continue;
        }
        let cmdline = fs::read(entry.path().join("cmdline")).unwrap_or_default();
        if cmdline_is_transient_steam(&cmdline) {
            continue;
        }
        if cmdline_is_gamepadui(&cmdline) {
            gamepadui_running = true;
        } else {
            desktop_running = true;
        }
    }
    (desktop_running, gamepadui_running)
}

#[cfg(target_os = "linux")]
fn spawn_steam_silent(steam_bin: &Path, uri: Option<&str>) -> std::io::Result<()> {
    use std::process::{Command, Stdio};
    let mut cmd = Command::new(steam_bin);
    cmd.args(["-silent", "-nochatui", "-nofriendsui"]);
    if let Some(u) = uri {
        cmd.arg(u);
    }
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
    Ok(())
}

/// Ensures Desktop Steam is running with a live IPC pipe before falling back to direct
/// launch for a game that requires `SteamAPI_Init`.
#[cfg(target_os = "linux")]
fn ensure_steam_client_ready_for_direct_launch() {
    use std::time::{Duration, Instant};

    let mut pipe_ready = steam_ipc_pipe_ready();
    if pipe_ready {
        return;
    }
    let mut spawned = false;
    let wait = Instant::now();
    let mut last_minimize = wait;
    while !pipe_ready && wait.elapsed() < Duration::from_secs(15) {
        if !spawned && !detect_steam_state().0 {
            spawned = true;
            if let Some(steam_bin) = find_executable("steam") {
                handoff_log(&format!(
                    "handoff: direct launch requires Steam; starting `{} -silent -nochatui -nofriendsui`",
                    steam_bin.display()
                ));
                if let Err(e) = spawn_steam_silent(&steam_bin, None) {
                    handoff_log(&format!("handoff: failed starting Steam for direct launch: {e}"));
                    break;
                }
            } else {
                break;
            }
        }
        if last_minimize.elapsed() >= Duration::from_millis(500) {
            last_minimize = Instant::now();
            crate::host::minimize_steam_windows();
        }
        std::thread::sleep(Duration::from_millis(150));
        pipe_ready = steam_ipc_pipe_ready();
    }
    handoff_log(&format!(
        "handoff: direct-launch Steam readiness pipe_ready={pipe_ready} (waited {}ms)",
        wait.elapsed().as_millis()
    ));
}

/// Attempts to launch a Steam-store handoff session through Steam's Non-Steam PeerParty
/// shortcut (`steam -silent steam://rungameid/<id>` on cold start or `steam -ifrunning
/// steam://rungameid/<id>` when already running) so Steam Input automatically switches
/// the Steam Deck controller from Desktop Config into Gamepad Action Set without manual
/// Hold-Menu toggling. Sends the URI strictly once so Steam never queues duplicates that
/// trigger a focus-stealing "Game already running" modal on Monitor 0. Returns `Some(true)`
/// once the Steam-launched session finishes, or `None` if unavailable/timed out so the
/// caller falls back cleanly to direct launch.
#[cfg(unix)]
fn try_launch_via_steam_rungameid(args: &[String], rt_dir: Option<&Path>) -> Option<bool> {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let rungameid = crate::steamos::ensure_peerparty_gamepad_shortcut()?;
    let steam_bin = find_executable("steam")?;

    let exec_path = crate::platform::data_dir().join(HANDOFF_EXEC_FILENAME);
    let pid_path = rt_dir
        .map(|rt| rt.join(STEAM_SESSION_PID_FILENAME))
        .unwrap_or_else(|| PathBuf::from(format!("/tmp/{STEAM_SESSION_PID_FILENAME}")));
    let _ = fs::remove_file(&pid_path);
    let payload = HandoffExec {
        created_unix: now_unix_secs(),
        ttl_secs: 60,
        args: args.to_vec(),
        pid_file: Some(pid_path.to_string_lossy().into_owned()),
    };
    if let Err(e) = write_handoff_exec(&payload, &exec_path) {
        handoff_log(&format!("handoff: failed writing {}: {e}", exec_path.display()));
        return None;
    }

    let uri = format!("steam://rungameid/{rungameid}");

    // `app-steam@autostart.service` is suppressed in tmpfs so KDE never opens a visible
    // Steam window.
    // - Cold start (Steam not running): launch `steam -silent -nochatui -nofriendsui <uri>`
    //   ONCE immediately so Steam boots minimized to tray and runs the shortcut once login
    //   completes.
    // - Already running: wait up to 6s for Steam's IPC pipe (`steam.pipe`) to exist, then
    //   invoke `steam -ifrunning <uri>` ONCE. Never loop `-ifrunning` while Steam is still
    //   logging in: Steam queues every write to `steam.pipe` and fires "Game already
    //   running" popups that steal focus and raise Steam over Monitor 0.
    #[cfg(target_os = "linux")]
    let spawn_cold_steam = || -> Result<(), std::io::Error> {
        handoff_log(&format!(
            "handoff: Steam not running; starting `{} -silent -nochatui -nofriendsui {uri}`",
            steam_bin.display()
        ));
        Command::new(&steam_bin)
            .args(["-silent", "-nochatui", "-nofriendsui", &uri])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(|_| ())
    };

    let mut launched_steam = false;
    #[cfg(target_os = "linux")]
    {
        // Right after `steamosctl switch-to-desktop-mode`, Gaming Mode's `-gamepadui`
        // Steam client can still be shutting down for a few seconds. Wait for it to exit
        // before deciding whether Desktop Steam is already running so we never send
        // `-ifrunning` into a dying Gaming Mode Steam process.
        let (mut desktop_running, mut gamepadui_running) = detect_steam_state();
        if gamepadui_running && !desktop_running {
            let shutdown_wait = Instant::now();
            while gamepadui_running && !desktop_running && shutdown_wait.elapsed() < Duration::from_secs(8) {
                std::thread::sleep(Duration::from_millis(150));
                let state = detect_steam_state();
                desktop_running = state.0;
                gamepadui_running = state.1;
            }
            handoff_log(&format!(
                "handoff: Gaming Mode Steam still shutting down; waited {}ms (exited={}, desktop_running={})",
                shutdown_wait.elapsed().as_millis(),
                !gamepadui_running,
                desktop_running,
            ));
        }

        if desktop_running {
            let pipe_wait = Instant::now();
            let mut pipe_ready = steam_ipc_pipe_ready();
            while !pipe_ready && desktop_running && pipe_wait.elapsed() < Duration::from_secs(6) {
                std::thread::sleep(Duration::from_millis(150));
                desktop_running = detect_steam_state().0;
                if desktop_running {
                    pipe_ready = steam_ipc_pipe_ready();
                }
            }
            if desktop_running && pipe_ready {
                handoff_log(&format!(
                    "handoff: Steam already running (pipe_ready=true, waited {}ms); invoking {} -ifrunning {uri}",
                    pipe_wait.elapsed().as_millis(),
                    steam_bin.display()
                ));
            } else {
                handoff_log(&format!(
                    "handoff: Desktop Steam has no live IPC pipe (desktop_running={desktop_running}, pipe_ready={pipe_ready}, waited {}ms); falling back to cold start",
                    pipe_wait.elapsed().as_millis(),
                ));
                desktop_running = false;
            }
        }

        if !desktop_running {
            match spawn_cold_steam() {
                Ok(()) => launched_steam = true,
                Err(e) => {
                    handoff_log(&format!("handoff: failed spawning steam -silent: {e}"));
                    let _ = fs::remove_file(&exec_path);
                    return None;
                }
            }
        }
    }

    if !launched_steam {
        match Command::new(&steam_bin)
            .args(["-ifrunning", &uri])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(_) => {}
            Err(e) => {
                handoff_log(&format!("handoff: failed spawning steam -ifrunning: {e}"));
                let _ = fs::remove_file(&exec_path);
                return None;
            }
        }
    }

    let read_pid = || -> Option<u32> {
        let raw = fs::read_to_string(&pid_path).ok()?;
        let pid = raw.trim().parse::<u32>().ok()?;
        (pid > 1).then_some(pid)
    };

    // Cold-starting Desktop Steam (`steam -silent <uri>`) typically takes 8-12s to finish
    // login and launch PeerParty; wait up to 20s without re-sending the URI, and iconify
    // any Steam X11 splash/main window that tries to map behind the loading curtain.
    let mut wait_start = Instant::now();
    let mut last_minimize = wait_start;
    let timeout = Duration::from_secs(20);
    let mut launched_pid: Option<u32> = None;
    while wait_start.elapsed() < timeout {
        if let Some(pid) = read_pid() {
            launched_pid = Some(pid);
            break;
        }
        #[cfg(target_os = "linux")]
        if !launched_steam && !detect_steam_state().0 {
            // The Steam process we saw at t=0 was exiting and just vanished, so
            // `-ifrunning` went nowhere. Cold-start Desktop Steam once and give it a
            // fresh 20s boot window.
            handoff_log("handoff: Steam exited while waiting on -ifrunning; recovering with cold start");
            match spawn_cold_steam() {
                Ok(()) => {
                    launched_steam = true;
                    wait_start = Instant::now();
                }
                Err(e) => {
                    handoff_log(&format!("handoff: failed recovering with steam -silent: {e}"));
                    break;
                }
            }
        }
        if last_minimize.elapsed() >= Duration::from_millis(500) {
            last_minimize = Instant::now();
            crate::host::minimize_steam_windows();
        }
        std::thread::sleep(Duration::from_millis(120));
    }

    if launched_pid.is_none() {
        // Atomically reclaim exec_path before deciding to fall back. If rename fails, the
        // Steam-launched PeerParty process already claimed it right around the timeout —
        // grant a 2s grace window for it to write pid_path so we never double-launch.
        let cancel_path = exec_path.with_extension(format!("json.{}.cancel", std::process::id()));
        let reclaimed = fs::rename(&exec_path, &cancel_path).is_ok();
        let _ = fs::remove_file(&cancel_path);
        if !reclaimed {
            handoff_log("handoff: handoff-exec.json already claimed at timeout; waiting 2s grace for session pid");
            let grace = Instant::now();
            while grace.elapsed() < Duration::from_secs(2) {
                if let Some(pid) = read_pid() {
                    launched_pid = Some(pid);
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }

    let Some(child_pid) = launched_pid else {
        let _ = fs::remove_file(&exec_path);
        let _ = fs::remove_file(&pid_path);
        handoff_log(&format!(
            "handoff: {uri} did not launch session within {}ms; falling back to direct launch",
            timeout.as_millis()
        ));
        return None;
    };

    handoff_log(&format!(
        "handoff: {uri} launched session pid={child_pid} in {}ms (automatic Gamepad mode)",
        wait_start.elapsed().as_millis()
    ));
    if let Some(initial_start) = proc_live_start_time(child_pid) {
        while proc_live_start_time(child_pid) == Some(initial_start) {
            std::thread::sleep(Duration::from_millis(250));
        }
    }
    let _ = fs::remove_file(&pid_path);
    handoff_log(&format!("handoff: Steam-launched session pid={child_pid} exited"));
    Some(true)
}

/// Parses the owner PID from an active `peerparty-handoff.active` sentinel marked
/// `phase=running` (returns `None` for pending or unowned sentinels).
pub fn parse_running_sentinel_pid(content: &str) -> Option<u32> {
    let mut running = false;
    let mut pid: Option<u32> = None;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed == "phase=running" {
            running = true;
        } else if let Some(rest) = trimmed.strip_prefix("pid=")
            && let Ok(p) = rest.trim().parse::<u32>()
            && p > 1
        {
            pid = Some(p);
        }
    }
    running.then_some(pid).flatten()
}

/// Entrypoint for `peerparty --resume-handoff` invoked by `peerparty-handoff.service`
/// (or Plasma XDG autostart fallback):
/// 1. Immediately deletes the autostart entry, transient service, and consumes the ticket.
/// 2. Immediately raises the native Wayland Launching Curtain over every output.
/// 3. Extends all requested physical displays via `kscreen-doctor` behind the curtain.
/// 4. Runs the split-screen session with `PEERPARTY_COUCH=1` (curtain dismisses once Frame 0 paints).
/// 5. Cleans up tmpfs Bare KWin Appliance drop-ins and returns seamlessly to Gaming Mode.
#[cfg(unix)]
pub fn run_resume_handoff() -> std::process::ExitCode {
    use std::process::{Command, ExitCode, Stdio};
    use std::time::{Duration, Instant};

    let rt_dir = runtime_dir();
    let t_path = ticket_path();
    let a_path = autostart_path().unwrap_or_else(|| PathBuf::from("/tmp/peerparty-handoff.desktop"));
    let Some(ticket) = consume_handoff_files(&t_path, &a_path, now_unix_secs()) else {
        if let Some(rt) = rt_dir.as_deref() {
            let sentinel = rt.join(APPLIANCE_SENTINEL_FILENAME);
            if let Ok(content) = fs::read_to_string(&sentinel) {
                if let Some(owner_pid) = parse_running_sentinel_pid(&content)
                    && owner_pid != std::process::id()
                    && proc_live_start_time(owner_pid).is_some()
                {
                    handoff_log(&format!(
                        "handoff: duplicate --resume-handoff detected while owner pid={owner_pid} is active; exiting without touching appliance"
                    ));
                    return ExitCode::SUCCESS;
                }
                handoff_log("handoff: no valid pending multi-display handoff ticket with stale sentinel; restoring desktop");
                cleanup_appliance_runtime(rt, &[STEAM_AUTOSTART_UNIT]);
                restore_plasmashell_fallback();
                return ExitCode::SUCCESS;
            }
        }
        handoff_log("handoff: no valid pending multi-display handoff ticket; exiting");
        return ExitCode::SUCCESS;
    };
    if let Some(rt) = rt_dir.as_deref() {
        let _ = fs::write(
            rt.join(APPLIANCE_SENTINEL_FILENAME),
            format!("phase=running\npid={}\n", std::process::id()),
        );
        let _ = fs::remove_file(rt.join(CURTAIN_DISMISS_FILENAME));
    }

    // Re-apply AllowDesktopConfig=0 early on Plasma startup (before Desktop Steam finishes
    // loading shortcuts.vdf) in case Gaming Mode Steam flushed stale state on shutdown.
    if ticket.requires_steam_client {
        let _ = crate::steamos::ensure_peerparty_gamepad_shortcut();
    }

    // RAII guard: removes tmpfs Bare KWin Appliance sentinel/drop-ins/unit files on every
    // exit path WITHOUT running `systemctl --user daemon-reload` or `unmask` (which would
    // cause systemd to abort this unit's cgroup before `switch_session(false)` can execute).
    // Removing `peerparty-handoff.active` immediately unblocks `ConditionPathExists=!` units.
    struct ApplianceGuard(Option<PathBuf>);
    impl Drop for ApplianceGuard {
        fn drop(&mut self) {
            if let Some(rt) = self.0.as_deref() {
                cleanup_appliance_runtime(rt, &[STEAM_AUTOSTART_UNIT]);
                let _ = fs::remove_file(rt.join(STEAM_SESSION_PID_FILENAME));
            }
            let _ = fs::remove_file(crate::platform::data_dir().join(HANDOFF_EXEC_FILENAME));
            handoff_log("handoff: cleaned up tmpfs appliance files (sentinel/drop-ins/service removed)");
        }
    }
    let appliance_guard = ApplianceGuard(rt_dir.clone());

    let xdg_desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    let session_type = std::env::var("XDG_SESSION_TYPE").unwrap_or_default();
    let wl_disp = std::env::var("WAYLAND_DISPLAY").unwrap_or_default();
    let x_disp = std::env::var("DISPLAY").unwrap_or_default();
    let gs_disp = std::env::var("GAMESCOPE_WAYLAND_DISPLAY").unwrap_or_default();
    let in_gs = super::display::in_gamescope();
    handoff_log(&format!(
        "handoff: resuming {:?} (desktop={xdg_desktop:?} session={session_type:?} wl={wl_disp:?} x11={x_disp:?} gs_env={gs_disp:?} in_gs={in_gs})",
        ticket.game_name
    ));
    log_systemd_unit_states(
        "resume",
        &[
            "plasma-kwin_wayland.service",
            "plasma-plasmashell.service",
            "plasma-ksplash.service",
            "plasma-kscreen-osd.service",
            "app-steam@autostart.service",
        ],
    );

    if in_gs {
        handoff_log("handoff: still inside Gamescope; aborting handoff to avoid loop");
        return ExitCode::SUCCESS;
    }

    // Remove any stale Gamescope env var inherited from systemd --user before running
    // display probes, kscreen-doctor, or the child session (single-threaded here).
    unsafe { std::env::remove_var("GAMESCOPE_WAYLAND_DISPLAY") };

    // If launched right after KWin before WAYLAND_DISPLAY / DISPLAY was exported into our
    // unit environment, probe live Wayland and X11 sockets independently and export both so
    // the curtain, kscreen-doctor, enumerate_monitors(), XWayland focus checks, and Proton/Wine
    // games all inherit valid display sockets.
    let mut have_wl = !wl_disp.is_empty();
    let mut have_x11 = !x_disp.is_empty();
    if !have_wl || !have_x11 {
        let wait_start = Instant::now();
        let mut wl_found_at: Option<Instant> = have_wl.then(Instant::now);
        while wait_start.elapsed() < Duration::from_secs(6) && (!have_wl || !have_x11) {
            if !have_wl {
                let found_wl = rt_dir.as_deref().and_then(|dir| {
                    fs::read_dir(dir).ok()?.flatten().find_map(|e| {
                        let name = e.file_name().to_string_lossy().into_owned();
                        (name.starts_with("wayland-")
                            && !name.ends_with(".lock")
                            && std::os::unix::net::UnixStream::connect(e.path()).is_ok())
                        .then_some(name)
                    })
                });
                if let Some(wl) = found_wl {
                    handoff_log(&format!("handoff: discovered live Wayland socket {wl:?} in {}ms", wait_start.elapsed().as_millis()));
                    unsafe { std::env::set_var("WAYLAND_DISPLAY", &wl) };
                    have_wl = true;
                    wl_found_at = Some(Instant::now());
                }
            }
            if !have_x11 {
                let found_x11 = fs::read_dir("/tmp/.X11-unix").ok().and_then(|rd| {
                    rd.flatten().find_map(|e| {
                        let name = e.file_name().to_string_lossy().into_owned();
                        let num = name.strip_prefix('X')?;
                        (!num.is_empty()
                            && num.bytes().all(|b| b.is_ascii_digit())
                            && std::os::unix::net::UnixStream::connect(e.path()).is_ok())
                        .then(|| format!(":{num}"))
                    })
                });
                if let Some(x11) = found_x11 {
                    handoff_log(&format!("handoff: discovered live X11 display {x11:?} in {}ms", wait_start.elapsed().as_millis()));
                    unsafe { std::env::set_var("DISPLAY", &x11) };
                    have_x11 = true;
                }
            }
            if have_wl && have_x11 {
                break;
            }
            if let Some(t_wl) = wl_found_at
                && t_wl.elapsed() >= Duration::from_secs(2)
            {
                handoff_log("handoff: Wayland ready without X11 socket after 2s; proceeding");
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    // Raise the native Wayland Launching Curtain IMMEDIATELY before kscreen-doctor touches
    // outputs so the screen stays dark and branded from frame 0 through mode-setting.
    let dismiss_path = rt_dir.as_deref().map(|rt| rt.join(CURTAIN_DISMISS_FILENAME));
    let mut launch_curtain = crate::host::wayland_curtain::WaylandCurtain::start(
        dismiss_path,
        Duration::from_secs(35),
        "launch",
    );
    handoff_log(&format!("handoff: launch curtain active={}", launch_curtain.is_some()));

    // Automatically enable and extend the physical connectors behind the curtain so the
    // user never has to open KDE Display Configuration. When an external 4K+ TV defaults
    // to <=30 Hz (common on USB-C HDMI 1.4 docks), switch it to 1920x1080@60Hz to halve
    // display scanout latency (33 ms -> 16.6 ms).
    if let Some(kscreen) = find_executable("kscreen-doctor") {
        let mode_overrides = Command::new(&kscreen)
            .arg("-o")
            .stdin(Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| {
                let text = String::from_utf8_lossy(&o.stdout);
                select_preferred_60hz_modes(&text, &ticket.connectors)
            })
            .unwrap_or_default();
        for ov in &mode_overrides {
            handoff_log(&format!(
                "handoff: upgrading 30Hz external display {} to {} (mode id {}) for lower scanout latency",
                ov.connector, ov.label, ov.mode_id
            ));
        }
        let kscreen_args = build_kscreen_doctor_args_with_modes(&ticket.connectors, &mode_overrides);
        if !kscreen_args.is_empty() {
            handoff_log(&format!("handoff: applying display layout via kscreen-doctor: {}", kscreen_args.join(" ")));
            let run_kscreen = |attempt: u8| {
                let t0 = Instant::now();
                let res = Command::new(&kscreen)
                    .args(&kscreen_args)
                    .stdin(Stdio::null())
                    .output();
                match &res {
                    Ok(out) => {
                        let stdout = String::from_utf8_lossy(&out.stdout);
                        let stderr = String::from_utf8_lossy(&out.stderr);
                        handoff_log(&format!(
                            "handoff: kscreen-doctor attempt {attempt} -> {} in {}ms (stdout={:?}, stderr={:?})",
                            out.status,
                            t0.elapsed().as_millis(),
                            stdout.trim(),
                            stderr.trim(),
                        ));
                    }
                    Err(e) => {
                        handoff_log(&format!(
                            "handoff: kscreen-doctor attempt {attempt} spawn error after {}ms: {e}",
                            t0.elapsed().as_millis()
                        ));
                    }
                }
                res.map(|o| o.status)
            };
            let mut ks_status = run_kscreen(1);
            if !ks_status.as_ref().is_ok_and(|s| s.success()) {
                std::thread::sleep(Duration::from_millis(400));
                ks_status = run_kscreen(2);
            }
            let _ = ks_status;
            // Wait up to 4s for KWin/KScreen to publish >= 2 active outputs.
            let settle = Instant::now();
            while settle.elapsed() < Duration::from_secs(4) {
                if super::display::enumerate_monitors().len() >= 2 {
                    break;
                }
                std::thread::sleep(Duration::from_millis(150));
            }
            handoff_log(&format!(
                "handoff: active monitors after kscreen-doctor: {} (settled in {}ms)",
                super::display::enumerate_monitors().len(),
                settle.elapsed().as_millis(),
            ));
        }
    }

    let appimage = std::env::var_os("APPIMAGE").map(PathBuf::from).filter(|p| p.is_file());
    let cur_exe = std::env::current_exe().ok();
    let Some(exe) = handoff_exec_path(appimage.as_deref(), cur_exe.as_deref()) else {
        handoff_log("handoff: could not resolve PeerParty executable path");
        drop(launch_curtain);
        drop(appliance_guard);
        restore_plasmashell_fallback();
        return ExitCode::from(1);
    };
    handoff_log(&format!(
        "handoff: launching {:?} ({} args, requires_steam={})",
        ticket.game_name,
        ticket.args.len(),
        ticket.requires_steam_client
    ));
    let steam_result = if ticket.requires_steam_client {
        try_launch_via_steam_rungameid(&ticket.args, rt_dir.as_deref())
    } else {
        None
    };
    let exit_ok = match steam_result {
        Some(ok) => ok,
        None => {
            #[cfg(target_os = "linux")]
            if ticket.requires_steam_client && !steam_ipc_pipe_ready() {
                ensure_steam_client_ready_for_direct_launch();
            }
            let mut cmd = Command::new(&exe);
            cmd.args(&ticket.args).env("PEERPARTY_COUCH", "1");
            match cmd.status() {
                Ok(s) => {
                    handoff_log(&format!("handoff: session process exited with {s}"));
                    s.success()
                }
                Err(e) => {
                    handoff_log(&format!("handoff: failed to spawn session: {e}"));
                    false
                }
            }
        }
    };
    if let Some(c) = launch_curtain.as_mut() {
        c.dismiss();
    }
    drop(launch_curtain);

    let mut return_curtain = if ticket.return_to_gaming_mode && can_handoff_to_plasma() {
        crate::host::wayland_curtain::WaylandCurtain::start(None, Duration::from_secs(5), "return")
    } else {
        None
    };

    drop(appliance_guard);
    let mut returned_to_gaming_mode = false;
    if ticket.return_to_gaming_mode && can_handoff_to_plasma() {
        handoff_log(&format!("handoff: session finished (ok={exit_ok}); returning to Gaming Mode"));
        match switch_session(false) {
            Ok(()) => returned_to_gaming_mode = true,
            Err(e) => handoff_log(&format!("handoff: failed to return to Gaming Mode: {e}")),
        }
    }
    if returned_to_gaming_mode {
        // Keep the return curtain alive until KWin tears down the Wayland connection (or the
        // 5s safety cap elapses) so the desktop stays dark through the switch to Gaming Mode.
        let mut compositor_exited = return_curtain.as_mut().is_some_and(|c| c.wait());
        handoff_log(&format!("handoff: post-switch return curtain wait done (compositor_exited={compositor_exited})"));
        if !compositor_exited {
            handoff_log("handoff: compositor still alive 5s after switch_session(false); trying KDE logout fallback");
            kde_logout_fallback();
            compositor_exited = crate::host::wayland_curtain::WaylandCurtain::start(
                None,
                Duration::from_secs(3),
                "return-fallback",
            )
            .is_none_or(|mut c| c.wait());
        }
        if !compositor_exited {
            handoff_log("handoff: compositor still alive after logout fallback; restoring plasmashell so desktop is not empty");
            restore_plasmashell_fallback();
        }
    } else {
        if let Some(c) = return_curtain.as_mut() {
            c.dismiss();
        }
        restore_plasmashell_fallback();
    }
    if exit_ok { ExitCode::SUCCESS } else { ExitCode::from(1) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticket_roundtrip_ttl_and_atomic_consume() {
        let dir = std::env::temp_dir().join(format!("peerparty-handoff-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let t_path = dir.join(TICKET_FILENAME);
        let a_path = dir.join(AUTOSTART_FILENAME);

        let connectors = vec![
            ConnectorTarget { name: "HDMI-A-1".into(), width: 3840, height: 2160 },
            ConnectorTarget { name: "eDP-1".into(), width: 1280, height: 800 },
        ];
        let ticket = HandoffTicket::new(
            "Co-op Test".into(),
            vec!["--split-screen".into(), "--layout".into(), "monitors".into(), "/games/test.exe".into()],
            connectors.clone(),
            1_700_000_000,
        );
        assert!(ticket.is_valid_at(1_700_000_010));
        assert!(ticket.is_valid_at(1_700_000_180));
        assert!(!ticket.is_valid_at(1_700_000_181), "expired ticket must be rejected");
        assert!(!ticket.is_valid_at(1_699_999_900), "far-future ticket must be rejected");

        write_handoff_files(&ticket, &t_path, &a_path, Path::new("/home/deck/.local/share/peerparty/peerparty")).unwrap();
        assert!(t_path.is_file());
        assert!(a_path.is_file());
        let desktop = fs::read_to_string(&a_path).unwrap();
        assert!(desktop.contains("Exec=/home/deck/.local/share/peerparty/peerparty --resume-handoff"));
        assert!(desktop.contains("NoDisplay=true"));

        let consumed = consume_handoff_files(&t_path, &a_path, 1_700_000_020);
        assert_eq!(consumed, Some(ticket));
        assert!(!t_path.exists(), "ticket must be deleted on consume");
        assert!(!a_path.exists(), "autostart must be deleted on consume");
        assert_eq!(consume_handoff_files(&t_path, &a_path, 1_700_000_021), None);

        // Stale ticket still cleans up both files and returns None.
        let stale = HandoffTicket::new("Old".into(), vec!["/a.exe".into()], connectors, 1_000);
        write_handoff_files(&stale, &t_path, &a_path, Path::new("/opt/My Apps/peerparty")).unwrap();
        let quoted = fs::read_to_string(&a_path).unwrap();
        assert!(quoted.contains("Exec=\"/opt/My Apps/peerparty\" --resume-handoff"));
        assert_eq!(consume_handoff_files(&t_path, &a_path, 2_000), None);
        assert!(!t_path.exists());
        assert!(!a_path.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn kscreen_doctor_args_and_handoff_predicates() {
        let targets = vec![
            ConnectorTarget { name: "HDMI-A-1".into(), width: 3840, height: 2160 },
            ConnectorTarget { name: "eDP-1".into(), width: 1280, height: 800 },
            ConnectorTarget { name: "bad;rm -rf".into(), width: 1920, height: 1080 },
        ];
        let args = build_kscreen_doctor_args(&targets);
        assert_eq!(
            args,
            vec![
                "output.HDMI-A-1.enable",
                "output.HDMI-A-1.position.0,0",
                "output.HDMI-A-1.primary",
                "output.eDP-1.enable",
                "output.eDP-1.position.3840,0",
            ]
        );

        assert!(layout_targets_multiple_monitors("monitors", "", 0, 2, 2));
        assert!(layout_targets_multiple_monitors("horizontal", "", 2, 2, 2));
        assert!(!layout_targets_multiple_monitors("horizontal", "", 0, 2, 2));
        let custom_multi = peerparty_protocol::session::LayoutPreset::format_slots(
            &crate::launch::SplitScreen::layout_named("monitors").unwrap().to_slots_for(2, 2),
        );
        let custom_single = peerparty_protocol::session::LayoutPreset::format_slots(
            &peerparty_protocol::session::LayoutPreset::Horizontal.to_slots_for(2, 1),
        );
        assert!(layout_targets_multiple_monitors("custom", &custom_multi, 0, 2, 2));
        assert!(!layout_targets_multiple_monitors("custom", &custom_single, 0, 2, 2));

        assert!(needs_gamescope_handoff(true, true, 2, true, 2));
        assert!(!needs_gamescope_handoff(false, true, 2, true, 2));
        assert!(!needs_gamescope_handoff(true, false, 2, true, 2));
        assert!(!needs_gamescope_handoff(true, true, 2, false, 2));
        assert!(!needs_gamescope_handoff(true, true, 2, true, 1));

        // Session switcher prefers steamosctl (Wayland Desktop Mode on SteamOS 3.8+/3.9+)
        // and falls back to steamos-session-select.
        assert_eq!(
            session_switch_commands(true, true, true),
            vec![("steamosctl", "switch-to-desktop-mode"), ("steamos-session-select", "plasma")]
        );
        assert_eq!(
            session_switch_commands(true, true, false),
            vec![("steamosctl", "switch-to-game-mode"), ("steamos-session-select", "gamescope")]
        );
        assert_eq!(session_switch_commands(false, true, true), vec![("steamos-session-select", "plasma")]);
        assert_eq!(session_switch_commands(true, false, false), vec![("steamosctl", "switch-to-game-mode")]);
        assert!(session_switch_commands(false, false, true).is_empty());

        // AppImage path takes precedence over ephemeral mount current_exe.
        assert_eq!(
            handoff_exec_path(
                Some(Path::new("/home/deck/Applications/PeerParty.AppImage")),
                Some(Path::new("/tmp/.mount_PeerPa1234/usr/bin/peerparty")),
            ),
            Some(PathBuf::from("/home/deck/Applications/PeerParty.AppImage"))
        );
        assert_eq!(
            handoff_exec_path(Some(Path::new("relative.AppImage")), Some(Path::new("/usr/bin/peerparty"))),
            Some(PathBuf::from("/usr/bin/peerparty"))
        );
        assert_eq!(
            handoff_exec_path(None, Some(Path::new("/home/deck/.local/share/peerparty/peerparty"))),
            Some(PathBuf::from("/home/deck/.local/share/peerparty/peerparty"))
        );
        assert_eq!(
            handoff_exec_path(Some(Path::new("/tmp/bad\nExec=evil")), Some(Path::new("/usr/bin/peerparty"))),
            Some(PathBuf::from("/usr/bin/peerparty"))
        );
    }

    #[test]
    fn appliance_runtime_dropins_service_and_cleanup_roundtrip() {
        let dir = std::env::temp_dir().join(format!("peerparty-appliance-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let exe = Path::new("/opt/My Apps/peerparty 100%");
        let exec_line = systemd_exec_start(exe);
        assert_eq!(exec_line, "\"/opt/My Apps/peerparty 100%%\" --resume-handoff");

        let desktop = autostart_desktop_content(Path::new("/usr/bin/peerparty"));
        assert!(desktop.contains("X-KDE-autostart-phase=0"));

        let created = install_appliance_runtime(&dir, Path::new("/usr/bin/peerparty"), &["app-steam@autostart.service"]).unwrap();
        assert!(created.len() >= 7, "sentinel + 4 drop-ins + service + 2 target wants: {created:?}");
        assert!(dir.join(APPLIANCE_SENTINEL_FILENAME).is_file());
        let dropin = fs::read_to_string(dir.join("systemd/user/plasma-plasmashell.service.d").join(APPLIANCE_DROPIN_NAME)).unwrap();
        assert!(dropin.contains("ConditionPathExists=!%t/peerparty-handoff.active"));
        assert!(dir.join("systemd/user/app-steam@autostart.service.d").join(APPLIANCE_DROPIN_NAME).is_file());
        let svc = fs::read_to_string(dir.join("systemd/user").join(APPLIANCE_SERVICE_NAME)).unwrap();
        assert!(svc.contains("After=plasma-kwin_wayland.service"));
        assert!(svc.contains("Type=simple"), "service must not block plasma targets with Type=oneshot");
        assert!(svc.contains("KillMode=none"), "service must survive cleanup without self-termination");
        assert!(!svc.contains("PartOf=graphical-session.target"));
        assert!(svc.contains("ExecStart=/usr/bin/peerparty --resume-handoff"));
        assert!(svc.contains("ExecStopPost=-/bin/rm -f %t/peerparty-handoff.active"));

        #[cfg(unix)]
        {
            let legacy_mask = dir.join("systemd/user/plasma-kscreen-osd.service");
            std::os::unix::fs::symlink("/dev/null", &legacy_mask).unwrap();
            assert!(remove_legacy_kscreen_osd_mask(&dir));
            assert!(!legacy_mask.exists());
            // Non-/dev/null symlink is left untouched.
            std::os::unix::fs::symlink("/tmp/other", &legacy_mask).unwrap();
            assert!(!remove_legacy_kscreen_osd_mask(&dir));
            let _ = fs::remove_file(&legacy_mask);
        }

        remove_appliance_service(&dir);
        assert!(!dir.join("systemd/user").join(APPLIANCE_SERVICE_NAME).exists());
        assert!(dir.join(APPLIANCE_SENTINEL_FILENAME).exists(), "sentinel stays until full cleanup");

        fs::write(dir.join(CURTAIN_DISMISS_FILENAME), b"ready\n").unwrap();
        cleanup_appliance_runtime(&dir, &["app-steam@autostart.service"]);
        assert!(!dir.join(APPLIANCE_SENTINEL_FILENAME).exists());
        assert!(!dir.join(CURTAIN_DISMISS_FILENAME).exists());
        assert!(!dir.join("systemd/user/plasma-plasmashell.service.d").exists());
        assert!(!dir.join("systemd/user/app-steam@autostart.service.d").exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn classifies_steam_vs_standalone_and_roundtrips_handoff_exec() {
        assert!(game_requires_steam_client(true, false, false, &[]));
        assert!(game_requires_steam_client(false, true, false, &[]));
        assert!(game_requires_steam_client(false, false, true, &[]));
        assert!(game_requires_steam_client(
            false,
            false,
            false,
            &["--set".into(), "steam=official".into()]
        ));
        assert!(game_requires_steam_client(
            false,
            false,
            false,
            &["--set".into(), "network=official".into()]
        ));
        assert!(!game_requires_steam_client(
            false,
            false,
            false,
            &["--split-screen".into(), "/games/local.exe".into()]
        ));
        assert!(APPLIANCE_SUPPRESSED_UNITS.contains(&STEAM_AUTOSTART_UNIT));
        assert!(extra_suppressed_units(true).is_empty());
        assert!(extra_suppressed_units(false).is_empty());

        // Older tickets without `requires_steam_client` deserialize safely to `true`.
        let legacy = r#"{"version":1,"created_unix":100,"ttl_secs":180,"game_name":"Test","args":["/g.exe"],"connectors":[{"name":"DP-1","width":1920,"height":1080},{"name":"eDP-1","width":1280,"height":800}],"return_to_gaming_mode":true}"#;
        let parsed: HandoffTicket = serde_json::from_str(legacy).unwrap();
        assert!(parsed.requires_steam_client);

        // HandoffExec atomic write, consume, and TTL check.
        let dir = std::env::temp_dir().join(format!("peerparty-handoff-exec-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let exec_path = dir.join(HANDOFF_EXEC_FILENAME);
        let exec = HandoffExec {
            created_unix: 1_700_000_000,
            ttl_secs: 60,
            args: vec!["--split-screen".into(), "/games/steam_coop.exe".into()],
            pid_file: Some("/run/user/1000/peerparty-steam-session.pid".into()),
        };
        write_handoff_exec(&exec, &exec_path).unwrap();
        assert!(exec_path.is_file());
        assert_eq!(consume_handoff_exec(&exec_path, 1_700_000_010), Some(exec.clone()));
        assert!(!exec_path.exists());

        write_handoff_exec(&exec, &exec_path).unwrap();
        assert_eq!(consume_handoff_exec(&exec_path, 1_700_000_200), None, "expired exec rejected");
        assert!(!exec_path.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn selects_1080p60_override_only_for_30hz_external_4k_displays() {
        let targets = vec![
            ConnectorTarget { name: "eDP-1".into(), width: 1280, height: 800 },
            ConnectorTarget { name: "DP-1".into(), width: 3840, height: 2160 },
        ];
        // ANSI-colored kscreen-doctor -o output with DP-1 stuck at 4K@30Hz.
        let sample_30hz = "\
\x1b[01;32mOutput:\x1b[0;0m 1 eDP-1
        enabled
        Modes:  1:1280x800@90*!  2:1280x800@60
\x1b[01;32mOutput:\x1b[0;0m 2 DP-1
        enabled
        Modes:  1:3840x2160@30*!  2:3840x2160@24  3:1920x1080@60  4:1920x1080@59.94  5:1920x1080@50
";
        let ovs = select_preferred_60hz_modes(sample_30hz, &targets);
        assert_eq!(
            ovs,
            vec![KscreenModeOverride {
                connector: "DP-1".into(),
                mode_id: "3".into(),
                label: "1920x1080@60".into(),
                width: 1920,
            }]
        );
        let args = build_kscreen_doctor_args_with_modes(&targets, &ovs);
        assert_eq!(
            args,
            vec![
                "output.eDP-1.enable",
                "output.eDP-1.position.0,0",
                "output.eDP-1.primary",
                "output.DP-1.enable",
                "output.DP-1.mode.3",
                "output.DP-1.position.1280,0",
            ]
        );

        // External 4K@60Hz is left untouched (no mode override).
        let sample_60hz = "\
Output: 2 DP-1
        Modes:  1:3840x2160@60*!  2:1920x1080@60
";
        assert!(select_preferred_60hz_modes(sample_60hz, &targets).is_empty());

        // Sentinel owner parsing distinguishes active handoff owners from pending/stale sentinels.
        assert_eq!(parse_running_sentinel_pid("phase=running\npid=26977\n"), Some(26977));
        assert_eq!(parse_running_sentinel_pid("pid=26977\n"), None);
        assert_eq!(parse_running_sentinel_pid("phase=running\npid=1\n"), None);
        assert!(APPLIANCE_SUPPRESSED_UNITS.contains(&"plasma-xdg-desktop-portal-kde.service"));

        // Gaming Mode Steam cmdline detection distinguishes `-gamepadui` / `-steamos3`
        // teardown from a live Desktop Steam client, and ignores transient CLI wrappers.
        assert!(cmdline_is_gamepadui(b"/home/deck/.local/share/Steam/ubuntu12_32/steam\0-gamepadui\0-steamos3\0"));
        assert!(cmdline_is_gamepadui(b"steam\0-tenfoot\0"));
        assert!(!cmdline_is_gamepadui(b"/home/deck/.local/share/Steam/ubuntu12_32/steam\0-silent\0-nochatui\0"));
        assert!(!cmdline_is_gamepadui(b""));
        assert!(cmdline_is_transient_steam(b"/usr/bin/steam\0-ifrunning\0steam://rungameid/1\0"));
        assert!(cmdline_is_transient_steam(b"/usr/bin/steam\0-shutdown\0"));
        assert!(!cmdline_is_transient_steam(b"/home/deck/.local/share/Steam/ubuntu12_32/steam\0-silent\0"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn fifo_has_reader_distinguishes_stale_fifo_from_live_ipc_pipe() {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::OpenOptionsExt;

        let dir = std::env::temp_dir().join(format!("peerparty-fifo-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let missing = dir.join("missing.pipe");
        assert!(!fifo_has_reader(&missing));

        let regular = dir.join("regular.pipe");
        fs::write(&regular, b"").unwrap();
        assert!(!fifo_has_reader(&regular));

        let fifo = dir.join("steam.pipe");
        let c_fifo = CString::new(fifo.as_os_str().as_bytes()).unwrap();
        let rc = unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) };
        assert_eq!(rc, 0, "mkfifo should succeed");

        // Stale FIFO with no reader returns false (ENXIO on O_WRONLY | O_NONBLOCK).
        assert!(!fifo_has_reader(&fifo));

        // Open a non-blocking reader: now a live reader is attached.
        let reader = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&fifo)
            .unwrap();
        assert!(fifo_has_reader(&fifo));

        drop(reader);
        assert!(!fifo_has_reader(&fifo));

        let _ = fs::remove_dir_all(&dir);
    }
}
