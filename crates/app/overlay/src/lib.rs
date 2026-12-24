//! The overlay's pages, drawn with egui into a software canvas (raster.rs).
//!
//! Built for controllers first: every page is a list of rows, one selected at a time.
//! Up / down (d-pad, stick, arrow keys) moves, south (A / Cross, Enter, Space) does the
//! row's main action, west (X / Square, the Delete or X key) its second one, north (Y /
//! Triangle, the Y key) its details, left / right changes a setting, the shoulders (Q /
//! E, Page Up / Down) switch pages, east (B / Circle, Escape) goes back and closes. The
//! mouse works too: hovering selects a row, clicking acts.
//!
//! It's for what can be done in the game now; how it looks and opens is set in the
//! PeerParty window. Two pages: Players (what keeps them out, invites, everyone once, in
//! groups) and Network (this PC's firewall, the home network, the internet); a
//! split-screen session has a third, Split screen, first. A player's page and the
//! connection details open from them, and B goes back.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

mod render;
mod rows;
#[cfg(test)]
mod tests_render;
#[cfg(test)]
mod tests_state;

pub use render::{background, panel_rect};

use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, Pos2, Rect, Stroke};
use peerparty_protocol::ipc::{HostMsg, InviteBlock, Notice};

use peerparty_input::pad::Style;
use peerparty_rt::t;
use peerparty_ui_kit::icons::Icon;
use peerparty_ui_kit::theme::{self, TEXT};

pub use peerparty_rt::game_state::*;

const PANEL: Color32 = theme::SURFACE;
const PANEL_TOP: Color32 = theme::CARD_HI;
const ROW: Color32 = theme::CARD;
const ROW_SEL: Color32 = Color32::from_rgb(56, 94, 184);
const DIM: Color32 = theme::TEXT2;

/// Active page displayed inside the in-game overlay.
#[derive(Clone, PartialEq, Debug)]
pub enum Page {
    /// A split-screen session's players on this PC (only in a session of two or more).
    SplitScreen,
    /// Connected and invited players list.
    Players,
    /// Firewall, LAN, and internet connectivity summary.
    Network,
    /// Profile detail page for the given player id.
    Profile(String),
    /// Network's connection details: the router, port forwarding, finding players.
    Details,
}

impl Page {
    /// The tab a page sits under.
    fn tab(&self) -> Page {
        match self {
            Page::Profile(_) => Page::Players,
            Page::Details => Page::Network,
            p => p.clone(),
        }
    }
}

fn tab_name(p: &Page) -> &'static str {
    match p {
        Page::SplitScreen => t!("game.split_screen"),
        Page::Players => t!("overlay.tab_players"),
        _ => t!("overlay.tab_network"),
    }
}

fn tab_icon(p: &Page) -> Icon {
    match p {
        Page::SplitScreen => Icon::Gamepad,
        Page::Players => Icon::People,
        _ => Icon::Wifi,
    }
}

/// Directional navigation edges pressed this frame.
#[derive(Default, Clone, Copy, Debug)]
pub struct NavDir {
    /// Move selection up.
    pub up: bool,
    /// Move selection down.
    pub down: bool,
    /// Adjust selected setting left or step previous.
    pub left: bool,
    /// Adjust selected setting right or step next.
    pub right: bool,
}

impl NavDir {
    /// Returns `true` if any directional edge fired this frame.
    pub fn any(&self) -> bool {
        self.up || self.down || self.left || self.right
    }
}

/// Face-button action edges pressed this frame.
#[derive(Default, Clone, Copy, Debug)]
pub struct NavAct {
    /// South (A / Cross, Enter, Space): the row's main action.
    pub select: bool,
    /// West (X / Square, Delete, X): the row's secondary action.
    pub second: bool,
    /// North (Y / Triangle): the row's details.
    pub third: bool,
    /// East (B / Circle, Escape): go back or close.
    pub back: bool,
}

impl NavAct {
    /// Returns `true` if any action edge fired this frame.
    pub fn any(&self) -> bool {
        self.select || self.second || self.third || self.back
    }
}

