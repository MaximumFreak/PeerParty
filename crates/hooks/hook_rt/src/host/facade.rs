//! Flat free-function facade over the active `Host` capability implementation.

fn fallback_lan_steam_id(peer: peerparty_core::PeerId) -> u64 {
    let b = [peer.0[0], peer.0[1], peer.0[2], peer.0[3]];
    let account = (u32::from_le_bytes(b) & 0x07FF_FFFF) | 0x7800_0000;
    (1u64 << 56) | (1u64 << 52) | (1u64 << 32) | u64::from(account)
}

/// Child-process tracking facade.
pub mod child {
    use crate::host::traits::ProcessHost;

    /// Notifies the host that a child process loaded SDK `name`.
    pub fn sdk_loaded(name: &str) {
        if let Some(h) = crate::host::host() {
            ProcessHost::child_sdk_loaded(h, name);
        }
    }
}

/// Local HTTPS server, pass-through client, and TLS inspection facade.
pub mod https {
    use std::net::Ipv4Addr;

    use crate::host::traits::HttpsHost;

    /// Re-exported HTTP request/response types for stand-in server handlers.
    pub mod server {
        pub use crate::host::types::{HttpResponse, Request};
    }

    /// Learned service-hostname queries.
    pub mod learn {
        use crate::host::traits::HttpsHost;

        /// Returns whether `host` has been dynamically learned for `service`.
        pub fn is_learned(service: &str, host: &str) -> bool {
            crate::host::host().is_some_and(|h| HttpsHost::is_learned_host(h, service, host))
        }
    }

    /// Spawns a named accept loop forwarding incoming connections to `handler`.
    pub fn spawn_accept_loop(
        listener: std::net::TcpListener,
        accept_name: &'static str,
        conn_name: &'static str,
        handler: fn(std::net::TcpStream),
    ) -> bool {
        crate::host::host().is_some_and(|h| {
            HttpsHost::spawn_accept_loop(h, listener, accept_name, conn_name, handler)
        })
    }

    /// Spawns an accept loop that auto-detects the protocol on each connection.
    pub fn spawn_auto_listener(
        listener: std::net::TcpListener,
        accept_name: &'static str,
        conn_name: &'static str,
    ) -> bool {
        crate::host::host()
            .is_some_and(|h| HttpsHost::spawn_auto_listener(h, listener, accept_name, conn_name))
    }

    /// Outbound HTTPS pass-through client helpers.
    pub mod client {
        use crate::host::traits::HttpsHost;
        pub use crate::host::types::Waits;
        use crate::host::types::{HostRpcError, Request};

        /// Forwards `req` upstream to `host` using the given timeouts.
        pub fn pass_on(
            host: &'static str,
            req: &Request,
            waits: Waits,
        ) -> Result<(u16, String), HostRpcError> {
            crate::host::host()
                .ok_or(HostRpcError::HostNotRegistered)
                .and_then(|h| HttpsHost::pass_on(h, host, req, waits))
        }
    }

    /// Server-side TLS and certificate helpers.
    pub mod tls {
        use std::io;
        use std::net::TcpStream;

        #[cfg(windows)]
        use windows_sys::Win32::Security::Cryptography::CERT_CONTEXT;

        use crate::host::traits::HttpsHost;
        pub use crate::host::traits::TlsConn;

        /// Returns whether `context` is PeerParty's own local TLS certificate.
        #[cfg(windows)]
        pub fn is_peerparty(context: *const CERT_CONTEXT) -> bool {
            crate::host::host().is_some_and(|h| HttpsHost::tls_is_peerparty(h, context))
        }

        /// Performs a server-side TLS handshake on `stream`.
        pub fn accept(stream: TcpStream) -> io::Result<Box<dyn TlsConn>> {
            crate::host::host()
                .ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, "host not registered"))
                .and_then(|h| HttpsHost::tls_accept(h, stream))
        }
    }

    /// Returns the local HTTPS server's loopback IPv4 address if running.
    pub fn server() -> Option<Ipv4Addr> {
        crate::host::host().and_then(HttpsHost::server)
    }

    /// Returns whether the local HTTPS server is currently serving.
    pub fn serving() -> bool {
        crate::host::host().is_some_and(HttpsHost::serving)
    }

    /// Returns whether Schannel interception is active.
    pub fn schannel_active() -> bool {
        crate::host::host().is_some_and(HttpsHost::schannel_active)
    }

    /// Returns whether `host` should be intercepted by Schannel hooks.
    pub fn schannel_host(host: &str) -> bool {
        crate::host::host().is_some_and(|h| HttpsHost::schannel_host(h, host))
    }
}

