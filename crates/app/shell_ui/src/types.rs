use peerparty_input::input_hub::KbmDeviceInfo;
use peerparty_input::pad::DeviceInfo;
use peerparty_input::stage::StageDevice;
use peerparty_layout::{StudioAction, StudioSync};
use peerparty_perf::{PerfFix, PerfHudMode, PerfPreset};
use peerparty_rt::game_state as ui;
use peerparty_rt::launch_types::InstanceInputs;
use peerparty_rt::store::Prefs;
use peerparty_rt::t;
use peerparty_ui_kit::icons::Icon;

/// Visual severity/category of a toast or snackbar notification.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SnackTone {
    /// Success confirmation.
    Ok,
    /// Persistent error notification.
    Error,
    /// Controller connected notice.
    PadConnected,
    /// Controller disconnected notice.
    PadDisconnected,
}

impl SnackTone {
    /// Returns `true` if this tone represents an error.
    pub fn is_error(self) -> bool {
        matches!(self, SnackTone::Error)
    }
}

/// Request to switch the running session to a different game.
#[derive(Clone, Debug)]
pub struct SwitchGameRequest {
    /// Canonical library game key.
    pub key: String,
    /// Display name of the target game.
    pub name: String,
    /// Launch command-line arguments.
    pub args: Vec<String>,
    /// Number of split-screen players to launch.
    pub split_players: u8,
    /// Optional solo player slot override.
    pub solo_slot: Option<u32>,
}

/// Actions returned from rendering the embedded Library panel.
#[derive(Default)]
pub struct LibraryPanelOutcome {
    /// Close the shell overlay and resume the active session.
    pub resume: bool,
    /// Close the active session.
    pub close_session: bool,
    /// Switch the active session to another game.
    pub switch_game: Option<SwitchGameRequest>,
}

/// Operating mode of the unified [`crate::ShellUi`].
///
/// - [`ShellMode::Idle`]: Out-of-game desktop/couch launcher (3 global tabs: Library,
///   Players, Settings; window controls and idle status pills).
/// - [`ShellMode::Session`]: In-game zoom-out shell (all 6 tabs, live stage, Resume CTA,
///   and live session status pills).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ShellMode {
    /// Out-of-game launcher mode.
    #[default]
    Idle,
    /// In-game zoom-out shell mode.
    Session,
}

/// Unified top-level tabs in the PeerParty shell: global launcher tabs stay pinned on the
/// left in their exact idle positions, with live session tabs appearing to their right.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellTab {
    /// Game library browser.
    Library,
    /// Players, peers, and invites tab.
    Players,
    /// Global and session settings tab.
    Settings,
    /// Split-screen layout editor tab.
    Layout,
    /// Live input assignment tab.
    Inputs,
    /// Performance metrics and tuning tab.
    Performance,
}

impl ShellTab {
    /// Global tabs visible in [`ShellMode::Idle`] (out-of-game desktop/couch launcher).
    pub const IDLE: [ShellTab; 3] = [ShellTab::Library, ShellTab::Players, ShellTab::Settings];

    /// Full tab set visible in [`ShellMode::Session`] (in-game zoom-out shell).
    pub const ALL: [ShellTab; 6] = [
        ShellTab::Library,
        ShellTab::Players,
        ShellTab::Settings,
        ShellTab::Layout,
        ShellTab::Inputs,
        ShellTab::Performance,
    ];

    /// [`Self::ALL`] without `Layout`: a session of one copy has no panes to lay out.
    pub const SINGLE_COPY: [ShellTab; 5] = [
        ShellTab::Library,
        ShellTab::Players,
        ShellTab::Settings,
        ShellTab::Inputs,
        ShellTab::Performance,
    ];

