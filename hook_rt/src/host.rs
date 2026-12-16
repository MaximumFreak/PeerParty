//! Unified host-crate capability bridge wired once by `peerparty_hook` at initialization time.
//!
//! Keeps the extracted `peerparty_hook_*` SDK crates decoupled from `hook`'s internal
//! modules (networking, HTTPS server, hub, invites, IPC, overlay, saves, import-swap,
//! windowing, and cross-SDK bridges) via capability-scoped traits implemented by a
//! zero-sized host adapter in `peerparty_hook`, while exposing a flat free-function
//! facade so SDK crates stay concise and conflict-free.

use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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

/// Per-layer mode configuration capability.
pub trait ConfigHost: Send + Sync {
    fn modes_official(&self, layer: &'static str) -> bool;
    fn modes_official_now(&self, layer: &'static str) -> bool;
    fn modes_is_official_mode(&self, layer: &'static str) -> bool;
}

/// Server-side TLS connection handed back by `HttpsHost::tls_accept` (e.g. XMPP STARTTLS).
pub trait TlsConn: io::Read + io::Write + Send {
    fn set_read_timeout(&self, dur: Option<Duration>) -> io::Result<()>;
}

/// Local HTTPS server, pass-through client, and TLS inspection capability.
pub trait HttpsHost: Send + Sync {
    fn server(&self) -> Option<Ipv4Addr>;
    fn serving(&self) -> bool;
    fn add_header(&self, name: &str, value: &str);
    fn set_binary_body(&self, content_type: &'static str, body: Vec<u8>);
    fn pass_on(
        &self,
        host: &'static str,
        req: &Request,
        waits: Waits,
    ) -> Result<(u16, String), String>;
    fn tls_is_peerparty(&self, context: *const CERT_CONTEXT) -> bool;
    fn tls_accept(&self, stream: TcpStream) -> io::Result<Box<dyn TlsConn>>;
    fn schannel_active(&self) -> bool;
    fn schannel_host(&self, host: &str) -> bool;
}

/// Cross-platform account identity and privacy mapping capability.
pub trait HubHost: Send + Sync {
    fn my_steam_id(&self) -> u64;
    fn steam_id(&self, peer: PeerId) -> u64;
    fn peer_of_steam_id(&self, id: u64) -> Option<PeerId>;
    fn xuid(&self, peer: PeerId) -> u64;
    fn peer_of_xuid(&self, xuid: u64) -> Option<PeerId>;
    fn xbox_chat_permission(&self, target: u64) -> (u32, u32);
    fn xbox_privacy_generation(&self) -> u64;
}

/// Session and lobby invite routing capability.
pub trait InviteHost: Send + Sync {
    fn connect_of(&self, front: net::Front) -> String;
    fn decision(&self, from: PeerId, connect: &str, lobby: Option<&Lobby>) -> InviteDecision;
    fn send(&self, to: Option<PeerId>, connect: &str) -> usize;
    fn send_lobby(&self, to: Option<PeerId>, lobby: Lobby) -> usize;
}

/// Launcher IPC pipe capability.
pub trait IpcHost: Send + Sync {
    fn connected(&self) -> bool;
    fn enabled(&self) -> bool;
    fn local_store(&self, service: &'static str, path: &Path);
    fn note_notice(&self, notice: Notice);
    fn on_this_pc(&self, peer: PeerId) -> bool;
}

/// IP-forwarding subsystem capability under `net::ipfwd`.
pub trait NetIpfwdHost: Send + Sync {
    fn active(&self) -> bool;
    fn hooks_connect(&self) -> bool;
    fn forwarded_peer(&self, addr: SocketAddr) -> Option<PeerId>;
}

/// Virtual LAN subsystem capability under `net::vlan`.
pub trait NetVlanHost: Send + Sync {
    fn active(&self) -> bool;
    fn ip_for_peer(&self, peer: PeerId) -> Option<Ipv4Addr>;
    fn peer_for_ip(&self, ip: Ipv4Addr) -> Option<PeerId>;
    fn own_virtual_ip(&self) -> Option<Ipv4Addr>;
    fn enter_game_caller(&self);
    fn leave_game_caller(&self);
    fn note_own_socket(&self, s: usize);
    fn other_slot_peer_for_backing(&self, ip: IpAddr) -> Option<PeerId>;
}

/// Core networking, event bus, IP-forwarding, and VLAN capability.
pub trait NetHost: NetIpfwdHost + NetVlanHost + Send + Sync {
    fn enabled(&self) -> bool;
    fn skip(&self, name: &str) -> bool;
    fn is_service_host(&self, host: &str) -> bool;
    fn lan(&self) -> Option<&'static Lan>;
    fn lan_if_started(&self) -> Option<&'static Lan>;
    fn fronts(&self) -> Vec<net::Front>;
    fn companions_of(&self, host: PeerId) -> Vec<PeerId>;
    fn my_companions(&self) -> Vec<PeerId>;
    fn has_live_host(&self, peer: PeerId) -> bool;
    fn set_presence(&self, source: &'static str, kv: Vec<(String, String)>);
    fn subscribe(&self, front: net::Front);
    fn take(&self, front: net::Front) -> Vec<Event>;
    fn take_one(
        &self,
        front: net::Front,
        want: &dyn Fn(&Event) -> bool,
        others: &dyn Fn(&Event) -> bool,
    ) -> Option<Event>;
}

/// In-game overlay UI capability.
pub trait OverlayHost: Send + Sync {
    fn visible(&self) -> bool;
    fn close(&self);
    fn page(&self, page: &str, peer: Option<PeerId>) -> bool;
    fn invite_dialog(&self, connect: &str, lobby: Option<Lobby>) -> bool;
    fn steam_dialog(&self, dialog: &str, peer: Option<PeerId>) -> bool;
}

/// Save-file isolation, adoption, and VFS capability.
pub trait SavesHost: Send + Sync {
    fn adopt_legacy_steam(&self, own: u64, legacy: u64);
    fn adopt_on(&self) -> bool;
    fn adopt_steam(&self, own: u64, game: u64, earlier: &[u64]);
    fn arm_now(&self);
    fn earlier_own_steam_ids(&self) -> Vec<u64>;
    fn first_slot(&self) -> Option<PeerId>;
    fn learn(&self, lan: &str, main: &str);
    fn own_saves(&self) -> bool;
    fn set_aside_unreadable(&self, path: &Path, what: &str);
    fn watching(&self) -> bool;
    fn write_whole(&self, path: &Path, data: &[u8]) -> std::io::Result<()>;
    fn vfs_slot_player_dir(&self) -> Option<(u32, PathBuf)>;
    fn vfs_note_steam_remote(&self);
}

/// Process lifecycle, import-table swap, module watch, and window slot capability.
pub trait ProcessHost: Send + Sync {
    fn child_sdk_loaded(&self, name: &str);
    fn screen_prefs_get_value_hooked(&self) -> bool;
    fn screen_prefs_is_default(&self, name: &str) -> Option<bool>;
    fn swap_register(&self, base: usize, name: &str, resolve: fn(&str) -> Option<usize>);
    fn swap_patch_imports(&self);
    fn swap_importers_patched(&self, base: usize) -> usize;
    fn watch_stop(&self, what: &str) -> !;
    fn window_session_slot(&self) -> Option<u32>;
    fn window_virtual_size(&self) -> Option<(u32, u32)>;
}

/// Cross-SDK bridge capability shared between hook crates.
pub trait BridgeHost: Send + Sync {
    fn curl_trace(&self) -> bool;
    fn curl_xcurl_traced(&self) -> bool;
    fn demonware_active(&self) -> bool;
    fn demonware_app_ticket(&self, steam_id: u64, included: &[u8]) -> Vec<u8>;
    fn demonware_harvest_wanted(&self) -> bool;
    fn demonware_note_lpc_write(&self, path: &str, finalized: bool);
    fn eos_product_user_id(&self, peer: PeerId) -> String;
    fn gfwl_active(&self) -> bool;
    fn gfwl_peer_xuid(&self, peer: PeerId) -> u64;
    fn input_refuse_open_w(&self, name: *const u16) -> bool;
    fn input_opened_w(&self, name: *const u16, handle: isize);
    fn input_refuse_open_a(&self, name: *const u8) -> bool;
    fn input_opened_a(&self, name: *const u8, handle: isize);
    fn playfab_entity_of(&self, peer: PeerId) -> String;
    fn steam_lan_steam_id(&self, peer: PeerId) -> u64;
    fn ugs_wanted(&self) -> bool;
    fn xboxlive_learn(&self, xuid: u64);
    fn xboxlive_my_xuid(&self) -> Option<u64>;
    fn xboxlive_peer_of(&self, xuid: u64) -> Option<PeerId>;
}

/// Unified host capability trait composed from the domain-scoped host traits.
pub trait Host:
    ConfigHost
    + HttpsHost
    + HubHost
    + InviteHost
    + IpcHost
    + NetHost
    + OverlayHost
    + SavesHost
    + ProcessHost
    + BridgeHost
    + Send
    + Sync
    + 'static
{
}

impl<T> Host for T where
    T: ConfigHost
        + HttpsHost
        + HubHost
        + InviteHost
        + IpcHost
        + NetHost
        + OverlayHost
        + SavesHost
        + ProcessHost
        + BridgeHost
        + Send
        + Sync
        + 'static
{
}

/// Compatibility alias re-exported by extracted `hook_*` crates as `<Sdk>Host`.
pub use Host as HostServices;

static HOST: OnceLock<&'static dyn Host> = OnceLock::new();

/// Registers the host `hook` crate's capability implementation. Safe to call more than once.
pub fn set_host(host: &'static dyn Host) {
    let _ = HOST.set(host);
}

#[inline]
fn host() -> Option<&'static dyn Host> {
    HOST.get().copied()
}

pub mod child {
    use super::ProcessHost;

    pub fn sdk_loaded(name: &str) {
        if let Some(h) = super::host() {
            ProcessHost::child_sdk_loaded(h, name);
        }
    }
}

pub mod curl {
    use super::BridgeHost;

    pub fn trace() -> bool {
        super::host().is_some_and(BridgeHost::curl_trace)
    }

    pub fn xcurl_traced() -> bool {
        super::host().is_some_and(BridgeHost::curl_xcurl_traced)
    }
}

pub mod demonware {
    use super::BridgeHost;

    pub fn active() -> bool {
        super::host().is_some_and(BridgeHost::demonware_active)
    }

    pub mod auth {
        use super::super::BridgeHost;

        pub fn app_ticket(steam_id: u64, included: &[u8]) -> Vec<u8> {
            super::super::host().map_or_else(Vec::new, |h| {
                BridgeHost::demonware_app_ticket(h, steam_id, included)
            })
        }
    }

    pub mod storage {
        use super::super::BridgeHost;

        pub fn harvest_wanted() -> bool {
            super::super::host().is_some_and(BridgeHost::demonware_harvest_wanted)
        }

        pub fn note_lpc_write(path: &str, finalized: bool) {
            if let Some(h) = super::super::host() {
                BridgeHost::demonware_note_lpc_write(h, path, finalized);
            }
        }
    }
}

pub mod eos {
    use peerparty_core::PeerId;

    use super::BridgeHost;

    pub fn product_user_id(peer: PeerId) -> String {
        super::host().map_or_else(|| peer.hex(), |h| BridgeHost::eos_product_user_id(h, peer))
    }
}

pub mod gfwl {
    use super::BridgeHost;

    pub fn active() -> bool {
        super::host().is_some_and(BridgeHost::gfwl_active)
    }

    pub mod state {
        use peerparty_core::PeerId;

        use super::super::BridgeHost;

        pub fn peer_xuid(peer: PeerId) -> u64 {
            super::super::host().map_or_else(
                || {
                    let low =
                        u32::from_le_bytes([peer.0[0], peer.0[1], peer.0[2], peer.0[3]]) as u64;
                    0x0009_0000_0000_0000 | low.max(1)
                },
                |h| BridgeHost::gfwl_peer_xuid(h, peer),
            )
        }
    }
}

pub mod input {
    use super::BridgeHost;

    pub fn refuse_open_w(name: *const u16) -> bool {
        super::host().is_some_and(|h| BridgeHost::input_refuse_open_w(h, name))
    }

    pub fn opened_w(name: *const u16, handle: isize) {
        if let Some(h) = super::host() {
            BridgeHost::input_opened_w(h, name, handle);
        }
    }

    pub fn refuse_open_a(name: *const u8) -> bool {
        super::host().is_some_and(|h| BridgeHost::input_refuse_open_a(h, name))
    }

    pub fn opened_a(name: *const u8, handle: isize) {
        if let Some(h) = super::host() {
            BridgeHost::input_opened_a(h, name, handle);
        }
    }
}

pub mod https {
    use std::net::Ipv4Addr;

    use super::HttpsHost;

    pub mod server {
        use super::super::HttpsHost;
        pub use super::super::Request;

        pub fn add_header(name: &str, value: &str) {
            if let Some(h) = super::super::host() {
                HttpsHost::add_header(h, name, value);
            }
        }

        pub fn set_binary(content_type: &'static str, body: Vec<u8>) {
            if let Some(h) = super::super::host() {
                HttpsHost::set_binary_body(h, content_type, body);
            }
        }
    }

    pub mod client {
        pub use super::super::Waits;
        use super::super::{HttpsHost, Request};

        pub fn pass_on(
            host: &'static str,
            req: &Request,
            waits: Waits,
        ) -> Result<(u16, String), String> {
            super::super::host()
                .ok_or_else(|| "host not registered".to_string())
                .and_then(|h| HttpsHost::pass_on(h, host, req, waits))
        }
    }

    pub mod tls {
        use std::io;
        use std::net::TcpStream;

        use windows_sys::Win32::Security::Cryptography::CERT_CONTEXT;

        use super::super::HttpsHost;
        pub use super::super::TlsConn;

        pub fn is_peerparty(context: *const CERT_CONTEXT) -> bool {
            super::super::host().is_some_and(|h| HttpsHost::tls_is_peerparty(h, context))
        }

        pub fn accept(stream: TcpStream) -> io::Result<Box<dyn TlsConn>> {
            super::super::host()
                .ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, "host not registered"))
                .and_then(|h| HttpsHost::tls_accept(h, stream))
        }
    }

    pub fn server() -> Option<Ipv4Addr> {
        super::host().and_then(HttpsHost::server)
    }

    pub fn serving() -> bool {
        super::host().is_some_and(HttpsHost::serving)
    }

    pub fn schannel_active() -> bool {
        super::host().is_some_and(HttpsHost::schannel_active)
    }

    pub fn schannel_host(host: &str) -> bool {
        super::host().is_some_and(|h| HttpsHost::schannel_host(h, host))
    }
}

pub mod hub {
    pub mod accounts {
        use peerparty_core::PeerId;

        use super::super::HubHost;

        pub const XBOX_ALL_CHAT: u32 = 0x1F;

        pub fn my_steam_id() -> u64 {
            super::super::host().map_or(0, HubHost::my_steam_id)
        }

        pub fn steam_id(peer: PeerId) -> u64 {
            super::super::host().map_or_else(
                || {
                    let b = [peer.0[0], peer.0[1], peer.0[2], peer.0[3]];
                    let account = (u32::from_le_bytes(b) & 0x07FF_FFFF) | 0x7800_0000;
                    (1u64 << 56) | (1u64 << 52) | (1u64 << 32) | u64::from(account)
                },
                |h| HubHost::steam_id(h, peer),
            )
        }

        pub fn peer_of_steam_id(id: u64) -> Option<PeerId> {
            super::super::host().and_then(|h| HubHost::peer_of_steam_id(h, id))
        }

        pub fn xuid(peer: PeerId) -> u64 {
            super::super::host().map_or(0, |h| HubHost::xuid(h, peer))
        }

        pub fn peer_of_xuid(xuid: u64) -> Option<PeerId> {
            super::super::host().and_then(|h| HubHost::peer_of_xuid(h, xuid))
        }

        pub fn xbox_chat_permission(target: u64) -> (u32, u32) {
            super::super::host().map_or((XBOX_ALL_CHAT, 0), |h| {
                HubHost::xbox_chat_permission(h, target)
            })
        }

        pub fn xbox_privacy_generation() -> u64 {
            super::super::host().map_or(0, HubHost::xbox_privacy_generation)
        }
    }
}

pub mod invite {
    use peerparty_core::{Lobby, PeerId};

    pub use super::InviteDecision as Decision;
    use super::InviteHost;
    pub use crate::util::lobbychat;

    pub fn connect_of(front: super::net::Front) -> String {
        super::host().map_or_else(String::new, |h| InviteHost::connect_of(h, front))
    }

    pub fn decision(from: PeerId, connect: &str, lobby: Option<&Lobby>) -> Decision {
        super::host().map_or(Decision::Auto, |h| {
            InviteHost::decision(h, from, connect, lobby)
        })
    }

    pub fn send(to: Option<PeerId>, connect: &str) -> usize {
        super::host().map_or(0, |h| InviteHost::send(h, to, connect))
    }

    pub fn send_lobby(to: Option<PeerId>, lobby: Lobby) -> usize {
        super::host().map_or(0, |h| InviteHost::send_lobby(h, to, lobby))
    }
}

pub mod ipc {
    use std::path::Path;

    use peerparty_core::PeerId;
    use peerparty_protocol::ipc::Notice;

    use super::IpcHost;

    pub fn connected() -> bool {
        super::host().is_some_and(IpcHost::connected)
    }

    pub fn enabled() -> bool {
        super::host().is_some_and(IpcHost::enabled)
    }

    pub fn local_store(service: &'static str, path: &Path) {
        if let Some(h) = super::host() {
            IpcHost::local_store(h, service, path);
        }
    }

    pub fn note_notice(notice: Notice) {
        if let Some(h) = super::host() {
            IpcHost::note_notice(h, notice);
        }
    }

    pub fn on_this_pc(peer: PeerId) -> bool {
        super::host().is_some_and(|h| IpcHost::on_this_pc(h, peer))
    }
}

pub mod modes {
    use super::ConfigHost;

    pub fn official(layer: &'static str) -> bool {
        super::host().is_some_and(|h| ConfigHost::modes_official(h, layer))
    }

    pub fn official_now(layer: &'static str) -> bool {
        super::host().is_some_and(|h| ConfigHost::modes_official_now(h, layer))
    }

    pub fn is_official_mode(layer: &'static str) -> bool {
        super::host().is_some_and(|h| ConfigHost::modes_is_official_mode(h, layer))
    }
}

pub mod net {
    use peerparty_core::{Event, Lan, PeerId};

    use super::NetHost;

    pub const SERVER_NAME_KEY: &str = "peerparty:server_name";

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
        Shift,
    }

    pub fn enabled() -> bool {
        super::host().map_or_else(
            || crate::config::HookConfig::global().active,
            NetHost::enabled,
        )
    }

    pub fn skip(name: &str) -> bool {
        super::host().is_some_and(|h| NetHost::skip(h, name))
    }

    pub fn is_service_host(host: &str) -> bool {
        super::host().is_some_and(|h| NetHost::is_service_host(h, host))
    }

    pub fn lan() -> Option<&'static Lan> {
        super::host().and_then(NetHost::lan)
    }

    pub fn lan_if_started() -> Option<&'static Lan> {
        super::host().and_then(NetHost::lan_if_started)
    }

