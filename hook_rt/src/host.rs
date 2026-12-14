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

/// Per-layer mode configuration callbacks.
#[derive(Clone, Copy)]
pub struct ConfigServices {
    pub modes_official: fn(&'static str) -> bool,
    pub modes_official_now: fn(&'static str) -> bool,
    pub modes_is_official_mode: fn(&'static str) -> bool,
}

/// Local HTTPS server, pass-through client, and TLS inspection callbacks.
#[derive(Clone, Copy)]
pub struct HttpsServices {
    pub server: fn() -> Option<Ipv4Addr>,
    pub serving: fn() -> bool,
    pub add_header: fn(&str, &str),
    pub pass_on: HttpsPassOnFn,
    pub tls_is_peerparty: fn(*const CERT_CONTEXT) -> bool,
    pub schannel_active: fn() -> bool,
    pub schannel_host: fn(&str) -> bool,
}

/// Cross-platform account identity and privacy mapping callbacks.
#[derive(Clone, Copy)]
pub struct HubServices {
    pub my_steam_id: fn() -> u64,
    pub steam_id: fn(PeerId) -> u64,
    pub peer_of_steam_id: fn(u64) -> Option<PeerId>,
    pub xuid: fn(PeerId) -> u64,
    pub peer_of_xuid: fn(u64) -> Option<PeerId>,
    pub xbox_chat_permission: fn(u64) -> (u32, u32),
    pub xbox_privacy_generation: fn() -> u64,
}

/// Session and lobby invite routing callbacks.
#[derive(Clone, Copy)]
pub struct InviteServices {
    pub connect_of: fn(net::Front) -> String,
    pub decision: fn(PeerId, &str, Option<&Lobby>) -> InviteDecision,
    pub send: fn(Option<PeerId>, &str) -> usize,
    pub send_lobby: fn(Option<PeerId>, Lobby) -> usize,
}

/// Launcher IPC pipe callbacks.
#[derive(Clone, Copy)]
pub struct IpcServices {
    pub connected: fn() -> bool,
    pub enabled: fn() -> bool,
    pub local_store: fn(&'static str, &Path),
    pub note_notice: fn(Notice),
    pub on_this_pc: fn(PeerId) -> bool,
}

/// IP-forwarding subsystem callbacks under `net::ipfwd`.
#[derive(Clone, Copy)]
pub struct NetIpfwdServices {
    pub active: fn() -> bool,
    pub hooks_connect: fn() -> bool,
    pub forwarded_peer: fn(SocketAddr) -> Option<PeerId>,
}

/// Virtual LAN subsystem callbacks under `net::vlan`.
#[derive(Clone, Copy)]
pub struct NetVlanServices {
    pub active: fn() -> bool,
    pub ip_for_peer: fn(PeerId) -> Option<Ipv4Addr>,
    pub peer_for_ip: fn(Ipv4Addr) -> Option<PeerId>,
    pub own_virtual_ip: fn() -> Option<Ipv4Addr>,
    pub enter_game_caller: fn(),
    pub leave_game_caller: fn(),
    pub note_own_socket: fn(usize),
    pub other_slot_peer_for_backing: fn(IpAddr) -> Option<PeerId>,
}

/// Core networking, event bus, IP-forwarding, and VLAN callbacks.
#[derive(Clone, Copy)]
pub struct NetServices {
    pub enabled: fn() -> bool,
    pub skip: fn(&str) -> bool,
    pub is_service_host: fn(&str) -> bool,
    pub lan: fn() -> Option<&'static Lan>,
    pub lan_if_started: fn() -> Option<&'static Lan>,
    pub fronts: fn() -> Vec<net::Front>,
    pub companions_of: fn(PeerId) -> Vec<PeerId>,
    pub my_companions: fn() -> Vec<PeerId>,
    pub has_live_host: fn(PeerId) -> bool,
    pub set_presence: fn(&'static str, Vec<(String, String)>),
    pub subscribe: fn(net::Front),
    pub take: fn(net::Front) -> Vec<Event>,
    pub take_one: NetTakeOneFn,
    pub ipfwd: NetIpfwdServices,
    pub vlan: NetVlanServices,
}

/// In-game overlay UI callbacks.
#[derive(Clone, Copy)]
pub struct OverlayServices {
    pub visible: fn() -> bool,
    pub close: fn(),
    pub page: fn(&str, Option<PeerId>) -> bool,
    pub invite_dialog: fn(&str, Option<Lobby>) -> bool,
    pub steam_dialog: fn(&str, Option<PeerId>) -> bool,
}

/// Save-file isolation, adoption, and VFS callbacks.
#[derive(Clone, Copy)]
pub struct SavesServices {
    pub adopt_on: fn() -> bool,
    pub adopt_steam: fn(u64, u64, &[u64]),
    pub arm_now: fn(),
    pub earlier_own_steam_ids: fn() -> Vec<u64>,
    pub first_slot: fn() -> Option<PeerId>,
    pub learn: fn(&str, &str),
    pub own_saves: fn() -> bool,
    pub set_aside_unreadable: fn(&Path, &str),
    pub watching: fn() -> bool,
    pub write_whole: fn(&Path, &[u8]) -> std::io::Result<()>,
    pub vfs_slot_player_dir: fn() -> Option<(u32, PathBuf)>,
    pub vfs_note_steam_remote: fn(),
}

/// Process lifecycle, import-table swap, module watch, and window slot callbacks.
#[derive(Clone, Copy)]
pub struct ProcessServices {
    pub child_sdk_loaded: fn(&str),
    pub screen_prefs_get_value_hooked: fn() -> bool,
    pub screen_prefs_is_default: fn(&str) -> Option<bool>,
    pub swap_register: SwapRegisterFn,
    pub swap_patch_imports: fn(),
    pub swap_importers_patched: fn(usize) -> usize,
    pub watch_stop: fn(&str) -> !,
    pub window_session_slot: fn() -> Option<u32>,
    pub window_virtual_size: fn() -> Option<(u32, u32)>,
}

/// Cross-SDK bridge callbacks shared between hook crates.
#[derive(Clone, Copy)]
pub struct BridgeServices {
    pub curl_trace: fn() -> bool,
    pub curl_xcurl_traced: fn() -> bool,
    pub demonware_active: fn() -> bool,
    pub demonware_app_ticket: fn(u64, &[u8]) -> Vec<u8>,
    pub demonware_harvest_wanted: fn() -> bool,
    pub demonware_note_lpc_write: fn(&str, bool),
    pub eos_product_user_id: fn(PeerId) -> String,
    pub gfwl_active: fn() -> bool,
    pub gfwl_peer_xuid: fn(PeerId) -> u64,
    pub input_refuse_open_w: fn(*const u16) -> bool,
    pub input_opened_w: fn(*const u16, isize),
    pub input_refuse_open_a: fn(*const u8) -> bool,
    pub input_opened_a: fn(*const u8, isize),
    pub playfab_entity_of: fn(PeerId) -> String,
    pub steam_lan_steam_id: fn(PeerId) -> u64,
    pub ugs_wanted: fn() -> bool,
    pub xboxlive_learn: fn(u64),
    pub xboxlive_my_xuid: fn() -> Option<u64>,
    pub xboxlive_peer_of: fn(u64) -> Option<PeerId>,
}

/// Unified host service table grouped by domain.
#[derive(Clone, Copy)]
pub struct HostServices {
    pub config: ConfigServices,
    pub https: HttpsServices,
    pub hub: HubServices,
    pub invite: InviteServices,
    pub ipc: IpcServices,
    pub net: NetServices,
    pub overlay: OverlayServices,
    pub saves: SavesServices,
    pub process: ProcessServices,
    pub bridges: BridgeServices,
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
            (h.process.child_sdk_loaded)(name);
        }
    }
}

pub mod curl {
    pub fn trace() -> bool {
        super::host().is_some_and(|h| (h.bridges.curl_trace)())
    }

    pub fn xcurl_traced() -> bool {
        super::host().is_some_and(|h| (h.bridges.curl_xcurl_traced)())
    }
}

pub mod demonware {
    pub fn active() -> bool {
        super::host().is_some_and(|h| (h.bridges.demonware_active)())
    }

    pub mod auth {
        pub fn app_ticket(steam_id: u64, included: &[u8]) -> Vec<u8> {
            super::super::host().map_or_else(Vec::new, |h| {
                (h.bridges.demonware_app_ticket)(steam_id, included)
            })
        }
    }

    pub mod storage {
        pub fn harvest_wanted() -> bool {
            super::super::host().is_some_and(|h| (h.bridges.demonware_harvest_wanted)())
        }

        pub fn note_lpc_write(path: &str, finalized: bool) {
            if let Some(h) = super::super::host() {
                (h.bridges.demonware_note_lpc_write)(path, finalized);
            }
        }
    }
}

pub mod eos {
    use peerparty_core::PeerId;

    pub fn product_user_id(peer: PeerId) -> String {
        super::host().map_or_else(|| peer.hex(), |h| (h.bridges.eos_product_user_id)(peer))
    }
}

pub mod gfwl {
    pub fn active() -> bool {
        super::host().is_some_and(|h| (h.bridges.gfwl_active)())
    }

    pub mod state {
        use peerparty_core::PeerId;

        pub fn peer_xuid(peer: PeerId) -> u64 {
            super::super::host().map_or_else(
                || {
                    let low =
                        u32::from_le_bytes([peer.0[0], peer.0[1], peer.0[2], peer.0[3]]) as u64;
                    0x0009_0000_0000_0000 | low.max(1)
                },
                |h| (h.bridges.gfwl_peer_xuid)(peer),
            )
        }
    }
}

pub mod input {
    pub fn refuse_open_w(name: *const u16) -> bool {
        super::host().is_some_and(|h| (h.bridges.input_refuse_open_w)(name))
    }

    pub fn opened_w(name: *const u16, handle: isize) {
        if let Some(h) = super::host() {
            (h.bridges.input_opened_w)(name, handle);
        }
    }

    pub fn refuse_open_a(name: *const u8) -> bool {
        super::host().is_some_and(|h| (h.bridges.input_refuse_open_a)(name))
    }

    pub fn opened_a(name: *const u8, handle: isize) {
        if let Some(h) = super::host() {
            (h.bridges.input_opened_a)(name, handle);
        }
    }
}

pub mod https {
    use std::net::Ipv4Addr;

    pub mod server {
        pub use super::super::Request;

        pub fn add_header(name: &str, value: &str) {
            if let Some(h) = super::super::host() {
                (h.https.add_header)(name, value);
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
                .and_then(|h| (h.https.pass_on)(host, req, waits))
        }
    }

    pub mod tls {
        use windows_sys::Win32::Security::Cryptography::CERT_CONTEXT;

        pub fn is_peerparty(context: *const CERT_CONTEXT) -> bool {
            super::super::host().is_some_and(|h| (h.https.tls_is_peerparty)(context))
        }
    }

    pub fn server() -> Option<Ipv4Addr> {
        super::host().and_then(|h| (h.https.server)())
    }

    pub fn serving() -> bool {
        super::host().is_some_and(|h| (h.https.serving)())
    }

    pub fn schannel_active() -> bool {
        super::host().is_some_and(|h| (h.https.schannel_active)())
    }

    pub fn schannel_host(host: &str) -> bool {
        super::host().is_some_and(|h| (h.https.schannel_host)(host))
    }
}

pub mod hub {
    pub mod accounts {
        use peerparty_core::PeerId;

        pub const XBOX_ALL_CHAT: u32 = 0x1F;

        pub fn my_steam_id() -> u64 {
            super::super::host().map_or(0, |h| (h.hub.my_steam_id)())
        }

        pub fn steam_id(peer: PeerId) -> u64 {
            super::super::host().map_or_else(
                || {
                    let b = [peer.0[0], peer.0[1], peer.0[2], peer.0[3]];
                    let account = u32::from_le_bytes(b) | 0x8000_0000;
                    (1u64 << 56) | (1u64 << 52) | (1u64 << 32) | u64::from(account)
                },
                |h| (h.hub.steam_id)(peer),
            )
        }

        pub fn peer_of_steam_id(id: u64) -> Option<PeerId> {
            super::super::host().and_then(|h| (h.hub.peer_of_steam_id)(id))
        }

        pub fn xuid(peer: PeerId) -> u64 {
            super::super::host().map_or(0, |h| (h.hub.xuid)(peer))
        }

        pub fn peer_of_xuid(xuid: u64) -> Option<PeerId> {
            super::super::host().and_then(|h| (h.hub.peer_of_xuid)(xuid))
        }

        pub fn xbox_chat_permission(target: u64) -> (u32, u32) {
            super::super::host()
                .map_or((XBOX_ALL_CHAT, 0), |h| (h.hub.xbox_chat_permission)(target))
        }

        pub fn xbox_privacy_generation() -> u64 {
            super::super::host().map_or(0, |h| (h.hub.xbox_privacy_generation)())
        }
    }
}

pub mod invite {
    use peerparty_core::{Lobby, PeerId};

    pub use super::InviteDecision as Decision;
    pub use crate::util::lobbychat;

    pub fn connect_of(front: super::net::Front) -> String {
        super::host().map_or_else(String::new, |h| (h.invite.connect_of)(front))
    }

    pub fn decision(from: PeerId, connect: &str, lobby: Option<&Lobby>) -> Decision {
        super::host().map_or(Decision::Auto, |h| {
            (h.invite.decision)(from, connect, lobby)
        })
    }

    pub fn send(to: Option<PeerId>, connect: &str) -> usize {
        super::host().map_or(0, |h| (h.invite.send)(to, connect))
    }

    pub fn send_lobby(to: Option<PeerId>, lobby: Lobby) -> usize {
        super::host().map_or(0, |h| (h.invite.send_lobby)(to, lobby))
    }
}

pub mod ipc {
    use std::path::Path;

    use peerparty_core::PeerId;
    use peerparty_protocol::ipc::Notice;

    pub fn connected() -> bool {
        super::host().is_some_and(|h| (h.ipc.connected)())
    }

    pub fn enabled() -> bool {
        super::host().is_some_and(|h| (h.ipc.enabled)())
    }

    pub fn local_store(service: &'static str, path: &Path) {
        if let Some(h) = super::host() {
            (h.ipc.local_store)(service, path);
        }
    }

    pub fn note_notice(notice: Notice) {
        if let Some(h) = super::host() {
            (h.ipc.note_notice)(notice);
        }
    }

    pub fn on_this_pc(peer: PeerId) -> bool {
        super::host().is_some_and(|h| (h.ipc.on_this_pc)(peer))
    }
}

pub mod modes {
    pub fn official(layer: &'static str) -> bool {
        super::host().is_some_and(|h| (h.config.modes_official)(layer))
    }

    pub fn official_now(layer: &'static str) -> bool {
        super::host().is_some_and(|h| (h.config.modes_official_now)(layer))
    }

    pub fn is_official_mode(layer: &'static str) -> bool {
        super::host().is_some_and(|h| (h.config.modes_is_official_mode)(layer))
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
            |h| (h.net.enabled)(),
        )
    }

    pub fn skip(name: &str) -> bool {
        super::host().is_some_and(|h| (h.net.skip)(name))
    }

    pub fn is_service_host(host: &str) -> bool {
        super::host().is_some_and(|h| (h.net.is_service_host)(host))
    }

    pub fn lan() -> Option<&'static Lan> {
        super::host().and_then(|h| (h.net.lan)())
    }

    pub fn lan_if_started() -> Option<&'static Lan> {
        super::host().and_then(|h| (h.net.lan_if_started)())
    }

    pub fn fronts() -> Vec<Front> {
        super::host().map_or_else(Vec::new, |h| (h.net.fronts)())
    }

    pub fn companions_of(host: PeerId) -> Vec<PeerId> {
        super::host().map_or_else(Vec::new, |h| (h.net.companions_of)(host))
    }

    pub fn my_companions() -> Vec<PeerId> {
        super::host().map_or_else(Vec::new, |h| (h.net.my_companions)())
    }

    pub fn has_live_host(peer: PeerId) -> bool {
        super::host().is_some_and(|h| (h.net.has_live_host)(peer))
    }

    pub fn set_presence(source: &'static str, kv: Vec<(String, String)>) {
        if let Some(h) = super::host() {
            (h.net.set_presence)(source, kv);
        }
    }

    pub fn subscribe(front: Front) {
        if let Some(h) = super::host() {
            (h.net.subscribe)(front);
        }
    }

    pub fn take(front: Front) -> Vec<Event> {
        super::host().map_or_else(Vec::new, |h| (h.net.take)(front))
    }

    pub fn take_one(
        front: Front,
        want: impl Fn(&Event) -> bool,
        others: impl Fn(&Event) -> bool,
    ) -> Option<Event> {
        super::host().and_then(|h| (h.net.take_one)(front, &want, &others))
    }

    pub mod ipfwd {
        use std::net::SocketAddr;

        use peerparty_core::PeerId;

        pub fn active() -> bool {
            super::super::host().is_some_and(|h| (h.net.ipfwd.active)())
        }

        pub fn hooks_connect() -> bool {
            super::super::host().is_some_and(|h| (h.net.ipfwd.hooks_connect)())
        }

        pub fn forwarded_peer(addr: SocketAddr) -> Option<PeerId> {
            super::super::host().and_then(|h| (h.net.ipfwd.forwarded_peer)(addr))
        }
    }

    pub mod vlan {
        use std::net::{IpAddr, Ipv4Addr};

        use peerparty_core::PeerId;

        pub struct GameCallerGuard;

        impl GameCallerGuard {
            pub fn enter() -> Self {
                if let Some(h) = super::super::host() {
                    (h.net.vlan.enter_game_caller)();
                }
                GameCallerGuard
            }
        }

        impl Drop for GameCallerGuard {
            fn drop(&mut self) {
                if let Some(h) = super::super::host() {
                    (h.net.vlan.leave_game_caller)();
                }
            }
        }

        pub fn active() -> bool {
            super::super::host().is_some_and(|h| (h.net.vlan.active)())
        }

        pub fn vlan_ip_for_peer(peer: PeerId) -> Option<Ipv4Addr> {
            super::super::host().and_then(|h| (h.net.vlan.ip_for_peer)(peer))
        }

        pub fn peer_for_vlan_ip(ip: Ipv4Addr) -> Option<PeerId> {
            super::super::host().and_then(|h| (h.net.vlan.peer_for_ip)(ip))
        }

        pub fn own_virtual_ip() -> Option<Ipv4Addr> {
            super::super::host().and_then(|h| (h.net.vlan.own_virtual_ip)())
        }

        pub fn note_own_socket(s: usize) {
            if let Some(h) = super::super::host() {
                (h.net.vlan.note_own_socket)(s);
            }
        }

        pub fn other_slot_peer_for_backing(ip: IpAddr) -> Option<PeerId> {
            super::super::host().and_then(|h| (h.net.vlan.other_slot_peer_for_backing)(ip))
        }
    }
}

pub mod overlay {
    use peerparty_core::{Lobby, PeerId};

