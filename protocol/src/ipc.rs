//! The messages between the launcher and the hook in the game: one line of JSON each,
//! with its type in `t`.
//!
//! Up, hook to launcher (`HookMsg`): `state` (who we are, the players, the lobby,
//! invites waiting, settings), `open` (the game asked for an overlay page), `note` (a
//! result for the player, as a `Notice`), `local_saves`, `close`, `log`, `viewport` (the
//! game's frame size, window and graphics API), `surface` (the shared textures and fences
//! of its frames for a compositor, `frame_ring`).
//!
//! Down, launcher to hook (`HostMsg`): `invite`, `accept` / `decline`, `paste` / `copy`,
//! `join`, `block` / `unblock`, `mic` / `mute`, `set`, `overlay`, `pads_held`, `note` (a
//! line for the game's log), `frame` (the overlay frame's block), `instance` (this copy's
//! `InstanceSpec`, changed), `input_shm` (its virtual input block), `capture` (its frames
//! for a compositor, on or off, with the `frame_ring` block and the event to set).
//!
//! Notices carry a code and their arguments, so the launcher says them in the player's
//! language without matching English sentences. Their English (`Notice::title` and
//! `detail`) goes along too, for logs and for a reader that doesn't know the code.

use std::io::BufRead;

use crate::json::{Json, json_obj};

mod messages;

pub use messages::{HookMsg, HostMsg, SurfaceMsg, WinInput};

/// The longest line the launcher takes from the hook (a state with many players and
/// lobbies is a few tens of KB).
pub const MAX_HOOK_LINE: usize = 4 << 20;
/// The longest line the hook takes from the launcher (a frame name, settings, a paste).
pub const MAX_HOST_LINE: usize = 1 << 20;

/// Named Windows event the hook's invite thread watches (`--invite` / Invite button).
pub const INVITE_EVENT: &str = "Local\\peerparty.invite";
/// Named Windows event inviting from the last foreground game window.
pub const INVITE_LAST_EVENT: &str = "Local\\peerparty.invite.last";
/// Named Windows acknowledgement event signaled by the hook once it handles an invite trigger.
pub const INVITE_ACK_EVENT: &str = "Local\\peerparty.invite.ack";

/// The most items a notice's list keeps (services, layers), and the longest text kept.
const MAX_ITEMS: usize = 32;
const MAX_TEXT: usize = 4096;

/// Reads one line of at most `max` bytes into `buf`, without its `\n` or `\r\n`: false at
/// the end, on an error, or for a line that runs past `max` or the end of the stream
/// (the sender is broken: the connection ends rather than growing without end).
pub fn read_line_capped<R: BufRead>(r: &mut R, buf: &mut Vec<u8>, max: usize) -> bool {
    use std::io::Read;
    buf.clear();
    match r.by_ref().take(max as u64 + 1).read_until(b'\n', buf) {
        Ok(0) | Err(_) => false,
        Ok(_) if buf.last() == Some(&b'\n') => {
            buf.pop();
            if buf.last() == Some(&b'\r') {
                buf.pop();
            }
            true
        }
        Ok(_) => false,
    }
}

/// A message's type (`t`), whichever way it goes.
pub fn msg_type(v: &Json) -> Option<&str> {
    v.get("t").as_str()
}

fn text(v: &Json, key: &str) -> Option<String> {
    v.get_str(key).map(|s| s.chars().take(MAX_TEXT).collect())
}

fn texts(v: &Json, key: &str) -> Vec<String> {
    v.get(key)
        .as_arr()
        .iter()
        .filter_map(Json::as_str)
        .take(MAX_ITEMS)
        .map(|s| s.chars().take(MAX_TEXT).collect())
        .collect()
}

fn flag(v: &Json, key: &str) -> bool {
    v.get_bool(key) == Some(true)
}

/// Why there's nothing to invite to (hook/src/invite.rs `why_not_for`): the overlay's
/// note after Invite or a Join request, and the state's `invite_note`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InviteBlock {
    /// The game's online play is on these services' own servers (their labels).
    Official(Vec<String>),
    /// The game was started with Official Servers (`env::NETWORK`): PeerParty's
    /// networking is off for it.
    OfficialServers,
    /// The game hosts a room on PeerParty's Photon, which has no invites: its name.
    PhotonRoom(String),
    /// The layers the game's lobbies travel through are turned off (their ids).
    LayersOff(Vec<String>),
    /// The game's services carry no invite PeerParty can hand it (their labels).
    Unsupported(Vec<String>),
    /// In a lobby, but PeerParty hasn't learned how to hand it over yet.
    LearnFirst,
    /// Not hosting or in a game yet.
    HostFirst,
}

