//! Flat free-function facade over the active `Host` capability implementation.

pub mod child {
    use crate::host::traits::ProcessHost;

    pub fn sdk_loaded(name: &str) {
        if let Some(h) = crate::host::host() {
            ProcessHost::child_sdk_loaded(h, name);
        }
    }
}

pub mod curl {
    use crate::host::traits::BridgeHost;

    pub fn trace() -> bool {
        crate::host::host().is_some_and(BridgeHost::curl_trace)
    }

    pub fn xcurl_traced() -> bool {
        crate::host::host().is_some_and(BridgeHost::curl_xcurl_traced)
    }
}

pub mod demonware {
    use crate::host::traits::BridgeHost;

    pub fn active() -> bool {
        crate::host::host().is_some_and(BridgeHost::demonware_active)
    }

    pub mod auth {
        use crate::host::traits::BridgeHost;

        pub fn app_ticket(steam_id: u64, included: &[u8]) -> Vec<u8> {
            crate::host::host().map_or_else(Vec::new, |h| {
                BridgeHost::demonware_app_ticket(h, steam_id, included)
            })
        }
    }

    pub mod storage {
        use crate::host::traits::BridgeHost;

        pub fn harvest_wanted() -> bool {
            crate::host::host().is_some_and(BridgeHost::demonware_harvest_wanted)
        }

        pub fn note_lpc_write(path: &str, finalized: bool) {
            if let Some(h) = crate::host::host() {
                BridgeHost::demonware_note_lpc_write(h, path, finalized);
            }
        }
    }
}

pub mod eos {
    use peerparty_core::PeerId;

    use crate::host::traits::BridgeHost;

    pub fn product_user_id(peer: PeerId) -> String {
        crate::host::host().map_or_else(|| peer.hex(), |h| BridgeHost::eos_product_user_id(h, peer))
    }
}

pub mod gfwl {
    use crate::host::traits::BridgeHost;

    pub fn active() -> bool {
        crate::host::host().is_some_and(BridgeHost::gfwl_active)
    }

    pub mod state {
        use peerparty_core::PeerId;

        use crate::host::traits::BridgeHost;

        pub fn peer_xuid(peer: PeerId) -> u64 {
            crate::host::host().map_or_else(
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
    use crate::host::traits::BridgeHost;

    pub fn refuse_open_w(name: *const u16) -> bool {
        crate::host::host().is_some_and(|h| BridgeHost::input_refuse_open_w(h, name))
    }

    pub fn opened_w(name: *const u16, handle: isize) {
        if let Some(h) = crate::host::host() {
            BridgeHost::input_opened_w(h, name, handle);
        }
    }

    pub fn refuse_open_a(name: *const u8) -> bool {
        crate::host::host().is_some_and(|h| BridgeHost::input_refuse_open_a(h, name))
    }

    pub fn opened_a(name: *const u8, handle: isize) {
        if let Some(h) = crate::host::host() {
            BridgeHost::input_opened_a(h, name, handle);
        }
    }
}

pub mod https {
    use std::net::Ipv4Addr;

    use crate::host::traits::HttpsHost;

    pub mod server {
        use crate::host::traits::HttpsHost;
        pub use crate::host::types::Request;

        pub fn add_header(name: &str, value: &str) {
            if let Some(h) = crate::host::host() {
                HttpsHost::add_header(h, name, value);
            }
        }

        pub fn set_binary(content_type: &'static str, body: Vec<u8>) {
            if let Some(h) = crate::host::host() {
                HttpsHost::set_binary_body(h, content_type, body);
            }
        }
    }

    pub mod client {
        use crate::host::traits::HttpsHost;
        use crate::host::types::Request;
        pub use crate::host::types::Waits;

        pub fn pass_on(
            host: &'static str,
            req: &Request,
            waits: Waits,
        ) -> Result<(u16, String), String> {
            crate::host::host()
                .ok_or_else(|| "host not registered".to_string())
                .and_then(|h| HttpsHost::pass_on(h, host, req, waits))
        }
    }

    pub mod tls {
        use std::io;
        use std::net::TcpStream;

        use windows_sys::Win32::Security::Cryptography::CERT_CONTEXT;

        use crate::host::traits::HttpsHost;
        pub use crate::host::traits::TlsConn;

        pub fn is_peerparty(context: *const CERT_CONTEXT) -> bool {
            crate::host::host().is_some_and(|h| HttpsHost::tls_is_peerparty(h, context))
        }

        pub fn accept(stream: TcpStream) -> io::Result<Box<dyn TlsConn>> {
            crate::host::host()
                .ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, "host not registered"))
                .and_then(|h| HttpsHost::tls_accept(h, stream))
        }
    }

