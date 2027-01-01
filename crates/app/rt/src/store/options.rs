//! Persisted per-game options, global preferences, hotkeys, and update channel types.

use std::collections::HashMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Which GitHub release track to follow.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdateChannel {
    /// Stable tagged releases.
    #[default]
    Stable,
    /// Pre-release beta builds.
    Beta,
    /// Rolling nightly builds.
    Nightly,
}

/// Summary of the most recent clean run of a game on this machine.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct LastGoodRun {
    /// Number of players in the clean run.
    pub players: u8,
    /// SDK identifiers active during the clean run.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sdks: Vec<String>,
    /// Unix timestamp in seconds when the run succeeded.
    pub when: u64,
}

/// Split-screen opt-out toggle flags flattened into [`GameOptions`] JSON.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct SplitToggles {
    /// Turn off compositor-locked frame pacing (`--no-sync`; false = sync ON by default).
    pub split_no_sync: bool,
    /// Turn off Contrast Adaptive Sharpening (CAS) on upscaled panes (`--no-upscale`).
    pub split_no_upscale: bool,
    /// Turn off fair-share VRAM budget reporting (`--no-vram-budget`).
    pub split_no_vram_budget: bool,
    /// Turn off CPU core partitioning and worker thread scaling (`--no-cpu-balance`).
    pub split_no_cpu_balance: bool,
    /// Keep the PC's keyboard and mouse from reaching games in split screen (`--no-kbm`,
    /// controllers only), unless a player explicitly chose keyboard and mouse.
    pub split_no_kbm: bool,
}

