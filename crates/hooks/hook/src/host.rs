//! Zero-sized host adapter implementing `peerparty_hook_rt::host` capability traits.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};

use peerparty_core::{Event, Lan, Lobby, PeerId};
use peerparty_hook_rt::host::{
    BridgeHost, ConfigHost, HostRpcError, HttpsHost, HubHost, InviteDecision, InviteHost, IpcHost,
    NetHost, NetIpfwdHost, NetVlanHost, OverlayHost, ProcessHost, Request, SavesHost, Waits,
};
use peerparty_protocol::ipc::Notice;
use windows_sys::Win32::Security::Cryptography::CERT_CONTEXT;

use crate::{
    child, config, curl, demonware, eos, gfwl, https, hub, input, invite, ipc, net, overlapped,
    overlay, playfab, saves, screen_prefs, steam, sys, ugs, watch, window, xboxlive,
};

/// Zero-sized host adapter wired once into `peerparty_hook_rt::host::set_host`.
pub(crate) struct HookHost;

struct HookTlsConn(https::tls::TlsStream);

impl std::io::Read for HookTlsConn {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.0.read(buf)
    }
}

impl std::io::Write for HookTlsConn {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

impl peerparty_hook_rt::host::TlsConn for HookTlsConn {
    fn set_read_timeout(&self, dur: Option<std::time::Duration>) -> std::io::Result<()> {
        self.0.set_read_timeout(dur)
    }
}

impl ConfigHost for HookHost {
    fn modes_official(&self, layer: &'static str) -> bool {
        config::modes::official(layer)
    }

    fn modes_official_now(&self, layer: &'static str) -> bool {
        config::modes::official_now(layer)
    }

    fn modes_is_official_mode(&self, layer: &'static str) -> bool {
        config::modes::mode(layer) == config::modes::Mode::Official
    }
}

impl HttpsHost for HookHost {
    fn server(&self) -> Option<Ipv4Addr> {
        https::server()
    }

    fn serving(&self) -> bool {
        https::serving()
    }

    fn is_learned_host(&self, service: &str, host: &str) -> bool {
        https::learn::is_learned(service, host)
    }

    fn spawn_accept_loop(
        &self,
        listener: TcpListener,
        accept_name: &'static str,
        conn_name: &'static str,
        handler: fn(TcpStream),
    ) -> bool {
        https::spawn_accept_loop(listener, accept_name, conn_name, handler)
    }

    fn spawn_auto_listener(
        &self,
        listener: TcpListener,
        accept_name: &'static str,
        conn_name: &'static str,
    ) -> bool {
        https::spawn_accept_loop(listener, accept_name, conn_name, https::server::serve_auto)
    }

    fn pass_on(
        &self,
        host: &'static str,
        req: &Request,
        waits: Waits,
    ) -> Result<(u16, String), HostRpcError> {
        let w = https::client::Waits {
            connect: waits.connect,
            answer: waits.answer,
        };
        https::client::pass_on(host, req, w).map_err(|e| HostRpcError::Transport(e.to_string()))
    }

    fn tls_is_peerparty(&self, context: *const CERT_CONTEXT) -> bool {
        https::tls::is_peerparty(context)
    }

    fn tls_accept(
        &self,
        stream: std::net::TcpStream,
    ) -> std::io::Result<Box<dyn peerparty_hook_rt::host::TlsConn>> {
        https::tls::TlsStream::accept(stream)
            .map(|t| Box::new(HookTlsConn(t)) as Box<dyn peerparty_hook_rt::host::TlsConn>)
    }

    fn schannel_active(&self) -> bool {
        hub::SCHANNEL.iter().any(|s| (s.active_or_wanted)())
    }

    fn schannel_host(&self, host: &str) -> bool {
        hub::SCHANNEL.iter().any(|s| (s.is_active_host)(host))
    }
}

impl HubHost for HookHost {
    fn my_steam_id(&self) -> u64 {
        hub::accounts::my_steam_id()
    }

    fn steam_id(&self, peer: PeerId) -> u64 {
        hub::accounts::steam_id(peer)
    }

    fn peer_of_steam_id(&self, id: u64) -> Option<PeerId> {
        hub::accounts::peer_of_steam_id(id)
    }

    fn xuid(&self, peer: PeerId) -> u64 {
        hub::accounts::xuid(peer)
    }

    fn peer_of_xuid(&self, xuid: u64) -> Option<PeerId> {
        hub::accounts::peer_of_xuid(xuid)
    }

    fn xbox_chat_permission(&self, target: u64) -> (u32, u32) {
        hub::accounts::xbox_chat_permission(target)
    }