    pub fn fronts() -> Vec<Front> {
        super::host().map_or_else(Vec::new, NetHost::fronts)
    }

    pub fn companions_of(host: PeerId) -> Vec<PeerId> {
        super::host().map_or_else(Vec::new, |h| NetHost::companions_of(h, host))
    }

    pub fn my_companions() -> Vec<PeerId> {
        super::host().map_or_else(Vec::new, NetHost::my_companions)
    }

    pub fn has_live_host(peer: PeerId) -> bool {
        super::host().is_some_and(|h| NetHost::has_live_host(h, peer))
    }

    pub fn set_presence(source: &'static str, kv: Vec<(String, String)>) {
        if let Some(h) = super::host() {
            NetHost::set_presence(h, source, kv);
        }
    }

    pub fn subscribe(front: Front) {
        if let Some(h) = super::host() {
            NetHost::subscribe(h, front);
        }
    }

    pub fn take(front: Front) -> Vec<Event> {
        super::host().map_or_else(Vec::new, |h| NetHost::take(h, front))
    }

    pub fn take_one(
        front: Front,
        want: impl Fn(&Event) -> bool,
        others: impl Fn(&Event) -> bool,
    ) -> Option<Event> {
        super::host().and_then(|h| NetHost::take_one(h, front, &want, &others))
    }