/// Cross-platform account hub facade.
pub mod hub {
    /// Account ID mappings and privacy permission queries.
    pub mod accounts {
        use peerparty_core::PeerId;

        use crate::host::traits::HubHost;

        /// Default Xbox chat permission mask allowing all chat channels.
        pub const XBOX_ALL_CHAT: u32 = 0x1F;

        /// Returns the local player's SteamID, or `0` when no host is registered.
        pub fn my_steam_id() -> u64 {
            crate::host::host().map_or(0, HubHost::my_steam_id)
        }

        /// Returns the mapped SteamID for `peer`, falling back to a deterministic LAN ID.
        pub fn steam_id(peer: PeerId) -> u64 {
            crate::host::host().map_or_else(
                || super::super::fallback_lan_steam_id(peer),
                |h| HubHost::steam_id(h, peer),
            )
        }

        /// Resolves a SteamID back to its `PeerId`, if known.
        pub fn peer_of_steam_id(id: u64) -> Option<PeerId> {
            crate::host::host().and_then(|h| HubHost::peer_of_steam_id(h, id))
        }

        /// Returns the mapped Xbox User ID (XUID) for `peer`, or `0` when unregistered.
        pub fn xuid(peer: PeerId) -> u64 {
            crate::host::host().map_or(0, |h| HubHost::xuid(h, peer))
        }

        /// Resolves an XUID back to its `PeerId`, if known.
        pub fn peer_of_xuid(xuid: u64) -> Option<PeerId> {
            crate::host::host().and_then(|h| HubHost::peer_of_xuid(h, xuid))
        }

        /// Returns `(allowed_mask, denied_mask)` Xbox chat permissions for `target`.
        pub fn xbox_chat_permission(target: u64) -> (u32, u32) {
            crate::host::host().map_or((XBOX_ALL_CHAT, 0), |h| {
                HubHost::xbox_chat_permission(h, target)
            })
        }

        /// Returns the monotonically increasing Xbox privacy generation counter.
        pub fn xbox_privacy_generation() -> u64 {
            crate::host::host().map_or(0, HubHost::xbox_privacy_generation)
        }
    }
}

/// Session and lobby invite routing facade.
pub mod invite {
    use peerparty_core::{Lobby, PeerId};

    use crate::host::traits::InviteHost;
    pub use crate::host::types::InviteDecision as Decision;
    pub use crate::util::lobbychat;

    /// Returns the invite connection string for `front`.
    pub fn connect_of(front: super::net::Front) -> String {
        crate::host::host().map_or_else(String::new, |h| InviteHost::connect_of(h, front))
    }

    /// Decides how to deliver an invite from `from`.
    pub fn decision(from: PeerId, connect: &str, lobby: Option<&Lobby>) -> Decision {
        crate::host::host().map_or(Decision::Auto, |h| {
            InviteHost::decision(h, from, connect, lobby)
        })
    }

    /// Sends a connection-string invite to `to` (or all peers if `None`).
    pub fn send(to: Option<PeerId>, connect: &str) -> usize {
        crate::host::host().map_or(0, |h| InviteHost::send(h, to, connect))
    }

    /// Sends a lobby invite to `to` (or all peers if `None`).
    pub fn send_lobby(to: Option<PeerId>, lobby: Lobby) -> usize {
        crate::host::host().map_or(0, |h| InviteHost::send_lobby(h, to, lobby))
    }
}

/// Launcher IPC pipe facade.
pub mod ipc {
    use std::path::Path;

    use peerparty_core::PeerId;
    use peerparty_protocol::ipc::{HookMsg, Notice};

    use crate::host::traits::IpcHost;

