//! Host-crate callbacks wired by `peerparty_hook` at initialization time.
//!
//! Keeps `peerparty_hook_eos` decoupled from `hook`'s hub, invite, IPC, net, overlay,
//! saves, import-swap, and watch modules while preserving exact runtime behavior.

use std::path::Path;
use std::sync::OnceLock;

use peerparty_core::{Event, Lan, Lobby, PeerId};

/// Invite routing decision mirrored from `hook::invite::Decision`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum InviteDecision {
    Auto,
    Ask,
    Forced,
}

impl InviteDecision {
    /// Whether the game hears "received" (it hasn't yet).
    pub fn received(self) -> bool {
        self != InviteDecision::Forced
    }

    /// Whether the game hears "accepted".
    pub fn accept(self) -> bool {
        self != InviteDecision::Ask
    }
}

/// Callbacks provided by the host `hook` crate.
#[derive(Clone, Copy)]
pub struct EosHost {
    pub hub_steam_id: fn(PeerId) -> u64,
    pub hub_peer_of_steam_id: fn(u64) -> Option<PeerId>,
    pub hub_xuid: fn(PeerId) -> u64,
    pub hub_peer_of_xuid: fn(u64) -> Option<PeerId>,
    pub invite_connect_of_steam: fn() -> String,
    pub invite_decision: fn(PeerId, &str, Option<&Lobby>) -> InviteDecision,
    pub ipc_local_store: fn(&'static str, &Path),
    pub net_enabled: fn() -> bool,
    pub net_lan: fn() -> Option<&'static Lan>,
    pub net_subscribe_eos: fn(),
    pub net_take_eos: fn() -> Vec<Event>,
    pub net_set_presence: fn(&'static str, Vec<(String, String)>),
    pub overlay_visible: fn() -> bool,
    pub overlay_close: fn(),
    pub overlay_page: fn(&str, Option<PeerId>) -> bool,
    pub saves_write_whole: fn(&Path, &[u8]) -> std::io::Result<()>,
    pub swap_register: fn(usize, &str, fn(&str) -> Option<usize>),
    pub swap_patch_imports: fn(),
    pub watch_stop: fn(&str) -> !,
}

static HOST: OnceLock<EosHost> = OnceLock::new();

/// Registers the host `hook` crate's callbacks. Safe to call more than once.
pub fn set_host(host: EosHost) {
    let _ = HOST.set(host);
}

#[inline]
fn host() -> Option<&'static EosHost> {
    HOST.get()
}

pub(crate) mod hub {
    pub(crate) mod accounts {
        use peerparty_core::PeerId;

        pub(crate) fn steam_id(peer: PeerId) -> u64 {
            super::super::host().map_or(0, |h| (h.hub_steam_id)(peer))
        }

        pub(crate) fn peer_of_steam_id(id: u64) -> Option<PeerId> {
            super::super::host().and_then(|h| (h.hub_peer_of_steam_id)(id))
        }

        pub(crate) fn xuid(peer: PeerId) -> u64 {
            super::super::host().map_or(0, |h| (h.hub_xuid)(peer))
        }

        pub(crate) fn peer_of_xuid(xuid: u64) -> Option<PeerId> {
            super::super::host().and_then(|h| (h.hub_peer_of_xuid)(xuid))
        }
    }
}

pub(crate) mod invite {
    use peerparty_core::{Lobby, PeerId};

    use super::InviteDecision;
    use super::net::Front;

    pub(crate) fn connect_of(front: Front) -> String {
        match front {
            Front::Steam => super::host().map_or_else(String::new, |h| (h.invite_connect_of_steam)()),
            Front::Eos => String::new(),
        }
    }

    pub(crate) fn decision(from: PeerId, connect: &str, lobby: Option<&Lobby>) -> InviteDecision {
        super::host().map_or(InviteDecision::Auto, |h| (h.invite_decision)(from, connect, lobby))
    }
}

pub(crate) mod ipc {
    use std::path::Path;

    pub(crate) fn local_store(service: &'static str, path: &Path) {
        if let Some(h) = super::host() {
            (h.ipc_local_store)(service, path);
        }
    }
}

pub(crate) mod net {
    use peerparty_core::{Event, Lan};

    #[derive(Clone, Copy)]
    pub(crate) enum Front {
        Eos,
        Steam,
    }

    pub(crate) fn enabled() -> bool {
        super::host().is_some_and(|h| (h.net_enabled)())
    }

    pub(crate) fn lan() -> Option<&'static Lan> {
        super::host().and_then(|h| (h.net_lan)())
    }

    pub(crate) fn subscribe(_front: Front) {
        if let Some(h) = super::host() {
            (h.net_subscribe_eos)();
        }
    }

    pub(crate) fn take(_front: Front) -> Vec<Event> {
        super::host().map_or_else(Vec::new, |h| (h.net_take_eos)())
    }

    pub(crate) fn set_presence(source: &'static str, kv: Vec<(String, String)>) {
        if let Some(h) = super::host() {
            (h.net_set_presence)(source, kv);
        }
    }
}

pub(crate) mod overlay {
    use peerparty_core::PeerId;

    pub(crate) fn visible() -> bool {
        super::host().is_some_and(|h| (h.overlay_visible)())
    }

    pub(crate) fn close() {
        if let Some(h) = super::host() {
            (h.overlay_close)();
        }
    }

    pub(crate) fn page(page: &str, peer: Option<PeerId>) -> bool {
        super::host().is_some_and(|h| (h.overlay_page)(page, peer))
    }
}

pub(crate) mod saves {
    use std::path::Path;

    pub(crate) fn write_whole(path: &Path, data: &[u8]) -> std::io::Result<()> {
        if let Some(h) = super::host() {
            (h.saves_write_whole)(path, data)
        } else {
            std::fs::write(path, data)
        }
    }
}

pub(crate) mod swap {
    pub(crate) fn register(base: usize, name: &str, resolve: fn(&str) -> Option<usize>) {
        if let Some(h) = super::host() {
            (h.swap_register)(base, name, resolve);
        }
    }

    pub(crate) fn patch_imports() {
        if let Some(h) = super::host() {
            (h.swap_patch_imports)();
        }
    }
}

pub(crate) mod watch {
    pub(crate) fn stop(what: &str) -> ! {
        if let Some(h) = super::host() {
            (h.watch_stop)(what);
        }
        std::process::exit(1)
    }
}