/// Persisted per-game launch and compatibility options stored inside `ui.json`.
#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct GameOptions {
    /// Copies on this PC: 1, or 2–4 for local multiplayer / split screen.
    pub players: u8,
    /// Run all copies in one split-screen window (when `players >= 2`).
    pub split_screen: bool,
    /// Split-screen layout preset: "" (auto: side by side for 2, 2+1 for 3, grid for 4),
    /// "horizontal", "vertical", "top2", "bottom2", "grid", or "custom".
    pub split_layout: String,
    /// Saved normalized custom layout from Layout Studio (`slots:x,y,w,h,fit,aspect,z;...`).
    pub split_custom_layout: String,
    /// Split-screen launch staggering (`""` = smart ready-gate, `"0"` = at once, or seconds).
    pub split_stagger: String,
    /// Per-pane render resolution percentage (`--render-scale`; 0 = platform default, 1 = auto, else 33..=100).
    pub split_render_scale: u8,
    /// Per-copy FPS cap (`--fps`; default = match display refresh, `"1/2"`/`"1/3"`, or `15..=240`).
    pub split_fps: crate::launch_types::FpsCap,
    /// Split-screen opt-out toggle flags (flattened in `ui.json` for compatibility).
    #[serde(flatten)]
    pub split: SplitToggles,
    /// What each split-screen player plays with, by player: "auto", "kbm", "pad", or a
    /// pinned device token (`xinput:N`, `wgi:ID`, `hid:ID`); missing ones are "auto".
    pub split_inputs: Vec<String>,
    /// Friendly display names remembered for pinned device tokens (`xinput:0` -> name)
    /// so unplugged pinned devices still show a readable label.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub split_input_names: HashMap<String, String>,
    /// The monitor the split-screen window opens on (`--monitor`, from 1:
    /// `MonitorBounds::all`'s numbers); 0 or 1 is the main one.
    pub split_monitor: u8,
    /// Route each player's game audio to the display's linked audio output (`--audio-per-display`);
    /// `None` follows `Prefs::audio_per_display`.
    pub split_audio_per_display: Option<bool>,
    /// Start a Companion Screen virtual Display 2 streaming server for this split-screen game (`--companion`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub split_companion: bool,
    /// Optional per-player audio output overrides (`"auto"`, `"default"`, or PipeWire sink name).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub split_audio_outputs: Vec<String>,
    /// How the split-screen window shows the copies (`PEERPARTY_COMPOSITOR`): "" (the
    /// default: their frames, drawn on the GPU), "dwm" (their windows) or "pixels".
    pub compositor: String,
    // "Copy Player 1's saves to Player N" isn't kept here: it is for one start (the window's
    // `App::copy_saves`). A `copy_saves` an older ui.json has is ignored on reading and
    // gone at the next save.
    /// Extra command-line arguments passed when launching this game.
    pub args: String,
    /// A different program than the one found, chosen by the player.
    pub exe: Option<PathBuf>,
    /// This game's own answer for auto-accepting invites (`None` follows `Prefs`).
    pub auto_accept: Option<bool>,
    /// This game's own answer for enabling the in-game overlay (`None` follows `Prefs`).
    pub overlay: Option<bool>,
    /// This game's own answer for enabling voice chat (`None` follows `Prefs`).
    pub voice: Option<bool>,
    /// This game's own answer for copying saves for SteamID mode (`None` follows `Prefs`).
    pub steam_saves: Option<bool>,
    /// Per SDK ("photon", "eos", ...): "lan", "official" or "auto". Missing ones follow
    /// the global setting.
    pub modes: HashMap<String, String>,
    /// PeerParty layers turned off for this game (`PEERPARTY_SKIP`).
    pub skip: Vec<String>,
    /// Split screen's ways of fitting the game to its pane turned off for this game
    /// (`PEERPARTY_SCREEN_OFF`, `catalog::SCREEN_METHODS`): for finding which it needs.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub screen_off: Vec<String>,
    /// Official Servers, the game page's network switch (`PEERPARTY_NETWORK=official`):
    /// PeerParty's networking is off for this game, which talks to its own online
    /// services; only the local features run. `modes` and the networking layers in
    /// `skip` apply only with PeerParty Network (false, the default).
    pub official_servers: bool,
    /// The key players meet under (`PEERPARTY_GAME`); empty is the exe's name.
    pub game_key: String,
    /// Paths to companion executables (e.g. local bridge helpers and/or dedicated servers)
    /// started alongside the game in the same room and game key.
    ///
    /// Capped at [`MAX_COMPANION_SERVERS`], deduplicated, and skipping empty entries.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub companion_servers: Vec<String>,
    /// Legacy single-entry companion path retained for backwards-compatible deserialization.
    /// Merged into [`Self::companion_servers`] by [`Self::effective_companion_servers`].
    #[serde(default, skip_serializing)]
    pub companion_server: Option<String>,
    /// Players 2–16's saves: "" (each player's own, the default) or "shared" (player
    /// 1's, `PEERPARTY_SEPARATE_SAVES=0`).
    pub save_mode: String,
    /// A later player with no saves yet starts from a copy of player 1's.
    pub seed_saves: bool,
    /// Additional per-player save folders configured for this game.
    pub save_paths: Vec<String>,
    /// Folders shared across all local players instead of isolated per player.
    pub shared_save_paths: Vec<String>,
    /// The player a lone copy plays as (1–16; 0 is player 1).
    pub play_as: u8,
    /// Each copy started outside split screen runs as a one-copy session: the game in PeerParty's own
    /// borderless window (Windows). Off by default, not written when off.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub solo_compositor: bool,
    /// Summary of the last clean run (locally remembered, backward-compatible).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_good: Option<LastGoodRun>,
}

/// Maximum number of companion executables configured per game.
pub const MAX_COMPANION_SERVERS: usize = 4;

fn normalize_companion_list(items: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in items {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if out
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(trimmed))
        {
            continue;
        }
        out.push(trimmed.to_string());
        if out.len() >= MAX_COMPANION_SERVERS {
            break;
        }
    }
    out
}

impl GameOptions {
    /// Returns the deduplicated, trimmed list of configured companion executable paths
    /// (capped at [`MAX_COMPANION_SERVERS`]), merging any legacy `companion_server` entry
    /// first for backwards compatibility.
    pub fn effective_companion_servers(&self) -> Vec<String> {
        let legacy = self.companion_server.iter().cloned();
        let list = self.companion_servers.iter().cloned();
        normalize_companion_list(legacy.chain(list))
    }

    /// Whether at least one non-empty companion executable path is configured.
    pub fn has_companion_servers(&self) -> bool {
        !self.effective_companion_servers().is_empty()
    }

    /// Migrates any legacy `companion_server` entry into `companion_servers`, trims,
    /// removes empty entries, deduplicates, and caps at [`MAX_COMPANION_SERVERS`].
    pub fn normalize_companion_servers(&mut self) {
        self.companion_servers = self.effective_companion_servers();
        self.companion_server = None;
    }