    /// Returns whether the IPC pipe is currently connected to the launcher.
    pub fn connected() -> bool {
        crate::host::host().is_some_and(IpcHost::connected)
    }

    /// Returns whether IPC is enabled for this process.
    pub fn enabled() -> bool {
        crate::host::host().is_some_and(IpcHost::enabled)
    }

    /// Reports a stand-in's local store directory to the launcher.
    pub fn local_store(service: &'static str, path: &Path) {
        if let Some(h) = crate::host::host() {
            IpcHost::local_store(h, service, path);
        }
    }

    /// Records an IPC notice to deliver to the launcher.
    pub fn note_notice(notice: Notice) {
        if let Some(h) = crate::host::host() {
            IpcHost::note_notice(h, notice);
        }
    }

    /// Returns whether `peer` is another process running on this PC.
    pub fn on_this_pc(peer: PeerId) -> bool {
        crate::host::host().is_some_and(|h| IpcHost::on_this_pc(h, peer))
    }

    /// Sends an IPC message from the hook to the PeerParty host process.
    pub fn send(msg: HookMsg) {
        if let Some(h) = crate::host::host() {
            IpcHost::send(h, msg);
        }
    }
}

/// Per-layer mode configuration facade.
pub mod modes {
    use crate::host::traits::ConfigHost;

    /// Returns whether `layer` is configured for official servers (cached).
    pub fn official(layer: &'static str) -> bool {
        crate::host::host().is_some_and(|h| ConfigHost::modes_official(h, layer))
    }

    /// Returns whether `layer` is currently configured for official servers (live).
    pub fn official_now(layer: &'static str) -> bool {
        crate::host::host().is_some_and(|h| ConfigHost::modes_official_now(h, layer))
    }

    /// Returns whether `layer`'s mode string explicitly selects official servers.
    pub fn is_official_mode(layer: &'static str) -> bool {
        crate::host::host().is_some_and(|h| ConfigHost::modes_is_official_mode(h, layer))
    }
}

/// Core networking, event bus, IP-forwarding, and VLAN facade.
pub mod net {
    use peerparty_core::{Event, Lan, PeerId};

    use crate::host::traits::NetHost;
    pub use crate::host::types::Front;

    /// Presence metadata key holding the display name of the hosted server.
    pub const SERVER_NAME_KEY: &str = "peerparty:server_name";

    /// Returns whether PeerParty networking is enabled for this process.
    pub fn enabled() -> bool {
        crate::host::host().map_or_else(
            || crate::config::HookConfig::global().process.active,
            NetHost::enabled,
        )
    }

    /// Returns whether layer `name` is skipped.
    pub fn skip(name: &str) -> bool {
        crate::host::host().is_some_and(|h| NetHost::skip(h, name))
    }

    /// Returns whether `host` belongs to an intercepted online service.
    pub fn is_service_host(host: &str) -> bool {
        crate::host::host().is_some_and(|h| NetHost::is_service_host(h, host))
    }