    pub fn visible() -> bool {
        super::host().is_some_and(|h| (h.overlay.visible)())
    }

    pub fn close() {
        if let Some(h) = super::host() {
            (h.overlay.close)();
        }
    }

    pub fn page(page: &str, peer: Option<PeerId>) -> bool {
        super::host().is_some_and(|h| (h.overlay.page)(page, peer))
    }

    pub fn invite_dialog(connect: &str, lobby: Option<Lobby>) -> bool {
        super::host().is_some_and(|h| (h.overlay.invite_dialog)(connect, lobby))
    }

    pub fn steam_dialog(dialog: &str, peer: Option<PeerId>) -> bool {
        super::host().is_some_and(|h| (h.overlay.steam_dialog)(dialog, peer))
    }
}

pub mod saves {
    use std::path::{Path, PathBuf};

    use peerparty_core::PeerId;

    pub fn adopt_on() -> bool {
        super::host().is_some_and(|h| (h.saves.adopt_on)())
    }

    pub fn adopt_steam(own: u64, game: u64, earlier: &[u64]) {
        if let Some(h) = super::host() {
            (h.saves.adopt_steam)(own, game, earlier);
        }
    }

    pub fn arm_now() {
        if let Some(h) = super::host() {
            (h.saves.arm_now)();
        }
    }