    /// Appends a companion executable path if non-empty, not a duplicate, and under
    /// [`MAX_COMPANION_SERVERS`]. Returns `true` if the list changed.
    pub fn add_companion_server(&mut self, path: impl Into<String>) -> bool {
        self.normalize_companion_servers();
        if self.companion_servers.len() >= MAX_COMPANION_SERVERS {
            return false;
        }
        let candidate = path.into();
        let trimmed = candidate.trim();
        if trimmed.is_empty()
            || self
                .companion_servers
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(trimmed))
        {
            return false;
        }
        self.companion_servers.push(trimmed.to_string());
        true
    }

    /// Removes the companion executable at `index` (after normalizing legacy state).
    pub fn remove_companion_server(&mut self, index: usize) -> Option<String> {
        self.normalize_companion_servers();
        if index < self.companion_servers.len() {
            Some(self.companion_servers.remove(index))
        } else {
            None
        }
    }

    /// Clears all configured companion executables, including any legacy entry.
    pub fn clear_companion_servers(&mut self) {
        self.companion_servers.clear();
        self.companion_server = None;
    }

    /// Whether this game launches in a unified split-screen session.
    pub fn uses_split_screen(&self) -> bool {
        self.players >= 2 && self.split_screen
    }

    /// Whether a saved Layout Studio custom layout exists for the current player count.
    pub fn has_custom_layout(&self) -> bool {
        let want = usize::from(
            self.players
                .clamp(2, crate::launch_types::SplitScreen::MAX_INSTANCES as u8),
        );
        peerparty_protocol::session::LayoutPreset::parse_slots(&self.split_custom_layout)
            .is_some_and(|s| s.len() == want)
    }

    /// The layout preset name selected on the game page.
    pub fn effective_split_layout(&self) -> &'static str {
        match self.split_layout.as_str() {
            "custom" if self.has_custom_layout() => "custom",
            "horizontal" => "horizontal",
            "vertical" => "vertical",
            "top2" => "top2",
            "bottom2" => "bottom2",
            "grid" => "grid",
            "monitors" => "monitors",
            _ if self.players == 3 => "top2",
            _ if self.players >= 4 => "grid",
            _ => "horizontal",
        }
    }

    /// The value passed to `--layout` (resolving `"custom"` to its saved `slots:...` string).
    pub fn split_layout_arg(&self) -> String {
        let eff = self.effective_split_layout();
        if eff == "custom" {
            self.split_custom_layout.clone()
        } else {
            eff.to_string()
        }
    }

    /// Whether any active split-screen player is explicitly assigned keyboard and mouse
    /// (shared or pinned).
    pub fn has_kbm_player(&self) -> bool {
        let n = usize::from(
            self.players
                .clamp(2, crate::launch_types::SplitScreen::MAX_INSTANCES as u8),
        );
        (0..n).any(|k| {
            let p = self.split_profile(k);
            p.is_kbm_only() || p.has_pinned_kbm()
        })
    }

    /// Split-screen player `k`'s input token: "auto", "kbm", "pad", a device pin, or a
    /// compound `+`-joined profile token (`kb:...`, `mouse:...`, `xinput:0+xinput:1`, ...).
    pub fn split_input(&self, k: usize) -> String {
        crate::launch_types::SlotInput::named(self.split_inputs.get(k).map_or("", String::as_str))
            .unwrap_or_default()
            .to_arg()
    }

    /// Split-screen player `k`'s parsed composable `InstanceInputs` profile.
    pub fn split_profile(&self, k: usize) -> crate::launch_types::InstanceInputs {
        crate::launch_types::InstanceInputs::parse(
            self.split_inputs.get(k).map_or("", String::as_str),
        )
        .unwrap_or_default()
    }

    /// Saves composable `profile` for player `k`, automatically clearing any duplicate
    /// pinned keyboard, mouse, or controller from other instances so two players never
    /// fight over the same physical hardware.
    pub fn set_split_profile(&mut self, k: usize, profile: &crate::launch_types::InstanceInputs) {
        use crate::launch_types::{KbmDeviceBinding, PadPortBinding};
        let pinned_kb = match profile.keyboard {
            KbmDeviceBinding::Pinned(id) => Some(id),
            _ => None,
        };
        let pinned_ms = match profile.mouse {
            KbmDeviceBinding::Pinned(id) => Some(id),
            _ => None,
        };
        let pinned_pads: Vec<crate::DevicePin> = profile
            .pads
            .iter()
            .filter_map(|p| match *p {
                PadPortBinding::Pinned(pin) => Some(pin),
                _ => None,
            })
            .collect();
        for j in 0..self.split_inputs.len() {
            if j == k {
                continue;
            }
            let mut other = self.split_profile(j);
            let mut changed = false;
            if let Some(id) = pinned_kb
                && other.keyboard == KbmDeviceBinding::Pinned(id)
            {
                other.keyboard = KbmDeviceBinding::None;
                changed = true;
            }
            if let Some(id) = pinned_ms
                && other.mouse == KbmDeviceBinding::Pinned(id)
            {
                other.mouse = KbmDeviceBinding::None;
                changed = true;
            }
            if !pinned_pads.is_empty() {
                let was_single_pad_only = other.pads.len() == 1
                    && other.keyboard == KbmDeviceBinding::Shared
                    && other.mouse == KbmDeviceBinding::Shared;
                let before = other.pads.len();
                other.pads.retain(
                    |p| !matches!(p, PadPortBinding::Pinned(pin) if pinned_pads.contains(pin)),
                );
                if other.pads.len() != before {
                    if was_single_pad_only && other.pads.is_empty() {
                        other = crate::launch_types::InstanceInputs::auto();
                    }
                    changed = true;
                }
            }
            if changed {
                if other.mode != crate::launch_types::InstanceInputMode::WatchOnly
                    && other.keyboard == KbmDeviceBinding::None
                    && other.mouse == KbmDeviceBinding::None
                    && other.pads.is_empty()
                {
                    other = crate::launch_types::InstanceInputs::auto();
                }
                if let Some(slot) = self.split_inputs.get_mut(j) {
                    *slot = other.to_token();
                }
            }
        }
        self.set_split_input(k, &profile.to_token());
    }

    /// Records a human-friendly display name for a pinned device `token`.
    pub fn remember_input_name(&mut self, token: &str, friendly_name: &str) {
        let name = friendly_name.trim();
        if !token.is_empty() && !name.is_empty() {
            self.split_input_names
                .insert(token.to_string(), name.to_string());
        }
    }

    /// Sets player `k`'s raw split-screen input token, padding earlier slots with `"auto"`.
    pub fn set_split_input(&mut self, k: usize, v: &str) {
        if self.split_inputs.len() <= k {
            self.split_inputs.resize(k + 1, "auto".into());
        }
        if let Some(slot) = self.split_inputs.get_mut(k) {
            *slot = v.into();
        }
    }

    /// Assigns `token` to player `k`, clearing any duplicate pin on another player so two
    /// players never fight over the same physical device, and remembers its friendly name.
    pub fn set_split_device(&mut self, k: usize, token: &str, friendly_name: Option<&str>) {
        let profile = crate::launch_types::InstanceInputs::parse(token).unwrap_or_default();
        let canonical = profile.to_token();
        if let Some(name) = friendly_name {
            self.remember_input_name(&canonical, name);
        }
        self.set_split_profile(k, &profile);
    }

    /// `--inputs`' value for the players there are, or None when they're all "auto".
    pub fn split_inputs_arg(&self) -> Option<String> {
        let n = usize::from(
            self.players
                .clamp(2, crate::launch_types::SplitScreen::MAX_INSTANCES as u8),
        );
        let v: Vec<String> = (0..n).map(|k| self.split_input(k)).collect();
        v.iter().any(|i| i != "auto").then(|| v.join(","))
    }

    /// Comma-separated `--audio-outputs` value for active players, or `None` if all are blank.
    pub fn split_audio_outputs_arg(&self) -> Option<String> {
        let n = usize::from(
            self.players
                .clamp(2, crate::launch_types::SplitScreen::MAX_INSTANCES as u8),
        );
        let active = self
            .split_audio_outputs
            .get(..self.split_audio_outputs.len().min(n))
            .unwrap_or(&self.split_audio_outputs);
        active
            .iter()
            .any(|s| !s.trim().is_empty())
            .then(|| active.join(","))
    }

    /// Effective render scale percentage (`RENDER_SCALE_AUTO`, or `MIN_RENDER_SCALE..=100`).
    /// Unconfigured (`0`) defaults to `RENDER_SCALE_AUTO` on SteamOS handhelds (keeping
    /// handheld panels native while downscaling 1080p/1440p/4K external displays) and
    /// `100` (Native) on desktop PCs.
    pub fn effective_split_render_scale(&self) -> u8 {
        if self.split_render_scale == peerparty_protocol::session::RENDER_SCALE_AUTO {
            peerparty_protocol::session::RENDER_SCALE_AUTO
        } else if self.split_render_scale == 0 {
            if crate::steamos::is_steamos() {
                peerparty_protocol::session::RENDER_SCALE_AUTO
            } else {
                100
            }
        } else if self.split_render_scale >= 100 {
            100
        } else {
            self.split_render_scale
                .clamp(peerparty_protocol::session::MIN_RENDER_SCALE, 100)
        }
    }

    /// The settings a game can answer for itself (`None` follows `Prefs`), each with its
    /// field in `Prefs`.
    pub(super) fn own_answers(&self) -> [OwnAnswer; 4] {
        [
            (self.auto_accept, |p| &mut p.auto_accept),
            (self.overlay, |p| &mut p.overlay),
            (self.voice, |p| &mut p.voice),
            (self.steam_saves, |p| &mut p.steam_saves),
        ]
    }
}

