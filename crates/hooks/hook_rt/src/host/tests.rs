use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};

use peerparty_core::{Event, Lan, Lobby, PeerId};
use peerparty_protocol::ipc::Notice;
#[cfg(windows)]
use windows_sys::Win32::Security::Cryptography::CERT_CONTEXT;

use super::*;

std::thread_local! {
    static STUB_GAME_CALLER_DEPTH: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
    static ALT_GAME_CALLER_DEPTH: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
}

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
        Ok((200, String::new()))
    }
    #[cfg(windows)]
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
    fn enter_game_caller(&self) {
        let _ = STUB_GAME_CALLER_DEPTH.try_with(|c| c.set(c.get() + 1));
    }
    fn leave_game_caller(&self) {
        let _ = STUB_GAME_CALLER_DEPTH.try_with(|c| c.set(c.get() - 1));
    }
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
}

struct SampleBridge {
    value: u32,
}

static SAMPLE_BRIDGE: SampleBridge = SampleBridge { value: 7 };

impl BridgeHost for StubHost {
    fn bridge(&self, key: std::any::TypeId) -> Option<&(dyn std::any::Any + Send + Sync)> {
        (key == std::any::TypeId::of::<SampleBridge>())
            .then_some(&SAMPLE_BRIDGE as &(dyn std::any::Any + Send + Sync))
    }
}

struct AltHost;

impl ConfigHost for AltHost {
    fn modes_official(&self, layer: &'static str) -> bool {
        layer == "eos"
    }
    fn modes_official_now(&self, _: &'static str) -> bool {
        false
    }
    fn modes_is_official_mode(&self, layer: &'static str) -> bool {
        layer == "eos"
    }
}

impl HttpsHost for AltHost {
    fn server(&self) -> Option<Ipv4Addr> {
        Some(Ipv4Addr::new(127, 0, 0, 2))
    }
    fn serving(&self) -> bool {
        false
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
        Ok((204, String::new()))
    }
    #[cfg(windows)]
    fn tls_is_peerparty(&self, _: *const CERT_CONTEXT) -> bool {
        false
    }
    fn tls_accept(&self, _: TcpStream) -> io::Result<Box<dyn TlsConn>> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "alt tls"))
    }
    fn schannel_active(&self) -> bool {
        false
    }
    fn schannel_host(&self, _: &str) -> bool {
        false
    }
}

impl HubHost for AltHost {
    fn my_steam_id(&self) -> u64 {
        99
    }
    fn steam_id(&self, _: PeerId) -> u64 {
        99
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
        2
    }
}

impl InviteHost for AltHost {
    fn connect_of(&self, _: net::Front) -> String {
        String::new()
    }
    fn decision(&self, _: PeerId, _: &str, _: Option<&Lobby>) -> InviteDecision {
        InviteDecision::Ask
    }
    fn send(&self, _: Option<PeerId>, _: &str) -> usize {
        0
    }
    fn send_lobby(&self, _: Option<PeerId>, _: Lobby) -> usize {
        0
    }
}

impl IpcHost for AltHost {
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
}

impl NetIpfwdHost for AltHost {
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

impl NetVlanHost for AltHost {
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
    fn enter_game_caller(&self) {
        let _ = ALT_GAME_CALLER_DEPTH.try_with(|c| c.set(c.get() + 1));
    }
    fn leave_game_caller(&self) {
        let _ = ALT_GAME_CALLER_DEPTH.try_with(|c| c.set(c.get() - 1));
    }
    fn note_own_socket(&self, _: usize) {}
    fn other_slot_peer_for_backing(&self, _: IpAddr) -> Option<PeerId> {
        None
    }
}

impl NetHost for AltHost {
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
    fn fronts(&self) -> Vec<net::Front> {
        vec![net::Front::Eos]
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

impl OverlayHost for AltHost {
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

impl SavesHost for AltHost {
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

impl ProcessHost for AltHost {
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
}

impl BridgeHost for AltHost {}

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
fn typed_bridge_extension_dispatches_through_scoped_host() {
    assert!(bridge::<SampleBridge>().is_none());

    {
        let _outer = with_test_host(&StubHost);
        assert_eq!(bridge::<SampleBridge>().map(|b| b.value), Some(7));
        assert!(bridge::<u64>().is_none());

        {
            let _inner = with_test_host(&AltHost);
            assert!(bridge::<SampleBridge>().is_none());
        }

        assert_eq!(bridge::<SampleBridge>().map(|b| b.value), Some(7));

        {
            let _cleared = without_test_host();
            assert!(bridge::<SampleBridge>().is_none());
        }

        assert_eq!(bridge::<SampleBridge>().map(|b| b.value), Some(7));
    }

    let _noop = with_test_host(&NoopHost);
    assert!(bridge::<SampleBridge>().is_none());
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