    pub fn server() -> Option<Ipv4Addr> {
        crate::host::host().and_then(HttpsHost::server)
    }

    pub fn serving() -> bool {
        crate::host::host().is_some_and(HttpsHost::serving)
    }

    pub fn schannel_active() -> bool {
        crate::host::host().is_some_and(HttpsHost::schannel_active)
    }

    pub fn schannel_host(host: &str) -> bool {
        crate::host::host().is_some_and(|h| HttpsHost::schannel_host(h, host))
    }
}

pub mod hub {
    pub mod accounts {
        use peerparty_core::PeerId;

        use crate::host::traits::HubHost;

        pub const XBOX_ALL_CHAT: u32 = 0x1F;

        pub fn my_steam_id() -> u64 {
            crate::host::host().map_or(0, HubHost::my_steam_id)
        }

        pub fn steam_id(peer: PeerId) -> u64 {
            crate::host::host().map_or_else(
                || {
                    let b = [peer.0[0], peer.0[1], peer.0[2], peer.0[3]];
                    let account = (u32::from_le_bytes(b) & 0x07FF_FFFF) | 0x7800_0000;
                    (1u64 << 56) | (1u64 << 52) | (1u64 << 32) | u64::from(account)
                },
                |h| HubHost::steam_id(h, peer),
            )
        }

        pub fn peer_of_steam_id(id: u64) -> Option<PeerId> {
            crate::host::host().and_then(|h| HubHost::peer_of_steam_id(h, id))
        }

        pub fn xuid(peer: PeerId) -> u64 {
            crate::host::host().map_or(0, |h| HubHost::xuid(h, peer))
        }

        pub fn peer_of_xuid(xuid: u64) -> Option<PeerId> {
            crate::host::host().and_then(|h| HubHost::peer_of_xuid(h, xuid))
        }

        pub fn xbox_chat_permission(target: u64) -> (u32, u32) {
            crate::host::host().map_or((XBOX_ALL_CHAT, 0), |h| {
                HubHost::xbox_chat_permission(h, target)
            })
        }

        pub fn xbox_privacy_generation() -> u64 {
            crate::host::host().map_or(0, HubHost::xbox_privacy_generation)
        }
    }
}

pub mod invite {
    use peerparty_core::{Lobby, PeerId};

    use crate::host::traits::InviteHost;
    pub use crate::host::types::InviteDecision as Decision;
    pub use crate::util::lobbychat;

    pub fn connect_of(front: super::net::Front) -> String {
        crate::host::host().map_or_else(String::new, |h| InviteHost::connect_of(h, front))
    }

    pub fn decision(from: PeerId, connect: &str, lobby: Option<&Lobby>) -> Decision {
        crate::host::host().map_or(Decision::Auto, |h| {
            InviteHost::decision(h, from, connect, lobby)
        })
    }

    pub fn send(to: Option<PeerId>, connect: &str) -> usize {
        crate::host::host().map_or(0, |h| InviteHost::send(h, to, connect))
    }

    pub fn send_lobby(to: Option<PeerId>, lobby: Lobby) -> usize {
        crate::host::host().map_or(0, |h| InviteHost::send_lobby(h, to, lobby))
    }
}

pub mod ipc {
    use std::path::Path;

    use peerparty_core::PeerId;
    use peerparty_protocol::ipc::Notice;