impl InviteBlock {
    /// Wire code identifying this block reason.
    pub fn code(&self) -> &'static str {
        match self {
            InviteBlock::Official(_) => "official",
            InviteBlock::OfficialServers => "official_servers",
            InviteBlock::PhotonRoom(_) => "photon_room",
            InviteBlock::LayersOff(_) => "layers_off",
            InviteBlock::Unsupported(_) => "unsupported",
            InviteBlock::LearnFirst => "learn_first",
            InviteBlock::HostFirst => "host_first",
        }
    }

    /// The hook's English for it.
    pub fn english(&self) -> String {
        match self {
            InviteBlock::Official(names) => format!(
                "This game's online play goes through {}'s own servers, which PeerParty can't invite through: use the game's own invites or room codes, or set it to PeerParty's own in this game's page in PeerParty (Advanced, Online services)",
                names.join(" and ")
            ),
            InviteBlock::OfficialServers => {
                "This game is set to Official Servers in PeerParty, so it plays online through its own servers: use the game's own invites, or switch it to PeerParty Network on its page in PeerParty".into()
            }
            InviteBlock::PhotonRoom(room) => {
                format!("This game has no invites: players on your network join your session from the game's own menu (room {room})")
            }
            InviteBlock::LayersOff(layers) => format!("Turned off for this game in PeerParty: {}", layers.join(", ")),
            InviteBlock::Unsupported(names) => format!("Not supported for this game yet: PeerParty can't hand it an invite through {}", names.join(" or ")),
            InviteBlock::LearnFirst => "Invite someone once from the game's friends list first. After that, Invite and Join work here".into(),
            InviteBlock::HostFirst => "Host or join a game first".into(),
        }
    }

    /// Serializes this block reason as JSON.
    pub fn to_json(&self) -> Json {
        match self {
            InviteBlock::Official(items)
            | InviteBlock::LayersOff(items)
            | InviteBlock::Unsupported(items) => {
                json_obj! { "code" => self.code(), "items" => items }
            }
            InviteBlock::PhotonRoom(room) => json_obj! { "code" => self.code(), "room" => room },
            InviteBlock::OfficialServers | InviteBlock::LearnFirst | InviteBlock::HostFirst => {
                json_obj! { "code" => self.code() }
            }
        }
    }

    /// Parses an [`InviteBlock`] from JSON.
    pub fn from_json(v: &Json) -> Option<InviteBlock> {
        Some(match v.get("code").as_str()? {
            "official" => InviteBlock::Official(texts(v, "items")),
            "official_servers" => InviteBlock::OfficialServers,
            "photon_room" => InviteBlock::PhotonRoom(text(v, "room")?),
            "layers_off" => InviteBlock::LayersOff(texts(v, "items")),
            "unsupported" => InviteBlock::Unsupported(texts(v, "items")),
            "learn_first" => InviteBlock::LearnFirst,
            "host_first" => InviteBlock::HostFirst,
            _ => return None,
        })
    }
}

/// What a notice is about. Its wire name is `as_str`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NoticeCode {
    /// An invite went: to one player (`name`) or to `count`.
    InviteSent,
    /// Invite found nothing to invite to (`reason`).
    CantInvite,
    /// No other player of this game to invite.
    NobodyToInvite,
    /// A player asked to join, and there's nothing to invite them to (`reason`).
    JoinAsked,
    /// Join's answer: already playing with that player (`name`).
    AlreadyTogether,
    /// Join's answer: that player (`name`) isn't anywhere to join yet.
    CantJoin,
    /// Join's answer: the game joins that player's (`name`) server only from its own
    /// server list.
    JoinInBrowser,
    /// Paste found nothing code-like on the clipboard.
    NoCodeToPaste,
    /// The game unlocked an achievement (`name`).
    Achievement,
    /// Free text (`fallback_title`, `fallback_detail`): an older hook's note.
    Text,
}

