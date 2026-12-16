//! Domain-scoped host capability traits implemented by `peerparty_hook`.

use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use peerparty_core::{Event, Lan, Lobby, PeerId};
use peerparty_protocol::ipc::Notice;
use windows_sys::Win32::Security::Cryptography::CERT_CONTEXT;

use super::types::{Front, InviteDecision, Request, Waits};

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
    fn connect_of(&self, front: Front) -> String;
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
    fn fronts(&self) -> Vec<Front>;
    fn companions_of(&self, host: PeerId) -> Vec<PeerId>;
    fn my_companions(&self) -> Vec<PeerId>;
    fn has_live_host(&self, peer: PeerId) -> bool;
    fn set_presence(&self, source: &'static str, kv: Vec<(String, String)>);
    fn subscribe(&self, front: Front);
    fn take(&self, front: Front) -> Vec<Event>;
    fn take_one(
        &self,
        front: Front,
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