    /// Returns the shared LAN engine, starting it if needed.
    pub fn lan() -> Option<&'static Lan> {
        crate::host::host().and_then(NetHost::lan)
    }

    /// Returns the shared LAN engine only if it has already been started.
    pub fn lan_if_started() -> Option<&'static Lan> {
        crate::host::host().and_then(NetHost::lan_if_started)
    }

    /// Returns all registered front ends.
    pub fn fronts() -> Vec<Front> {
        crate::host::host().map_or_else(Vec::new, NetHost::fronts)
    }

    /// Returns companion server peers owned by `host`.
    pub fn companions_of(host: PeerId) -> Vec<PeerId> {
        crate::host::host().map_or_else(Vec::new, |h| NetHost::companions_of(h, host))
    }

    /// Returns this process's own companion server peers.
    pub fn my_companions() -> Vec<PeerId> {
        crate::host::host().map_or_else(Vec::new, NetHost::my_companions)
    }

    /// Returns whether `peer` currently has a live host session.
    pub fn has_live_host(peer: PeerId) -> bool {
        crate::host::host().is_some_and(|h| NetHost::has_live_host(h, peer))
    }

    /// Publishes key/value presence metadata from `source`.
    pub fn set_presence(source: &'static str, kv: Vec<(String, String)>) {
        if let Some(h) = crate::host::host() {
            NetHost::set_presence(h, source, kv);
        }
    }

    /// Subscribes `front` to the shared LAN event bus.
    pub fn subscribe(front: Front) {
        if let Some(h) = crate::host::host() {
            NetHost::subscribe(h, front);
        }
    }

    /// Drains all pending events queued for `front`.
    pub fn take(front: Front) -> Vec<Event> {
        crate::host::host().map_or_else(Vec::new, |h| NetHost::take(h, front))
    }

    /// Takes the first event matching `want`, leaving others classified by `others`.
    pub fn take_one(
        front: Front,
        want: impl Fn(&Event) -> bool,
        others: impl Fn(&Event) -> bool,
    ) -> Option<Event> {
        crate::host::host().and_then(|h| NetHost::take_one(h, front, &want, &others))
    }

    /// Waits up to `timeout` for at least one event to be queued for `front`,
    /// returning immediately if its queue is already non-empty.
    pub fn wait_events(front: Front, timeout: std::time::Duration) {
        if let Some(h) = crate::host::host() {
            NetHost::wait_events(h, front, timeout);
        } else {
            std::thread::sleep(timeout);
        }
    }

    /// IP-forwarding subsystem queries.
    pub mod ipfwd {
        use std::net::SocketAddr;

        use peerparty_core::PeerId;

        use crate::host::traits::NetIpfwdHost;

        /// Returns whether IP forwarding is active.
        pub fn active() -> bool {
            crate::host::host().is_some_and(NetIpfwdHost::active)
        }

        /// Returns whether socket `connect` calls are hooked for IP forwarding.
        pub fn hooks_connect() -> bool {
            crate::host::host().is_some_and(NetIpfwdHost::hooks_connect)
        }

        /// Resolves a forwarded socket address back to its owning `PeerId`.
        pub fn forwarded_peer(addr: SocketAddr) -> Option<PeerId> {
            crate::host::host().and_then(|h| NetIpfwdHost::forwarded_peer(h, addr))
        }
    }

    /// Virtual LAN addressing and socket-ownership facade.
    pub mod vlan {
        use std::net::{IpAddr, Ipv4Addr};

        use peerparty_core::PeerId;

        use crate::host::traits::NetVlanHost;

        /// RAII guard marking the current thread as re-entering from game code into VLAN hooks.
        pub struct GameCallerGuard {
            host: Option<&'static dyn crate::host::Host>,
        }

        impl GameCallerGuard {
            /// Enters a game-caller scope until the returned guard is dropped.
            pub fn enter() -> Self {
                let host = crate::host::host();
                if let Some(h) = host {
                    NetVlanHost::enter_game_caller(h);
                }
                GameCallerGuard { host }
            }
        }

        impl Drop for GameCallerGuard {
            fn drop(&mut self) {
                if let Some(h) = self.host {
                    NetVlanHost::leave_game_caller(h);
                }
            }
        }

        /// Returns whether virtual LAN addressing is active.
        pub fn active() -> bool {
            crate::host::host().is_some_and(NetVlanHost::active)
        }

        /// Returns the virtual IPv4 address assigned to `peer`, if any.
        pub fn vlan_ip_for_peer(peer: PeerId) -> Option<Ipv4Addr> {
            crate::host::host().and_then(|h| NetVlanHost::ip_for_peer(h, peer))
        }

        /// Resolves a virtual IPv4 address back to its owning `PeerId`.
        pub fn peer_for_vlan_ip(ip: Ipv4Addr) -> Option<PeerId> {
            crate::host::host().and_then(|h| NetVlanHost::peer_for_ip(h, ip))
        }

        /// Returns this process's own virtual IPv4 address, if assigned.
        pub fn own_virtual_ip() -> Option<Ipv4Addr> {
            crate::host::host().and_then(NetVlanHost::own_virtual_ip)
        }

        /// Registers a socket handle `s` as belonging to PeerParty itself.
        pub fn note_own_socket(s: usize) {
            if let Some(h) = crate::host::host() {
                NetVlanHost::note_own_socket(h, s);
            }
        }

        /// Resolves another local slot's `PeerId` from its backing IP address.
        pub fn other_slot_peer_for_backing(ip: IpAddr) -> Option<PeerId> {
            crate::host::host().and_then(|h| NetVlanHost::other_slot_peer_for_backing(h, ip))
        }
    }
}

