//! Handoff ticket/exec state, persistence, sentinel parsing, and multi-monitor checks.

use super::*;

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

pub(super) fn default_true() -> bool {
    true
}

/// Physical DRM display connector targeted by a multi-display handoff.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectorTarget {
    /// DRM connector name (e.g. `eDP-1`, `HDMI-A-1`).
    pub name: String,
    /// Active display width in pixels.
    pub width: u32,
    /// Active display height in pixels.
    pub height: u32,
}

impl From<&DrmDisplayInfo> for ConnectorTarget {
    fn from(d: &DrmDisplayInfo) -> Self {
        Self {
            name: d.connector.clone(),
            width: d.width,
            height: d.height,
        }
    }
}

/// One-shot launch handoff ticket passed from SteamOS Gaming Mode into Desktop Mode.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffTicket {
    /// Ticket schema version (must equal `TICKET_VERSION`).
    pub version: u32,
    /// Creation timestamp as seconds since Unix epoch.
    pub created_unix: u64,
    /// Ticket lifetime in seconds.
    pub ttl_secs: u64,
    /// Display name of the session being handed off.
    pub game_name: String,
    /// Command-line arguments forwarded to the resumed session.
    pub args: Vec<String>,
    /// Physical DRM connectors to enable and extend.
    pub connectors: Vec<ConnectorTarget>,
    /// Whether to switch back to Gaming Mode once the session exits.
    pub return_to_gaming_mode: bool,
    /// True for Steam-store / official-server titles (keeps Steam running for store checks
    /// and launches via `steam://rungameid/` for automatic Gamepad Action Set). False for
    /// standalone / non-Steam titles (suppresses `app-steam@autostart.service` so PeerParty
    /// owns `28de:1205` with Lizard Mode disabled).
    #[serde(default = "default_true")]
    pub requires_steam_client: bool,
}

impl HandoffTicket {
    /// Builds a handoff ticket with `requires_steam_client` defaulting to `true`.
    #[cfg(test)]
    pub fn new(
        game_name: String,
        args: Vec<String>,
        connectors: Vec<ConnectorTarget>,
        now_unix: u64,
    ) -> Self {
        Self::new_with_steam(game_name, args, connectors, now_unix, true)
    }

    /// Builds a handoff ticket with an explicit `requires_steam_client` flag.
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
    /// Creation timestamp as seconds since Unix epoch.
    pub created_unix: u64,
    /// Payload lifetime in seconds.
    pub ttl_secs: u64,
    /// Command-line arguments to execute in the launched process.
    pub args: Vec<String>,
    /// Optional path where the launched process records its PID for handoff monitoring.
    pub pid_file: Option<String>,
}

impl HandoffExec {
    /// Returns true if `args` is non-empty and the payload has not expired at `now_unix`.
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
            && (w[1].eq_ignore_ascii_case("steam=official")
                || w[1].eq_ignore_ascii_case("network=official"))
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
pub fn write_handoff_exec(exec: &HandoffExec, path: &Path) -> Result<(), HandoffError> {
    let json = serde_json::to_string_pretty(exec).map_err(HandoffError::SerializeExec)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| HandoffError::io(parent, e))?;
    }
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    fs::write(&tmp, &json).map_err(|e| HandoffError::io(&tmp, e))?;
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        HandoffError::io(path, e)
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
    let path = peerparty_rt::os::data_dir().join(HANDOFF_EXEC_FILENAME);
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

/// Returns true when Companion Screen satisfies the requested layout inside SteamOS
/// Gaming Mode (Gamescope + virtual Companion display) without needing a second physical
/// display, so PeerParty should stay in Gaming Mode instead of handing off to Plasma.
///
/// In the launcher's multi-monitor preview (`players.rs`), connected physical displays
/// occupy indices `0..connected_drm` and the virtual Companion Screen is appended at
/// index `connected_drm`. Any secondary physical display therefore sits at
/// `1..connected_drm`.
pub fn companion_suppresses_handoff(
    split_companion: bool,
    layout: &str,
    custom_layout: &str,
    split_monitor: u8,
    players: u8,
    connected_drm: usize,
) -> bool {
    if !split_companion || split_monitor >= 2 {
        return false;
    }
    if layout.eq_ignore_ascii_case("monitors") {
        // Gamescope (1 physical display) + Companion (1 virtual display) covers 2 players;
        // 3-4 players on "monitors" with 2+ physical displays still need Plasma.
        return players <= 2;
    }
    if layout.eq_ignore_ascii_case("custom")
        && let Some(slots) = peerparty_protocol::session::LayoutPreset::parse_slots(custom_layout)
    {
        return !slots.iter().take(usize::from(players.max(2))).any(|s| {
            let m = usize::from(s.monitor);
            m >= 1 && m < connected_drm
        });
    }
    true
}