    pub fn earlier_own_steam_ids() -> Vec<u64> {
        super::host().map_or_else(Vec::new, |h| (h.saves.earlier_own_steam_ids)())
    }

    pub fn first_slot() -> Option<PeerId> {
        super::host().and_then(|h| (h.saves.first_slot)())
    }

    pub fn learn(lan: &str, main: &str) {
        if let Some(h) = super::host() {
            (h.saves.learn)(lan, main);
        }
    }

    pub fn own_saves() -> bool {
        super::host().is_some_and(|h| (h.saves.own_saves)())
    }

    pub fn set_aside_unreadable(path: &Path, what: &str) {
        if let Some(h) = super::host() {
            (h.saves.set_aside_unreadable)(path, what);
        }
    }

    pub fn watching() -> bool {
        super::host().is_some_and(|h| (h.saves.watching)())
    }

    pub fn write_whole(path: &Path, data: &[u8]) -> std::io::Result<()> {
        if let Some(h) = super::host() {
            (h.saves.write_whole)(path, data)
        } else {
            std::fs::write(path, data)
        }
    }

    pub fn vfs_slot_player_dir() -> Option<(u32, PathBuf)> {
        super::host().and_then(|h| (h.saves.vfs_slot_player_dir)())
    }

    pub fn vfs_note_steam_remote() {
        if let Some(h) = super::host() {
            (h.saves.vfs_note_steam_remote)();
        }
    }
}

pub mod swap {
    pub fn register(base: usize, name: &str, resolve: fn(&str) -> Option<usize>) {
        if let Some(h) = super::host() {
            (h.process.swap_register)(base, name, resolve);
        }
    }