    fn xbox_privacy_generation(&self) -> u64 {
        hub::accounts::xbox_privacy_generation()
    }
}

impl InviteHost for HookHost {
    fn connect_of(&self, front: net::Front) -> String {
        invite::connect_of(front)
    }

    fn decision(&self, from: PeerId, connect: &str, lobby: Option<&Lobby>) -> InviteDecision {
        invite::decision(from, connect, lobby)
    }

    fn send(&self, to: Option<PeerId>, connect: &str) -> usize {
        invite::send(to, connect)
    }

    fn send_lobby(&self, to: Option<PeerId>, lobby: Lobby) -> usize {
        invite::send_lobby(to, lobby)
    }
}

impl IpcHost for HookHost {
    fn connected(&self) -> bool {
        ipc::connected()
    }

    fn enabled(&self) -> bool {
        ipc::enabled()
    }

    fn local_store(&self, service: &'static str, path: &Path) {
        ipc::local_store(service, path);
    }

    fn note_notice(&self, notice: Notice) {
        ipc::note_notice(notice);
    }

    fn on_this_pc(&self, peer: PeerId) -> bool {
        ipc::on_this_pc(peer)
    }
}

impl NetIpfwdHost for HookHost {
    fn active(&self) -> bool {
        net::ipfwd::active()
    }

    fn hooks_connect(&self) -> bool {
        net::ipfwd::hooks_connect()
    }

    fn forwarded_peer(&self, addr: SocketAddr) -> Option<PeerId> {
        net::ipfwd::forwarded_peer(addr)
    }
}

impl NetVlanHost for HookHost {
    fn active(&self) -> bool {
        net::vlan::active()
    }

    fn ip_for_peer(&self, peer: PeerId) -> Option<Ipv4Addr> {
        net::vlan::vlan_ip_for_peer(peer)
    }

    fn peer_for_ip(&self, ip: Ipv4Addr) -> Option<PeerId> {
        net::vlan::peer_for_vlan_ip(ip)
    }

    fn own_virtual_ip(&self) -> Option<Ipv4Addr> {
        net::vlan::own_virtual_ip()
    }

    fn enter_game_caller(&self) {
        net::vlan::enter_game_caller();
    }

    fn leave_game_caller(&self) {
        net::vlan::leave_game_caller();
    }

    fn note_own_socket(&self, s: usize) {
        net::vlan::note_own_socket(s);
    }

    fn other_slot_peer_for_backing(&self, ip: IpAddr) -> Option<PeerId> {
        net::vlan::other_slot_peer_for_backing(ip)
    }
}

impl NetHost for HookHost {
    fn enabled(&self) -> bool {
        net::enabled()
    }

    fn skip(&self, name: &str) -> bool {
        net::skip(name)
    }

    fn is_service_host(&self, host: &str) -> bool {
        net::dns::is_service_host(host)
    }

    fn lan(&self) -> Option<&'static Lan> {
        net::lan()
    }

    fn lan_if_started(&self) -> Option<&'static Lan> {
        net::lan_if_started()
    }

    fn fronts(&self) -> Vec<net::Front> {
        net::fronts()
    }

    fn companions_of(&self, host: PeerId) -> Vec<PeerId> {
        net::companions_of(host)
    }

    fn my_companions(&self) -> Vec<PeerId> {
        net::my_companions()
    }

    fn has_live_host(&self, peer: PeerId) -> bool {
        net::has_live_host(peer)
    }

    fn set_presence(&self, source: &'static str, kv: Vec<(String, String)>) {
        net::set_presence(source, kv);
    }

    fn subscribe(&self, front: net::Front) {
        net::subscribe(front);
    }

    fn take(&self, front: net::Front) -> Vec<Event> {
        net::take(front)
    }

    fn take_one(
        &self,
        front: net::Front,
        want: &dyn Fn(&Event) -> bool,
        others: &dyn Fn(&Event) -> bool,
    ) -> Option<Event> {
        net::take_one(front, want, others)
    }

    fn wait_events(&self, front: net::Front, timeout: std::time::Duration) {
        net::wait_events(front, timeout);
    }
}

impl OverlayHost for HookHost {
    fn visible(&self) -> bool {
        overlay::visible()
    }

    fn close(&self) {
        overlay::close();
    }

    fn page(&self, page: &str, peer: Option<PeerId>) -> bool {
        overlay::page(page, peer)
    }

    fn invite_dialog(&self, connect: &str, lobby: Option<Lobby>) -> bool {
        overlay::invite_dialog(connect, lobby)
    }