type OwnAnswer = (Option<bool>, fn(&mut Prefs) -> &mut bool);

impl Default for GameOptions {
    fn default() -> Self {
        GameOptions {
            players: 1,
            split_screen: false,
            split_layout: String::new(),
            split_custom_layout: String::new(),
            split_stagger: String::new(),
            split_render_scale: 0,
            split_fps: crate::launch_types::FpsCap::Display,
            split: SplitToggles::default(),
            split_inputs: Vec::new(),
            split_input_names: HashMap::new(),
            split_monitor: 0,
            split_audio_per_display: None,
            split_companion: false,
            split_audio_outputs: Vec::new(),
            compositor: String::new(),
            args: String::new(),
            exe: None,
            auto_accept: None,
            overlay: None,
            voice: None,
            steam_saves: None,
            modes: HashMap::new(),
            skip: Vec::new(),
            screen_off: Vec::new(),
            official_servers: false,
            game_key: String::new(),
            companion_servers: Vec::new(),
            companion_server: None,
            save_mode: String::new(),
            seed_saves: false,
            save_paths: Vec::new(),
            shared_save_paths: Vec::new(),
            play_as: 0,
            solo_compositor: false,
            last_good: None,
        }
    }
}

/// Which hotkeys open the overlay. The keyboard ones are the stores' own (Steam and GOG
/// Shift+Tab, Epic Shift+F3, EA Shift+F1, Ubisoft Shift+F2); one whose store's overlay
/// is in the game is left to that overlay.
#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Hotkeys {
    /// Open overlay with Shift+Tab (Steam/GOG).
    pub shift_tab: bool,
    /// Open overlay with Shift+F3 (Epic).
    pub shift_f3: bool,
    /// Open overlay with Shift+F1 (EA).
    pub shift_f1: bool,
    /// Open overlay with Shift+F2 (Ubisoft).
    pub shift_f2: bool,
    /// The Home / Xbox Guide / PS button.
    pub guide: bool,
    /// A controller chord the player recorded in the overlay (host::pad's button bits,
    /// two or more), held for a second; 0 = none. Replaces the fixed View + Menu chord,
    /// which Windows uses for its on-screen keyboard (a saved `combo` is ignored).
    pub chord: u32,
}