/// One frame's navigation, as edges (pressed this frame).
#[derive(Default, Clone, Copy, Debug)]
pub struct Nav {
    /// Directional movement / value-adjust edges.
    pub dir: NavDir,
    /// Face-button action edges.
    pub act: NavAct,
    /// Switch to the previous tab.
    pub prev_tab: bool,
    /// Switch to the next tab.
    pub next_tab: bool,
    /// Close the overlay immediately.
    pub close: bool,
}

impl Nav {
    /// Returns `true` if any navigation edge fired this frame.
    pub fn any(&self) -> bool {
        self.dir.any() || self.act.any() || self.prev_tab || self.next_tab || self.close
    }
}

/// What the overlay asks of the host.
pub enum Cmd {
    /// A command for the hook (ipc.rs).
    Hook(HostMsg),
    /// Close the overlay.
    Close,
    /// The global settings changed: save them and tell the hook what it needs.
    Prefs,
    /// A split-screen session: player `k`'s controller trades places with the next
    /// player's who plays with one.
    SwapSeat(usize),
    /// Player `k`'s controller is let go: the next controller used takes their seat.
    FreeSeat(usize),
    /// Adds another controller port to player `k` live mid-session (up to 8 per instance).
    AddPadSlot(usize),
    /// The keyboard and mouse go to the next (1) or previous (-1) player.
    KeyboardStep(i32),
    /// Open the live Layout Studio canvas over the split-screen panes.
    OpenLayoutStudio,
    /// Toggle WASAPI mute for this pane's game audio.
    ToggleGameAudioMute,
    /// Escalate from the compact pane overlay to the full Unified Shell (`ShellUi`).
    OpenFullMenu,
    /// Let the game through Windows Firewall (on public networks too, when true).
    FixFirewall(bool),
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Action {
    InviteAll,
    /// A split-screen session's seats (`Cmd::SwapSeat` and the others).
    SwapSeat(usize),
    FreeSeat(usize),
    AddPadSlot(usize),
    KeyboardStep(i32),
    ArrangePanes,
    /// Mute or unmute this pane's game audio (`Cmd::ToggleGameAudioMute`).
    ToggleGameAudioMute,
    /// Escalate to the full Unified Shell (`Cmd::OpenFullMenu`).
    OpenFullMenu,
    /// Copy the room code we're in; type the copied one into the game.
    CopyCode,
    PasteCode,
    /// Copy a local / virtual LAN / stand-in IP to the clipboard for typed-IP games.
    CopyMyIp,
    CopyMyStandIn,
    CopyPeerIp(usize),
    Invite(usize),
    Join(usize),
    Profile(usize),
    Block(usize),
    /// The player's microphone, in every voice chat of the game.
    ToggleMic,
    /// Mute or hear again this player's voice.
    ToggleMute(usize),
    /// Takes back the block just made (`Overlay::blocked`).
    Unblock,
    Accept(usize),
    Decline(usize),
    ToggleInternet,
    FixFirewall(bool),
    Open(PageRef),
    None,
}

/// A page a row opens (`Page` holds a String, so isn't Copy).
#[derive(Clone, Copy, PartialEq, Debug)]
enum PageRef {
    Network,
    Details,
}

/// How a row reads: plainly, as a problem, or as good news.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Tone {
    Plain,
    Warn,
    Good,
}

struct Row {
    title: String,
    detail: String,
    /// A value shown on the right ("On", "Off", ...).
    value: String,
    main: Action,
    second: Action,
    /// North's: the row's details.
    third: Action,
    /// left / right
    change: Option<(Action, Action)>,
    main_label: &'static str,
    second_label: &'static str,
    third_label: &'static str,
    selectable: bool,
    /// A small heading over the rows after it.
    header: bool,
    /// A quiet line of text, at the foot of a page.
    note: bool,
    icon: Option<Icon>,
    tone: Tone,
    /// What the row is about, when its title doesn't say it alone (two invites or two
    /// players can read the same): see `key`.
    id: String,
}

impl Row {
    fn info(title: impl Into<String>, detail: impl Into<String>) -> Row {
        Row {
            title: title.into(),
            detail: detail.into(),
            value: String::new(),
            main: Action::None,
            second: Action::None,
            third: Action::None,
            change: None,
            main_label: "",
            second_label: "",
            third_label: "",
            selectable: false,
            header: false,
            note: false,
            icon: None,
            tone: Tone::Plain,
            id: String::new(),
        }
    }

