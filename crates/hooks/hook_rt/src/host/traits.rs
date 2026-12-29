//! Domain-scoped host capability traits implemented by `peerparty_hook`.

use std::any::{Any, TypeId};
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use peerparty_core::{Event, Lan, Lobby, PeerId};
use peerparty_protocol::ipc::Notice;
#[cfg(windows)]
use windows_sys::Win32::Security::Cryptography::CERT_CONTEXT;

use super::types::{Front, HostRpcError, InviteDecision, Request, Waits};

/// Per-layer mode configuration capability.
pub trait ConfigHost: Send + Sync {
    /// Returns whether `layer` is configured for official servers (cached).
    fn modes_official(&self, layer: &'static str) -> bool;
    /// Returns whether `layer` is currently configured for official servers (live).
    fn modes_official_now(&self, layer: &'static str) -> bool;
    /// Returns whether `layer`'s mode string explicitly selects official servers.
    fn modes_is_official_mode(&self, layer: &'static str) -> bool;
}

/// Server-side TLS connection handed back by `HttpsHost::tls_accept` (e.g. XMPP STARTTLS).
pub trait TlsConn: io::Read + io::Write + Send {
    /// Sets the read timeout on the underlying stream.
    fn set_read_timeout(&self, dur: Option<Duration>) -> io::Result<()>;
}

/// Local HTTPS server, pass-through client, and TLS inspection capability.
pub trait HttpsHost: Send + Sync {
    /// Returns the local HTTPS server's loopback IPv4 address if running.
    fn server(&self) -> Option<Ipv4Addr>;
    /// Returns whether the local HTTPS server is currently serving.
    fn serving(&self) -> bool;
    /// Returns whether `host` has been dynamically learned for `service`.
    fn is_learned_host(&self, service: &str, host: &str) -> bool;
    /// Spawns a named accept loop forwarding incoming connections to `handler`.
    fn spawn_accept_loop(
        &self,
        listener: TcpListener,
        accept_name: &'static str,
        conn_name: &'static str,
        handler: fn(TcpStream),
    ) -> bool;
    /// Spawns an accept loop that auto-detects the protocol on each connection.
    fn spawn_auto_listener(
        &self,
        listener: TcpListener,
        accept_name: &'static str,
        conn_name: &'static str,
    ) -> bool;
    /// Forwards `req` upstream to `host` using the given timeouts.
    fn pass_on(
        &self,
        host: &'static str,
        req: &Request,
        waits: Waits,
    ) -> Result<(u16, String), HostRpcError>;
    /// Returns whether `context` is PeerParty's own local TLS certificate.
    #[cfg(windows)]
    fn tls_is_peerparty(&self, context: *const CERT_CONTEXT) -> bool;
    /// Performs a server-side TLS handshake on `stream`.
    fn tls_accept(&self, stream: TcpStream) -> io::Result<Box<dyn TlsConn>>;
    /// Returns whether Schannel interception is active.
    fn schannel_active(&self) -> bool;
    /// Returns whether `host` should be intercepted by Schannel hooks.
    fn schannel_host(&self, host: &str) -> bool;
}

/// Cross-platform account identity and privacy mapping capability.
pub trait HubHost: Send + Sync {
    /// Returns the local player's SteamID.
    fn my_steam_id(&self) -> u64;
    /// Returns the mapped SteamID for `peer`.
    fn steam_id(&self, peer: PeerId) -> u64;
    /// Resolves a SteamID back to its `PeerId`, if known.
    fn peer_of_steam_id(&self, id: u64) -> Option<PeerId>;
    /// Returns the mapped Xbox User ID (XUID) for `peer`.
    fn xuid(&self, peer: PeerId) -> u64;
    /// Resolves an XUID back to its `PeerId`, if known.
    fn peer_of_xuid(&self, xuid: u64) -> Option<PeerId>;
    /// Returns `(allowed_mask, denied_mask)` Xbox chat permissions for `target`.
    fn xbox_chat_permission(&self, target: u64) -> (u32, u32);
    /// Returns the monotonically increasing Xbox privacy generation counter.
    fn xbox_privacy_generation(&self) -> u64;
}

/// Session and lobby invite routing capability.
pub trait InviteHost: Send + Sync {
    /// Returns the invite connection string for `front`.
    fn connect_of(&self, front: Front) -> String;
    /// Decides how to deliver an invite from `from`.
    fn decision(&self, from: PeerId, connect: &str, lobby: Option<&Lobby>) -> InviteDecision;
    /// Sends a connection-string invite to `to` (or all peers if `None`).
    fn send(&self, to: Option<PeerId>, connect: &str) -> usize;
    /// Sends a lobby invite to `to` (or all peers if `None`).
    fn send_lobby(&self, to: Option<PeerId>, lobby: Lobby) -> usize;
}

/// Launcher IPC pipe capability.
pub trait IpcHost: Send + Sync {
    /// Returns whether the IPC pipe is currently connected to the launcher.
    fn connected(&self) -> bool;
    /// Returns whether IPC is enabled for this process.
    fn enabled(&self) -> bool;
    /// Reports a stand-in's local store directory to the launcher.
    fn local_store(&self, service: &'static str, path: &Path);
    /// Records an IPC notice to deliver to the launcher.
    fn note_notice(&self, notice: Notice);
    /// Returns whether `peer` is another process running on this PC.
    fn on_this_pc(&self, peer: PeerId) -> bool;
}

/// IP-forwarding subsystem capability under `net::ipfwd`.
pub trait NetIpfwdHost: Send + Sync {
    /// Returns whether IP forwarding is active.
    fn active(&self) -> bool;
    /// Returns whether socket `connect` calls are hooked for IP forwarding.
    fn hooks_connect(&self) -> bool;
    /// Resolves a forwarded socket address back to its owning `PeerId`.
    fn forwarded_peer(&self, addr: SocketAddr) -> Option<PeerId>;
}

/// Virtual LAN subsystem capability under `net::vlan`.
pub trait NetVlanHost: Send + Sync {
    /// Returns whether virtual LAN addressing is active.
    fn active(&self) -> bool;
    /// Returns the virtual IPv4 address assigned to `peer`, if any.
    fn ip_for_peer(&self, peer: PeerId) -> Option<Ipv4Addr>;
    /// Resolves a virtual IPv4 address back to its owning `PeerId`.
    fn peer_for_ip(&self, ip: Ipv4Addr) -> Option<PeerId>;
    /// Returns this process's own virtual IPv4 address, if assigned.
    fn own_virtual_ip(&self) -> Option<Ipv4Addr>;
    /// Marks the current thread as re-entering from game code into VLAN hooks.
    fn enter_game_caller(&self);
    /// Leaves the game-caller scope previously entered with [`Self::enter_game_caller`].
    fn leave_game_caller(&self);
    /// Registers a socket handle `s` as belonging to PeerParty itself.
    fn note_own_socket(&self, s: usize);
    /// Resolves another local slot's `PeerId` from its backing IP address.
    fn other_slot_peer_for_backing(&self, ip: IpAddr) -> Option<PeerId>;
}

/// Core networking, event bus, IP-forwarding, and VLAN capability.
pub trait NetHost: NetIpfwdHost + NetVlanHost + Send + Sync {
    /// Returns whether PeerParty networking is enabled for this process.
    fn enabled(&self) -> bool;
    /// Returns whether layer `name` is skipped.
    fn skip(&self, name: &str) -> bool;
    /// Returns whether `host` belongs to an intercepted online service.
    fn is_service_host(&self, host: &str) -> bool;
    /// Returns the shared LAN engine, starting it if needed.
    fn lan(&self) -> Option<&'static Lan>;
    /// Returns the shared LAN engine only if it has already been started.
    fn lan_if_started(&self) -> Option<&'static Lan>;
    /// Returns all registered front ends.
    fn fronts(&self) -> Vec<Front>;
    /// Returns companion server peers owned by `host`.
    fn companions_of(&self, host: PeerId) -> Vec<PeerId>;
    /// Returns this process's own companion server peers.
    fn my_companions(&self) -> Vec<PeerId>;
    /// Returns whether `peer` currently has a live host session.
    fn has_live_host(&self, peer: PeerId) -> bool;
    /// Publishes key/value presence metadata from `source`.
    fn set_presence(&self, source: &'static str, kv: Vec<(String, String)>);
    /// Subscribes `front` to the shared LAN event bus.
    fn subscribe(&self, front: Front);
    /// Drains all pending events queued for `front`.
    fn take(&self, front: Front) -> Vec<Event>;
    /// Takes the first event matching `want`, leaving others classified by `others`.
    fn take_one(
        &self,
        front: Front,
        want: &dyn Fn(&Event) -> bool,
        others: &dyn Fn(&Event) -> bool,
    ) -> Option<Event>;
    /// Waits up to `timeout` for at least one event to be queued for `front`,
    /// returning immediately if its queue is already non-empty.
    fn wait_events(&self, front: Front, timeout: Duration) {
        let _ = front;
        std::thread::sleep(timeout);
    }
}

/// In-game overlay UI capability.
pub trait OverlayHost: Send + Sync {
    /// Returns whether the overlay is currently visible.
    fn visible(&self) -> bool;
    /// Closes the overlay.
    fn close(&self);
    /// Opens a named overlay page, optionally focused on `peer`.
    fn page(&self, page: &str, peer: Option<PeerId>) -> bool;
    /// Opens the invite confirmation dialog in the overlay.
    fn invite_dialog(&self, connect: &str, lobby: Option<Lobby>) -> bool;
    /// Opens a Steam-compatible overlay dialog.
    fn steam_dialog(&self, dialog: &str, peer: Option<PeerId>) -> bool;
}

/// Save-file isolation, adoption, and VFS capability.
pub trait SavesHost: Send + Sync {
    /// Adopts legacy Steam saves mapped from `legacy` to `own`.
    fn adopt_legacy_steam(&self, own: u64, legacy: u64);
    /// Returns whether save adoption is enabled.
    fn adopt_on(&self) -> bool;
    /// Adopts Steam saves from `game` and `earlier` IDs into `own`.
    fn adopt_steam(&self, own: u64, game: u64, earlier: &[u64]);
    /// Arms save redirection immediately.
    fn arm_now(&self);
    /// Returns previously used SteamIDs owned by this slot.
    fn earlier_own_steam_ids(&self) -> Vec<u64>;
    /// Returns the `PeerId` of slot 0, if known.
    fn first_slot(&self) -> Option<PeerId>;
    /// Records a mapping between a LAN identifier and the main profile identifier.
    fn learn(&self, lan: &str, main: &str);
    /// Returns whether this process uses isolated saves.
    fn own_saves(&self) -> bool;
    /// Moves an unreadable save file aside for safe recovery and logs `what`.
    fn set_aside_unreadable(&self, path: &Path, what: &str);
    /// Returns whether save-path watching is active.
    fn watching(&self) -> bool;
    /// Writes `data` atomically to `path`.
    fn write_whole(&self, path: &Path, data: &[u8]) -> std::io::Result<()>;
    /// Returns `(slot, player_dir)` for save VFS redirection, if active.
    fn vfs_slot_player_dir(&self) -> Option<(u32, PathBuf)>;
    /// Notes that Steam remote storage was accessed by the game.
    fn vfs_note_steam_remote(&self);
}

/// Process lifecycle, import-table swap, and module watch capability.
pub trait ProcessHost: Send + Sync {
    /// Notifies the host that a child process loaded SDK `name`.
    fn child_sdk_loaded(&self, name: &str);
    /// Returns whether screen-preference value lookups are hooked.
    fn screen_prefs_get_value_hooked(&self) -> bool;
    /// Returns whether `name` refers to a default screen-manager preference key.
    fn screen_prefs_is_default(&self, name: &str) -> Option<bool>;
    /// Registers a module for import-table swapping.
    fn swap_register(&self, base: usize, name: &str, resolve: fn(&str) -> Option<usize>);
    /// Patches import tables of loaded modules with registered swap resolvers.
    fn swap_patch_imports(&self);
    /// Returns how many importer modules were patched for `base`.
    fn swap_importers_patched(&self, base: usize) -> usize;
    /// Stops module watching and terminates the process with a diagnostic reason `what`.
    fn watch_stop(&self, what: &str) -> !;
}

/// Generic typed-extension lookup for cross-SDK bridges wired by the host crate.
///
/// Consumer crates define their own narrow bridge struct and look it up via
/// [`super::bridge`], keeping `hook_rt` decoupled from individual SDK names.
pub trait BridgeHost: Send + Sync {
    /// Returns a type-erased reference to the extension registered for `key`, if any.
    fn bridge(&self, key: TypeId) -> Option<&(dyn Any + Send + Sync)> {
        let _ = key;
        None
    }

    /// Returns `true` for test no-op adapters so [`super::bridge`] does not warn
    /// on intentionally unimplemented extensions.
    #[doc(hidden)]
    fn is_noop(&self) -> bool {
        false
    }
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
