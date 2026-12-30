//! Domain-scoped host capability traits implemented by `peerparty_hook`.

use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use peerparty_core::{Event, Lan, Lobby, PeerId};
use peerparty_protocol::ipc::{HookMsg, Notice};
#[cfg(windows)]
use windows_sys::Win32::Security::Cryptography::CERT_CONTEXT;

use super::types::{Front, HostRpcError, InviteDecision, Request, Waits};
use crate::sys::pe::Export;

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
    /// Sends an IPC message from the hook to the PeerParty host process.
    fn send(&self, msg: HookMsg);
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
    /// Returns whether recent HID input reports from the overlay are still fresh.
    fn hid_reports_fresh(&self) -> bool;
    /// Returns whether virtual controller input is temporarily held back by the overlay.
    fn pads_held_back(&self) -> bool;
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
    /// Records observed frame dimensions `(width, height)` for screen-layout learning.
    fn note_frames(&self, w: u32, h: u32);
    /// Notifies the saves layer of the assigned split-screen slot and reason.
    fn own_slot_from_host(&self, slot: u32, why: &str);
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
    /// Returns whether the caller is currently executing inside the OS loader lock.
    fn watch_in_loader(&self) -> bool;
    /// Attaches screen-preference registry hooks for `kernelbase.dll` exports.
    fn screen_prefs_attach_kernelbase(&self, exports: &[Export]) -> usize;
    /// Installs overlapped I/O hooks and returns the count/result handle.
    fn overlapped_install(&self) -> usize;
}

/// Shared window and split-screen pane state capability.
///
/// Breaks the `hook_window <-> {hook_input, hook_video}` runtime cycles by exposing
/// narrow state queries and notifications directly on the host trait surface.
pub trait WindowStateHost: Send + Sync {
    /// Returns whether compositor capture mode is enabled for the game window.
    fn compositor_capture(&self) -> bool;
    /// Returns whether window focus is currently spoofed for the game.
    fn focus_spoofed(&self) -> bool;
    /// Returns the current game window handle (`HWND`), or `0` if none is tracked.
    fn game_window(&self) -> usize;
    /// Returns whether the game is currently running inside a split-screen pane.
    fn in_pane(&self) -> bool;
    /// Logs the current mouse and cursor state for diagnostics.
    fn log_mouse(&self);
    /// Returns the spoofed display mode `(width, height)` for the calling thread, if active.
    fn modes_for_caller(&self) -> Option<(u32, u32)>;
    /// Returns the Win32 device name buffer for the given monitor handle (`HMONITOR`).
    fn monitor_device_name(&self, mon: isize) -> Option<[u8; 32]>;
    /// Records a newly observed game window handle (`HWND`).
    fn note_game_window(&self, hwnd: usize);
    /// Returns the monitor handle (`HMONITOR`) assigned to this split-screen pane, if any.
    fn pane_monitor(&self) -> Option<isize>;
    /// Returns the spoofed screen resolution `(width, height)` for the calling thread, if active.
    fn screen_for_caller(&self) -> Option<(u32, u32)>;
    /// Re-synchronizes the game window size with its assigned pane bounds.
    fn sync_window_size(&self);
    /// Returns the virtualized viewport size `(width, height)` for split-screen mode, if set.
    fn virtual_size(&self) -> Option<(u32, u32)>;
    /// Returns whether window-related graphics hooks should be installed.
    fn wants_hooks(&self) -> bool;
}

/// Input-layer diagnostic state capability.
pub trait InputStateHost: Send + Sync {
    /// Logs a summary of the current input-hook state.
    fn log_summary(&self);
}

/// HTTP request tracing capability for curl and XCurl hooks.
pub trait CurlSdkHost: Send + Sync {
    /// Returns whether general HTTP request tracing is enabled.
    fn curl_trace(&self) -> bool;
    /// Returns whether XCurl HTTP request tracing is enabled.
    fn curl_xcurl_traced(&self) -> bool;
}

