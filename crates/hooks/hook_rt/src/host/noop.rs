//! Zero-boilerplate no-op `Host` implementation for isolated unit tests.

use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};

use peerparty_core::{Event, Lan, Lobby, PeerId};
use peerparty_protocol::ipc::{HookMsg, Notice};
#[cfg(windows)]
use windows_sys::Win32::Security::Cryptography::CERT_CONTEXT;

use super::facade::hub;
use super::traits::{
    ConfigHost, CurlSdkHost, DemonwareSdkHost, HttpsHost, HubHost, InputStateHost, InviteHost,
    IpcHost, NetHost, NetIpfwdHost, NetVlanHost, OverlayHost, PlatformIdentitySdkHost,
    PlayFabSdkHost, ProcessHost, SavesHost, TlsConn, UgsSdkHost, WindowStateHost, XboxLiveSdkHost,
};
use super::types::{Front, HostRpcError, InviteDecision, Request, Waits};
use crate::sys::pe::Export;

/// Reusable no-op `Host` adapter for unit tests that need a registered host
/// without implementing every capability trait manually.
pub struct NoopHost;

impl ConfigHost for NoopHost {
    fn modes_official(&self, _: &'static str) -> bool {
        false
    }

    fn modes_official_now(&self, _: &'static str) -> bool {
        false
    }

    fn modes_is_official_mode(&self, _: &'static str) -> bool {
        false
    }
}

impl HttpsHost for NoopHost {
    fn server(&self) -> Option<Ipv4Addr> {
        None
    }

    fn serving(&self) -> bool {
        false
    }

    fn is_learned_host(&self, _: &str, _: &str) -> bool {
        false
    }

    fn spawn_accept_loop(
        &self,
        _: TcpListener,
        _: &'static str,
        _: &'static str,
        _: fn(TcpStream),
    ) -> bool {
        false
    }

    fn spawn_auto_listener(&self, _: TcpListener, _: &'static str, _: &'static str) -> bool {
        false
    }

    fn pass_on(
        &self,
        _: &'static str,
        _: &Request,
        _: Waits,
    ) -> Result<(u16, String), HostRpcError> {
        Err(HostRpcError::NoopHost)
    }

    #[cfg(windows)]
    fn tls_is_peerparty(&self, _: *const CERT_CONTEXT) -> bool {
        false
    }

    fn tls_accept(&self, _: TcpStream) -> io::Result<Box<dyn TlsConn>> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "noop tls"))
    }

    fn schannel_active(&self) -> bool {
        false
    }

    fn schannel_host(&self, _: &str) -> bool {
        false
    }
}

impl HubHost for NoopHost {
    fn my_steam_id(&self) -> u64 {
        0
    }

    fn steam_id(&self, _: PeerId) -> u64 {
        0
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
        0
    }
}

