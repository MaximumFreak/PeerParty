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
}

impl HandoffTicket {
    pub fn new(game_name: String, args: Vec<String>, connectors: Vec<ConnectorTarget>, now_unix: u64) -> Self {
        Self {
            version: TICKET_VERSION,
            created_unix: now_unix,
            ttl_secs: DEFAULT_TTL_SECS,
            game_name,
            args,
            connectors,
            return_to_gaming_mode: true,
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

/// Builds the `kscreen-doctor` argument list to enable and lay out `connectors` side by
/// side from left to right, marking `connectors[0]` primary at `(0, 0)` so `--monitor`
/// and `PaneSlot::monitor` indices match Gaming Mode's preview 1:1.
pub fn build_kscreen_doctor_args(connectors: &[ConnectorTarget]) -> Vec<String> {
    let mut args = Vec::new();
    let mut x = 0u32;
    let mut valid_idx = 0usize;
    for c in connectors {
        if !is_safe_connector_name(&c.name) || c.width == 0 || c.height == 0 {
            continue;
        }
        args.push(format!("output.{}.enable", c.name));
        args.push(format!("output.{}.position.{x},0", c.name));
        if valid_idx == 0 {
            args.push(format!("output.{}.primary", c.name));
        }
        x = x.saturating_add(c.width);
        valid_idx += 1;
    }
    args
}

/// Builds the hidden XDG autostart `.desktop` entry that invokes `exe --resume-handoff`.
pub fn autostart_desktop_content(exe: &Path) -> String {
    let raw = exe.to_string_lossy();
    // Quote Exec path per Desktop Entry spec if it contains whitespace or reserved chars.
    let escaped = raw.replace('\\', "\\\\").replace('"', "\\\"");
    let exec_cmd = if raw.contains([' ', '\t', '"', '\'', '\\']) {
        format!("\"{escaped}\" --resume-handoff")
    } else {
        format!("{raw} --resume-handoff")
    };
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=PeerParty Multi-Display Handoff\n\
         Exec={exec_cmd}\n\
         Terminal=false\n\
         NoDisplay=true\n\
         X-KDE-autostart-phase=2\n"
    )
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

/// Atomically consumes a pending handoff ticket: ALWAYS removes both `autostart_path` and
/// `ticket_path` before returning so a failed launch or reboot can never loop.
pub fn consume_handoff_files(ticket_path: &Path, autostart_path: &Path, now_unix: u64) -> Option<HandoffTicket> {
    let _ = fs::remove_file(autostart_path);
    let raw = fs::read_to_string(ticket_path).ok();
    let _ = fs::remove_file(ticket_path);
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

/// Returns true when this SteamOS/handheld installation has `steamos-session-select`
/// available for passwordless Gaming Mode <-> Plasma multi-display handoff.
pub fn can_handoff_to_plasma() -> bool {
    #[cfg(unix)]
    {
        find_executable("steamos-session-select").is_some()
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// Initiates a seamless Gaming Mode -> Plasma multi-display handoff: writes the one-shot
/// ticket + autostart hook, then calls `steamos-session-select plasma`.
#[cfg(unix)]
pub fn initiate_handoff(game_name: &str, args: Vec<String>) -> Result<(), String> {
    let Some(select_bin) = find_executable("steamos-session-select") else {
        return Err("steamos-session-select not found".into());
    };
    let drm = super::display::connected_drm_displays();
    if drm.len() < 2 {
        return Err(format!("expected >= 2 physically connected displays, found {}", drm.len()));
    }
    let connectors: Vec<ConnectorTarget> = drm.iter().map(ConnectorTarget::from).collect();
    let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    let t_path = ticket_path();
    let a_path = autostart_path().ok_or_else(|| "HOME / XDG_CONFIG_HOME is not set".to_string())?;
    let ticket = HandoffTicket::new(game_name.to_string(), args, connectors, now_unix_secs());
    write_handoff_files(&ticket, &t_path, &a_path, &exe)?;

    eprintln!(
        "peerparty: handoff: switching to multi-display session for {:?} across {} displays",
        ticket.game_name,
        ticket.connectors.len()
    );
    let status = std::process::Command::new(&select_bin)
        .arg("plasma")
        .stdin(std::process::Stdio::null())
        .status();
    match status {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => {
            let _ = fs::remove_file(&a_path);
            let _ = fs::remove_file(&t_path);
            Err(format!("steamos-session-select plasma exited with {s}"))
        }
        Err(e) => {
            let _ = fs::remove_file(&a_path);
            let _ = fs::remove_file(&t_path);
            Err(format!("steamos-session-select plasma failed: {e}"))
        }
    }
}

/// Entrypoint for `peerparty --resume-handoff` invoked by Plasma autostart:
/// 1. Immediately deletes the autostart entry and consumes the ticket (crash-safe).
/// 2. Extends all requested physical displays via `kscreen-doctor` (if available).
/// 3. Runs the split-screen session with `PEERPARTY_COUCH=1`.
/// 4. Returns seamlessly to SteamOS Gaming Mode (`steamos-session-select gamescope`) on exit.
#[cfg(unix)]
pub fn run_resume_handoff() -> std::process::ExitCode {
    use std::process::{Command, ExitCode, Stdio};
    use std::time::{Duration, Instant};

    let t_path = ticket_path();
    let a_path = autostart_path().unwrap_or_else(|| PathBuf::from("/tmp/peerparty-handoff.desktop"));
    let Some(ticket) = consume_handoff_files(&t_path, &a_path, now_unix_secs()) else {
        eprintln!("peerparty: handoff: no valid pending multi-display handoff ticket; exiting");
        return ExitCode::SUCCESS;
    };
    if super::display::in_gamescope() {
        eprintln!("peerparty: handoff: still inside Gamescope; aborting handoff to avoid loop");
        return ExitCode::SUCCESS;
    }
    // Wait briefly for the Wayland/X11 session socket to come up on Plasma startup.
    let wait_start = Instant::now();
    while wait_start.elapsed() < Duration::from_secs(6) {
        let has_wl = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
        let has_x = std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty());
        if has_wl || has_x {
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    // Automatically enable and extend the physical connectors so the user never has to open
    // KDE Display Configuration.
    let kscreen_args = build_kscreen_doctor_args(&ticket.connectors);
    if !kscreen_args.is_empty()
        && let Some(kscreen) = find_executable("kscreen-doctor")
    {
        eprintln!("peerparty: handoff: applying display layout via kscreen-doctor: {}", kscreen_args.join(" "));
        let _ = Command::new(&kscreen)
            .args(&kscreen_args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        // Wait up to 4s for KWin/KScreen to publish >= 2 active outputs.
        let settle = Instant::now();
        while settle.elapsed() < Duration::from_secs(4) {
            if super::display::enumerate_monitors().len() >= 2 {
                break;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("peerparty: handoff: current_exe failed: {e}");
            return ExitCode::from(1);
        }
    };
    eprintln!("peerparty: handoff: launching {:?} ({} args)", ticket.game_name, ticket.args.len());
    let exit_ok = Command::new(&exe)
        .args(&ticket.args)
        .env("PEERPARTY_COUCH", "1")
        .status()
        .is_ok_and(|s| s.success());
    if ticket.return_to_gaming_mode
        && let Some(select_bin) = find_executable("steamos-session-select")
    {
        eprintln!("peerparty: handoff: session finished (ok={exit_ok}); returning to Gaming Mode");
        let _ = Command::new(&select_bin)
            .arg("gamescope")
            .stdin(Stdio::null())
            .status();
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
    }
}
