//! Host-crate callbacks wired by `peerparty_hook` at initialization time.

use std::path::Path;
use std::sync::OnceLock;

use peerparty_core::{Event, Lan, Lobby, PeerId};
use peerparty_protocol::ipc::Notice;

/// Invite routing decision mirrored from `hook::invite::Decision`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum InviteDecision {
    Auto,
    Ask,
    Forced,
}

impl InviteDecision {
    /// Whether the game hears "accepted".
    pub fn accept(self) -> bool {
        self != InviteDecision::Ask
    }
}

/// Callbacks provided by the host `hook` crate.
#[derive(Clone, Copy)]
pub struct GalaxyHost {
    pub invite_decision: fn(PeerId, &str, Option<&Lobby>) -> InviteDecision,
    pub invite_send: fn(Option<PeerId>, &str) -> usize,
    pub ipc_enabled: fn() -> bool,
    pub ipc_local_store: fn(&'static str, &Path),
    pub ipc_note_notice: fn(Notice),
    pub net_enabled: fn() -> bool,
    pub net_lan: fn() -> Option<&'static Lan>,
    pub net_set_presence: fn(&'static str, Vec<(String, String)>),
    pub net_subscribe_galaxy: fn(),
    pub net_take_galaxy: fn() -> Vec<Event>,
    pub overlay_visible: fn() -> bool,
    pub overlay_invite_dialog: fn(&str, Option<Lobby>) -> bool,
    pub saves_write_whole: fn(&Path, &[u8]) -> std::io::Result<()>,
}

static HOST: OnceLock<GalaxyHost> = OnceLock::new();

/// Registers the host `hook` crate's callbacks. Safe to call more than once.
pub fn set_host(host: GalaxyHost) {
    let _ = HOST.set(host);
}

#[inline]
fn host() -> Option<&'static GalaxyHost> {
    HOST.get()
}

pub(crate) mod invite {
    use peerparty_core::{Lobby, PeerId};

    pub(crate) use peerparty_hook_rt::util::lobbychat;

    pub(crate) fn decision(from: PeerId, connect: &str, lobby: Option<&Lobby>) -> super::InviteDecision {
        super::host().map_or(super::InviteDecision::Auto, |h| (h.invite_decision)(from, connect, lobby))
    }

    pub(crate) fn send(to: Option<PeerId>, connect: &str) -> usize {
        super::host().map_or(0, |h| (h.invite_send)(to, connect))
    }
}

pub(crate) mod ipc {
    use std::path::Path;

    use peerparty_protocol::ipc::Notice;

    pub(crate) fn enabled() -> bool {
        super::host().is_some_and(|h| (h.ipc_enabled)())
    }

    pub(crate) fn local_store(sdk: &'static str, path: &Path) {
        if let Some(h) = super::host() {
            (h.ipc_local_store)(sdk, path);
        }
    }

    pub(crate) fn note_notice(notice: Notice) {
        if let Some(h) = super::host() {
            (h.ipc_note_notice)(notice);
        }
    }
}

pub(crate) mod net {
    use peerparty_core::{Event, Lan};

    #[derive(Clone, Copy, PartialEq, Eq)]
    pub(crate) enum Front {
        Galaxy,
    }

    pub(crate) fn enabled() -> bool {
        super::host()
            .map_or_else(|| crate::config::HookConfig::global().active, |h| (h.net_enabled)())
    }

    pub(crate) fn lan() -> Option<&'static Lan> {
        super::host().and_then(|h| (h.net_lan)())
    }

    pub(crate) fn set_presence(source: &'static str, kv: Vec<(String, String)>) {
        if let Some(h) = super::host() {
            (h.net_set_presence)(source, kv);
        }
    }

    pub(crate) fn subscribe(_front: Front) {
        if let Some(h) = super::host() {
            (h.net_subscribe_galaxy)();
        }
    }

    pub(crate) fn take(_front: Front) -> Vec<Event> {
        super::host().map_or_else(Vec::new, |h| (h.net_take_galaxy)())
    }
}

pub(crate) mod overlay {
    use peerparty_core::Lobby;

    pub(crate) fn visible() -> bool {
        super::host().is_some_and(|h| (h.overlay_visible)())
    }

    pub(crate) fn invite_dialog(connect: &str, lobby: Option<Lobby>) -> bool {
        super::host().is_some_and(|h| (h.overlay_invite_dialog)(connect, lobby))
    }
}

pub(crate) mod saves {
    use std::path::Path;

    pub(crate) fn write_whole(path: &Path, data: &[u8]) -> std::io::Result<()> {
        super::host().map_or_else(
            || std::fs::write(path, data),
            |h| (h.saves_write_whole)(path, data),
        )
    }
}