impl InviteHost for NoopHost {
    fn connect_of(&self, _: Front) -> String {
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

impl IpcHost for NoopHost {
    fn connected(&self) -> bool {
        false
    }

    fn enabled(&self) -> bool {
        false
    }

    fn local_store(&self, _: &'static str, _: &Path) {}

    fn note_notice(&self, _: Notice) {}

    fn on_this_pc(&self, _: PeerId) -> bool {
        false
    }

    fn send(&self, _: HookMsg) {}
}

impl NetIpfwdHost for NoopHost {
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

impl NetVlanHost for NoopHost {
    fn active(&self) -> bool {
        false
    }

    fn ip_for_peer(&self, _: PeerId) -> Option<Ipv4Addr> {
        None
    }

    fn peer_for_ip(&self, _: Ipv4Addr) -> Option<PeerId> {
        None
    }

    fn own_virtual_ip(&self) -> Option<Ipv4Addr> {
        None
    }

    fn enter_game_caller(&self) {}

    fn leave_game_caller(&self) {}

    fn note_own_socket(&self, _: usize) {}

    fn other_slot_peer_for_backing(&self, _: IpAddr) -> Option<PeerId> {
        None
    }
}

impl NetHost for NoopHost {
    fn enabled(&self) -> bool {
        false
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

    fn fronts(&self) -> Vec<Front> {
        Vec::new()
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

    fn subscribe(&self, _: Front) {}

    fn take(&self, _: Front) -> Vec<Event> {
        Vec::new()
    }

    fn take_one(
        &self,
        _: Front,
        _: &dyn Fn(&Event) -> bool,
        _: &dyn Fn(&Event) -> bool,
    ) -> Option<Event> {
        None
    }
}

impl OverlayHost for NoopHost {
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

    fn hid_reports_fresh(&self) -> bool {
        false
    }

    fn pads_held_back(&self) -> bool {
        false
    }
}

impl SavesHost for NoopHost {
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

    fn note_frames(&self, _: u32, _: u32) {}

    fn own_slot_from_host(&self, _: u32, _: &str) {}
}

impl ProcessHost for NoopHost {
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

    fn watch_in_loader(&self) -> bool {
        false
    }

    fn screen_prefs_attach_kernelbase(&self, _: &[Export]) -> usize {
        0
    }

    fn overlapped_install(&self) -> usize {
        0
    }
}

impl WindowStateHost for NoopHost {
    fn compositor_capture(&self) -> bool {
        false
    }

    fn focus_spoofed(&self) -> bool {
        false
    }

    fn game_window(&self) -> usize {
        0
    }

    fn in_pane(&self) -> bool {
        false
    }

    fn log_mouse(&self) {}

    fn modes_for_caller(&self) -> Option<(u32, u32)> {
        None
    }

    fn monitor_device_name(&self, _: isize) -> Option<[u8; 32]> {
        None
    }

    fn note_game_window(&self, _: usize) {}

    fn pane_monitor(&self) -> Option<isize> {
        None
    }

    fn screen_for_caller(&self) -> Option<(u32, u32)> {
        None
    }

    fn sync_window_size(&self) {}

    fn virtual_size(&self) -> Option<(u32, u32)> {
        None
    }

    fn wants_hooks(&self) -> bool {
        false
    }
}

impl InputStateHost for NoopHost {
    fn log_summary(&self) {}
}

impl CurlSdkHost for NoopHost {
    fn curl_trace(&self) -> bool {
        false
    }

    fn curl_xcurl_traced(&self) -> bool {
        false
    }
}

impl UgsSdkHost for NoopHost {
    fn ugs_wanted(&self) -> bool {
        false
    }
}

impl DemonwareSdkHost for NoopHost {
    fn demonware_active(&self) -> bool {
        false
    }

    fn demonware_mm_together(&self, _: u64, _: u64) -> bool {
        false
    }

    fn demonware_app_ticket(&self, _: u64, _: &[u8]) -> Vec<u8> {
        Vec::new()
    }

    fn demonware_harvest_wanted(&self) -> bool {
        false
    }

    fn demonware_note_lpc_write(&self, _: &str, _: bool) {}
}

impl PlayFabSdkHost for NoopHost {
    fn playfab_lobby_address(&self, _: PeerId, _: u16) -> Option<String> {
        None
    }

    fn playfab_entity_of(&self, peer: PeerId) -> String {
        super::facade::sdk::fallback_playfab_entity_of(peer)
    }
}

impl PlatformIdentitySdkHost for NoopHost {
    fn gfwl_active(&self) -> bool {
        false
    }

    fn gfwl_peer_xuid(&self, peer: PeerId) -> u64 {
        peerparty_protocol::saves::lan_gfwl_xuid(&peer.0)
    }

    fn steam_lan_steam_id(&self, peer: PeerId) -> u64 {
        peerparty_protocol::saves::lan_steam_id(&peer.0)
    }

    fn eos_product_user_id(&self, peer: PeerId) -> String {
        peer.hex()
    }
}

impl XboxLiveSdkHost for NoopHost {
    fn xboxlive_learn(&self, _: u64) {}

    fn xboxlive_my_xuid(&self) -> Option<u64> {
        None
    }

    fn xboxlive_peer_of(&self, _: u64) -> Option<PeerId> {
        None
    }
}