impl Default for Hotkeys {
    fn default() -> Self {
        Hotkeys {
            shift_tab: true,
            shift_f3: true,
            shift_f1: false,
            shift_f2: false,
            guide: true,
            chord: 0,
        }
    }
}

/// Presentation and feedback preference toggles flattened into [`Prefs`] JSON.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct UiPrefs {
    /// Corner notifications (invites, players arriving) while the overlay is closed.
    pub toasts: bool,
    /// The overlay's Game Bar tip has been shown.
    pub guide_tip_shown: bool,
    /// Lighting and animations in the window and the overlay (off also when Windows'
    /// animation effects are off).
    pub effects: bool,
    /// Subtle controller rumble micro-pulses on navigation and game launch (Linux / Steam Deck).
    pub haptics: bool,
    /// Show live RTSS-style frametime graph inside the performance HUD (Compact/Full modes).
    pub perf_hud_graph: bool,
    /// Route each split-screen player's game audio to the sound device linked to their
    /// display on Linux/SteamOS multi-monitor sessions. Off by default (opt-in).
    pub audio_per_display: bool,
}

impl Default for UiPrefs {
    fn default() -> Self {
        Self {
            toasts: true,
            guide_tip_shown: false,
            effects: true,
            haptics: true,
            perf_hud_graph: true,
            audio_per_display: false,
        }
    }
}

