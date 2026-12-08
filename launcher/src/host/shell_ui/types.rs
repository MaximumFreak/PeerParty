use crate::host::input_hub::KbmDeviceInfo;
use crate::host::layout_studio::{StudioAction, StudioSync};
use crate::host::pad::DeviceInfo;
use crate::host::perf::{PerfFix, PerfHudMode, PerfPreset};
use crate::host::ui;
use crate::launch::InstanceInputs;
use crate::t;
use crate::ui::icons::Icon;
use crate::ui::input_stage::StageDevice;
use crate::ui::store::Prefs;
use crate::ui::SwitchGameRequest;

/// Unified top-level tabs in the in-game shell: global launcher tabs stay pinned on the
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

    pub fn tabs(_has_library: bool) -> &'static [ShellTab] {
        &Self::ALL
    }
}

/// Snapshot of live session state displayed across the unified shell tabs.
#[derive(Clone, Debug, Default, PartialEq)]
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
    pub voice_muted: bool,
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
    #[allow(dead_code)]
    pub active_monitor: usize,
    #[allow(dead_code)]
    pub pad_active_mask: u32,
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
    pub audio_sinks: Vec<crate::host::audio::AudioSinkOption>,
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
        self.firewall.is_some()
            || game_alert(&self.game)
            || self.copies.iter().any(game_alert)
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
    #[allow(dead_code)]
    pub monitor: u8,
    #[allow(dead_code)]
    pub input_label: String,
    #[allow(dead_code)]
    pub has_pad: bool,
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
    ToggleVoiceMute(usize),
    AcceptInvite(usize, u64),
    DeclineInvite(usize, u64),
    InviteAll(usize),
    InvitePeer { from_copy: usize, peer_id: String },
    JoinPeer { copy_idx: usize, peer_id: String },
    PasteCode(usize),
    TogglePeerMute { copy_idx: usize, peer_id: String, on: bool },
    BlockPeer { copy_idx: usize, peer_id: String },
    UnblockPeer { copy_idx: usize, peer_id: String },
    FixFirewall(bool),
    #[allow(dead_code)]
    SwapSeats(usize, usize),
    #[allow(dead_code)]
    FreeSeat(usize),
    #[allow(dead_code)]
    HandKbm(Option<usize>),
    ToggleKbmOff,
    AssignInputDevice { target: usize, device: StageDevice },
    UnassignInputDevice { target: usize, device: StageDevice },
    SetLiveProfile { target: usize, profile: InstanceInputs },
    ApplyLivePreset(Vec<InstanceInputs>),
    SetSync(StudioSync),
    SetFpsCap(u16),
    SetUpscale(bool),
    SetRenderScale(u8),
    SetPaneRenderScale { index: usize, scale: Option<u8> },
    SetPaneFpsCap { index: usize, cap: Option<u16> },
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
    Haptic(crate::host::pad::Haptic),
}