    pub mod ipfwd {
        use std::net::SocketAddr;

        use peerparty_core::PeerId;

        use super::super::NetIpfwdHost;

        pub fn active() -> bool {
            super::super::host().is_some_and(NetIpfwdHost::active)
        }

        pub fn hooks_connect() -> bool {
            super::super::host().is_some_and(NetIpfwdHost::hooks_connect)
        }

        pub fn forwarded_peer(addr: SocketAddr) -> Option<PeerId> {
            super::super::host().and_then(|h| NetIpfwdHost::forwarded_peer(h, addr))
        }
    }

    pub mod vlan {
        use std::net::{IpAddr, Ipv4Addr};

        use peerparty_core::PeerId;

        use super::super::NetVlanHost;

        pub struct GameCallerGuard;

        impl GameCallerGuard {
            pub fn enter() -> Self {
                if let Some(h) = super::super::host() {
                    NetVlanHost::enter_game_caller(h);
                }
                GameCallerGuard
            }
        }

        impl Drop for GameCallerGuard {
            fn drop(&mut self) {
                if let Some(h) = super::super::host() {
                    NetVlanHost::leave_game_caller(h);
                }
            }
        }

        pub fn active() -> bool {
            super::super::host().is_some_and(NetVlanHost::active)
        }

        pub fn vlan_ip_for_peer(peer: PeerId) -> Option<Ipv4Addr> {
            super::super::host().and_then(|h| NetVlanHost::ip_for_peer(h, peer))
        }