    /// The row across state updates: the selection stays on it while rows come and go
    /// round it. Its action can't be the key (`Accept(1)` is another invite once the
    /// first one is gone); its id, or else its title and button, can.
    fn key(&self) -> String {
        if self.id.is_empty() {
            format!("{}\u{1f}{}", self.title, self.main_label)
        } else {
            self.id.clone()
        }
    }

    fn header(title: impl Into<String>) -> Row {
        Row {
            header: true,
            ..Row::info(title, "")
        }
    }

    fn note(text: impl Into<String>) -> Row {
        Row {
            note: true,
            ..Row::info(text, "")
        }
    }

    fn action(
        title: impl Into<String>,
        detail: impl Into<String>,
        main: Action,
        main_label: &'static str,
    ) -> Row {
        Row {
            main,
            main_label,
            selectable: true,
            ..Row::info(title, detail)
        }
    }

    fn setting(
        title: impl Into<String>,
        detail: impl Into<String>,
        value: impl Into<String>,
        main: Action,
        change: (Action, Action),
    ) -> Row {
        Row {
            value: value.into(),
            main,
            main_label: t!("overlay.change"),
            change: Some(change),
            selectable: true,
            ..Row::info(title, detail)
        }
    }

    /// An On / Off setting: Select flips it, and left / right stay free for switching pages.
    fn toggle(title: impl Into<String>, detail: impl Into<String>, on: bool, main: Action) -> Row {
        Row {
            value: if on {
                t!("common.on")
            } else {
                t!("common.off")
            }
            .into(),
            main,
            main_label: t!("overlay.change"),
            selectable: true,
            ..Row::info(title, detail)
        }
    }

    fn icon(mut self, icon: Icon, tone: Tone) -> Row {
        self.icon = Some(icon);
        self.tone = tone;
        self
    }

    fn second(mut self, a: Action, label: &'static str) -> Row {
        self.second = a;
        self.second_label = label;
        self
    }

    fn third(mut self, a: Action, label: &'static str) -> Row {
        self.third = a;
        self.third_label = label;
        self
    }

    fn is_on(&self) -> bool {
        self.value == t!("common.on")
    }
}

/// How long Select waits after the selected row went away (`Overlay::sel_moved`).
const MOVED_HOLD: Duration = Duration::from_millis(300);
/// Room each side of the rows, inside their scroll area, for the selected row's glow.
const LIST_ROOM: f32 = 12.0;

/// A small left (`dir` -1) or right (1) pointing triangle centred on `c`.
fn arrow(p: &egui::Painter, c: Pos2, dir: f32) {
    let (w, h) = (4.0, 5.0);
    let pts = vec![
        Pos2::new(c.x + dir * w, c.y),
        Pos2::new(c.x - dir * w, c.y - h),
        Pos2::new(c.x - dir * w, c.y + h),
    ];
    p.add(egui::Shape::convex_polygon(pts, TEXT, Stroke::NONE));
}

/// Transient corner notification displayed outside the overlay panel.
pub struct Toast {
    /// Short notification heading.
    pub title: String,
    /// Supporting notification text.
    pub detail: String,
    /// Expiration timestamp.
    pub until: Instant,
}

/// Why the Players page was opened by the game (mutually exclusive intents).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PlayersMode {
    /// Opened normally by the user.
    #[default]
    Normal,
    /// Opened from the game's invite dialog: the Players page invites.
    Invite,
    /// Opened from the game's "Add friend" button: the Players page says first that
    /// everyone on it is a friend already (PeerParty has no friend requests).
    FriendAdd,
}

/// Two-step player block confirmation and post-block undo window.
enum BlockState {
    Idle,
    /// Block pressed once for this player (by id): a second press within `BLOCK_ARMED`
    /// blocks them.
    Armed {
        id: String,
        at: Instant,
    },
    /// The player just blocked: the Players page offers Undo for `BLOCK_UNDO`.
    Blocked {
        id: String,
        name: String,
        at: Instant,
    },
}