/// In-game overlay UI facade.
pub mod overlay {
    use peerparty_core::{Lobby, PeerId};

    use crate::host::traits::OverlayHost;

    /// Returns whether the overlay is currently visible.
    pub fn visible() -> bool {
        crate::host::host().is_some_and(OverlayHost::visible)
    }

    /// Closes the overlay.
    pub fn close() {
        if let Some(h) = crate::host::host() {
            OverlayHost::close(h);
        }
    }

    /// Opens a named overlay page, optionally focused on `peer`.
    pub fn page(page: &str, peer: Option<PeerId>) -> bool {
        crate::host::host().is_some_and(|h| OverlayHost::page(h, page, peer))
    }

    /// Opens the invite confirmation dialog in the overlay.
    pub fn invite_dialog(connect: &str, lobby: Option<Lobby>) -> bool {
        crate::host::host().is_some_and(|h| OverlayHost::invite_dialog(h, connect, lobby))
    }

    /// Opens a Steam-compatible overlay dialog.
    pub fn steam_dialog(dialog: &str, peer: Option<PeerId>) -> bool {
        crate::host::host().is_some_and(|h| OverlayHost::steam_dialog(h, dialog, peer))
    }

    /// Returns whether recent HID input reports from the overlay are still fresh.
    pub fn hid_reports_fresh() -> bool {
        crate::host::host().is_some_and(OverlayHost::hid_reports_fresh)
    }

    /// Returns whether virtual controller input is temporarily held back by the overlay.
    pub fn pads_held_back() -> bool {
        crate::host::host().is_some_and(OverlayHost::pads_held_back)
    }
}

/// Save-file isolation, adoption, and VFS facade.
pub mod saves {
    use std::path::{Path, PathBuf};

    use peerparty_core::PeerId;

    use crate::host::traits::SavesHost;

    /// Adopts legacy Steam saves mapped from `legacy` to `own`.
    pub fn adopt_legacy_steam(own: u64, legacy: u64) {
        if let Some(h) = crate::host::host() {
            SavesHost::adopt_legacy_steam(h, own, legacy);
        }
    }

    /// Returns whether save adoption is enabled.
    pub fn adopt_on() -> bool {
        crate::host::host().is_some_and(SavesHost::adopt_on)
    }

    /// Adopts Steam saves from `game` and `earlier` IDs into `own`.
    pub fn adopt_steam(own: u64, game: u64, earlier: &[u64]) {
        if let Some(h) = crate::host::host() {
            SavesHost::adopt_steam(h, own, game, earlier);
        }
    }

    /// Arms save redirection immediately.
    pub fn arm_now() {
        if let Some(h) = crate::host::host() {
            SavesHost::arm_now(h);
        }
    }

    /// Returns previously used SteamIDs owned by this slot.
    pub fn earlier_own_steam_ids() -> Vec<u64> {
        crate::host::host().map_or_else(Vec::new, SavesHost::earlier_own_steam_ids)
    }

    /// Returns the `PeerId` of slot 0, if known.
    pub fn first_slot() -> Option<PeerId> {
        crate::host::host().and_then(SavesHost::first_slot)
    }

    /// Records a mapping between a LAN identifier and the main profile identifier.
    pub fn learn(lan: &str, main: &str) {
        if let Some(h) = crate::host::host() {
            SavesHost::learn(h, lan, main);
        }
    }

    /// Returns whether this process uses isolated saves.
    pub fn own_saves() -> bool {
        crate::host::host().is_some_and(SavesHost::own_saves)
    }

    /// Moves an unreadable save file aside for safe recovery and logs `what`.
    pub fn set_aside_unreadable(path: &Path, what: &str) {
        if let Some(h) = crate::host::host() {
            SavesHost::set_aside_unreadable(h, path, what);
        }
    }

