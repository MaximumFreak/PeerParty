//! Host-crate callbacks wired by `peerparty_hook` at initialization time.
//!
//! Keeps `peerparty_hook_steam` decoupled from `hook`'s demonware, HTTPS, invite, IPC,
//! net, overlay, saves, import-swap, and window modules while preserving exact runtime
//! behavior.

use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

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

/// Timeouts for an outbound HTTPS pass-through request.
#[derive(Clone, Copy)]
pub struct Waits {
    pub connect: Duration,
    pub answer: Duration,
}

/// Minimal HTTP request representation passed from `hook::https`.
#[derive(Clone, Debug)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// Callbacks provided by the host `hook` crate.
#[derive(Clone, Copy)]
pub struct SteamHost {
    pub config_modes_official_now: fn(&'static str) -> bool,
    pub demonware_active: fn() -> bool,
    pub demonware_app_ticket: fn(u64, &[u8]) -> Vec<u8>,
    pub https_server: fn() -> Option<Ipv4Addr>,
    pub https_pass_on: fn(&'static str, &Request, Waits) -> Result<(u16, String), String>,
    pub invite_decision: fn(PeerId, &str, Option<&Lobby>) -> InviteDecision,
    pub invite_send: fn(Option<PeerId>, &str) -> usize,
    pub invite_send_lobby: fn(Option<PeerId>, Lobby) -> usize,
    pub ipc_connected: fn() -> bool,
    pub ipc_note_notice: fn(Notice),
    pub net_enabled: fn() -> bool,
    pub net_skip: fn(&str) -> bool,
    pub net_lan: fn() -> Option<&'static Lan>,
    pub net_lan_if_started: fn() -> Option<&'static Lan>,
    pub net_has_steam_front: fn() -> bool,
    pub net_companions_of: fn(PeerId) -> Vec<PeerId>,
    pub net_my_companions: fn() -> Vec<PeerId>,
    pub net_has_live_host: fn(PeerId) -> bool,
    pub net_set_presence: fn(&'static str, Vec<(String, String)>),
    pub net_subscribe_steam: fn(),
    pub net_take_steam: fn() -> Vec<Event>,
    pub net_ipfwd_hooks_connect: fn() -> bool,
    pub net_ipfwd_forwarded_peer: fn(SocketAddr) -> Option<PeerId>,
    pub net_vlan_active: fn() -> bool,
    pub net_vlan_ip_for_peer: fn(PeerId) -> Option<Ipv4Addr>,
    pub net_vlan_peer_for_ip: fn(Ipv4Addr) -> Option<PeerId>,
    pub overlay_invite_dialog: fn(&str, Option<Lobby>) -> bool,
    pub overlay_steam_dialog: fn(&str, Option<PeerId>) -> bool,
    pub saves_adopt_steam: fn(u64, u64, &[u64]),
    pub saves_earlier_own_steam_ids: fn() -> Vec<u64>,
    pub saves_first_slot: fn() -> Option<PeerId>,
    pub saves_learn: fn(&str, &str),
    pub saves_own_saves: fn() -> bool,
    pub saves_watching: fn() -> bool,
    pub saves_write_whole: fn(&Path, &[u8]) -> std::io::Result<()>,
    pub saves_vfs_slot_player_dir: fn() -> Option<(u32, PathBuf)>,
    pub saves_vfs_note_steam_remote: fn(),
    pub swap_register: fn(usize, &str, fn(&str) -> Option<usize>),
    pub window_session_slot: fn() -> Option<u32>,
}

static HOST: OnceLock<SteamHost> = OnceLock::new();

/// Registers the host `hook` crate's callbacks. Safe to call more than once.
pub fn set_host(host: SteamHost) {
    let _ = HOST.set(host);
}

#[inline]
fn host() -> Option<&'static SteamHost> {
    HOST.get()
}

pub(crate) mod modes {
    pub(crate) fn official_now(layer: &'static str) -> bool {
        super::host().is_some_and(|h| (h.config_modes_official_now)(layer))
    }
}

pub(crate) mod demonware {
    pub(crate) fn active() -> bool {
        super::host().is_some_and(|h| (h.demonware_active)())
    }

    pub(crate) mod auth {
        pub(crate) fn app_ticket(steam_id: u64, included: &[u8]) -> Vec<u8> {
            super::super::host().map_or_else(Vec::new, |h| (h.demonware_app_ticket)(steam_id, included))
        }
    }
}

pub(crate) mod https {
    use std::net::Ipv4Addr;

    pub(crate) mod server {
        pub(crate) use super::super::Request;
    }

    pub(crate) mod client {
        pub(crate) use super::super::Waits;
        use super::super::Request;

        pub(crate) fn pass_on(
            host: &'static str,
            req: &Request,
            waits: Waits,
        ) -> Result<(u16, String), String> {
            super::super::host()
                .ok_or_else(|| "host not registered".to_string())
                .and_then(|h| (h.https_pass_on)(host, req, waits))
        }
    }

    pub(crate) fn server() -> Option<Ipv4Addr> {
        super::host().and_then(|h| (h.https_server)())
    }
}

pub(crate) mod invite {
    use peerparty_core::{Lobby, PeerId};

    pub(crate) use super::InviteDecision as Decision;
    pub(crate) use peerparty_hook_rt::util::lobbychat;

    pub(crate) fn decision(from: PeerId, connect: &str, lobby: Option<&Lobby>) -> Decision {
        super::host().map_or(Decision::Auto, |h| (h.invite_decision)(from, connect, lobby))
    }

    pub(crate) fn send(to: Option<PeerId>, connect: &str) -> usize {
        super::host().map_or(0, |h| (h.invite_send)(to, connect))
    }

    pub(crate) fn send_lobby(to: Option<PeerId>, lobby: Lobby) -> usize {
        super::host().map_or(0, |h| (h.invite_send_lobby)(to, lobby))
    }
}

pub(crate) mod ipc {
    use peerparty_protocol::ipc::Notice;

    pub(crate) fn connected() -> bool {
        super::host().is_some_and(|h| (h.ipc_connected)())
    }

    pub(crate) fn note_notice(notice: Notice) {
        if let Some(h) = super::host() {
            (h.ipc_note_notice)(notice);
        }
    }
}

pub(crate) mod net {
    use peerparty_core::{Event, Lan, PeerId};

    pub(crate) const SERVER_NAME_KEY: &str = "peerparty:server_name";

    #[derive(Clone, Copy, PartialEq, Eq)]
    pub(crate) enum Front {
        Steam,
    }

    pub(crate) fn enabled() -> bool {
        super::host()
            .map_or_else(|| crate::config::HookConfig::global().active, |h| (h.net_enabled)())
    }

    pub(crate) fn skip(name: &str) -> bool {
        super::host().is_some_and(|h| (h.net_skip)(name))
    }

    pub(crate) fn lan() -> Option<&'static Lan> {
        super::host().and_then(|h| (h.net_lan)())
    }

    pub(crate) fn lan_if_started() -> Option<&'static Lan> {
        super::host().and_then(|h| (h.net_lan_if_started)())
    }