    use crate::host::traits::IpcHost;

    pub fn connected() -> bool {
        crate::host::host().is_some_and(IpcHost::connected)
    }

    pub fn enabled() -> bool {
        crate::host::host().is_some_and(IpcHost::enabled)
    }

    pub fn local_store(service: &'static str, path: &Path) {
        if let Some(h) = crate::host::host() {
            IpcHost::local_store(h, service, path);
        }
    }

    pub fn note_notice(notice: Notice) {
        if let Some(h) = crate::host::host() {
            IpcHost::note_notice(h, notice);
        }
    }

    pub fn on_this_pc(peer: PeerId) -> bool {
        crate::host::host().is_some_and(|h| IpcHost::on_this_pc(h, peer))
    }
}

pub mod modes {
    use crate::host::traits::ConfigHost;

    pub fn official(layer: &'static str) -> bool {
        crate::host::host().is_some_and(|h| ConfigHost::modes_official(h, layer))
    }

    pub fn official_now(layer: &'static str) -> bool {
        crate::host::host().is_some_and(|h| ConfigHost::modes_official_now(h, layer))
    }

    pub fn is_official_mode(layer: &'static str) -> bool {
        crate::host::host().is_some_and(|h| ConfigHost::modes_is_official_mode(h, layer))
    }
}

pub mod net {
    use peerparty_core::{Event, Lan, PeerId};

    use crate::host::traits::NetHost;
    pub use crate::host::types::Front;

    pub const SERVER_NAME_KEY: &str = "peerparty:server_name";

    pub fn enabled() -> bool {
        crate::host::host().map_or_else(
            || crate::config::HookConfig::global().active,
            NetHost::enabled,
        )
    }

    pub fn skip(name: &str) -> bool {
        crate::host::host().is_some_and(|h| NetHost::skip(h, name))
    }

    pub fn is_service_host(host: &str) -> bool {
        crate::host::host().is_some_and(|h| NetHost::is_service_host(h, host))
    }

    pub fn lan() -> Option<&'static Lan> {
        crate::host::host().and_then(NetHost::lan)
    }

    pub fn lan_if_started() -> Option<&'static Lan> {
        crate::host::host().and_then(NetHost::lan_if_started)
    }

    pub fn fronts() -> Vec<Front> {
        crate::host::host().map_or_else(Vec::new, NetHost::fronts)
    }

    pub fn companions_of(host: PeerId) -> Vec<PeerId> {
        crate::host::host().map_or_else(Vec::new, |h| NetHost::companions_of(h, host))
    }

    pub fn my_companions() -> Vec<PeerId> {
        crate::host::host().map_or_else(Vec::new, NetHost::my_companions)
    }

    pub fn has_live_host(peer: PeerId) -> bool {
        crate::host::host().is_some_and(|h| NetHost::has_live_host(h, peer))
    }

    pub fn set_presence(source: &'static str, kv: Vec<(String, String)>) {
        if let Some(h) = crate::host::host() {
            NetHost::set_presence(h, source, kv);
        }
    }

    pub fn subscribe(front: Front) {
        if let Some(h) = crate::host::host() {
            NetHost::subscribe(h, front);
        }
    }

    pub fn take(front: Front) -> Vec<Event> {
        crate::host::host().map_or_else(Vec::new, |h| NetHost::take(h, front))
    }

    pub fn take_one(
        front: Front,
        want: impl Fn(&Event) -> bool,
        others: impl Fn(&Event) -> bool,
    ) -> Option<Event> {
        crate::host::host().and_then(|h| NetHost::take_one(h, front, &want, &others))
    }

    pub mod ipfwd {
        use std::net::SocketAddr;

        use peerparty_core::PeerId;

        use crate::host::traits::NetIpfwdHost;

        pub fn active() -> bool {
            crate::host::host().is_some_and(NetIpfwdHost::active)
        }

        pub fn hooks_connect() -> bool {
            crate::host::host().is_some_and(NetIpfwdHost::hooks_connect)
        }

        pub fn forwarded_peer(addr: SocketAddr) -> Option<PeerId> {
            crate::host::host().and_then(|h| NetIpfwdHost::forwarded_peer(h, addr))
        }
    }

    pub mod vlan {
        use std::net::{IpAddr, Ipv4Addr};

        use peerparty_core::PeerId;

        use crate::host::traits::NetVlanHost;

        pub struct GameCallerGuard {
            host: Option<&'static dyn crate::host::Host>,
        }

        impl GameCallerGuard {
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

        pub fn active() -> bool {
            crate::host::host().is_some_and(NetVlanHost::active)
        }

        pub fn vlan_ip_for_peer(peer: PeerId) -> Option<Ipv4Addr> {
            crate::host::host().and_then(|h| NetVlanHost::ip_for_peer(h, peer))
        }

        pub fn peer_for_vlan_ip(ip: Ipv4Addr) -> Option<PeerId> {
            crate::host::host().and_then(|h| NetVlanHost::peer_for_ip(h, ip))
        }

        pub fn own_virtual_ip() -> Option<Ipv4Addr> {
            crate::host::host().and_then(NetVlanHost::own_virtual_ip)
        }

        pub fn note_own_socket(s: usize) {
            if let Some(h) = crate::host::host() {
                NetVlanHost::note_own_socket(h, s);
            }
        }

        pub fn other_slot_peer_for_backing(ip: IpAddr) -> Option<PeerId> {
            crate::host::host().and_then(|h| NetVlanHost::other_slot_peer_for_backing(h, ip))
        }
    }
}