/// Returns true if the configured split-screen layout or anchor monitor targets 2+ displays.
pub fn layout_targets_multiple_monitors(
    layout: &str,
    custom_layout: &str,
    split_monitor: u8,
    players: u8,
    mon_count: usize,
) -> bool {
    if mon_count < 2 {
        return false;
    }
    if split_monitor >= 2 || layout.eq_ignore_ascii_case("monitors") {
        return true;
    }
    if layout.eq_ignore_ascii_case("custom")
        && let Some(slots) = peerparty_protocol::session::LayoutPreset::parse_slots(custom_layout)
    {
        return slots
            .iter()
            .take(usize::from(players.max(2)))
            .any(|s| s.monitor > 0);
    }
    false
}

/// Atomically writes `ticket` to `ticket_path` and the hidden autostart entry to
/// `autostart_path`.
pub fn write_handoff_files(
    ticket: &HandoffTicket,
    ticket_path: &Path,
    autostart_path: &Path,
    exe: &Path,
) -> Result<(), HandoffError> {
    let json = serde_json::to_string_pretty(ticket).map_err(HandoffError::SerializeTicket)?;
    if let Some(parent) = ticket_path.parent() {
        fs::create_dir_all(parent).map_err(|e| HandoffError::io(parent, e))?;
    }
    let tmp = ticket_path.with_extension(format!("json.{}.tmp", std::process::id()));
    fs::write(&tmp, &json).map_err(|e| HandoffError::io(&tmp, e))?;
    fs::rename(&tmp, ticket_path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        HandoffError::io(ticket_path, e)
    })?;

    if let Some(parent) = autostart_path.parent() {
        fs::create_dir_all(parent).map_err(|e| HandoffError::io(parent, e))?;
    }
    let desktop = autostart_desktop_content(exe);
    let tmp_d = autostart_path.with_extension(format!("desktop.{}.tmp", std::process::id()));
    fs::write(&tmp_d, &desktop).map_err(|e| HandoffError::io(&tmp_d, e))?;
    fs::rename(&tmp_d, autostart_path).map_err(|e| {
        let _ = fs::remove_file(&tmp_d);
        HandoffError::io(autostart_path, e)
    })?;
    Ok(())
}

/// Atomically consumes a pending handoff ticket via PID-scoped rename so concurrent
/// `peerparty-handoff.service` and XDG autostart invocations can never double-launch.
/// ALWAYS removes `autostart_path` and any claimed ticket so a failed launch can never loop.
pub fn consume_handoff_files(
    ticket_path: &Path,
    autostart_path: &Path,
    now_unix: u64,
) -> Option<HandoffTicket> {
    let _ = fs::remove_file(autostart_path);
    let claimed = ticket_path.with_extension(format!("json.{}.claimed", std::process::id()));
    fs::rename(ticket_path, &claimed).ok()?;
    let raw = fs::read_to_string(&claimed).ok();
    let _ = fs::remove_file(&claimed);
    let text = raw?;
    let ticket: HandoffTicket = serde_json::from_str(&text).ok()?;
    ticket.is_valid_at(now_unix).then_some(ticket)
}

pub(super) fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Resolves the live ticket path (`<data_dir>/multidisplay-handoff.json`).
pub fn ticket_path() -> PathBuf {
    peerparty_rt::os::data_dir().join(TICKET_FILENAME)
}

/// Resolves the user's XDG autostart file (`~/.config/autostart/peerparty-handoff.desktop`).
pub fn autostart_path() -> Option<PathBuf> {
    peerparty_rt::os::linux::xdg_dir("XDG_CONFIG_HOME", ".config")
        .map(|c| c.join("autostart").join(AUTOSTART_FILENAME))
}

/// Resolves the user's tmpfs runtime directory (`$XDG_RUNTIME_DIR`, or `/run/user/<euid>`).
#[cfg(unix)]
pub fn runtime_dir() -> Option<PathBuf> {
    if let Some(v) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(v));
    }
    let uid = peerparty_rt::os::linux::effective_user_id();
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
            peerparty_rt::logging::shell_note(&format!(
                "curtain: signaled session-ready ({})",
                dismiss.display()
            ));
        }
    }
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
