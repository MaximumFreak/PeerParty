//! Overlay page enums, navigation inputs, commands, row model, and theme constants.

use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, Pos2, Stroke};
use peerparty_protocol::ipc::HostMsg;
use peerparty_rt::t;
use peerparty_ui_kit::icons::Icon;
use peerparty_ui_kit::theme::{self, TEXT};

pub(crate) const PANEL: Color32 = theme::SURFACE;
pub(crate) const PANEL_TOP: Color32 = theme::CARD_HI;
pub(crate) const ROW: Color32 = theme::CARD;
pub(crate) const ROW_SEL: Color32 = Color32::from_rgb(56, 94, 184);
pub(crate) const DIM: Color32 = theme::TEXT2;

/// How long Select waits after the selected row went away (`Overlay::sel_moved`).
pub(crate) const MOVED_HOLD: Duration = Duration::from_millis(300);
/// Room each side of the rows, inside their scroll area, for the selected row's glow.
pub(crate) const LIST_ROOM: f32 = 12.0;

/// How long Block waits for its second press, and how long Undo is offered after.
pub(crate) const BLOCK_ARMED: Duration = Duration::from_secs(5);
pub(crate) const BLOCK_UNDO: Duration = Duration::from_secs(30);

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
    pub(crate) fn tab(&self) -> Page {
        match self {
            Page::Profile(_) => Page::Players,
            Page::Details => Page::Network,
            p => p.clone(),
        }
    }
}

pub(crate) fn tab_name(p: &Page) -> &'static str {
    match p {
        Page::SplitScreen => t!("game.split_screen"),
        Page::Players => t!("overlay.tab_players"),
        _ => t!("overlay.tab_network"),
    }
}

pub(crate) fn tab_icon(p: &Page) -> Icon {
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
pub(crate) enum Action {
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
pub(crate) enum PageRef {
    Network,
    Details,
}

/// How a row reads: plainly, as a problem, or as good news.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Tone {
    Plain,
    Warn,
    Good,
}

pub(crate) struct Row {
    pub(crate) title: String,
    pub(crate) detail: String,
    /// A value shown on the right ("On", "Off", ...).
    pub(crate) value: String,
    pub(crate) main: Action,
    pub(crate) second: Action,
    /// North's: the row's details.
    pub(crate) third: Action,
    /// left / right
    pub(crate) change: Option<(Action, Action)>,
    pub(crate) main_label: &'static str,
    pub(crate) second_label: &'static str,
    pub(crate) third_label: &'static str,
    pub(crate) selectable: bool,
    /// A small heading over the rows after it.
    pub(crate) header: bool,
    /// A quiet line of text, at the foot of a page.
    pub(crate) note: bool,
    pub(crate) icon: Option<Icon>,
    pub(crate) tone: Tone,
    /// What the row is about, when its title doesn't say it alone (two invites or two
    /// players can read the same): see `key`.
    pub(crate) id: String,
}

impl Row {
    pub(crate) fn info(title: impl Into<String>, detail: impl Into<String>) -> Row {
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
    pub(crate) fn key(&self) -> String {
        if self.id.is_empty() {
            format!("{}\u{1f}{}", self.title, self.main_label)
        } else {
            self.id.clone()
        }
    }

    pub(crate) fn header(title: impl Into<String>) -> Row {
        Row {
            header: true,
            ..Row::info(title, "")
        }
    }

    pub(crate) fn note(text: impl Into<String>) -> Row {
        Row {
            note: true,
            ..Row::info(text, "")
        }
    }

    pub(crate) fn action(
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

    pub(crate) fn setting(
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
    pub(crate) fn toggle(
        title: impl Into<String>,
        detail: impl Into<String>,
        on: bool,
        main: Action,
    ) -> Row {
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

    pub(crate) fn icon(mut self, icon: Icon, tone: Tone) -> Row {
        self.icon = Some(icon);
        self.tone = tone;
        self
    }

    pub(crate) fn second(mut self, a: Action, label: &'static str) -> Row {
        self.second = a;
        self.second_label = label;
        self
    }

    pub(crate) fn third(mut self, a: Action, label: &'static str) -> Row {
        self.third = a;
        self.third_label = label;
        self
    }

    pub(crate) fn is_on(&self) -> bool {
        self.value == t!("common.on")
    }
}

/// A small left (`dir` -1) or right (1) pointing triangle centred on `c`.
pub(crate) fn arrow(p: &egui::Painter, c: Pos2, dir: f32) {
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
pub(crate) enum BlockState {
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

/// How long a toast stays on screen: enough to notice it in the corner of a game and read
/// longer notices without rushing (8–15 s by UTF-8 length, which tracks CJK reading time too).
pub(crate) fn toast_duration(title: &str, detail: &str) -> Duration {
    let bytes = title.len() + detail.len();
    Duration::from_secs((7 + bytes / 15).clamp(8, 15) as u64)
}