    /// Returns whether save-path watching is active.
    pub fn watching() -> bool {
        crate::host::host().is_some_and(SavesHost::watching)
    }

    /// Writes `data` atomically to `path`, falling back to `std::fs::write` without a host.
    pub fn write_whole(path: &Path, data: &[u8]) -> std::io::Result<()> {
        if let Some(h) = crate::host::host() {
            SavesHost::write_whole(h, path, data)
        } else {
            std::fs::write(path, data)
        }
    }

    /// Returns `(slot, player_dir)` for save VFS redirection, if active.
    pub fn vfs_slot_player_dir() -> Option<(u32, PathBuf)> {
        crate::host::host().and_then(SavesHost::vfs_slot_player_dir)
    }

    /// Notes that Steam remote storage was accessed by the game.
    pub fn vfs_note_steam_remote() {
        if let Some(h) = crate::host::host() {
            SavesHost::vfs_note_steam_remote(h);
        }
    }

    /// Records observed frame dimensions `(width, height)` for screen-layout learning.
    pub fn note_frames(w: u32, h: u32) {
        if let Some(host) = crate::host::host() {
            SavesHost::note_frames(host, w, h);
        }
    }

    /// Notifies the saves layer of the assigned split-screen slot and reason.
    pub fn own_slot_from_host(slot: u32, why: &str) {
        if let Some(h) = crate::host::host() {
            SavesHost::own_slot_from_host(h, slot, why);
        }
    }
}

/// Import-table swap facade.
pub mod swap {
    use crate::host::traits::ProcessHost;

    /// Registers a module for import-table swapping.
    pub fn register(base: usize, name: &str, resolve: fn(&str) -> Option<usize>) {
        if let Some(h) = crate::host::host() {
            ProcessHost::swap_register(h, base, name, resolve);
        }
    }

    /// Patches import tables of loaded modules with registered swap resolvers.
    pub fn patch_imports() {
        if let Some(h) = crate::host::host() {
            ProcessHost::swap_patch_imports(h);
        }
    }

    /// Returns how many importer modules were patched for `base`.
    pub fn importers_patched(base: usize) -> usize {
        crate::host::host().map_or(0, |h| ProcessHost::swap_importers_patched(h, base))
    }
}

/// Module-watch termination and loader-lock facade.
pub mod watch {
    use crate::host::traits::ProcessHost;

    /// Stops module watching and terminates the process with diagnostic reason `what`.
    pub fn stop(what: &str) -> ! {
        if let Some(h) = crate::host::host() {
            ProcessHost::watch_stop(h, what);
        }
        std::process::exit(1)
    }

    /// Returns whether the caller is currently executing inside the OS loader lock.
    pub fn in_loader() -> bool {
        crate::host::host().is_some_and(ProcessHost::watch_in_loader)
    }
}

/// Screen-preference lookup facade.
pub mod screen_prefs {
    use crate::host::traits::ProcessHost;
    use crate::sys::pe::Export;

    /// Returns whether screen-preference value lookups are hooked.
    pub fn get_value_hooked() -> bool {
        crate::host::host().is_some_and(ProcessHost::screen_prefs_get_value_hooked)
    }

    /// Returns whether `name` refers to a default screen-manager preference key.
    pub fn is_default(name: &str) -> Option<bool> {
        crate::host::host().map_or_else(
            || {
                let rest = name.strip_prefix("Screenmanager ")?;
                Some(rest.contains(" Default_h"))
            },
            |h| ProcessHost::screen_prefs_is_default(h, name),
        )
    }

    /// Attaches screen-preference registry hooks for `kernelbase.dll` exports.
    pub fn attach_kernelbase(exports: &[Export]) -> usize {
        crate::host::host().map_or(0, |h| {
            ProcessHost::screen_prefs_attach_kernelbase(h, exports)
        })
    }
}

/// Overlapped I/O hook installation facade.
pub mod overlapped {
    use crate::host::traits::ProcessHost;

    /// Installs overlapped I/O hooks and returns the count/result handle.
    pub fn install() -> usize {
        crate::host::host().map_or(0, ProcessHost::overlapped_install)
    }
}