    fn steam_dialog(&self, dialog: &str, peer: Option<PeerId>) -> bool {
        overlay::steam_dialog(dialog, peer)
    }
}

impl SavesHost for HookHost {
    fn adopt_legacy_steam(&self, own: u64, legacy: u64) {
        saves::adopt_legacy_steam(own, legacy);
    }

    fn adopt_on(&self) -> bool {
        saves::adopt_on()
    }

    fn adopt_steam(&self, own: u64, game: u64, earlier: &[u64]) {
        saves::adopt_steam(own, game, earlier);
    }

    fn arm_now(&self) {
        saves::arm_now();
    }

    fn earlier_own_steam_ids(&self) -> Vec<u64> {
        saves::earlier_own_steam_ids()
    }

    fn first_slot(&self) -> Option<PeerId> {
        saves::first_slot()
    }

    fn learn(&self, lan: &str, main: &str) {
        saves::learn(lan, main);
    }

    fn own_saves(&self) -> bool {
        saves::own_saves()
    }

    fn set_aside_unreadable(&self, path: &Path, what: &str) {
        saves::set_aside_unreadable(path, what);
    }

    fn watching(&self) -> bool {
        saves::watching()
    }

    fn write_whole(&self, path: &Path, data: &[u8]) -> std::io::Result<()> {
        saves::write_whole(path, data)
    }

    fn vfs_slot_player_dir(&self) -> Option<(u32, PathBuf)> {
        saves::vfs::state().map(|s| (s.slot, s.player.clone()))
    }

    fn vfs_note_steam_remote(&self) {
        if let Some(st) = saves::vfs::state().filter(|s| s.slot == 0) {
            saves::vfs::note(&st, peerparty_protocol::saves::Discovered::SteamRemote);
        }
    }
}

impl ProcessHost for HookHost {
    fn child_sdk_loaded(&self, name: &str) {
        child::sdk_loaded(name);
    }

    fn screen_prefs_get_value_hooked(&self) -> bool {
        screen_prefs::get_value_hooked()
    }

    fn screen_prefs_is_default(&self, name: &str) -> Option<bool> {
        screen_prefs::screen_value(name).map(|s| s == screen_prefs::Screen::Default)
    }

    fn swap_register(&self, base: usize, name: &str, resolve: fn(&str) -> Option<usize>) {
        sys::swap::register(base, name, resolve);
    }

    fn swap_patch_imports(&self) {
        sys::swap::patch_imports();
    }

    fn swap_importers_patched(&self, base: usize) -> usize {
        sys::swap::importers_patched(base)
    }

    fn watch_stop(&self, what: &str) -> ! {
        watch::stop(what)
    }
}

static CURL_BRIDGE: peerparty_hook_xboxlive::CurlBridge = peerparty_hook_xboxlive::CurlBridge {
    trace: curl::trace,
    xcurl_traced: curl::xcurl_traced,
};
static UGS_BRIDGE: peerparty_hook_voice::UgsBridge = peerparty_hook_voice::UgsBridge {
    wanted: ugs::wanted,
};
static DEMONWARE_BRIDGE: peerparty_hook_steam::DemonwareBridge =
    peerparty_hook_steam::DemonwareBridge {
        active: demonware::active,
        app_ticket: demonware::auth::app_ticket,
    };
static STEAM_PLAYFAB_BRIDGE: peerparty_hook_steam::PlayFabBridge =
    peerparty_hook_steam::PlayFabBridge {
        lobby_address: peerparty_hook_playfab::api::lobby_address,
    };
static DEMONWARE_STORAGE_BRIDGE: peerparty_hook_saves::DemonwareStorageBridge =
    peerparty_hook_saves::DemonwareStorageBridge {
        harvest_wanted: demonware::storage::harvest_wanted,
        note_lpc_write: demonware::storage::note_lpc_write,
    };
static GFWL_BRIDGE: peerparty_hook_saves::GfwlBridge = peerparty_hook_saves::GfwlBridge {
    active: gfwl::active,
    peer_xuid: gfwl::state::peer_xuid,
};
static PLAYFAB_BRIDGE: peerparty_hook_saves::PlayFabBridge = peerparty_hook_saves::PlayFabBridge {
    entity_of: playfab::entity_of,
};
static STEAM_BRIDGE: peerparty_hook_saves::SteamBridge = peerparty_hook_saves::SteamBridge {
    lan_steam_id: steam::ids::lan_steam_id,
};
static EOS_BRIDGE: peerparty_hook_rallyhere::EosBridge = peerparty_hook_rallyhere::EosBridge {
    product_user_id: eos::product_user_id,
};
static XBOXLIVE_BRIDGE: peerparty_hook_playfab::XboxLiveBridge =
    peerparty_hook_playfab::XboxLiveBridge {
        learn: xboxlive::learn,
        my_xuid: xboxlive::my_xuid,
        peer_of: xboxlive::peer_of,
    };