pub mod overlay {
    use peerparty_core::{Lobby, PeerId};

    use crate::host::traits::OverlayHost;

    pub fn visible() -> bool {
        crate::host::host().is_some_and(OverlayHost::visible)
    }

    pub fn close() {
        if let Some(h) = crate::host::host() {
            OverlayHost::close(h);
        }
    }

    pub fn page(page: &str, peer: Option<PeerId>) -> bool {
        crate::host::host().is_some_and(|h| OverlayHost::page(h, page, peer))
    }

    pub fn invite_dialog(connect: &str, lobby: Option<Lobby>) -> bool {
        crate::host::host().is_some_and(|h| OverlayHost::invite_dialog(h, connect, lobby))
    }

    pub fn steam_dialog(dialog: &str, peer: Option<PeerId>) -> bool {
        crate::host::host().is_some_and(|h| OverlayHost::steam_dialog(h, dialog, peer))
    }
}

pub mod saves {
    use std::path::{Path, PathBuf};

    use peerparty_core::PeerId;

    use crate::host::traits::SavesHost;

    pub fn adopt_legacy_steam(own: u64, legacy: u64) {
        if let Some(h) = crate::host::host() {
            SavesHost::adopt_legacy_steam(h, own, legacy);
        }
    }

    pub fn adopt_on() -> bool {
        crate::host::host().is_some_and(SavesHost::adopt_on)
    }

    pub fn adopt_steam(own: u64, game: u64, earlier: &[u64]) {
        if let Some(h) = crate::host::host() {
            SavesHost::adopt_steam(h, own, game, earlier);
        }
    }

    pub fn arm_now() {
        if let Some(h) = crate::host::host() {
            SavesHost::arm_now(h);
        }
    }

    pub fn earlier_own_steam_ids() -> Vec<u64> {
        crate::host::host().map_or_else(Vec::new, SavesHost::earlier_own_steam_ids)
    }

    pub fn first_slot() -> Option<PeerId> {
        crate::host::host().and_then(SavesHost::first_slot)
    }

    pub fn learn(lan: &str, main: &str) {
        if let Some(h) = crate::host::host() {
            SavesHost::learn(h, lan, main);
        }
    }

    pub fn own_saves() -> bool {
        crate::host::host().is_some_and(SavesHost::own_saves)
    }

    pub fn set_aside_unreadable(path: &Path, what: &str) {
        if let Some(h) = crate::host::host() {
            SavesHost::set_aside_unreadable(h, path, what);
        }
    }