/// Shared window and split-screen pane state facade.
pub mod window {
    use crate::host::traits::WindowStateHost;

    /// Returns whether compositor capture mode is enabled for the game window.
    pub fn compositor_capture() -> bool {
        crate::host::host().is_some_and(WindowStateHost::compositor_capture)
    }

    /// Returns whether window focus is currently spoofed for the game.
    pub fn focus_spoofed() -> bool {
        crate::host::host().is_some_and(WindowStateHost::focus_spoofed)
    }

    /// Returns the current game window handle (`HWND`), or `0` if none is tracked.
    pub fn game_window() -> usize {
        crate::host::host().map_or(0, WindowStateHost::game_window)
    }

    /// Returns whether the game is currently running inside a split-screen pane.
    pub fn in_pane() -> bool {
        crate::host::host().is_some_and(WindowStateHost::in_pane)
    }

    /// Logs the current mouse and cursor state for diagnostics.
    pub fn log_mouse() {
        if let Some(h) = crate::host::host() {
            WindowStateHost::log_mouse(h);
        }
    }

    /// Returns the spoofed display mode `(width, height)` for the calling thread, if active.
    pub fn modes_for_caller() -> Option<(u32, u32)> {
        crate::host::host().and_then(WindowStateHost::modes_for_caller)
    }

    /// Returns the Win32 device name buffer for the given monitor handle (`HMONITOR`).
    pub fn monitor_device_name(mon: isize) -> Option<[u8; 32]> {
        crate::host::host().and_then(|h| WindowStateHost::monitor_device_name(h, mon))
    }

    /// Records a newly observed game window handle (`HWND`).
    pub fn note_game_window(hwnd: usize) {
        if let Some(h) = crate::host::host() {
            WindowStateHost::note_game_window(h, hwnd);
        }
    }

    /// Returns the monitor handle (`HMONITOR`) assigned to this split-screen pane, if any.
    pub fn pane_monitor() -> Option<isize> {
        crate::host::host().and_then(WindowStateHost::pane_monitor)
    }

    /// Returns the spoofed screen resolution `(width, height)` for the calling thread, if active.
    pub fn screen_for_caller() -> Option<(u32, u32)> {
        crate::host::host().and_then(WindowStateHost::screen_for_caller)
    }

    /// Re-synchronizes the game window size with its assigned pane bounds.
    pub fn sync_window_size() {
        if let Some(h) = crate::host::host() {
            WindowStateHost::sync_window_size(h);
        }
    }

    /// Returns the virtualized viewport size `(width, height)` for split-screen mode, if set.
    pub fn virtual_size() -> Option<(u32, u32)> {
        crate::host::host().and_then(WindowStateHost::virtual_size)
    }

    /// Returns whether window-related graphics hooks should be installed.
    pub fn wants_hooks() -> bool {
        crate::host::host().is_some_and(WindowStateHost::wants_hooks)
    }
}

/// Input-layer diagnostic state facade.
pub mod input {
    use crate::host::traits::InputStateHost;

    /// Logs a summary of the current input-hook state.
    pub fn log_summary() {
        if let Some(h) = crate::host::host() {
            InputStateHost::log_summary(h);
        }
    }
}

/// Compile-time-checked cross-SDK bridge facade.
pub mod sdk {
    use std::fmt::Write as _;

    use peerparty_core::PeerId;

    use crate::host::traits::{
        CurlSdkHost, DemonwareSdkHost, PlatformIdentitySdkHost, PlayFabSdkHost, UgsSdkHost,
        XboxLiveSdkHost,
    };

    /// Deterministic fallback PlayFab entity ID (uppercase hex of the first 8 bytes).
    pub(crate) fn fallback_playfab_entity_of(peer: PeerId) -> String {
        let mut out = String::with_capacity(16);
        for b in peer.0.iter().take(8) {
            let _ = write!(out, "{b:02X}");
        }
        out
    }

    /// Returns whether general HTTP request tracing is enabled.
    pub fn curl_trace() -> bool {
        crate::host::host().is_some_and(CurlSdkHost::curl_trace)
    }