    /// Localized label for this tab.
    pub fn label(self) -> &'static str {
        match self {
            ShellTab::Layout => t!("shell.tab_layout"),
            ShellTab::Inputs => t!("shell.tab_inputs"),
            ShellTab::Performance => t!("shell.tab_performance"),
            ShellTab::Library => t!("nav.library"),
            ShellTab::Players => t!("nav.together"),
            ShellTab::Settings => t!("nav.settings"),
        }
    }

    /// Icon displayed alongside this tab label.
    pub fn icon(self) -> Icon {
        match self {
            ShellTab::Layout => Icon::Grid,
            ShellTab::Inputs => Icon::Gamepad,
            ShellTab::Performance => Icon::Bolt,
            ShellTab::Library => Icon::Library,
            ShellTab::Players => Icon::People,
            ShellTab::Settings => Icon::Settings,
        }
    }

    /// Returns the active tab list for `mode` (`IDLE` in Idle mode, `ALL` in Session mode).
    pub fn tabs_for(mode: ShellMode) -> &'static [ShellTab] {
        match mode {
            ShellMode::Idle => &Self::IDLE,
            ShellMode::Session => &Self::ALL,
        }
    }

    /// True if this tab requires a live split-screen session (`Layout`, `Inputs`, `Performance`).
    pub fn is_session_only(self) -> bool {
        matches!(self, Self::Layout | Self::Inputs | Self::Performance)
    }
}

/// Resolves the controller button glyph style, honoring the user's `prefs.glyphs`
/// override before falling back to the auto-detected `detected` controller style.
pub fn resolve_glyph_style(
    pref: &str,
    detected: peerparty_input::pad::Style,
) -> peerparty_input::pad::Style {
    match pref {
        "xbox" => peerparty_input::pad::Style::Xbox,
        "playstation" => peerparty_input::pad::Style::PlayStation,
        "nintendo" => peerparty_input::pad::Style::Nintendo,
        _ => detected,
    }
}

/// Session identity, local players, peer/lobby state, invites, and firewall alerts.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShellPlayersView {
    /// Active game display name.
    pub game_name: String,
    /// Number of currently running player panes.
    pub player_count: usize,
    /// Total expected player count for the session.
    pub total_players: usize,
    /// Local player rows for this session.
    pub players: Vec<ShellPlayerRow>,
    /// Pending peer invites across copies.
    pub invites: Vec<ShellInviteRow>,
    /// Aggregate game/lobby state.
    pub game: ui::GameState,
    /// Per-copy game/lobby states.
    pub copies: Vec<ui::GameState>,
    /// Index of the focused copy.
    pub focus_copy: usize,
    /// Firewall warning state, if any.
    pub firewall: Option<ui::Firewall>,
    /// Active room code, if connected.
    pub room_code: Option<String>,
    /// Whether the session is shutting down.
    pub closing: bool,
}

/// Live input routing profiles, connected KB/M and controller hardware, and seated pad labels.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShellInputView {
    /// Whether keyboard/mouse forwarding is currently disabled.
    pub kbm_off: bool,
    /// Player slot owning shared KB/M input, if any.
    pub kbm_player: Option<usize>,
    /// Whether live input routing is initialized.
    pub inputs_ready: bool,
    /// Per-instance input routing profiles.
    pub profiles: Vec<InstanceInputs>,
    /// Connected keyboard and mouse devices.
    pub kbm_devices: Vec<KbmDeviceInfo>,
    /// Connected controller devices.
    pub pad_devices: Vec<DeviceInfo>,
    /// Friendly names of seated controllers per player slot.
    pub seated_pads: Vec<Vec<String>>,
}

/// Frame pacing, resolution scaling, per-pane overrides, performance toggles, and HUD settings.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShellPerfView {
    /// Frame synchronization mode.
    pub sync: StudioSync,
    /// Global FPS cap (`0` for uncapped).
    pub fps_cap: u16,
    /// Whether upscaling is enabled.
    pub upscale: bool,
    /// Global render scale percentage.
    pub render_scale: u8,
    /// Effective render scale percentage per pane.
    pub pane_render_scales: Vec<u8>,
    /// Explicit per-pane render scale overrides.
    pub pane_scale_overrides: Vec<Option<u8>>,
    /// Explicit per-pane FPS cap overrides.
    pub pane_fps_caps: Vec<Option<u16>>,
    /// VRAM budget state captured at launch.
    pub vram_budget_at_launch: bool,
    /// Saved VRAM budget preference for future launches.
    pub vram_budget_saved: bool,
    /// CPU balancing state captured at launch.
    pub cpu_balance_at_launch: bool,
    /// Current live CPU balancing state.
    pub cpu_balance_live: bool,
    /// Whether process priority boost is enabled.
    pub priority_boost: bool,
    /// Active performance HUD mode.
    pub perf_hud: PerfHudMode,
    /// Whether the performance HUD includes a frame-time graph.
    pub perf_hud_graph: bool,
}