/// Settings for every game, changed in the launcher window's Settings page or the
/// overlay. A game started from a shortcut or Steam reads them too.
#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Prefs {
    /// The name other players see, in every service (Steam's persona name, EOS and GOG
    /// display names, PlayFab, Unity). Empty: the Windows user name.
    pub name: String,
    /// The name a second copy of a game on this PC goes by (`PEERPARTY_OTHER_NAME`; the
    /// third onwards numbered). Empty: `name` with "(2)". Shown only on a game page set
    /// to two players, or with a copy running.
    pub other_name: String,
    /// Name for split-screen player 3 (`--names` overrides it). Empty: `name (3)`.
    pub third_name: String,
    /// Name for split-screen player 4 (`--names` overrides it). Empty: `name (4)`.
    pub fourth_name: String,
    /// Names for players 5..16 (index 0 is player 5). Empty entries fall back to `name (N)`.
    #[serde(default)]
    pub extra_names: Vec<String>,
    /// Invites from other players are accepted without asking. Off: the overlay asks.
    pub auto_accept: bool,
    /// Whether the in-game overlay is enabled by default.
    pub overlay: bool,
    /// Hotkey bindings that open the in-game overlay.
    pub hotkeys: Hotkeys,
    /// Overlay size, 0.75 to 1.5.
    pub overlay_scale: f32,
    /// Button glyphs: "auto" (the pad in use), "xbox", "playstation" or "nintendo".
    pub glyphs: String,
    /// How the overlay is drawn: "auto", "window" (a window over the game) or "ingame"
    /// (inside the game's own frames).
    pub draw: String,
    /// Per SDK: "lan", "official" or "auto" (see the per-game `modes`).
    pub modes: HashMap<String, String>,
    /// Whether voice chat is enabled by default.
    pub voice: bool,
    /// A game given a SteamID of its own for this PC (the "Steam player ID" mode) starts
    /// its saves keyed by SteamID from a copy of the ones it had (`PEERPARTY_STEAM_SAVES=0`
    /// when off). On by default.
    pub steam_saves: bool,
    /// Internet play: a room code (`PEERPARTY_ROOM`) shared with the friends to play
    /// with over the internet. Empty: local network only.
    pub room: String,
    /// Public sessions (`PEERPARTY_PUBLIC`): also find anyone online playing the same
    /// game through PeerParty. Off by default.
    pub public: bool,
    /// The name public players see (`PEERPARTY_PUBLIC_NAME`). Empty: `name`, else
    /// "Player-" and the start of this PC's key.
    pub public_name: String,
    /// Voice and party chat with public players (`PEERPARTY_PUBLIC_VOICE`). Off by
    /// default: strangers hear the microphone only once the player says so. Room and
    /// LAN players always have voice.
    pub public_voice: bool,
    /// The internet switch (`PEERPARTY_INTERNET=0` when off): the room and public
    /// sessions are kept but not used, local network only. On by default; the overlay's
    /// Internet page flips it while a game runs.
    pub internet: bool,
    /// The interface language: a code from `i18n::LANGS`, or empty for the system's.
    pub language: String,
    /// Presentation and feedback preference toggles (flattened in `ui.json`).
    #[serde(flatten)]
    pub ui: UiPrefs,
    /// In-game per-pane performance HUD preset: "off" (default), "minimal", "compact", or "full".
    #[serde(default)]
    pub perf_hud: String,
    /// Optional zero-knowledge UDP relay ("host:port", `PEERPARTY_INET_RELAY`) for
    /// symmetric NAT / CGNAT traversal when direct hole punching fails.
    #[serde(default)]
    pub relay: String,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs {
            name: String::new(),
            other_name: String::new(),
            third_name: String::new(),
            fourth_name: String::new(),
            extra_names: Vec::new(),
            auto_accept: false,
            overlay: true,
            hotkeys: Hotkeys::default(),
            overlay_scale: 1.0,
            glyphs: "auto".into(),
            draw: "auto".into(),
            modes: HashMap::new(),
            voice: true,
            steam_saves: true,
            room: String::new(),
            public: false,
            public_name: String::new(),
            public_voice: false,
            internet: true,
            language: String::new(),
            ui: UiPrefs::default(),
            perf_hud: "off".into(),
            relay: String::new(),
        }
    }
}