    /// Returns whether XCurl HTTP request tracing is enabled.
    pub fn curl_xcurl_traced() -> bool {
        crate::host::host().is_some_and(CurlSdkHost::curl_xcurl_traced)
    }

    /// Returns whether the Unity Gaming Services stand-in is wanted.
    pub fn ugs_wanted() -> bool {
        crate::host::host().is_some_and(UgsSdkHost::ugs_wanted)
    }

    /// Returns whether the Demonware stand-in is currently active.
    pub fn demonware_active() -> bool {
        crate::host::host().is_some_and(DemonwareSdkHost::demonware_active)
    }

    /// Generates or retrieves a Demonware auth app ticket for the given Steam ID and payload.
    pub fn demonware_app_ticket(steam_id: u64, included: &[u8]) -> Vec<u8> {
        crate::host::host().map_or_else(Vec::new, |h| {
            DemonwareSdkHost::demonware_app_ticket(h, steam_id, included)
        })
    }

    /// Returns whether Demonware LPC storage harvesting is currently requested.
    pub fn demonware_harvest_wanted() -> bool {
        crate::host::host().is_some_and(DemonwareSdkHost::demonware_harvest_wanted)
    }

    /// Records a Demonware LPC file write and whether it has been finalized.
    pub fn demonware_note_lpc_write(path: &str, finalized: bool) {
        if let Some(h) = crate::host::host() {
            DemonwareSdkHost::demonware_note_lpc_write(h, path, finalized);
        }
    }

    /// Returns the address advertised by a player's PlayFab lobby for the given game port.
    pub fn playfab_lobby_address(owner: PeerId, port: u16) -> Option<String> {
        crate::host::host().and_then(|h| PlayFabSdkHost::playfab_lobby_address(h, owner, port))
    }

    /// Resolves a PeerParty [`PeerId`] to its PlayFab entity ID string.
    pub fn playfab_entity_of(peer: PeerId) -> String {
        crate::host::host().map_or_else(
            || fallback_playfab_entity_of(peer),
            |h| PlayFabSdkHost::playfab_entity_of(h, peer),
        )
    }

    /// Returns whether the GFWL stand-in is currently active.
    pub fn gfwl_active() -> bool {
        crate::host::host().is_some_and(PlatformIdentitySdkHost::gfwl_active)
    }

    /// Resolves a PeerParty [`PeerId`] to its GFWL XUID.
    pub fn gfwl_peer_xuid(peer: PeerId) -> u64 {
        crate::host::host().map_or_else(
            || peerparty_protocol::saves::lan_gfwl_xuid(&peer.0),
            |h| PlatformIdentitySdkHost::gfwl_peer_xuid(h, peer),
        )
    }

    /// Resolves a PeerParty [`PeerId`] to its synthetic LAN Steam ID.
    pub fn steam_lan_steam_id(peer: PeerId) -> u64 {
        crate::host::host().map_or_else(
            || peerparty_protocol::saves::lan_steam_id(&peer.0),
            |h| PlatformIdentitySdkHost::steam_lan_steam_id(h, peer),
        )
    }

    /// Returns the EOS product user ID string for the given [`PeerId`].
    pub fn eos_product_user_id(peer: PeerId) -> String {
        crate::host::host().map_or_else(
            || peer.hex(),
            |h| PlatformIdentitySdkHost::eos_product_user_id(h, peer),
        )
    }

    /// Records an observed Xbox Live XUID for the local player.
    pub fn xboxlive_learn(xuid: u64) {
        if let Some(h) = crate::host::host() {
            XboxLiveSdkHost::xboxlive_learn(h, xuid);
        }
    }

    /// Returns the local player's Xbox Live XUID, if known.
    pub fn xboxlive_my_xuid() -> Option<u64> {
        crate::host::host().and_then(XboxLiveSdkHost::xboxlive_my_xuid)
    }

    /// Resolves an Xbox Live XUID to its PeerParty [`PeerId`], if known.
    pub fn xboxlive_peer_of(xuid: u64) -> Option<PeerId> {
        crate::host::host().and_then(|h| XboxLiveSdkHost::xboxlive_peer_of(h, xuid))
    }
}