    pub(crate) fn fronts() -> Vec<Front> {
        if super::host().is_some_and(|h| (h.net_has_steam_front)()) {
            vec![Front::Steam]
        } else {
            Vec::new()
        }
    }

    pub(crate) fn companions_of(host: PeerId) -> Vec<PeerId> {
        super::host().map_or_else(Vec::new, |h| (h.net_companions_of)(host))
    }

    pub(crate) fn my_companions() -> Vec<PeerId> {
        super::host().map_or_else(Vec::new, |h| (h.net_my_companions)())
    }

    pub(crate) fn has_live_host(peer: PeerId) -> bool {
        super::host().is_some_and(|h| (h.net_has_live_host)(peer))
    }

    pub(crate) fn set_presence(source: &'static str, kv: Vec<(String, String)>) {
        if let Some(h) = super::host() {
            (h.net_set_presence)(source, kv);
        }
    }

    pub(crate) fn subscribe(_front: Front) {
        if let Some(h) = super::host() {
            (h.net_subscribe_steam)();
        }
    }

    pub(crate) fn take(_front: Front) -> Vec<Event> {
        super::host().map_or_else(Vec::new, |h| (h.net_take_steam)())
    }

    pub(crate) mod ipfwd {
        use std::net::SocketAddr;

        use peerparty_core::PeerId;

