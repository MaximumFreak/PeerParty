use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};

use peerparty_core::{Event, Lan, Lobby, PeerId};
use peerparty_protocol::ipc::{HookMsg, Notice};
#[cfg(windows)]
use windows_sys::Win32::Security::Cryptography::CERT_CONTEXT;

use super::*;
use crate::sys::pe::Export;

std::thread_local! {
    static STUB_GAME_CALLER_DEPTH: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
    static ALT_GAME_CALLER_DEPTH: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
}

macro_rules! impl_test_host {
    (
        $ty:ty,
        official_layer: $official_layer:literal,
        server: $server:expr,
        serving: $serving:expr,
        status: $status:expr,
        tls_err: $tls_err:literal,
        steam_id: $steam_id:expr,
        privacy_gen: $privacy_gen:expr,
        decision: $decision:expr,
        ipc_on: $ipc_on:expr,
        vlan_active: $vlan_active:expr,
        virtual_ip: $virtual_ip:expr,
        caller_depth: $caller_depth:ident,
        net_enabled: $net_enabled:expr,
        front: $front:expr,
    ) => {
        impl ConfigHost for $ty {
            fn modes_official(&self, layer: &'static str) -> bool {
                layer == $official_layer
            }
            fn modes_official_now(&self, _: &'static str) -> bool {
                false
            }
            fn modes_is_official_mode(&self, layer: &'static str) -> bool {
                layer == $official_layer
            }
        }

        impl HttpsHost for $ty {
            fn server(&self) -> Option<Ipv4Addr> {
                Some($server)
            }
            fn serving(&self) -> bool {
                $serving
            }
            fn is_learned_host(&self, _: &str, _: &str) -> bool {
                false
            }
            fn spawn_accept_loop(
                &self,
                _: std::net::TcpListener,
                _: &'static str,
                _: &'static str,
                _: fn(TcpStream),
            ) -> bool {
                false
            }
            fn spawn_auto_listener(
                &self,
                _: std::net::TcpListener,
                _: &'static str,
                _: &'static str,
            ) -> bool {
                false
            }
            fn pass_on(
                &self,
                _: &'static str,
                _: &Request,
                _: Waits,
            ) -> Result<(u16, String), HostRpcError> {
                Ok(($status, String::new()))
            }
            #[cfg(windows)]
            fn tls_is_peerparty(&self, _: *const CERT_CONTEXT) -> bool {
                false
            }
            fn tls_accept(&self, _: TcpStream) -> io::Result<Box<dyn TlsConn>> {
                Err(io::Error::new(io::ErrorKind::Unsupported, $tls_err))
            }
            fn schannel_active(&self) -> bool {
                false
            }
            fn schannel_host(&self, _: &str) -> bool {
                false
            }
        }

        impl HubHost for $ty {
            fn my_steam_id(&self) -> u64 {
                $steam_id
            }
            fn steam_id(&self, _: PeerId) -> u64 {
                $steam_id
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
                $privacy_gen
            }
        }

        impl InviteHost for $ty {
            fn connect_of(&self, _: net::Front) -> String {
                String::new()
            }
            fn decision(&self, _: PeerId, _: &str, _: Option<&Lobby>) -> InviteDecision {
                $decision
            }
            fn send(&self, _: Option<PeerId>, _: &str) -> usize {
                0
            }
            fn send_lobby(&self, _: Option<PeerId>, _: Lobby) -> usize {
                0
            }
        }

        impl IpcHost for $ty {
            fn connected(&self) -> bool {
                $ipc_on
            }
            fn enabled(&self) -> bool {
                $ipc_on
            }
            fn local_store(&self, _: &'static str, _: &Path) {}
            fn note_notice(&self, _: Notice) {}
            fn on_this_pc(&self, _: PeerId) -> bool {
                $ipc_on
            }
            fn send(&self, _: HookMsg) {}
        }

        impl NetIpfwdHost for $ty {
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

        impl NetVlanHost for $ty {
            fn active(&self) -> bool {
                $vlan_active
            }
            fn ip_for_peer(&self, _: PeerId) -> Option<Ipv4Addr> {
                None
            }
            fn peer_for_ip(&self, _: Ipv4Addr) -> Option<PeerId> {
                None
            }
            fn own_virtual_ip(&self) -> Option<Ipv4Addr> {
                $virtual_ip
            }
            fn enter_game_caller(&self) {
                let _ = $caller_depth.try_with(|c| c.set(c.get() + 1));
            }
            fn leave_game_caller(&self) {
                let _ = $caller_depth.try_with(|c| c.set(c.get() - 1));
            }
            fn note_own_socket(&self, _: usize) {}
            fn other_slot_peer_for_backing(&self, _: IpAddr) -> Option<PeerId> {
                None
            }
        }

        impl NetHost for $ty {
            fn enabled(&self) -> bool {
                $net_enabled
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
                vec![$front]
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

        impl OverlayHost for $ty {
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

        impl SavesHost for $ty {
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

        impl ProcessHost for $ty {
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

        impl WindowStateHost for $ty {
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

        impl InputStateHost for $ty {
            fn log_summary(&self) {}
        }
    };
}

struct StubHost;

impl_test_host!(
    StubHost,
    official_layer: "steam",
    server: Ipv4Addr::LOCALHOST,
    serving: true,
    status: 200,
    tls_err: "stub tls",
    steam_id: 42,
    privacy_gen: 1,
    decision: InviteDecision::Auto,
    ipc_on: true,
    vlan_active: true,
    virtual_ip: Some(Ipv4Addr::new(10, 66, 0, 1)),
    caller_depth: STUB_GAME_CALLER_DEPTH,
    net_enabled: true,
    front: net::Front::Steam,
);

impl CurlSdkHost for StubHost {
    fn curl_trace(&self) -> bool {
        true
    }
    fn curl_xcurl_traced(&self) -> bool {
        false
    }
}

impl UgsSdkHost for StubHost {
    fn ugs_wanted(&self) -> bool {
        true
    }
}

impl DemonwareSdkHost for StubHost {
    fn demonware_active(&self) -> bool {
        false
    }
    fn demonware_app_ticket(&self, _: u64, _: &[u8]) -> Vec<u8> {
        vec![1, 2, 3]
    }
    fn demonware_harvest_wanted(&self) -> bool {
        false
    }
    fn demonware_note_lpc_write(&self, _: &str, _: bool) {}
}

impl PlayFabSdkHost for StubHost {
    fn playfab_lobby_address(&self, _: PeerId, _: u16) -> Option<String> {
        None
    }
    fn playfab_entity_of(&self, peer: PeerId) -> String {
        sdk::fallback_playfab_entity_of(peer)
    }
}

impl PlatformIdentitySdkHost for StubHost {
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

impl XboxLiveSdkHost for StubHost {
    fn xboxlive_learn(&self, _: u64) {}
    fn xboxlive_my_xuid(&self) -> Option<u64> {
        Some(7)
    }
    fn xboxlive_peer_of(&self, _: u64) -> Option<PeerId> {
        None
    }
}

struct AltHost;

impl_test_host!(
    AltHost,
    official_layer: "eos",
    server: Ipv4Addr::new(127, 0, 0, 2),
    serving: false,
    status: 204,
    tls_err: "alt tls",
    steam_id: 99,
    privacy_gen: 2,
    decision: InviteDecision::Ask,
    ipc_on: false,
    vlan_active: false,
    virtual_ip: None,
    caller_depth: ALT_GAME_CALLER_DEPTH,
    net_enabled: false,
    front: net::Front::Eos,
);

impl CurlSdkHost for AltHost {
    fn curl_trace(&self) -> bool {
        false
    }
    fn curl_xcurl_traced(&self) -> bool {
        false
    }
}

impl UgsSdkHost for AltHost {
    fn ugs_wanted(&self) -> bool {
        false
    }
}

impl DemonwareSdkHost for AltHost {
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
}

impl PlayFabSdkHost for AltHost {
    fn playfab_lobby_address(&self, _: PeerId, _: u16) -> Option<String> {
        None
    }
    fn playfab_entity_of(&self, peer: PeerId) -> String {
        sdk::fallback_playfab_entity_of(peer)
    }
}

impl PlatformIdentitySdkHost for AltHost {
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

impl XboxLiveSdkHost for AltHost {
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
fn front_catalog_metadata_matches_protocol() {
    for f in net::Front::ALL {
        assert!(!f.label().is_empty(), "{f:?}");
    }
    assert_eq!(
        peerparty_protocol::catalog::FRONTS.len(),
        net::Front::ALL.len()
    );
    assert_eq!(net::Front::Party.label(), "PlayFab Party");
    let carriers: Vec<net::Front> = net::Front::ALL
        .into_iter()
        .filter(|f| f.carries_invites())
        .collect();
    assert_eq!(
        carriers,
        [
            net::Front::Eos,
            net::Front::Steam,
            net::Front::PfLobby,
            net::Front::Galaxy,
            net::Front::Ubisoft,
            net::Front::Discord,
        ]
    );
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
    assert!(!ProcessHost::screen_prefs_get_value_hooked(h));
    assert_eq!(ProcessHost::swap_importers_patched(h, 0), 0);
}

#[test]
fn scoped_test_host_overrides_nest_and_restore_without_global_leak() {
    // Baseline without any registered global host on this thread.
    assert!(host().is_none());
    assert_eq!(hub::accounts::my_steam_id(), 0);
    assert_eq!(https::server(), None);

    {
        let _outer = with_test_host(&StubHost);
        assert!(modes::official("steam"));
        assert!(!modes::official("eos"));
        assert_eq!(hub::accounts::my_steam_id(), 42);
        assert_eq!(https::server(), Some(Ipv4Addr::LOCALHOST));
        assert_eq!(net::fronts(), vec![net::Front::Steam]);

        // Thread-local override must not leak into other threads or global OnceLock.
        let other_thread_id = std::thread::spawn(hub::accounts::my_steam_id)
            .join()
            .expect("spawned thread should not panic");
        assert_eq!(other_thread_id, 0);

        {
            let _inner = with_test_host(&AltHost);
            assert!(!modes::official("steam"));
            assert!(modes::official("eos"));
            assert_eq!(hub::accounts::my_steam_id(), 99);
            assert_eq!(https::server(), Some(Ipv4Addr::new(127, 0, 0, 2)));
            assert_eq!(net::fronts(), vec![net::Front::Eos]);

            {
                let _cleared = without_test_host();
                assert!(host().is_none());
                assert!(!modes::official("eos"));
                assert_eq!(hub::accounts::my_steam_id(), 0);
                assert_eq!(https::server(), None);
                assert!(net::fronts().is_empty());
            }

            // Restored to AltHost after `_cleared` drops.
            assert_eq!(hub::accounts::my_steam_id(), 99);
            assert!(modes::official("eos"));
        }

        // Restored to StubHost after `_inner` drops.
        assert_eq!(hub::accounts::my_steam_id(), 42);
        assert!(modes::official("steam"));
    }

    // Restored to unregistered baseline after `_outer` drops.
    assert!(host().is_none());
    assert_eq!(hub::accounts::my_steam_id(), 0);
}

#[test]
fn scoped_test_host_restores_across_panic_unwind() {
    let _outer = with_test_host(&StubHost);
    assert_eq!(hub::accounts::my_steam_id(), 42);

    let panicked = std::panic::catch_unwind(|| {
        let _inner = with_test_host(&AltHost);
        assert_eq!(hub::accounts::my_steam_id(), 99);
        panic!("intentional unwind");
    });
    assert!(panicked.is_err());

    assert_eq!(hub::accounts::my_steam_id(), 42);
    assert!(modes::official("steam"));
}

#[test]
fn game_caller_guard_leaves_the_same_host_it_entered() {
    let _outer = with_test_host(&StubHost);
    assert_eq!(STUB_GAME_CALLER_DEPTH.with(std::cell::Cell::get), 0);
    assert_eq!(ALT_GAME_CALLER_DEPTH.with(std::cell::Cell::get), 0);

    {
        let guard = net::vlan::GameCallerGuard::enter();
        assert_eq!(STUB_GAME_CALLER_DEPTH.with(std::cell::Cell::get), 1);

        let _inner = with_test_host(&AltHost);
        assert_eq!(ALT_GAME_CALLER_DEPTH.with(std::cell::Cell::get), 0);
        drop(guard);

        assert_eq!(STUB_GAME_CALLER_DEPTH.with(std::cell::Cell::get), 0);
        assert_eq!(ALT_GAME_CALLER_DEPTH.with(std::cell::Cell::get), 0);
    }

    {
        let _cleared = without_test_host();
        let guard = net::vlan::GameCallerGuard::enter();
        let _reinstalled = with_test_host(&StubHost);
        drop(guard);
        assert_eq!(STUB_GAME_CALLER_DEPTH.with(std::cell::Cell::get), 0);
    }
}

#[test]
fn noop_host_dispatches_safely_through_scoped_guard() {
    let _guard = with_test_host(&NoopHost);
    assert!(!modes::official("steam"));
    assert_eq!(https::server(), None);
    assert_eq!(hub::accounts::my_steam_id(), 0);
    assert_eq!(
        hub::accounts::xbox_chat_permission(42),
        (hub::accounts::XBOX_ALL_CHAT, 0)
    );
    assert!(!net::enabled());
    assert!(net::fronts().is_empty());
    assert!(!ipc::connected());
}

#[test]
fn typed_cross_sdk_and_window_dispatch_through_scoped_host() {
    assert!(!sdk::curl_trace());
    assert_eq!(sdk::xboxlive_my_xuid(), None);
    assert_eq!(window::game_window(), 0);

    {
        let _outer = with_test_host(&StubHost);
        assert!(sdk::curl_trace());
        assert!(sdk::ugs_wanted());
        assert_eq!(sdk::xboxlive_my_xuid(), Some(7));
        assert_eq!(sdk::demonware_app_ticket(1, &[]), vec![1, 2, 3]);

        {
            let _inner = with_test_host(&AltHost);
            assert!(!sdk::curl_trace());
            assert!(!sdk::ugs_wanted());
            assert_eq!(sdk::xboxlive_my_xuid(), None);
        }

        assert!(sdk::curl_trace());
        assert_eq!(sdk::xboxlive_my_xuid(), Some(7));

        {
            let _cleared = without_test_host();
            assert!(!sdk::curl_trace());
            assert_eq!(sdk::xboxlive_my_xuid(), None);
        }

        assert!(sdk::curl_trace());
        assert_eq!(sdk::xboxlive_my_xuid(), Some(7));
    }

    let _noop = with_test_host(&NoopHost);
    assert!(!sdk::curl_trace());
    assert_eq!(sdk::xboxlive_my_xuid(), None);
}

#[test]
fn host_rpc_error_reports_unregistered_noop_and_transport() {
    let req = Request {
        method: "GET".into(),
        path: "/".into(),
        headers: Vec::new(),
        body: Vec::new(),
    };
    let waits = Waits {
        connect: std::time::Duration::from_secs(1),
        answer: std::time::Duration::from_secs(1),
    };
    {
        let _cleared = without_test_host();
        assert_eq!(
            https::client::pass_on("example.invalid", &req, waits),
            Err(HostRpcError::HostNotRegistered)
        );
    }
    {
        let _noop = with_test_host(&NoopHost);
        assert_eq!(
            https::client::pass_on("example.invalid", &req, waits),
            Err(HostRpcError::NoopHost)
        );
    }
    assert_eq!(
        HostRpcError::HostNotRegistered.to_string(),
        "host not registered"
    );
    assert_eq!(HostRpcError::NoopHost.to_string(), "noop host");
    assert_eq!(
        HostRpcError::Transport("timeout".into()).to_string(),
        "timeout"
    );
}