static INPUT_BRIDGE: peerparty_hook_input::InputBridge = peerparty_hook_input::InputBridge {
    ipc_send: ipc::send,
    overlapped_install: overlapped::install,
    overlay_hid_reports_fresh: overlay::hid_reports_fresh,
    overlay_pads_held_back: overlay::pads_held_back,
    watch_in_loader: watch::in_loader,
    window_focus_spoofed: window::focus_spoofed,
    window_game_window: window::game_window,
    window_in_pane: window::in_pane,
    window_virtual_size: window::virtual_size,
};
static VIDEO_BRIDGE: peerparty_hook_video::VideoBridge = peerparty_hook_video::VideoBridge {
    compositor_capture: window::compositor_capture,
    game_window: window::game_window,
    in_pane: window::in_pane,
    log_mouse: window::log_mouse,
    modes_for_caller: window::modes_for_caller,
    monitor_device_name: window::monitor_device_name,
    note_game_window: window::note_game_window,
    pane_monitor: window::pane_monitor,
    screen_for_caller: window::screen_for_caller,
    sync_window_size: window::sync_window_size,
    virtual_size: window::virtual_size,
    wants_hooks: window::wants_hooks,
    ipc_send: ipc::send,
    input_log_summary: input::log_summary,
    saves_note_frames: saves::screen_learn::note_frames,
};
static WINDOW_BRIDGE: peerparty_hook_window::WindowBridge = peerparty_hook_window::WindowBridge {
    saves_own_slot_from_host: saves::own_slot_from_host,
    screen_prefs_attach_kernelbase: screen_prefs::attach_kernelbase,
};

impl BridgeHost for HookHost {
    fn bridge(&self, key: std::any::TypeId) -> Option<&(dyn std::any::Any + Send + Sync)> {
        use std::any::{Any, TypeId};
        if key == TypeId::of::<peerparty_hook_xboxlive::CurlBridge>() {
            Some(&CURL_BRIDGE as &(dyn Any + Send + Sync))
        } else if key == TypeId::of::<peerparty_hook_voice::UgsBridge>() {
            Some(&UGS_BRIDGE as &(dyn Any + Send + Sync))
        } else if key == TypeId::of::<peerparty_hook_steam::DemonwareBridge>() {
            Some(&DEMONWARE_BRIDGE as &(dyn Any + Send + Sync))
        } else if key == TypeId::of::<peerparty_hook_steam::PlayFabBridge>() {
            Some(&STEAM_PLAYFAB_BRIDGE as &(dyn Any + Send + Sync))
        } else if key == TypeId::of::<peerparty_hook_saves::DemonwareStorageBridge>() {
            Some(&DEMONWARE_STORAGE_BRIDGE as &(dyn Any + Send + Sync))
        } else if key == TypeId::of::<peerparty_hook_saves::GfwlBridge>() {
            Some(&GFWL_BRIDGE as &(dyn Any + Send + Sync))
        } else if key == TypeId::of::<peerparty_hook_saves::PlayFabBridge>() {
            Some(&PLAYFAB_BRIDGE as &(dyn Any + Send + Sync))
        } else if key == TypeId::of::<peerparty_hook_saves::SteamBridge>() {
            Some(&STEAM_BRIDGE as &(dyn Any + Send + Sync))
        } else if key == TypeId::of::<peerparty_hook_rallyhere::EosBridge>() {
            Some(&EOS_BRIDGE as &(dyn Any + Send + Sync))
        } else if key == TypeId::of::<peerparty_hook_playfab::XboxLiveBridge>() {
            Some(&XBOXLIVE_BRIDGE as &(dyn Any + Send + Sync))
        } else if key == TypeId::of::<peerparty_hook_input::InputBridge>() {
            Some(&INPUT_BRIDGE as &(dyn Any + Send + Sync))
        } else if key == TypeId::of::<peerparty_hook_video::VideoBridge>() {
            Some(&VIDEO_BRIDGE as &(dyn Any + Send + Sync))
        } else if key == TypeId::of::<peerparty_hook_window::WindowBridge>() {
            Some(&WINDOW_BRIDGE as &(dyn Any + Send + Sync))
        } else {
            None
        }
    }
}