/// Controller-first in-game overlay UI state and software renderer entry point.
pub struct Overlay {
    /// Currently visible page.
    pub page: Page,
    /// Intent under which the Players page was opened.
    pub players_mode: PlayersMode,
    sel: usize,
    scroll_to_sel: bool,
    /// The selected row's `Row::key`, to find it again after a state update.
    sel_key: Option<String>,
    /// When the selected row went away and the selection moved to its neighbour: Select
    /// waits a moment (`MOVED_HOLD`), a press meant for the row that went doesn't act on
    /// the one that took its place.
    sel_moved: Option<Instant>,
    /// Latest synchronized game state from the hook.
    pub state: GameState,
    /// Display name of the running game.
    pub game_name: String,
    /// Active corner toast notifications.
    pub toasts: Vec<Toast>,
    /// What closes the overlay besides B (the footer).
    pub hotkey_hint: String,
    /// Controller glyph style for button prompts.
    pub style: Style,
    /// Optional contextual tip shown with the current page or row.
    pub tip: Option<String>,
    /// What just happened (an invite that went or couldn't), shown under the panel.
    pub notice: Option<(String, Instant)>,
    /// The firewall warning (mod.rs checks it), if any.
    pub firewall: Option<Firewall>,
    /// Where the panel was drawn last, in points.
    panel: Option<Rect>,
    /// Whether `frame` paints the panel's background itself (the host draws it once
    /// and keeps it instead: see `background`).
    pub paints_background: bool,
    block_state: BlockState,
    /// A split-screen session's players on this PC, for the Players page (the host
    /// fills it in while the overlay is open).
    pub seats: Option<Seats>,
    /// Whether this pane's game audio is muted via `AudioMixer`.
    pub audio_muted: bool,
    /// Optional active audio output label shown in the compact overlay's Game Audio row (Linux).
    pub audio_output: Option<String>,
    /// Live per-copy FPS from `PerfMonitor`.
    pub fps: Option<f32>,
    /// Live per-copy frame time in milliseconds from `PerfMonitor`.
    pub frame_ms: Option<f32>,
    /// True in composited sessions so players on non-main or shared monitors have a
    /// 1-press escape hatch to the full Unified Shell (`ShellUi`).
    pub can_open_full_menu: bool,
    /// The session shows one copy, so the full menu has no Layout tab.
    pub single_copy: bool,
    /// Optional monitor badge (e.g. `"M2"`) when running across multiple monitors.
    pub monitor_label: Option<String>,
}

/// The players of a split-screen session on this PC (`Overlay::seats`).
#[derive(Clone, Debug, PartialEq)]
pub struct Seats {
    /// Per-player seat status entries in slot order.
    pub players: Vec<PlayerSeat>,
    /// This overlay's player.
    pub me: usize,
    /// The player the keyboard and mouse go to (the pane with the focus), or None when
    /// keyboard and mouse are off for the games (controllers only).
    pub keyboard: Option<usize>,
}

/// One player of a split-screen session (`Seats`).
#[derive(Clone, Debug, PartialEq)]
pub struct PlayerSeat {
    /// What they play with now, in words.
    pub detail: String,
    /// Their controller can trade places with another player's.
    pub can_swap: bool,
    /// They hold a controller that can be let go.
    pub can_free: bool,
    /// Another controller port can be stacked onto this instance live mid-session.
    pub can_add_pad: bool,
}

/// How long Block waits for its second press, and how long Undo is offered after.
const BLOCK_ARMED: Duration = Duration::from_secs(5);
const BLOCK_UNDO: Duration = Duration::from_secs(30);

/// How long a toast stays on screen: enough to notice it in the corner of a game and read
/// longer notices without rushing (8–15 s by UTF-8 length, which tracks CJK reading time too).
fn toast_duration(title: &str, detail: &str) -> Duration {
    let bytes = title.len() + detail.len();
    Duration::from_secs((7 + bytes / 15).clamp(8, 15) as u64)
}