/// Live Companion Screen virtual display & streaming telemetry shown in the Shell UI.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShellCompanionView {
    /// Whether the Companion Screen streaming server is currently running.
    pub active: bool,
    /// Bound TCP port (both HTTP/WS and TLS 1.3 HTTPS/WSS multiplex on this port).
    pub port: u16,
    /// Primary pairing URL currently encoded in the QR code.
    pub qr_url: String,
    /// Plain HTTP pairing URL.
    pub http_url: String,
    /// Encrypted HTTPS pairing URL (unlocks WebGPU + WebCodecs + Gamepad API).
    pub https_url: String,
    /// Whether the QR code currently encodes the HTTPS URL.
    pub prefer_https: bool,
    /// Short 6-character manual pairing PIN.
    pub pin: String,
    /// Active quality preset wire name (`"ultra_low_latency"`, `"balanced"`, `"crisp"`).
    pub preset: String,
    /// Whether remote Companion Screen gamepad/touch/KBM inputs are forwarded to `InputHub`.
    pub input_enabled: bool,
    /// Whether a companion device is paired and actively streaming.
    pub connected: bool,
    /// Friendly name of the connected device (e.g. `"iPad"`, `"Android"`).
    pub device_name: String,
    /// Negotiated companion display dimensions `(width, height)`.
    pub viewport: (u32, u32),
    /// Negotiated companion display refresh rate in Hz.
    pub refresh_hz: u32,
    /// Negotiated codec label (e.g. `"H.264 WebCodecs"`, `"Adaptive Tiles"`).
    pub codec: String,
    /// Host encoder backend label (e.g. `"MF HW H.264"`, `"Adaptive Tiles"`).
    pub encoder: String,
    /// Browser renderer path (e.g. `"WebGPU + CAS"`, `"WebGL2 + CAS"`).
    pub renderer: String,
    /// Smoothed network RTT in milliseconds.
    pub rtt_ms: f32,
    /// Smoothed host encode time in milliseconds.
    pub encode_ms: f32,
    /// Smoothed client decode time in milliseconds.
    pub decode_ms: f32,
    /// Achieved streaming frames per second.
    pub fps: f32,
    /// Current ABR target bitrate in kbps.
    pub bitrate_kbps: u32,
    /// Measured wire throughput in kbps.
    pub wire_kbps: u32,
    /// Whether a physical or virtual gamepad is currently active on the companion device.
    pub has_remote_gamepad: bool,
    /// 0-based virtual monitor index in the session compositor, if attached.
    pub monitor_index: Option<usize>,
    /// 0-based player pane indices currently assigned to the Companion Screen display.
    pub assigned_panes: Vec<usize>,
}

/// Display topology, overlay hint text, and per-display/per-player audio routing state.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShellChromeView {
    /// Number of connected monitors available to the session.
    pub monitor_count: usize,
    /// Active button combo / hotkey hint for opening the in-game PeerParty menu.
    pub overlay_hint: String,
    /// Whether per-display audio routing is currently enabled (Linux/SteamOS).
    pub audio_per_display: bool,
    /// Selectable PipeWire audio outputs for per-player override (Linux/SteamOS).
    pub audio_sinks: Vec<peerparty_sys::audio::AudioSinkOption>,
    /// Compact active audio output labels parallel to `session.players` (Linux/SteamOS).
    pub player_audio_labels: Vec<String>,
    /// Live Companion Screen virtual display & streaming status.
    pub companion: ShellCompanionView,
}

/// Snapshot of live session state displayed across the unified shell tabs,
/// decomposed into domain-scoped sub-views.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShellSessionView {
    /// Players, peers, and invite view data.
    pub session: ShellPlayersView,
    /// Input routing view data.
    pub input: ShellInputView,
    /// Performance tuning view data.
    pub perf: ShellPerfView,
    /// Display and audio chrome view data.
    pub chrome: ShellChromeView,
}

