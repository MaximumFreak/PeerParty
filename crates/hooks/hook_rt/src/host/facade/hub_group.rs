//! Account hub, invite, IPC, mode configuration, and overlay facade modules.

fn fallback_lan_steam_id(peer: peerparty_core::PeerId) -> u64 {
    let b = [peer.0[0], peer.0[1], peer.0[2], peer.0[3]];
    let account = (u32::from_le_bytes(b) & 0x07FF_FFFF) | 0x7800_0000;
    (1u64 << 56) | (1u64 << 52) | (1u64 << 32) | u64::from(account)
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
    pub fn connect_of(front: crate::host::types::Front) -> String {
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