        pub fn peer_for_vlan_ip(ip: Ipv4Addr) -> Option<PeerId> {
            super::super::host().and_then(|h| NetVlanHost::peer_for_ip(h, ip))
        }

        pub fn own_virtual_ip() -> Option<Ipv4Addr> {
            super::super::host().and_then(NetVlanHost::own_virtual_ip)
        }

        pub fn note_own_socket(s: usize) {
            if let Some(h) = super::super::host() {
                NetVlanHost::note_own_socket(h, s);
            }
        }

        pub fn other_slot_peer_for_backing(ip: IpAddr) -> Option<PeerId> {
            super::super::host().and_then(|h| NetVlanHost::other_slot_peer_for_backing(h, ip))
        }
    }
}

pub mod overlay {
    use peerparty_core::{Lobby, PeerId};

    use super::OverlayHost;

    pub fn visible() -> bool {
        super::host().is_some_and(OverlayHost::visible)
    }

    pub fn close() {
        if let Some(h) = super::host() {
            OverlayHost::close(h);
        }
    }

    pub fn page(page: &str, peer: Option<PeerId>) -> bool {
        super::host().is_some_and(|h| OverlayHost::page(h, page, peer))
    }

    pub fn invite_dialog(connect: &str, lobby: Option<Lobby>) -> bool {
        super::host().is_some_and(|h| OverlayHost::invite_dialog(h, connect, lobby))
    }