impl ShellSessionView {
    /// Returns the game state for copy `idx`, falling back to the aggregate state.
    pub fn copy_state(&self, idx: usize) -> &ui::GameState {
        self.session.copies.get(idx).unwrap_or(&self.session.game)
    }

    /// Returns `true` if any firewall, network, version, or layer alert is active.
    pub fn has_alerts(&self) -> bool {
        let game_alert = |g: &ui::GameState| {
            g.lan_unreachable.is_some_and(|n| n > 0)
                || g.other_version > 0
                || !g.layers_off.is_empty()
        };
        self.session.firewall.is_some()
            || game_alert(&self.session.game)
            || self.session.copies.iter().any(game_alert)
    }
}

/// Per-pane visual rendering state used by the zoomed-out shell to draw crisp dark
/// placeholder cards for panes not yet composited live on the GPU.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PaneVisualState {
    /// Pane is actively composited on the GPU.
    GpuLive,
    /// Pane process is launching.
    #[default]
    Starting,
    /// Waiting for the pane to present its first frame.
    Waiting,
    /// Pane is live via fallback presentation.
    FallbackLive,
    /// Pane has exited or been closed.
    Closed,
}

/// Summary row for a local player pane in the Players tab.
#[derive(Clone, Debug, PartialEq)]
pub struct ShellPlayerRow {
    /// Zero-based pane index.
    pub index: usize,
    /// Player display name.
    pub name: String,
    /// Whether this player's process has exited.
    pub gone: bool,
    /// Current visual state of this pane.
    pub visual_state: PaneVisualState,
    /// Whether this player's audio is muted.
    pub muted: bool,
    /// Whether this pane is currently zoomed fullscreen.
    pub zoomed: bool,
    /// Whether a controller assigned to this player is actively pressed.
    pub pad_pressed: bool,
}

/// Pending lobby/session invite row displayed in the Players tab.
#[derive(Clone, Debug, PartialEq)]
pub struct ShellInviteRow {
    /// Index of the local copy that received the invite.
    pub copy_idx: usize,
    /// Monotonic invite sequence number.
    pub seq: u64,
    /// Sender peer identifier.
    pub from: String,
    /// Sender display name.
    pub name: String,
    /// Invite category label.
    pub kind: String,
    /// Room or session code attached to the invite.
    pub code: String,
}

