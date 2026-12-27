//! Learned invite templates: captures a game's own invite format when it names
//! the current lobby id, and fills it with whichever lobby we are in later.

use peerparty_core::sync::traced::Mutex;

use super::delivery::current_lobby;
use super::types::{CODE_PREFIX, JOIN_REQUEST};
use crate::log;
use crate::net;

/// Where the lobby id goes in a learned invite.
const LOBBY_MARK: &str = "{peerparty:lobby}";

/// Cached load state of this game's learned invite template (read once from disk).
enum LearnState {
    Unprobed,
    None,
    Learned(String),
}

static LEARNED: Mutex<LearnState> = Mutex::new("invite.learned", LearnState::Unprobed);

fn learned_path() -> Option<std::path::PathBuf> {
    let name = crate::util::local_store::file_name(&net::game_key())?;
    Some(crate::util::local_store::sdk_dir("invite-templates")?.join(format!("{name}.txt")))
}

fn learned() -> Option<String> {
    let mut l = crate::sys::lock(&LEARNED);
    if matches!(*l, LearnState::Unprobed) {
        let loaded = learned_path()
            .and_then(|p| crate::util::local_store::read_to_string_bounded(&p, 64 * 1024).ok())
            .map(|t| t.trim().to_string())
            .filter(|t| t.contains(LOBBY_MARK));
        *l = match loaded {
            Some(t) => LearnState::Learned(t),
            None => LearnState::None,
        };
    }
    match &*l {
        LearnState::Learned(t) => Some(t.clone()),
        LearnState::Unprobed | LearnState::None => None,
    }
}

/// The template of an invite that names `lobby_id`: the id swapped for the mark.
pub(super) fn template_of(connect: &str, lobby_id: &str) -> Option<String> {
    let c = connect.trim();
    if c.is_empty()
        || lobby_id.len() < 4
        || c.starts_with(CODE_PREFIX)
        || c == JOIN_REQUEST
        || !c.contains(lobby_id)
    {
        return None;
    }
    Some(c.replace(lobby_id, LOBBY_MARK))
}

/// A learned invite for the lobby `lobby_id`.
pub(super) fn fill(template: &str, lobby_id: &str) -> String {
    template.replace(LOBBY_MARK, lobby_id)
}

/// Keeps the game's own invite as this game's template when it names the lobby we're in.
pub(super) fn learn(connect: &str) {
    let Some(lobby) = current_lobby() else { return };
    let Some(t) = template_of(connect, &lobby.id) else {
        return;
    };
    if learned().as_deref() == Some(t.as_str()) {
        return;
    }
    let saved = learned_path().is_some_and(|p| {
        p.parent()
            .is_some_and(|d| std::fs::create_dir_all(d).is_ok())
            && crate::saves::write_whole(&p, t.as_bytes()).is_ok()
    });
    *crate::sys::lock(&LEARNED) = LearnState::Learned(t);
    log!(
        "invite: learned this game's invite from its own (the lobby id in it){}; peerparty's Invite and Join use it from now on",
        if saved {
            ", kept for next time"
        } else {
            ", for this run only (couldn't save it)"
        }
    );
}

/// The game's own invite, learned earlier, for the lobby we're in now.
pub(super) fn learned_connect() -> Option<String> {
    let t = learned()?;
    Some(fill(&t, &current_lobby()?.id))
}
