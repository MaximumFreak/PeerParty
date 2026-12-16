use peerparty_launcher_input::input_hub::KbmDeviceInfo;
use peerparty_launcher_input::pad::DeviceInfo;
use peerparty_launcher_input::stage::StageDevice;
use peerparty_launcher_layout::{StudioAction, StudioSync};
use peerparty_launcher_overlay as ui;
use peerparty_launcher_perf::{PerfFix, PerfHudMode, PerfPreset};
use peerparty_launcher_rt::launch_types::InstanceInputs;
use peerparty_launcher_rt::store::Prefs;
use peerparty_launcher_rt::t;
use peerparty_launcher_ui_kit::icons::Icon;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SnackTone {
    Ok,
    Error,
    PadConnected,
    PadDisconnected,
}

impl SnackTone {
    pub fn is_error(self) -> bool {
        matches!(self, SnackTone::Error)
    }
}

#[derive(Clone, Debug)]
pub struct SwitchGameRequest {
    pub key: String,
    pub name: String,
    pub args: Vec<String>,
    pub split_players: u8,
}

#[derive(Default)]
pub struct LibraryPanelOutcome {
    pub resume: bool,
    pub close_session: bool,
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
    #[default]
    Idle,
    Session,
}

/// Unified top-level tabs in the PeerParty shell: global launcher tabs stay pinned on the
/// left in their exact idle positions, with live session tabs appearing to their right.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellTab {
    Library,
    Players,
    Settings,
    Layout,
    Inputs,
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

    pub fn tabs(_has_library: bool) -> &'static [ShellTab] {
        &Self::ALL
    }
}

/// Snapshot of live session state displayed across the unified shell tabs.
#[derive(Clone, Debug, Default, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "read-only UI snapshot of orthogonal session toggles"
)]
pub struct ShellSessionView {
    pub game_name: String,
    pub player_count: usize,
    pub total_players: usize,
    pub players: Vec<ShellPlayerRow>,
    pub invites: Vec<ShellInviteRow>,
    pub game: ui::GameState,
    pub copies: Vec<ui::GameState>,
    pub focus_copy: usize,
    pub firewall: Option<ui::Firewall>,
    pub room_code: Option<String>,
    pub kbm_off: bool,
    pub kbm_player: Option<usize>,
    pub sync: StudioSync,
    pub fps_cap: u16,
    pub upscale: bool,
    pub render_scale: u8,
    pub pane_render_scales: Vec<u8>,
    pub pane_scale_overrides: Vec<Option<u8>>,
    pub pane_fps_caps: Vec<Option<u16>>,
    pub vram_budget_at_launch: bool,
    pub vram_budget_saved: bool,
    pub cpu_balance_at_launch: bool,
    pub cpu_balance_live: bool,
    pub priority_boost: bool,
    pub perf_hud: PerfHudMode,
    pub perf_hud_graph: bool,
    pub monitor_count: usize,
    pub closing: bool,
    pub inputs_ready: bool,
    pub profiles: Vec<InstanceInputs>,
    pub kbm_devices: Vec<KbmDeviceInfo>,
    pub pad_devices: Vec<DeviceInfo>,
    pub seated_pads: Vec<Vec<String>>,
    /// Active button combo / hotkey hint for opening the in-game PeerParty menu.
    pub overlay_hint: String,
    /// Whether per-display audio routing is currently enabled (Linux/SteamOS).
    #[cfg_attr(not(unix), allow(dead_code))]
    pub audio_per_display: bool,
    /// Selectable PipeWire audio outputs for per-player override (Linux/SteamOS).
    #[cfg_attr(not(unix), allow(dead_code))]
    pub audio_sinks: Vec<peerparty_launcher_sys::audio::AudioSinkOption>,
    /// Compact active audio output labels parallel to `players` (Linux/SteamOS).
    #[cfg_attr(not(unix), allow(dead_code))]
    pub player_audio_labels: Vec<String>,
}

impl ShellSessionView {
    pub fn copy_state(&self, idx: usize) -> &ui::GameState {
        self.copies.get(idx).unwrap_or(&self.game)
    }

    pub fn has_alerts(&self) -> bool {
        let game_alert = |g: &ui::GameState| {
            g.lan_unreachable.is_some_and(|n| n > 0)
                || g.other_version > 0
                || !g.layers_off.is_empty()
        };
        self.firewall.is_some() || game_alert(&self.game) || self.copies.iter().any(game_alert)
    }
}

/// Per-pane visual rendering state used by the zoomed-out shell to draw crisp dark
/// placeholder cards for panes not yet composited live on the GPU.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PaneVisualState {
    GpuLive,
    #[default]
    Starting,
    Waiting,
    FallbackLive,
    Closed,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ShellPlayerRow {
    pub index: usize,
    pub name: String,
    pub gone: bool,
    pub visual_state: PaneVisualState,
    pub muted: bool,
    pub zoomed: bool,
    pub pad_pressed: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ShellInviteRow {
    pub copy_idx: usize,
    pub seq: u64,
    pub from: String,
    pub name: String,
    pub kind: String,
    pub code: String,
}

/// Actions emitted by the unified shell back to `SessionHost` / the unified app loop.
#[derive(Clone)]
#[allow(clippy::large_enum_variant)]
pub enum ShellAction {
    Studio(StudioAction),
    Resume,
    CloseSession,
    SwitchGame(SwitchGameRequest),
    SyncPrefs(Prefs, Prefs),
    ToggleMute(usize),
    #[cfg(unix)]
    SetAudioPerDisplay(bool),
    #[cfg(unix)]
    CyclePlayerAudioSink(usize),
    ToggleZoom(usize),
    AcceptInvite(usize, u64),
    DeclineInvite(usize, u64),
    InviteAll(usize),
    InvitePeer {
        from_copy: usize,
        peer_id: String,
    },
    JoinPeer {
        copy_idx: usize,
        peer_id: String,
    },
    PasteCode(usize),
    TogglePeerMute {
        copy_idx: usize,
        peer_id: String,
        on: bool,
    },
    BlockPeer {
        copy_idx: usize,
        peer_id: String,
    },
    UnblockPeer {
        copy_idx: usize,
        peer_id: String,
    },
    FixFirewall(bool),
    ToggleKbmOff,
    AssignInputDevice {
        target: usize,
        device: StageDevice,
    },
    UnassignInputDevice {
        target: usize,
        device: StageDevice,
    },
    SetLiveProfile {
        target: usize,
        profile: InstanceInputs,
    },
    ApplyLivePreset(Vec<InstanceInputs>),
    SetSync(StudioSync),
    SetFpsCap(u16),
    SetUpscale(bool),
    SetRenderScale(u8),
    SetPaneRenderScale {
        index: usize,
        scale: Option<u8>,
    },
    SetPaneFpsCap {
        index: usize,
        cap: Option<u16>,
    },
    SetVramBudget(bool),
    SetCpuBalance(bool),
    SetPriorityBoost(bool),
    SetPerfHudMode(PerfHudMode),
    SetPerfHudGraph(bool),
    ApplyPerfPreset(PerfPreset),
    ApplyPerfFix(PerfFix),
    SavePerfDefaults,
    CopyRoomCode(String),
    SwitchStageMonitor(usize),
    Haptic(peerparty_launcher_input::pad::Haptic),
}