/// Unity Gaming Services stand-in capability.
pub trait UgsSdkHost: Send + Sync {
    /// Returns whether the Unity Gaming Services stand-in is wanted.
    fn ugs_wanted(&self) -> bool;
}

/// Demonware stand-in, auth ticket, and LPC storage capability.
pub trait DemonwareSdkHost: Send + Sync {
    /// Returns whether the Demonware stand-in is currently active.
    fn demonware_active(&self) -> bool;
    /// Returns whether two Steam IDs are in the same Demonware matchmaking session.
    fn demonware_mm_together(&self, my_steam_id: u64, other_steam_id: u64) -> bool {
        let _ = (my_steam_id, other_steam_id);
        false
    }
    /// Generates or retrieves a Demonware auth app ticket for the given Steam ID and payload.
    fn demonware_app_ticket(&self, steam_id: u64, included: &[u8]) -> Vec<u8>;
    /// Returns whether Demonware LPC storage harvesting is currently requested.
    fn demonware_harvest_wanted(&self) -> bool;
    /// Records a Demonware LPC file write and whether it has been finalized.
    fn demonware_note_lpc_write(&self, path: &str, finalized: bool);
}

/// PlayFab lobby address and entity ID resolution capability.
pub trait PlayFabSdkHost: Send + Sync {
    /// Returns the address advertised by a player's PlayFab lobby for the given game port.
    fn playfab_lobby_address(&self, owner: PeerId, port: u16) -> Option<String>;
    /// Resolves a PeerParty [`PeerId`] to its PlayFab entity ID string.
    fn playfab_entity_of(&self, peer: PeerId) -> String;
}

/// Cross-SDK account identity mapping capability for GFWL, Steam, and EOS.
pub trait PlatformIdentitySdkHost: Send + Sync {
    /// Returns whether the GFWL stand-in is currently active.
    fn gfwl_active(&self) -> bool;
    /// Resolves a PeerParty [`PeerId`] to its GFWL XUID.
    fn gfwl_peer_xuid(&self, peer: PeerId) -> u64;
    /// Resolves a PeerParty [`PeerId`] to its synthetic LAN Steam ID.
    fn steam_lan_steam_id(&self, peer: PeerId) -> u64;
    /// Returns the EOS product user ID string for the given [`PeerId`].
    fn eos_product_user_id(&self, peer: PeerId) -> String;
}

/// Xbox Live XUID learning and peer-mapping capability.
pub trait XboxLiveSdkHost: Send + Sync {
    /// Records an observed Xbox Live XUID for the local player.
    fn xboxlive_learn(&self, xuid: u64);
    /// Returns the local player's Xbox Live XUID, if known.
    fn xboxlive_my_xuid(&self) -> Option<u64>;
    /// Resolves an Xbox Live XUID to its PeerParty [`PeerId`], if known.
    fn xboxlive_peer_of(&self, xuid: u64) -> Option<PeerId>;
}

/// Compile-time-checked cross-SDK bridge capability wired by the host crate.
///
/// Composed from the domain-scoped SDK sub-traits so callers stay decoupled from
/// unrelated SDK capabilities while preserving compatibility with existing `Host` bounds.
pub trait CrossSdkHost:
    CurlSdkHost
    + UgsSdkHost
    + DemonwareSdkHost
    + PlayFabSdkHost
    + PlatformIdentitySdkHost
    + XboxLiveSdkHost
    + Send
    + Sync
{
}

impl<T> CrossSdkHost for T where
    T: CurlSdkHost
        + UgsSdkHost
        + DemonwareSdkHost
        + PlayFabSdkHost
        + PlatformIdentitySdkHost
        + XboxLiveSdkHost
        + Send
        + Sync
{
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
    + WindowStateHost
    + InputStateHost
    + CrossSdkHost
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
        + WindowStateHost
        + InputStateHost
        + CrossSdkHost
        + Send
        + Sync
        + 'static
{
}

/// Compatibility alias re-exported by extracted `hook_*` crates as `<Sdk>Host`.
pub use Host as HostServices;