        pub(crate) fn hooks_connect() -> bool {
            super::super::host().is_some_and(|h| (h.net_ipfwd_hooks_connect)())
        }

        pub(crate) fn forwarded_peer(addr: SocketAddr) -> Option<PeerId> {
            super::super::host().and_then(|h| (h.net_ipfwd_forwarded_peer)(addr))
        }
    }

    pub(crate) mod vlan {
        use std::net::Ipv4Addr;

        use peerparty_core::PeerId;

        pub(crate) fn active() -> bool {
            super::super::host().is_some_and(|h| (h.net_vlan_active)())
        }

        pub(crate) fn vlan_ip_for_peer(peer: PeerId) -> Option<Ipv4Addr> {
            super::super::host().and_then(|h| (h.net_vlan_ip_for_peer)(peer))
        }

        pub(crate) fn peer_for_vlan_ip(ip: Ipv4Addr) -> Option<PeerId> {
            super::super::host().and_then(|h| (h.net_vlan_peer_for_ip)(ip))
        }
    }
}

pub(crate) mod overlay {
    use peerparty_core::{Lobby, PeerId};

    pub(crate) fn invite_dialog(connect: &str, lobby: Option<Lobby>) -> bool {
        super::host().is_some_and(|h| (h.overlay_invite_dialog)(connect, lobby))
    }

    pub(crate) fn steam_dialog(dialog: &str, peer: Option<PeerId>) -> bool {
        super::host().is_some_and(|h| (h.overlay_steam_dialog)(dialog, peer))
    }
}

pub(crate) mod saves {
    use std::path::{Path, PathBuf};

    use peerparty_core::PeerId;

    pub(crate) fn adopt_steam(own: u64, game: u64, earlier: &[u64]) {
        if let Some(h) = super::host() {
            (h.saves_adopt_steam)(own, game, earlier);
        }
    }

    pub(crate) fn earlier_own_steam_ids() -> Vec<u64> {
        super::host().map_or_else(Vec::new, |h| (h.saves_earlier_own_steam_ids)())
    }

    pub(crate) fn first_slot() -> Option<PeerId> {
        super::host().and_then(|h| (h.saves_first_slot)())
    }

    pub(crate) fn learn(lan: &str, main: &str) {
        if let Some(h) = super::host() {
            (h.saves_learn)(lan, main);
        }
    }

    pub(crate) fn own_saves() -> bool {
        super::host().is_some_and(|h| (h.saves_own_saves)())
    }

    pub(crate) fn watching() -> bool {
        super::host().is_some_and(|h| (h.saves_watching)())
    }

    pub(crate) fn write_whole(path: &Path, data: &[u8]) -> std::io::Result<()> {
        if let Some(h) = super::host() {
            (h.saves_write_whole)(path, data)
        } else {
            std::fs::write(path, data)
        }
    }

    #[cfg(test)]
    static TEST_VFS: peerparty_core::sync::traced::Mutex<Option<(u32, PathBuf)>> =
        peerparty_core::sync::traced::Mutex::new("steam.test_vfs", None);

    #[cfg(test)]
    pub(crate) fn set_test_vfs(slot_dir: Option<(u32, PathBuf)>) {
        *peerparty_hook_rt::sys::lock(&TEST_VFS) = slot_dir;
    }

    pub(crate) fn vfs_slot_player_dir() -> Option<(u32, PathBuf)> {
        #[cfg(test)]
        if let Some(v) = peerparty_hook_rt::sys::lock(&TEST_VFS).clone() {
            return Some(v);
        }
        super::host().and_then(|h| (h.saves_vfs_slot_player_dir)())
    }

    pub(crate) fn vfs_note_steam_remote() {
        if let Some(h) = super::host() {
            (h.saves_vfs_note_steam_remote)();
        }
    }
}

pub(crate) mod swap {
    pub(crate) fn register(base: usize, name: &str, resolve: fn(&str) -> Option<usize>) {
        if let Some(h) = super::host() {
            (h.swap_register)(base, name, resolve);
        }
    }
}

pub(crate) mod window {
    pub(crate) fn session_slot() -> Option<u32> {
        super::host().and_then(|h| (h.window_session_slot)())
    }
}
