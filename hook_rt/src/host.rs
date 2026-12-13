//! Unified host-crate service bridge wired once by `peerparty_hook` at initialization time.
//!
//! Keeps the extracted `peerparty_hook_*` SDK crates decoupled from `hook`'s internal
//! modules (networking, HTTPS server, hub, invites, IPC, overlay, saves, import-swap,
//! windowing, and cross-SDK bridges) without duplicating per-SDK callback structs.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use peerparty_core::{Event, Lan, Lobby, PeerId};
use peerparty_protocol::ipc::Notice;
use windows_sys::Win32::Security::Cryptography::CERT_CONTEXT;

pub use crate::util::http::Request;

/// Timeouts for an outbound HTTPS pass-through request.
#[derive(Clone, Copy, Debug)]
pub struct Waits {
    pub connect: Duration,
    pub answer: Duration,
}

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

/// Unified callbacks provided by the host `hook` crate.
pub type HttpsPassOnFn = fn(&'static str, &Request, Waits) -> Result<(u16, String), String>;
pub type NetTakeOneFn =
    fn(net::Front, &dyn Fn(&Event) -> bool, &dyn Fn(&Event) -> bool) -> Option<Event>;
pub type SwapRegisterFn = fn(usize, &str, fn(&str) -> Option<usize>);

#[derive(Clone, Copy)]
pub struct HostServices {
    pub child_sdk_loaded: fn(&str),
    pub config_modes_official: fn(&'static str) -> bool,
    pub config_modes_official_now: fn(&'static str) -> bool,
    pub config_modes_is_official_mode: fn(&'static str) -> bool,
    pub curl_trace: fn() -> bool,
    pub curl_xcurl_traced: fn() -> bool,
    pub demonware_active: fn() -> bool,
    pub demonware_app_ticket: fn(u64, &[u8]) -> Vec<u8>,
    pub eos_product_user_id: fn(PeerId) -> String,
    pub https_server: fn() -> Option<Ipv4Addr>,
    pub https_serving: fn() -> bool,
    pub https_add_header: fn(&str, &str),
    pub https_pass_on: HttpsPassOnFn,
    pub https_tls_is_peerparty: fn(*const CERT_CONTEXT) -> bool,
    pub hub_my_steam_id: fn() -> u64,
    pub hub_steam_id: fn(PeerId) -> u64,
    pub hub_peer_of_steam_id: fn(u64) -> Option<PeerId>,
    pub hub_xuid: fn(PeerId) -> u64,
    pub hub_peer_of_xuid: fn(u64) -> Option<PeerId>,
    pub hub_xbox_chat_permission: fn(u64) -> (u32, u32),
    pub hub_xbox_privacy_generation: fn() -> u64,
    pub invite_connect_of: fn(net::Front) -> String,
    pub invite_decision: fn(PeerId, &str, Option<&Lobby>) -> InviteDecision,
    pub invite_send: fn(Option<PeerId>, &str) -> usize,
    pub invite_send_lobby: fn(Option<PeerId>, Lobby) -> usize,
    pub ipc_connected: fn() -> bool,
    pub ipc_enabled: fn() -> bool,
    pub ipc_local_store: fn(&'static str, &Path),
    pub ipc_note_notice: fn(Notice),
    pub ipc_on_this_pc: fn(PeerId) -> bool,
    pub net_enabled: fn() -> bool,
    pub net_skip: fn(&str) -> bool,
    pub net_lan: fn() -> Option<&'static Lan>,
    pub net_lan_if_started: fn() -> Option<&'static Lan>,
    pub net_fronts: fn() -> Vec<net::Front>,
    pub net_companions_of: fn(PeerId) -> Vec<PeerId>,
    pub net_my_companions: fn() -> Vec<PeerId>,
    pub net_has_live_host: fn(PeerId) -> bool,
    pub net_set_presence: fn(&'static str, Vec<(String, String)>),
    pub net_subscribe: fn(net::Front),
    pub net_take: fn(net::Front) -> Vec<Event>,
    pub net_take_one: NetTakeOneFn,
    pub net_ipfwd_active: fn() -> bool,
    pub net_ipfwd_hooks_connect: fn() -> bool,
    pub net_ipfwd_forwarded_peer: fn(SocketAddr) -> Option<PeerId>,
    pub net_vlan_active: fn() -> bool,
    pub net_vlan_ip_for_peer: fn(PeerId) -> Option<Ipv4Addr>,
    pub net_vlan_peer_for_ip: fn(Ipv4Addr) -> Option<PeerId>,
    pub net_vlan_own_virtual_ip: fn() -> Option<Ipv4Addr>,
    pub net_vlan_enter_game_caller: fn(),
    pub net_vlan_leave_game_caller: fn(),
    pub net_vlan_note_own_socket: fn(usize),
    pub net_vlan_other_slot_peer_for_backing: fn(IpAddr) -> Option<PeerId>,
    pub overlay_visible: fn() -> bool,
    pub overlay_close: fn(),
    pub overlay_page: fn(&str, Option<PeerId>) -> bool,
    pub overlay_invite_dialog: fn(&str, Option<Lobby>) -> bool,
    pub overlay_steam_dialog: fn(&str, Option<PeerId>) -> bool,
    pub saves_adopt_on: fn() -> bool,
    pub saves_adopt_steam: fn(u64, u64, &[u64]),
    pub saves_arm_now: fn(),
    pub saves_earlier_own_steam_ids: fn() -> Vec<u64>,
    pub saves_first_slot: fn() -> Option<PeerId>,
    pub saves_learn: fn(&str, &str),
    pub saves_own_saves: fn() -> bool,
    pub saves_set_aside_unreadable: fn(&Path, &str),
    pub saves_watching: fn() -> bool,
    pub saves_write_whole: fn(&Path, &[u8]) -> std::io::Result<()>,
    pub saves_vfs_slot_player_dir: fn() -> Option<(u32, PathBuf)>,
    pub saves_vfs_note_steam_remote: fn(),
    pub swap_register: SwapRegisterFn,
    pub swap_patch_imports: fn(),
    pub swap_importers_patched: fn(usize) -> usize,
    pub ugs_wanted: fn() -> bool,
    pub watch_stop: fn(&str) -> !,
    pub window_session_slot: fn() -> Option<u32>,
    pub xboxlive_learn: fn(u64),
    pub xboxlive_my_xuid: fn() -> Option<u64>,
    pub xboxlive_peer_of: fn(u64) -> Option<PeerId>,
}

static HOST: OnceLock<HostServices> = OnceLock::new();

/// Registers the host `hook` crate's callbacks. Safe to call more than once.
pub fn set_host(host: HostServices) {
    let _ = HOST.set(host);
}

#[inline]
fn host() -> Option<&'static HostServices> {
    HOST.get()
}

pub mod child {
    pub fn sdk_loaded(name: &str) {
        if let Some(h) = super::host() {
            (h.child_sdk_loaded)(name);
        }
    }
}

pub mod curl {
    pub fn trace() -> bool {
        super::host().is_some_and(|h| (h.curl_trace)())
    }

    pub fn xcurl_traced() -> bool {
        super::host().is_some_and(|h| (h.curl_xcurl_traced)())
    }
}

pub mod demonware {
    pub fn active() -> bool {
        super::host().is_some_and(|h| (h.demonware_active)())
    }

    pub mod auth {
        pub fn app_ticket(steam_id: u64, included: &[u8]) -> Vec<u8> {
            super::super::host()
                .map_or_else(Vec::new, |h| (h.demonware_app_ticket)(steam_id, included))
        }
    }
}

pub mod eos {
    use peerparty_core::PeerId;

    pub fn product_user_id(peer: PeerId) -> String {
        super::host().map_or_else(|| peer.hex(), |h| (h.eos_product_user_id)(peer))
    }
}

pub mod https {
    use std::net::Ipv4Addr;

    pub mod server {
        pub use super::super::Request;

        pub fn add_header(name: &str, value: &str) {
            if let Some(h) = super::super::host() {
                (h.https_add_header)(name, value);
            }
        }
    }

    pub mod client {
        use super::super::Request;
        pub use super::super::Waits;

        pub fn pass_on(
            host: &'static str,
            req: &Request,
            waits: Waits,
        ) -> Result<(u16, String), String> {
            super::super::host()
                .ok_or_else(|| "host not registered".to_string())
                .and_then(|h| (h.https_pass_on)(host, req, waits))
        }
    }

    pub mod tls {
        use windows_sys::Win32::Security::Cryptography::CERT_CONTEXT;

        pub fn is_peerparty(context: *const CERT_CONTEXT) -> bool {
            super::super::host().is_some_and(|h| (h.https_tls_is_peerparty)(context))
        }
    }

    pub fn server() -> Option<Ipv4Addr> {
        super::host().and_then(|h| (h.https_server)())
    }

    pub fn serving() -> bool {
        super::host().is_some_and(|h| (h.https_serving)())
    }
}

pub mod hub {
    pub mod accounts {
        use peerparty_core::PeerId;

        pub const XBOX_ALL_CHAT: u32 = 0x1F;

        pub fn my_steam_id() -> u64 {
            super::super::host().map_or(0, |h| (h.hub_my_steam_id)())
        }

        pub fn steam_id(peer: PeerId) -> u64 {
            super::super::host().map_or_else(
                || {
                    let b = [peer.0[0], peer.0[1], peer.0[2], peer.0[3]];
                    let account = u32::from_le_bytes(b) | 0x8000_0000;
                    (1u64 << 56) | (1u64 << 52) | (1u64 << 32) | u64::from(account)
                },
                |h| (h.hub_steam_id)(peer),
            )
        }

        pub fn peer_of_steam_id(id: u64) -> Option<PeerId> {
            super::super::host().and_then(|h| (h.hub_peer_of_steam_id)(id))
        }

        pub fn xuid(peer: PeerId) -> u64 {
            super::super::host().map_or(0, |h| (h.hub_xuid)(peer))
        }

        pub fn peer_of_xuid(xuid: u64) -> Option<PeerId> {
            super::super::host().and_then(|h| (h.hub_peer_of_xuid)(xuid))
        }

        pub fn xbox_chat_permission(target: u64) -> (u32, u32) {
            super::super::host()
                .map_or((XBOX_ALL_CHAT, 0), |h| (h.hub_xbox_chat_permission)(target))
        }

        pub fn xbox_privacy_generation() -> u64 {
            super::super::host().map_or(0, |h| (h.hub_xbox_privacy_generation)())
        }
    }
}

pub mod invite {
    use peerparty_core::{Lobby, PeerId};

    pub use super::InviteDecision as Decision;
    pub use crate::util::lobbychat;

    pub fn connect_of(front: super::net::Front) -> String {
        super::host().map_or_else(String::new, |h| (h.invite_connect_of)(front))
    }

    pub fn decision(from: PeerId, connect: &str, lobby: Option<&Lobby>) -> Decision {
        super::host().map_or(Decision::Auto, |h| {
            (h.invite_decision)(from, connect, lobby)
        })
    }

    pub fn send(to: Option<PeerId>, connect: &str) -> usize {
        super::host().map_or(0, |h| (h.invite_send)(to, connect))
    }

    pub fn send_lobby(to: Option<PeerId>, lobby: Lobby) -> usize {
        super::host().map_or(0, |h| (h.invite_send_lobby)(to, lobby))
    }
}

pub mod ipc {
    use std::path::Path;

    use peerparty_core::PeerId;
    use peerparty_protocol::ipc::Notice;

    pub fn connected() -> bool {
        super::host().is_some_and(|h| (h.ipc_connected)())
    }

    pub fn enabled() -> bool {
        super::host().is_some_and(|h| (h.ipc_enabled)())
    }

    pub fn local_store(service: &'static str, path: &Path) {
        if let Some(h) = super::host() {
            (h.ipc_local_store)(service, path);
        }
    }

    pub fn note_notice(notice: Notice) {
        if let Some(h) = super::host() {
            (h.ipc_note_notice)(notice);
        }
    }

    pub fn on_this_pc(peer: PeerId) -> bool {
        super::host().is_some_and(|h| (h.ipc_on_this_pc)(peer))
    }
}

pub mod modes {
    pub fn official(layer: &'static str) -> bool {
        super::host().is_some_and(|h| (h.config_modes_official)(layer))
    }

    pub fn official_now(layer: &'static str) -> bool {
        super::host().is_some_and(|h| (h.config_modes_official_now)(layer))
    }

    pub fn is_official_mode(layer: &'static str) -> bool {
        super::host().is_some_and(|h| (h.config_modes_is_official_mode)(layer))
    }
}

pub mod net {
    use peerparty_core::{Event, Lan, PeerId};

    pub const SERVER_NAME_KEY: &str = "peerparty:server_name";

    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum Front {
        Eos,
        Steam,
        Party,
        PlayFab,
        PfLobby,
        Galaxy,
        Ugs,
        RallyHere,
        Vivox,
        Gfwl,
    }

    pub fn enabled() -> bool {
        super::host().map_or_else(
            || crate::config::HookConfig::global().active,
            |h| (h.net_enabled)(),
        )
    }

    pub fn skip(name: &str) -> bool {
        super::host().is_some_and(|h| (h.net_skip)(name))
    }

    pub fn lan() -> Option<&'static Lan> {
        super::host().and_then(|h| (h.net_lan)())
    }

    pub fn lan_if_started() -> Option<&'static Lan> {
        super::host().and_then(|h| (h.net_lan_if_started)())
    }

    pub fn fronts() -> Vec<Front> {
        super::host().map_or_else(Vec::new, |h| (h.net_fronts)())
    }

    pub fn companions_of(host: PeerId) -> Vec<PeerId> {
        super::host().map_or_else(Vec::new, |h| (h.net_companions_of)(host))
    }

    pub fn my_companions() -> Vec<PeerId> {
        super::host().map_or_else(Vec::new, |h| (h.net_my_companions)())
    }

    pub fn has_live_host(peer: PeerId) -> bool {
        super::host().is_some_and(|h| (h.net_has_live_host)(peer))
    }

    pub fn set_presence(source: &'static str, kv: Vec<(String, String)>) {
        if let Some(h) = super::host() {
            (h.net_set_presence)(source, kv);
        }
    }

    pub fn subscribe(front: Front) {
        if let Some(h) = super::host() {
            (h.net_subscribe)(front);
        }
    }

    pub fn take(front: Front) -> Vec<Event> {
        super::host().map_or_else(Vec::new, |h| (h.net_take)(front))
    }

    pub fn take_one(
        front: Front,
        want: impl Fn(&Event) -> bool,
        others: impl Fn(&Event) -> bool,
    ) -> Option<Event> {
        super::host().and_then(|h| (h.net_take_one)(front, &want, &others))
    }

    pub mod ipfwd {
        use std::net::SocketAddr;

        use peerparty_core::PeerId;

        pub fn active() -> bool {
            super::super::host().is_some_and(|h| (h.net_ipfwd_active)())
        }

        pub fn hooks_connect() -> bool {
            super::super::host().is_some_and(|h| (h.net_ipfwd_hooks_connect)())
        }

        pub fn forwarded_peer(addr: SocketAddr) -> Option<PeerId> {
            super::super::host().and_then(|h| (h.net_ipfwd_forwarded_peer)(addr))
        }
    }

    pub mod vlan {
        use std::net::{IpAddr, Ipv4Addr};

        use peerparty_core::PeerId;

        pub struct GameCallerGuard;

        impl GameCallerGuard {
            pub fn enter() -> Self {
                if let Some(h) = super::super::host() {
                    (h.net_vlan_enter_game_caller)();
                }
                GameCallerGuard
            }
        }

        impl Drop for GameCallerGuard {
            fn drop(&mut self) {
                if let Some(h) = super::super::host() {
                    (h.net_vlan_leave_game_caller)();
                }
            }
        }

        pub fn active() -> bool {
            super::super::host().is_some_and(|h| (h.net_vlan_active)())
        }

        pub fn vlan_ip_for_peer(peer: PeerId) -> Option<Ipv4Addr> {
            super::super::host().and_then(|h| (h.net_vlan_ip_for_peer)(peer))
        }

        pub fn peer_for_vlan_ip(ip: Ipv4Addr) -> Option<PeerId> {
            super::super::host().and_then(|h| (h.net_vlan_peer_for_ip)(ip))
        }

        pub fn own_virtual_ip() -> Option<Ipv4Addr> {
            super::super::host().and_then(|h| (h.net_vlan_own_virtual_ip)())
        }

        pub fn note_own_socket(s: usize) {
            if let Some(h) = super::super::host() {
                (h.net_vlan_note_own_socket)(s);
            }
        }

        pub fn other_slot_peer_for_backing(ip: IpAddr) -> Option<PeerId> {
            super::super::host().and_then(|h| (h.net_vlan_other_slot_peer_for_backing)(ip))
        }
    }
}

pub mod overlay {
    use peerparty_core::{Lobby, PeerId};

    pub fn visible() -> bool {
        super::host().is_some_and(|h| (h.overlay_visible)())
    }

    pub fn close() {
        if let Some(h) = super::host() {
            (h.overlay_close)();
        }
    }

    pub fn page(page: &str, peer: Option<PeerId>) -> bool {
        super::host().is_some_and(|h| (h.overlay_page)(page, peer))
    }

    pub fn invite_dialog(connect: &str, lobby: Option<Lobby>) -> bool {
        super::host().is_some_and(|h| (h.overlay_invite_dialog)(connect, lobby))
    }

    pub fn steam_dialog(dialog: &str, peer: Option<PeerId>) -> bool {
        super::host().is_some_and(|h| (h.overlay_steam_dialog)(dialog, peer))
    }
}

pub mod saves {
    use std::path::{Path, PathBuf};

    use peerparty_core::PeerId;

    pub fn adopt_on() -> bool {
        super::host().is_some_and(|h| (h.saves_adopt_on)())
    }

    pub fn adopt_steam(own: u64, game: u64, earlier: &[u64]) {
        if let Some(h) = super::host() {
            (h.saves_adopt_steam)(own, game, earlier);
        }
    }

    pub fn arm_now() {
        if let Some(h) = super::host() {
            (h.saves_arm_now)();
        }
    }

    pub fn earlier_own_steam_ids() -> Vec<u64> {
        super::host().map_or_else(Vec::new, |h| (h.saves_earlier_own_steam_ids)())
    }

    pub fn first_slot() -> Option<PeerId> {
        super::host().and_then(|h| (h.saves_first_slot)())
    }

    pub fn learn(lan: &str, main: &str) {
        if let Some(h) = super::host() {
            (h.saves_learn)(lan, main);
        }
    }

    pub fn own_saves() -> bool {
        super::host().is_some_and(|h| (h.saves_own_saves)())
    }

    pub fn set_aside_unreadable(path: &Path, what: &str) {
        if let Some(h) = super::host() {
            (h.saves_set_aside_unreadable)(path, what);
        }
    }

    pub fn watching() -> bool {
        super::host().is_some_and(|h| (h.saves_watching)())
    }

    pub fn write_whole(path: &Path, data: &[u8]) -> std::io::Result<()> {
        if let Some(h) = super::host() {
            (h.saves_write_whole)(path, data)
        } else {
            std::fs::write(path, data)
        }
    }

    pub fn vfs_slot_player_dir() -> Option<(u32, PathBuf)> {
        super::host().and_then(|h| (h.saves_vfs_slot_player_dir)())
    }

    pub fn vfs_note_steam_remote() {
        if let Some(h) = super::host() {
            (h.saves_vfs_note_steam_remote)();
        }
    }
}

pub mod swap {
    pub fn register(base: usize, name: &str, resolve: fn(&str) -> Option<usize>) {
        if let Some(h) = super::host() {
            (h.swap_register)(base, name, resolve);
        }
    }

    pub fn patch_imports() {
        if let Some(h) = super::host() {
            (h.swap_patch_imports)();
        }
    }

    pub fn importers_patched(base: usize) -> usize {
        super::host().map_or(0, |h| (h.swap_importers_patched)(base))
    }
}

pub mod ugs {
    pub fn wanted() -> bool {
        super::host().is_some_and(|h| (h.ugs_wanted)())
    }
}

pub mod watch {
    pub fn stop(what: &str) -> ! {
        if let Some(h) = super::host() {
            (h.watch_stop)(what);
        }
        std::process::exit(1)
    }
}

pub mod window {
    pub fn session_slot() -> Option<u32> {
        super::host().and_then(|h| (h.window_session_slot)())
    }
}

pub mod xboxlive {
    use std::sync::atomic::{AtomicU64, Ordering};

    use peerparty_core::PeerId;

    static FALLBACK_XUID: AtomicU64 = AtomicU64::new(0);

    pub fn learn(xuid: u64) {
        if let Some(h) = super::host() {
            (h.xboxlive_learn)(xuid);
        } else if xuid != 0 {
            FALLBACK_XUID.store(xuid, Ordering::Relaxed);
        }
    }

    pub fn my_xuid() -> Option<u64> {
        if let Some(h) = super::host() {
            (h.xboxlive_my_xuid)()
        } else {
            let v = FALLBACK_XUID.load(Ordering::Relaxed);
            (v != 0).then_some(v)
        }
    }

    pub fn peer_of(xuid: u64) -> Option<PeerId> {
        super::host().and_then(|h| (h.xboxlive_peer_of)(xuid))
    }
}