    pub fn patch_imports() {
        if let Some(h) = super::host() {
            (h.process.swap_patch_imports)();
        }
    }

    pub fn importers_patched(base: usize) -> usize {
        super::host().map_or(0, |h| (h.process.swap_importers_patched)(base))
    }
}

pub mod ugs {
    pub fn wanted() -> bool {
        super::host().is_some_and(|h| (h.bridges.ugs_wanted)())
    }
}

pub mod watch {
    pub fn stop(what: &str) -> ! {
        if let Some(h) = super::host() {
            (h.process.watch_stop)(what);
        }
        std::process::exit(1)
    }
}

pub mod playfab {
    use peerparty_core::PeerId;

    pub fn entity_of(peer: PeerId) -> String {
        super::host().map_or_else(
            || peer.0[..8].iter().map(|b| format!("{b:02X}")).collect(),
            |h| (h.bridges.playfab_entity_of)(peer),
        )
    }
}

pub mod screen_prefs {
    pub fn get_value_hooked() -> bool {
        super::host().is_some_and(|h| (h.process.screen_prefs_get_value_hooked)())
    }

    pub fn is_default(name: &str) -> Option<bool> {
        super::host().map_or_else(
            || {
                let rest = name.strip_prefix("Screenmanager ")?;
                Some(rest.contains(" Default_h"))
            },
            |h| (h.process.screen_prefs_is_default)(name),
        )
    }
}

pub mod steam {
    pub mod ids {
        use peerparty_core::PeerId;