impl NoticeCode {
    /// All supported notice codes.
    pub const ALL: [NoticeCode; 10] = [
        NoticeCode::InviteSent,
        NoticeCode::CantInvite,
        NoticeCode::NobodyToInvite,
        NoticeCode::JoinAsked,
        NoticeCode::AlreadyTogether,
        NoticeCode::CantJoin,
        NoticeCode::JoinInBrowser,
        NoticeCode::NoCodeToPaste,
        NoticeCode::Achievement,
        NoticeCode::Text,
    ];

    /// Wire name for this notice code.
    pub fn as_str(self) -> &'static str {
        match self {
            NoticeCode::InviteSent => "invite_sent",
            NoticeCode::CantInvite => "cant_invite",
            NoticeCode::NobodyToInvite => "nobody_to_invite",
            NoticeCode::JoinAsked => "join_asked",
            NoticeCode::AlreadyTogether => "already_together",
            NoticeCode::CantJoin => "cant_join",
            NoticeCode::JoinInBrowser => "join_in_browser",
            NoticeCode::NoCodeToPaste => "no_code",
            NoticeCode::Achievement => "achievement",
            NoticeCode::Text => "text",
        }
    }

    /// Parses a wire name into a [`NoticeCode`].
    pub fn parse(s: &str) -> Option<NoticeCode> {
        NoticeCode::ALL.into_iter().find(|c| c.as_str() == s)
    }
}

/// A short message for the player about something they just did: the overlay shows it,
/// or a notification while the overlay is closed. Build one with its constructor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    /// Semantic code for this notice.
    pub code: NoticeCode,
    /// A player's name (an invite to one, Join's answers) or an achievement's.
    pub name: Option<String>,
    /// How many players an invite went to.
    pub count: Option<u64>,
    /// Why nothing could be invited to.
    pub reason: Option<InviteBlock>,
    /// The English title, for `Text` (and what a reader shows for a code it doesn't know).
    pub fallback_title: Option<String>,
    /// The English detail, for `Text` (and what a reader shows for a code it doesn't know).
    pub fallback_detail: Option<String>,
}

impl Notice {
    fn new(code: NoticeCode) -> Notice {
        Notice {
            code,
            name: None,
            count: None,
            reason: None,
            fallback_title: None,
            fallback_detail: None,
        }
    }

    /// An invite reached these players (by name).
    pub fn invite_sent(reached: &[String]) -> Notice {
        let mut n = Notice::new(NoticeCode::InviteSent);
        n.count = Some(reached.len() as u64);
        if let [one] = reached {
            n.name = Some(one.clone());
        }
        n
    }

    /// Builds a [`NoticeCode::CantInvite`] notice with `reason`.
    pub fn cant_invite(reason: InviteBlock) -> Notice {
        Notice {
            reason: Some(reason),
            ..Notice::new(NoticeCode::CantInvite)
        }
    }

    /// Builds a [`NoticeCode::NobodyToInvite`] notice.
    pub fn nobody_to_invite() -> Notice {
        Notice::new(NoticeCode::NobodyToInvite)
    }

    /// Builds a [`NoticeCode::JoinAsked`] notice with `reason`.
    pub fn join_asked(reason: InviteBlock) -> Notice {
        Notice {
            reason: Some(reason),
            ..Notice::new(NoticeCode::JoinAsked)
        }
    }

    /// Builds a [`NoticeCode::AlreadyTogether`] notice for `name`.
    pub fn already_together(name: &str) -> Notice {
        Notice {
            name: Some(name.into()),
            ..Notice::new(NoticeCode::AlreadyTogether)
        }
    }

    /// Builds a [`NoticeCode::CantJoin`] notice for `name`.
    pub fn cant_join(name: &str) -> Notice {
        Notice {
            name: Some(name.into()),
            ..Notice::new(NoticeCode::CantJoin)
        }
    }

    /// Builds a [`NoticeCode::JoinInBrowser`] notice for `name`.
    pub fn join_in_browser(name: &str) -> Notice {
        Notice {
            name: Some(name.into()),
            ..Notice::new(NoticeCode::JoinInBrowser)
        }
    }

    /// Builds a [`NoticeCode::NoCodeToPaste`] notice.
    pub fn no_code_to_paste() -> Notice {
        Notice::new(NoticeCode::NoCodeToPaste)
    }