    pub fn steam_dialog(dialog: &str, peer: Option<PeerId>) -> bool {
        super::host().is_some_and(|h| OverlayHost::steam_dialog(h, dialog, peer))
    }
}

pub mod saves {
    use std::path::{Path, PathBuf};

    use peerparty_core::PeerId;

    use super::SavesHost;

    pub fn adopt_legacy_steam(own: u64, legacy: u64) {
        if let Some(h) = super::host() {
            SavesHost::adopt_legacy_steam(h, own, legacy);
        }
    }

    pub fn adopt_on() -> bool {
        super::host().is_some_and(SavesHost::adopt_on)
    }

    pub fn adopt_steam(own: u64, game: u64, earlier: &[u64]) {
        if let Some(h) = super::host() {
            SavesHost::adopt_steam(h, own, game, earlier);
        }
    }

    pub fn arm_now() {
        if let Some(h) = super::host() {
            SavesHost::arm_now(h);
        }
    }

    pub fn earlier_own_steam_ids() -> Vec<u64> {
        super::host().map_or_else(Vec::new, SavesHost::earlier_own_steam_ids)
    }

    pub fn first_slot() -> Option<PeerId> {
        super::host().and_then(SavesHost::first_slot)
    }

    pub fn learn(lan: &str, main: &str) {
        if let Some(h) = super::host() {
            SavesHost::learn(h, lan, main);
        }
    }