        pub fn lan_steam_id(peer: PeerId) -> u64 {
            super::super::host().map_or_else(
                || {
                    let b = [peer.0[0], peer.0[1], peer.0[2], peer.0[3]];
                    let account = u32::from_le_bytes(b) | 0x8000_0000;
                    (1u64 << 56) | (1u64 << 52) | (1u64 << 32) | u64::from(account)
                },
                |h| (h.bridges.steam_lan_steam_id)(peer),
            )
        }
    }
}

pub mod window {
    pub fn session_slot() -> Option<u32> {
        super::host().and_then(|h| (h.process.window_session_slot)())
    }

    pub fn virtual_size() -> Option<(u32, u32)> {
        super::host().and_then(|h| (h.process.window_virtual_size)())
    }
}

pub mod xboxlive {
    use std::sync::atomic::{AtomicU64, Ordering};

    use peerparty_core::PeerId;

    static FALLBACK_XUID: AtomicU64 = AtomicU64::new(0);

    pub fn learn(xuid: u64) {
        if let Some(h) = super::host() {
            (h.bridges.xboxlive_learn)(xuid);
        } else if xuid != 0 {
            FALLBACK_XUID.store(xuid, Ordering::Relaxed);
        }
    }

    pub fn my_xuid() -> Option<u64> {
        if let Some(h) = super::host() {
            (h.bridges.xboxlive_my_xuid)()
        } else {
            let v = FALLBACK_XUID.load(Ordering::Relaxed);
            (v != 0).then_some(v)
        }
    }

    pub fn peer_of(xuid: u64) -> Option<PeerId> {
        super::host().and_then(|h| (h.bridges.xboxlive_peer_of)(xuid))
    }
}