    /// Builds a [`NoticeCode::Achievement`] notice for `name`.
    pub fn achievement(name: &str) -> Notice {
        Notice {
            name: Some(name.into()),
            ..Notice::new(NoticeCode::Achievement)
        }
    }

    /// Builds a free-text [`NoticeCode::Text`] notice.
    pub fn text(title: &str, detail: &str) -> Notice {
        Notice {
            fallback_title: Some(title.into()),
            fallback_detail: Some(detail.into()),
            ..Notice::new(NoticeCode::Text)
        }
    }

    /// Its title in English, as the hook's log and older launchers know it.
    pub fn title(&self) -> String {
        match self.code {
            NoticeCode::InviteSent => "Invite sent".into(),
            NoticeCode::CantInvite => "Can't invite".into(),
            NoticeCode::NobodyToInvite => "Nobody to invite".into(),
            NoticeCode::JoinAsked => "A player asked to join you".into(),
            NoticeCode::AlreadyTogether => "Already playing together".into(),
            NoticeCode::CantJoin => "Can't join".into(),
            NoticeCode::JoinInBrowser => "Join from the game's server list".into(),
            NoticeCode::NoCodeToPaste => "No code to paste".into(),
            NoticeCode::Achievement => "Achievement unlocked".into(),
            NoticeCode::Text => self.fallback_title.clone().unwrap_or_default(),
        }
    }

    /// Its detail in English.
    pub fn detail(&self) -> String {
        let name = self.name.as_deref().unwrap_or("That player");
        let reason = || {
            self.reason
                .as_ref()
                .map(InviteBlock::english)
                .unwrap_or_default()
        };
        match self.code {
            NoticeCode::InviteSent => match &self.name {
                Some(one) => format!("To {one}"),
                None => format!("To {} players", self.count.unwrap_or(0)),
            },
            NoticeCode::CantInvite | NoticeCode::JoinAsked => reason(),
            NoticeCode::NobodyToInvite => "No other player of this game is running on your network, or they're all with you already".into(),
            NoticeCode::AlreadyTogether => format!("You're already in {name}'s game"),
            NoticeCode::CantJoin => format!("{name} isn't in a game you can join yet"),
            NoticeCode::JoinInBrowser => format!("This game joins a server only from its own server list: find {name}'s game there"),
            NoticeCode::NoCodeToPaste => "Copy the room code first, then try again".into(),
            NoticeCode::Achievement => self.name.clone().unwrap_or_default(),
            NoticeCode::Text => self.fallback_detail.clone().unwrap_or_default(),
        }
    }

    /// The `note` message: its code and arguments, and its English as `title` / `detail`.
    pub fn to_json(&self) -> Json {
        let mut pairs = vec![
            ("t", Json::str("note")),
            ("code", Json::str(self.code.as_str())),
        ];
        if let Some(n) = &self.name {
            pairs.push(("name", Json::str(n.as_str())));
        }
        if let Some(c) = self.count {
            pairs.push(("count", Json::u64(c)));
        }
        if let Some(r) = &self.reason {
            pairs.push(("reason", r.to_json()));
        }
        pairs.push(("title", Json::str(self.title())));
        pairs.push(("detail", Json::str(self.detail())));
        Json::obj(pairs)
    }

    /// A `note` message. One without a code, or with one this build doesn't know, is
    /// `Text` with its `title` and `detail`.
    pub fn from_json(v: &Json) -> Notice {
        let code = v.get("code").as_str().and_then(NoticeCode::parse);
        let reason = InviteBlock::from_json(v.get("reason"));
        let known = match code {
            Some(NoticeCode::CantInvite | NoticeCode::JoinAsked) => reason.is_some(),
            Some(
                NoticeCode::AlreadyTogether
                | NoticeCode::CantJoin
                | NoticeCode::JoinInBrowser
                | NoticeCode::Achievement,
            ) => v.get("name").as_str().is_some(),
            Some(_) => true,
            None => false,
        };
        let Some(code) = code.filter(|c| known && *c != NoticeCode::Text) else {
            return Notice::text(
                &text(v, "title").unwrap_or_default(),
                &text(v, "detail").unwrap_or_default(),
            );
        };
        // A known code's English is made again from its arguments.
        Notice {
            code,
            name: text(v, "name"),
            count: v.get("count").as_u64(),
            reason,
            fallback_title: None,
            fallback_detail: None,
        }
    }
}

#[cfg(test)]
mod tests;