    pub fn own_saves() -> bool {
        super::host().is_some_and(SavesHost::own_saves)
    }

    pub fn set_aside_unreadable(path: &Path, what: &str) {
        if let Some(h) = super::host() {
            SavesHost::set_aside_unreadable(h, path, what);
        }
    }

    pub fn watching() -> bool {
        super::host().is_some_and(SavesHost::watching)
    }

    pub fn write_whole(path: &Path, data: &[u8]) -> std::io::Result<()> {
        if let Some(h) = super::host() {
            SavesHost::write_whole(h, path, data)
        } else {
            std::fs::write(path, data)
        }
    }

    pub fn vfs_slot_player_dir() -> Option<(u32, PathBuf)> {
        super::host().and_then(SavesHost::vfs_slot_player_dir)
    }

    pub fn vfs_note_steam_remote() {
        if let Some(h) = super::host() {
            SavesHost::vfs_note_steam_remote(h);
        }
    }
}

pub mod swap {
    use super::ProcessHost;

    pub fn register(base: usize, name: &str, resolve: fn(&str) -> Option<usize>) {
        if let Some(h) = super::host() {
            ProcessHost::swap_register(h, base, name, resolve);
        }
    }

    pub fn patch_imports() {
        if let Some(h) = super::host() {
            ProcessHost::swap_patch_imports(h);
        }
    }

    pub fn importers_patched(base: usize) -> usize {
        super::host().map_or(0, |h| ProcessHost::swap_importers_patched(h, base))
    }
}

pub mod ugs {
    use super::BridgeHost;

    pub fn wanted() -> bool {
        super::host().is_some_and(BridgeHost::ugs_wanted)
    }
}

pub mod watch {
    use super::ProcessHost;

    pub fn stop(what: &str) -> ! {
        if let Some(h) = super::host() {
            ProcessHost::watch_stop(h, what);
        }
        std::process::exit(1)
    }
}

pub mod playfab {
    use peerparty_core::PeerId;

    use super::BridgeHost;

    pub fn entity_of(peer: PeerId) -> String {
        super::host().map_or_else(
            || peer.0[..8].iter().map(|b| format!("{b:02X}")).collect(),
            |h| BridgeHost::playfab_entity_of(h, peer),
        )
    }
}

pub mod screen_prefs {
    use super::ProcessHost;

    pub fn get_value_hooked() -> bool {
        super::host().is_some_and(ProcessHost::screen_prefs_get_value_hooked)
    }

    pub fn is_default(name: &str) -> Option<bool> {
        super::host().map_or_else(
            || {
                let rest = name.strip_prefix("Screenmanager ")?;
                Some(rest.contains(" Default_h"))
            },
            |h| ProcessHost::screen_prefs_is_default(h, name),
        )
    }
}

pub mod steam {
    pub mod ids {
        use peerparty_core::PeerId;

        use super::super::BridgeHost;

        pub fn lan_steam_id(peer: PeerId) -> u64 {
            super::super::host().map_or_else(
                || {
                    let b = [peer.0[0], peer.0[1], peer.0[2], peer.0[3]];
                    let account = (u32::from_le_bytes(b) & 0x07FF_FFFF) | 0x7800_0000;
                    (1u64 << 56) | (1u64 << 52) | (1u64 << 32) | u64::from(account)
                },
                |h| BridgeHost::steam_lan_steam_id(h, peer),
            )
        }

        pub fn legacy_lan_steam_id(peer: PeerId) -> u64 {
            let b = [peer.0[0], peer.0[1], peer.0[2], peer.0[3]];
            let account = u32::from_le_bytes(b) | 0x8000_0000;
            (1u64 << 56) | (1u64 << 52) | (1u64 << 32) | u64::from(account)
        }
    }
}

pub mod window {
    use super::ProcessHost;

    pub fn session_slot() -> Option<u32> {
        super::host().and_then(ProcessHost::window_session_slot)
    }

    pub fn virtual_size() -> Option<(u32, u32)> {
        super::host().and_then(ProcessHost::window_virtual_size)
    }
}

pub mod xboxlive {
    use std::sync::atomic::{AtomicU64, Ordering};

    use peerparty_core::PeerId;

    use super::BridgeHost;

    static FALLBACK_XUID: AtomicU64 = AtomicU64::new(0);

    pub fn learn(xuid: u64) {
        if let Some(h) = super::host() {
            BridgeHost::xboxlive_learn(h, xuid);
        } else if xuid != 0 {
            FALLBACK_XUID.store(xuid, Ordering::Relaxed);
        }
    }

    pub fn my_xuid() -> Option<u64> {
        if let Some(h) = super::host() {
            BridgeHost::xboxlive_my_xuid(h)
        } else {
            let v = FALLBACK_XUID.load(Ordering::Relaxed);
            (v != 0).then_some(v)
        }
    }