/// Actions emitted by the unified shell back to `SessionHost` / the unified app loop.
#[derive(Clone)]
#[expect(
    clippy::large_enum_variant,
    reason = "emitted sparsely per UI interaction across the shell loop"
)]
pub enum ShellAction {
    /// Forwarded layout studio action.
    Studio(StudioAction),
    /// Resume gameplay and close the overlay.
    Resume,
    /// Terminate the active session.
    CloseSession,
    /// Switch the running session to a different game.
    SwitchGame(SwitchGameRequest),
    /// Synchronize updated preferences `(before, after)`.
    SyncPrefs(Prefs, Prefs),
    /// Toggle mute for a local player pane.
    ToggleMute(usize),
    /// Enable or disable per-display audio routing.
    #[cfg(unix)]
    SetAudioPerDisplay(bool),
    /// Cycle the output audio sink for a local player pane.
    #[cfg(unix)]
    CyclePlayerAudioSink(usize),
    /// Toggle zoomed view for a local player pane.
    ToggleZoom(usize),
    /// Accept an incoming invite `(copy_idx, seq)`.
    AcceptInvite(usize, u64),
    /// Decline an incoming invite `(copy_idx, seq)`.
    DeclineInvite(usize, u64),
    /// Invite all room peers from copy index.
    InviteAll(usize),
    /// Invite a specific peer from a local copy.
    InvitePeer {
        /// Local copy sending the invite.
        from_copy: usize,
        /// Target peer identifier.
        peer_id: String,
    },
    /// Join a specific peer's session.
    JoinPeer {
        /// Local copy joining the peer.
        copy_idx: usize,
        /// Target peer identifier.
        peer_id: String,
    },
    /// Paste and join a room code for a local copy.
    PasteCode(usize),
    /// Mute or unmute a remote peer.
    TogglePeerMute {
        /// Local copy index.
        copy_idx: usize,
        /// Target peer identifier.
        peer_id: String,
        /// Desired mute state.
        on: bool,
    },
    /// Block a remote peer.
    BlockPeer {
        /// Local copy index.
        copy_idx: usize,
        /// Target peer identifier.
        peer_id: String,
    },
    /// Unblock a remote peer.
    UnblockPeer {
        /// Local copy index.
        copy_idx: usize,
        /// Target peer identifier.
        peer_id: String,
    },
    /// Apply or dismiss the firewall rule fix.
    FixFirewall(bool),
    /// Toggle keyboard/mouse capture off/on.
    ToggleKbmOff,
    /// Assign an input device to a player slot.
    AssignInputDevice {
        /// Target player slot index.
        target: usize,
        /// Input device to assign.
        device: StageDevice,
    },
    /// Unassign an input device from a player slot.
    UnassignInputDevice {
        /// Target player slot index.
        target: usize,
        /// Input device to unassign.
        device: StageDevice,
    },
    /// Replace the live input profile for a player slot.
    SetLiveProfile {
        /// Target player slot index.
        target: usize,
        /// New input profile.
        profile: InstanceInputs,
    },
    /// Apply a preset list of input profiles across all slots.
    ApplyLivePreset(Vec<InstanceInputs>),
    /// Set the frame synchronization mode.
    SetSync(StudioSync),
    /// Set the global FPS cap.
    SetFpsCap(u16),
    /// Enable or disable upscaling.
    SetUpscale(bool),
    /// Set the global render scale percentage.
    SetRenderScale(u8),
    /// Set or clear a per-pane render scale override.
    SetPaneRenderScale {
        /// Pane index.
        index: usize,
        /// Override scale percentage, or `None` to inherit global.
        scale: Option<u8>,
    },
    /// Set or clear a per-pane FPS cap override.
    SetPaneFpsCap {
        /// Pane index.
        index: usize,
        /// Override FPS cap, or `None` to inherit global.
        cap: Option<u16>,
    },
    /// Toggle the VRAM budget setting.
    SetVramBudget(bool),
    /// Toggle CPU balancing.
    SetCpuBalance(bool),
    /// Toggle process priority boost.
    SetPriorityBoost(bool),
    /// Set the performance HUD mode.
    SetPerfHudMode(PerfHudMode),
    /// Toggle the performance HUD frame-time graph.
    SetPerfHudGraph(bool),
    /// Apply a performance preset.
    ApplyPerfPreset(PerfPreset),
    /// Apply a suggested performance fix.
    ApplyPerfFix(PerfFix),
    /// Persist current performance settings as defaults.
    SavePerfDefaults,
    /// Copy the room code string to the clipboard.
    CopyRoomCode(String),
    /// Switch the stage preview to another monitor index.
    SwitchStageMonitor(usize),
    /// Start or stop the Companion Screen virtual display & streaming server.
    ToggleCompanion(bool),
    /// Toggle whether the Companion Screen QR code uses HTTPS (WebGPU/WebCodecs/Gamepad) or HTTP.
    SetCompanionHttps(bool),
    /// Update the Companion Screen latency/quality preset (`"ultra_low_latency"`, `"balanced"`, `"crisp"`).
    SetCompanionQuality(String),
    /// Enable or disable forwarding controller/touch/KBM input from the companion browser.
    SetCompanionInputEnabled(bool),
    /// Disconnect the currently paired companion device while keeping the server running.
    DisconnectCompanion,
    /// Move player pane `usize` directly onto the Companion Screen virtual display.
    MovePaneToCompanion(usize),
    /// Move player pane `usize` from the Companion Screen back onto Monitor 0.
    MovePaneFromCompanion(usize),
    /// Copy the Companion Screen pairing URL to the clipboard.
    CopyCompanionUrl(String),
    /// Trigger a controller haptic pulse.
    Haptic(peerparty_input::pad::Haptic),
}