    pub fn watching() -> bool {
        crate::host::host().is_some_and(SavesHost::watching)
    }

    pub fn write_whole(path: &Path, data: &[u8]) -> std::io::Result<()> {
        if let Some(h) = crate::host::host() {
            SavesHost::write_whole(h, path, data)
        } else {
            std::fs::write(path, data)
        }
    }

    pub fn vfs_slot_player_dir() -> Option<(u32, PathBuf)> {
        crate::host::host().and_then(SavesHost::vfs_slot_player_dir)
    }

    pub fn vfs_note_steam_remote() {
        if let Some(h) = crate::host::host() {
            SavesHost::vfs_note_steam_remote(h);
        }
    }
}

pub mod swap {
    use crate::host::traits::ProcessHost;

    pub fn register(base: usize, name: &str, resolve: fn(&str) -> Option<usize>) {
        if let Some(h) = crate::host::host() {
            ProcessHost::swap_register(h, base, name, resolve);
        }
    }

    pub fn patch_imports() {
        if let Some(h) = crate::host::host() {
            ProcessHost::swap_patch_imports(h);
        }
    }

    pub fn importers_patched(base: usize) -> usize {
        crate::host::host().map_or(0, |h| ProcessHost::swap_importers_patched(h, base))
    }
}

pub mod ugs {
    use crate::host::traits::BridgeHost;

    pub fn wanted() -> bool {
        crate::host::host().is_some_and(BridgeHost::ugs_wanted)
    }
}

pub mod watch {
    use crate::host::traits::ProcessHost;

    pub fn stop(what: &str) -> ! {
        if let Some(h) = crate::host::host() {
            ProcessHost::watch_stop(h, what);
        }
        std::process::exit(1)
    }
}

pub mod playfab {
    use peerparty_core::PeerId;

    use crate::host::traits::BridgeHost;

    pub fn entity_of(peer: PeerId) -> String {
        crate::host::host().map_or_else(
            || peer.0[..8].iter().map(|b| format!("{b:02X}")).collect(),
            |h| BridgeHost::playfab_entity_of(h, peer),
        )
    }
}

pub mod screen_prefs {
    use crate::host::traits::ProcessHost;

    pub fn get_value_hooked() -> bool {
        crate::host::host().is_some_and(ProcessHost::screen_prefs_get_value_hooked)
    }

    pub fn is_default(name: &str) -> Option<bool> {
        crate::host::host().map_or_else(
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

        use crate::host::traits::BridgeHost;

        pub fn lan_steam_id(peer: PeerId) -> u64 {
            crate::host::host().map_or_else(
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
    use crate::host::traits::ProcessHost;

    pub fn session_slot() -> Option<u32> {
        crate::host::host().and_then(ProcessHost::window_session_slot)
    }

    pub fn virtual_size() -> Option<(u32, u32)> {
        crate::host::host().and_then(ProcessHost::window_virtual_size)
    }
}

pub mod xboxlive {
    use std::sync::atomic::{AtomicU64, Ordering};

    use peerparty_core::PeerId;

    use crate::host::traits::BridgeHost;

    static FALLBACK_XUID: AtomicU64 = AtomicU64::new(0);

    pub fn learn(xuid: u64) {
        if let Some(h) = crate::host::host() {
            BridgeHost::xboxlive_learn(h, xuid);
        } else if xuid != 0 {
            FALLBACK_XUID.store(xuid, Ordering::Relaxed);
        }
    }

    pub fn my_xuid() -> Option<u64> {
        if let Some(h) = crate::host::host() {
            BridgeHost::xboxlive_my_xuid(h)
        } else {
            let v = FALLBACK_XUID.load(Ordering::Relaxed);
            (v != 0).then_some(v)
        }
    }

    pub fn peer_of(xuid: u64) -> Option<PeerId> {
        crate::host::host().and_then(|h| BridgeHost::xboxlive_peer_of(h, xuid))
    }
}