    pub fn peer_of(xuid: u64) -> Option<PeerId> {
        super::host().and_then(|h| BridgeHost::xboxlive_peer_of(h, xuid))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct StubHost;

    impl ConfigHost for StubHost {
        fn modes_official(&self, layer: &'static str) -> bool {
            layer == "steam"
        }
        fn modes_official_now(&self, _: &'static str) -> bool {
            false
        }
        fn modes_is_official_mode(&self, layer: &'static str) -> bool {
            layer == "steam"
        }
    }

    impl HttpsHost for StubHost {
        fn server(&self) -> Option<Ipv4Addr> {
            Some(Ipv4Addr::LOCALHOST)
        }
        fn serving(&self) -> bool {
            true
        }
        fn add_header(&self, _: &str, _: &str) {}
        fn set_binary_body(&self, _: &'static str, _: Vec<u8>) {}
        fn pass_on(&self, _: &'static str, _: &Request, _: Waits) -> Result<(u16, String), String> {
            Ok((200, String::new()))
        }
        fn tls_is_peerparty(&self, _: *const CERT_CONTEXT) -> bool {
            false
        }
        fn tls_accept(&self, _: TcpStream) -> io::Result<Box<dyn TlsConn>> {
            Err(io::Error::new(io::ErrorKind::Unsupported, "stub tls"))
        }
        fn schannel_active(&self) -> bool {
            false
        }
        fn schannel_host(&self, _: &str) -> bool {
            false
        }
    }

    impl HubHost for StubHost {
        fn my_steam_id(&self) -> u64 {
            42
        }
        fn steam_id(&self, _: PeerId) -> u64 {
            42
        }
        fn peer_of_steam_id(&self, _: u64) -> Option<PeerId> {
            None
        }
        fn xuid(&self, _: PeerId) -> u64 {
            0
        }
        fn peer_of_xuid(&self, _: u64) -> Option<PeerId> {
            None
        }
        fn xbox_chat_permission(&self, _: u64) -> (u32, u32) {
            (hub::accounts::XBOX_ALL_CHAT, 0)
        }
        fn xbox_privacy_generation(&self) -> u64 {
            1
        }
    }

    impl InviteHost for StubHost {
        fn connect_of(&self, _: net::Front) -> String {
            String::new()
        }
        fn decision(&self, _: PeerId, _: &str, _: Option<&Lobby>) -> InviteDecision {
            InviteDecision::Auto
        }
        fn send(&self, _: Option<PeerId>, _: &str) -> usize {
            0
        }
        fn send_lobby(&self, _: Option<PeerId>, _: Lobby) -> usize {
            0
        }
    }

    impl IpcHost for StubHost {
        fn connected(&self) -> bool {
            true
        }
        fn enabled(&self) -> bool {
            true
        }
        fn local_store(&self, _: &'static str, _: &Path) {}
        fn note_notice(&self, _: Notice) {}
        fn on_this_pc(&self, _: PeerId) -> bool {
            true
        }
    }

    impl NetIpfwdHost for StubHost {
        fn active(&self) -> bool {
            false
        }
        fn hooks_connect(&self) -> bool {
            false
        }
        fn forwarded_peer(&self, _: SocketAddr) -> Option<PeerId> {
            None
        }
    }

    impl NetVlanHost for StubHost {
        fn active(&self) -> bool {
            true
        }
        fn ip_for_peer(&self, _: PeerId) -> Option<Ipv4Addr> {
            None
        }
        fn peer_for_ip(&self, _: Ipv4Addr) -> Option<PeerId> {
            None
        }
        fn own_virtual_ip(&self) -> Option<Ipv4Addr> {
            Some(Ipv4Addr::new(10, 66, 0, 1))
        }
        fn enter_game_caller(&self) {}
        fn leave_game_caller(&self) {}
        fn note_own_socket(&self, _: usize) {}
        fn other_slot_peer_for_backing(&self, _: IpAddr) -> Option<PeerId> {
            None
        }
    }

    impl NetHost for StubHost {
        fn enabled(&self) -> bool {
            true
        }
        fn skip(&self, _: &str) -> bool {
            false
        }
        fn is_service_host(&self, _: &str) -> bool {
            false
        }
        fn lan(&self) -> Option<&'static Lan> {
            None
        }
        fn lan_if_started(&self) -> Option<&'static Lan> {
            None
        }
        fn fronts(&self) -> Vec<net::Front> {
            vec![net::Front::Steam]
        }
        fn companions_of(&self, _: PeerId) -> Vec<PeerId> {
            Vec::new()
        }
        fn my_companions(&self) -> Vec<PeerId> {
            Vec::new()
        }
        fn has_live_host(&self, _: PeerId) -> bool {
            false
        }
        fn set_presence(&self, _: &'static str, _: Vec<(String, String)>) {}
        fn subscribe(&self, _: net::Front) {}
        fn take(&self, _: net::Front) -> Vec<Event> {
            Vec::new()
        }
        fn take_one(
            &self,
            _: net::Front,
            _: &dyn Fn(&Event) -> bool,
            _: &dyn Fn(&Event) -> bool,
        ) -> Option<Event> {
            None
        }
    }

    impl OverlayHost for StubHost {
        fn visible(&self) -> bool {
            false
        }
        fn close(&self) {}
        fn page(&self, _: &str, _: Option<PeerId>) -> bool {
            false
        }
        fn invite_dialog(&self, _: &str, _: Option<Lobby>) -> bool {
            false
        }
        fn steam_dialog(&self, _: &str, _: Option<PeerId>) -> bool {
            false
        }
    }

    impl SavesHost for StubHost {
        fn adopt_legacy_steam(&self, _: u64, _: u64) {}
        fn adopt_on(&self) -> bool {
            false
        }
        fn adopt_steam(&self, _: u64, _: u64, _: &[u64]) {}
        fn arm_now(&self) {}
        fn earlier_own_steam_ids(&self) -> Vec<u64> {
            Vec::new()
        }
        fn first_slot(&self) -> Option<PeerId> {
            None
        }
        fn learn(&self, _: &str, _: &str) {}
        fn own_saves(&self) -> bool {
            false
        }
        fn set_aside_unreadable(&self, _: &Path, _: &str) {}
        fn watching(&self) -> bool {
            false
        }
        fn write_whole(&self, _: &Path, _: &[u8]) -> std::io::Result<()> {
            Ok(())
        }
        fn vfs_slot_player_dir(&self) -> Option<(u32, PathBuf)> {
            None
        }
        fn vfs_note_steam_remote(&self) {}
    }

    impl ProcessHost for StubHost {
        fn child_sdk_loaded(&self, _: &str) {}
        fn screen_prefs_get_value_hooked(&self) -> bool {
            false
        }
        fn screen_prefs_is_default(&self, _: &str) -> Option<bool> {
            None
        }
        fn swap_register(&self, _: usize, _: &str, _: fn(&str) -> Option<usize>) {}
        fn swap_patch_imports(&self) {}
        fn swap_importers_patched(&self, _: usize) -> usize {
            0
        }
        fn watch_stop(&self, _: &str) -> ! {
            std::process::exit(1)
        }
        fn window_session_slot(&self) -> Option<u32> {
            Some(0)
        }
        fn window_virtual_size(&self) -> Option<(u32, u32)> {
            Some((1920, 1080))
        }
    }

    impl BridgeHost for StubHost {
        fn curl_trace(&self) -> bool {
            false
        }
        fn curl_xcurl_traced(&self) -> bool {
            false
        }
        fn demonware_active(&self) -> bool {
            false
        }
        fn demonware_app_ticket(&self, _: u64, _: &[u8]) -> Vec<u8> {
            Vec::new()
        }
        fn demonware_harvest_wanted(&self) -> bool {
            false
        }
        fn demonware_note_lpc_write(&self, _: &str, _: bool) {}
        fn eos_product_user_id(&self, peer: PeerId) -> String {
            peer.hex()
        }
        fn gfwl_active(&self) -> bool {
            false
        }
        fn gfwl_peer_xuid(&self, _: PeerId) -> u64 {
            0
        }
        fn input_refuse_open_w(&self, _: *const u16) -> bool {
            false
        }
        fn input_opened_w(&self, _: *const u16, _: isize) {}
        fn input_refuse_open_a(&self, _: *const u8) -> bool {
            false
        }
        fn input_opened_a(&self, _: *const u8, _: isize) {}
        fn playfab_entity_of(&self, _: PeerId) -> String {
            String::new()
        }
        fn steam_lan_steam_id(&self, _: PeerId) -> u64 {
            0
        }
        fn ugs_wanted(&self) -> bool {
            false
        }
        fn xboxlive_learn(&self, _: u64) {}
        fn xboxlive_my_xuid(&self) -> Option<u64> {
            None
        }
        fn xboxlive_peer_of(&self, _: u64) -> Option<PeerId> {
            None
        }
    }

    #[test]
    fn invite_decision_flags() {
        assert!(InviteDecision::Auto.received() && InviteDecision::Auto.accept());
        assert!(InviteDecision::Ask.received() && !InviteDecision::Ask.accept());
        assert!(!InviteDecision::Forced.received() && InviteDecision::Forced.accept());
    }

    #[test]
    fn capability_traits_dispatch_through_dyn_host() {
        let h: &dyn HostServices = &StubHost;
        assert!(ConfigHost::modes_official(h, "steam"));
        assert!(!ConfigHost::modes_official(h, "eos"));
        assert_eq!(HttpsHost::server(h), Some(Ipv4Addr::LOCALHOST));
        assert_eq!(HubHost::my_steam_id(h), 42);
        assert!(IpcHost::enabled(h));
        assert!(NetHost::enabled(h));
        assert!(!NetIpfwdHost::active(h));
        assert!(NetVlanHost::active(h));
        assert_eq!(
            NetVlanHost::own_virtual_ip(h),
            Some(Ipv4Addr::new(10, 66, 0, 1))
        );
        assert_eq!(ProcessHost::window_session_slot(h), Some(0));
        assert_eq!(ProcessHost::window_virtual_size(h), Some((1920, 1080)));
    }
}