impl Overlay {
    /// Creates a new overlay instance for `game_name`.
    pub fn new(game_name: String) -> Overlay {
        Overlay {
            page: Page::Players,
            players_mode: PlayersMode::Normal,
            sel: 0,
            scroll_to_sel: false,
            sel_key: None,
            sel_moved: None,
            state: GameState::default(),
            game_name,
            toasts: Vec::new(),
            hotkey_hint: "Esc".into(),
            style: Style::Xbox,
            tip: None,
            notice: None,
            firewall: None,
            panel: None,
            paints_background: true,
            block_state: BlockState::Idle,
            seats: None,
            audio_muted: false,
            audio_output: None,
            fps: None,
            frame_ms: None,
            can_open_full_menu: false,
            single_copy: false,
            monitor_label: None,
        }
    }

    /// Returns `true` when the Players page was opened from the game's invite flow.
    pub fn invite_mode(&self) -> bool {
        self.players_mode == PlayersMode::Invite
    }

    /// Zero-based player slot for this overlay (used for accent color and `P{n}` badge).
    pub fn player_slot(&self) -> usize {
        self.seats
            .as_ref()
            .map_or(self.state.me_slot as usize, |s| s.me)
    }

    /// Distinct player accent color matching Layout Studio and Shell UI.
    pub fn player_accent(&self) -> Color32 {
        let colors = peerparty_layout::PLAYER_COLORS;
        colors[self.player_slot() % colors.len()]
    }

    /// Opens the overlay at `page`, optionally entering invite mode on the Players page.
    pub fn open(&mut self, page: Page, invite_mode: bool) {
        self.page = page;
        self.players_mode = if invite_mode {
            PlayersMode::Invite
        } else {
            PlayersMode::Normal
        };
        self.sel = 0;
        self.scroll_to_sel = true;
        self.sel_key = None;
        self.sel_moved = None;
    }

    /// Puts the selection back on its row after the rows changed under it (the hook's
    /// state adds and removes invites and problem rows above it). A row that is gone
    /// leaves the selection on the nearest one, for which Select waits a moment.
    pub(crate) fn follow_at(&mut self, rows: &[Row], now: Instant) {
        let Some(key) = self.sel_key.as_deref() else {
            return;
        };
        if rows
            .get(self.sel)
            .is_some_and(|r| r.selectable && r.key() == key)
        {
            return;
        }
        if let Some(i) = rows.iter().position(|r| r.selectable && r.key() == key) {
            self.sel = i;
        } else {
            let at = self.sel;
            if let Some(i) = (0..rows.len())
                .filter(|&i| rows[i].selectable)
                .min_by_key(|&i| i.abs_diff(at))
            {
                self.sel = i;
            }
            self.sel_moved = Some(now);
        }
        self.sel_key = rows.get(self.sel).filter(|r| r.selectable).map(Row::key);
        self.scroll_to_sel = true;
    }

    /// The hook's result to show (`note`).
    pub fn notice(&mut self, note: &Notice, visible: bool) {
        let (title, detail) = notice_text(note);
        self.note(title, detail, visible);
    }

    /// A result to show: under the panel while it's open, else as a notification.
    pub fn note(&mut self, title: String, detail: String, visible: bool) {
        if visible {
            let d = toast_duration(&title, &detail);
            self.notice = Some((format!("{title}: {detail}"), Instant::now() + d));
        } else {
            self.toast(title, detail);
        }
    }

    /// Queues a transient corner notification (keeping at most 3 visible).
    pub fn toast(&mut self, title: impl Into<String>, detail: impl Into<String>) {
        let (title, detail) = (title.into(), detail.into());
        let d = toast_duration(&title, &detail);
        let now = Instant::now();
        self.toasts.retain(|t| t.until > now);
        self.toasts.push(Toast {
            title,
            detail,
            until: now + d,
        });
        if self.toasts.len() > 3 {
            self.toasts.remove(0);
        }
    }

    /// Toasts that couldn't be seen for `d` stay that much longer.
    pub fn delay_toasts(&mut self, d: Duration) {
        for t in &mut self.toasts {
            t.until += d;
        }
    }

    /// Returns `true` if any corner toast notification has not yet expired.
    pub fn has_toasts(&self) -> bool {
        self.toasts.iter().any(|t| t.until > Instant::now())
    }
}