/// The SDKs that can use official servers instead of PeerParty's own stand-ins
/// (`catalog::mode_sdks`): each one's id, name and mode by default. The last isn't a
/// service: whether the game gets a SteamID of its own for this PC ("lan"), keeps
/// steam_api's ("official"), or the first unless the Steam client runs it.
pub fn sdk_modes() -> impl Iterator<Item = (&'static str, &'static str, &'static str)> {
    peerparty_protocol::catalog::mode_sdks().map(|s| (s.id, s.label, s.default_mode.as_str()))
}

impl Prefs {
    /// The settings that apply to `game`: these, with its own answers on top.
    pub fn effective_for(&self, game: &GameOptions) -> Prefs {
        let mut p = self.clone();
        for (own, field) in game.own_answers() {
            if let Some(v) = own {
                *field(&mut p) = v;
            }
        }
        p
    }

    /// A game's mode for an SDK: its own, else the global one, else the default.
    pub fn mode(&self, game: &GameOptions, sdk: &str) -> String {
        game.modes
            .get(sdk)
            .or_else(|| self.modes.get(sdk))
            .cloned()
            .unwrap_or_else(|| {
                sdk_modes()
                    .find(|m| m.0 == sdk)
                    .map_or("lan", |m| m.2)
                    .to_string()
            })
    }

    /// Configured name for local player `slot` (0 = player 1, 1 = player 2, ... up to 15).
    /// Returns `""` when unset so callers fall back to `name (slot + 1)`.
    pub fn local_name(&self, slot: u32) -> &str {
        match slot {
            0 => self.name.as_str(),
            1 => self.other_name.as_str(),
            2 => self.third_name.as_str(),
            3 => self.fourth_name.as_str(),
            s => self
                .extra_names
                .get((s - 4) as usize)
                .map_or("", String::as_str),
        }
    }

    /// Sets the configured name for local player `slot` (0..MAX_PLAYERS), trimming trailing
    /// empty entries from `extra_names` so `ui.json` stays compact.
    pub fn set_local_name(&mut self, slot: u32, value: String) {
        if slot >= peerparty_protocol::saves::MAX_PLAYERS {
            return;
        }
        match slot {
            0 => self.name = value,
            1 => self.other_name = value,
            2 => self.third_name = value,
            3 => self.fourth_name = value,
            s => {
                let idx = (s - 4) as usize;
                if value.is_empty() && idx >= self.extra_names.len() {
                    return;
                }
                if self.extra_names.len() <= idx {
                    self.extra_names.resize(idx + 1, String::new());
                }
                if let Some(slot) = self.extra_names.get_mut(idx) {
                    *slot = value;
                }
                while self.extra_names.last().is_some_and(|n| n.is_empty()) {
                    self.extra_names.pop();
                }
            }
        }
    }
}

impl crate::launch_types::SplitScreen {
    /// Players 3..N with no `--names` of their own get the ones in Settings
    /// (`Prefs::local_name`); players 1 and 2 have theirs from the environment
    /// (`PEERPARTY_NAME`, `PEERPARTY_OTHER_NAME`).
    pub fn fill_names(&mut self, prefs: &Prefs) {
        let cap = self.instances.min(Self::MAX_INSTANCES);
        for slot in 2..cap {
            let saved = prefs.local_name(slot).trim();
            if saved.is_empty() || self.name(slot).is_some() {
                continue;
            }
            if self.names.len() <= slot as usize {
                self.names.resize(slot as usize + 1, String::new());
            }
            if let Some(entry) = self.names.get_mut(slot as usize) {
                *entry = saved.chars().take(32).collect();
            }
        }
    }
}
