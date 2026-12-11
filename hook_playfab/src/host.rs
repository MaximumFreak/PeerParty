//! Host-crate callbacks wired by `peerparty_hook` at initialization time.
//!
//! Keeps `peerparty_hook_playfab` decoupled from `hook`'s HTTPS server, hub, IPC, net,
//! saves, import-swap, and Xbox Live modules while preserving exact runtime behavior.

use std::net::Ipv4Addr;
use std::path::Path;
use std::sync::OnceLock;

use peerparty_core::{Event, Lan, PeerId};

/// Callbacks provided by the host `hook` crate.
#[derive(Clone, Copy)]
pub struct PlayFabHost {
    pub config_modes_official: fn(&'static str) -> bool,
    pub https_server: fn() -> Option<Ipv4Addr>,
    pub https_serving: fn() -> bool,
    pub hub_xbox_chat_permission: fn(u64) -> (u32, u32),
    pub hub_xbox_privacy_generation: fn() -> u64,
    pub ipc_local_store: fn(&'static str, &Path),
    pub net_enabled: fn() -> bool,
    pub net_skip: fn(&str) -> bool,
    pub net_lan: fn() -> Option<&'static Lan>,
    pub net_set_presence: fn(&'static str, Vec<(String, String)>),
    pub net_subscribe_playfab: fn(),
    pub net_subscribe_pf_lobby: fn(),
    pub net_subscribe_party: fn(),
    pub net_take_pf_lobby: fn() -> Vec<Event>,
    pub net_take_party: fn() -> Vec<Event>,
    pub net_take_one_playfab:
        fn(&dyn Fn(&Event) -> bool, &dyn Fn(&Event) -> bool) -> Option<Event>,
    pub saves_set_aside_unreadable: fn(&Path, &str),
    pub saves_write_whole: fn(&Path, &[u8]) -> std::io::Result<()>,
    pub swap_register: fn(usize, &str, fn(&str) -> Option<usize>),
    pub swap_patch_imports: fn(),
    pub xboxlive_learn: fn(u64),
    pub xboxlive_my_xuid: fn() -> Option<u64>,
    pub xboxlive_peer_of: fn(u64) -> Option<PeerId>,
}

static HOST: OnceLock<PlayFabHost> = OnceLock::new();

/// Registers the host `hook` crate's callbacks. Safe to call more than once.
pub fn set_host(host: PlayFabHost) {
    let _ = HOST.set(host);
}

#[inline]
fn host() -> Option<&'static PlayFabHost> {
    HOST.get()
}

pub(crate) mod modes {
    pub(crate) fn official(layer: &'static str) -> bool {
        super::host().is_some_and(|h| (h.config_modes_official)(layer))
    }
}

pub mod https {
    use std::net::Ipv4Addr;

    pub mod server {
        /// Minimal HTTP request representation passed from `hook::https`.
        #[derive(Clone, Debug)]
        pub struct Request {
            pub method: String,
            pub path: String,
            pub headers: Vec<(String, String)>,
            pub body: Vec<u8>,
        }
    }

    pub(crate) fn server() -> Option<Ipv4Addr> {
        super::host().and_then(|h| (h.https_server)())
    }

    pub(crate) fn serving() -> bool {
        super::host().is_some_and(|h| (h.https_serving)())
    }
}

pub(crate) mod hub {
    pub(crate) mod accounts {
        pub(crate) const XBOX_ALL_CHAT: u32 = 0x1F;

        pub(crate) fn xbox_chat_permission(target: u64) -> (u32, u32) {
            super::super::host()
                .map_or((XBOX_ALL_CHAT, 0), |h| (h.hub_xbox_chat_permission)(target))
        }

        pub(crate) fn xbox_privacy_generation() -> u64 {
            super::super::host().map_or(0, |h| (h.hub_xbox_privacy_generation)())
        }
    }
}

pub(crate) mod ipc {
    use std::path::Path;

    pub(crate) fn local_store(service: &'static str, path: &Path) {
        if let Some(h) = super::host() {
            (h.ipc_local_store)(service, path);
        }
    }
}

pub(crate) mod net {
    use peerparty_core::{Event, Lan};

    #[derive(Clone, Copy)]
    pub(crate) enum Front {
        PlayFab,
        PfLobby,
        Party,
    }

    pub(crate) fn enabled() -> bool {
        super::host().is_some_and(|h| (h.net_enabled)())
    }

    pub(crate) fn skip(name: &str) -> bool {
        super::host().is_some_and(|h| (h.net_skip)(name))
    }

    pub(crate) fn lan() -> Option<&'static Lan> {
        super::host().and_then(|h| (h.net_lan)())
    }

    pub(crate) fn set_presence(source: &'static str, kv: Vec<(String, String)>) {
        if let Some(h) = super::host() {
            (h.net_set_presence)(source, kv);
        }
    }

    pub(crate) fn subscribe(front: Front) {
        if let Some(h) = super::host() {
            match front {
                Front::PlayFab => (h.net_subscribe_playfab)(),
                Front::PfLobby => (h.net_subscribe_pf_lobby)(),
                Front::Party => (h.net_subscribe_party)(),
            }
        }
    }

    pub(crate) fn take(front: Front) -> Vec<Event> {
        let Some(h) = super::host() else {
            return Vec::new();
        };
        match front {
            Front::PfLobby => (h.net_take_pf_lobby)(),
            Front::Party => (h.net_take_party)(),
            Front::PlayFab => Vec::new(),
        }
    }

    pub(crate) fn take_one(
        front: Front,
        want: impl Fn(&Event) -> bool,
        others: impl Fn(&Event) -> bool,
    ) -> Option<Event> {
        let h = super::host()?;
        match front {
            Front::PlayFab => (h.net_take_one_playfab)(&want, &others),
            Front::PfLobby | Front::Party => None,
        }
    }
}

pub(crate) mod saves {
    use std::path::Path;

    pub(crate) fn set_aside_unreadable(path: &Path, what: &str) {
        if let Some(h) = super::host() {
            (h.saves_set_aside_unreadable)(path, what);
        }
    }

    pub(crate) fn write_whole(path: &Path, data: &[u8]) -> std::io::Result<()> {
        if let Some(h) = super::host() {
            (h.saves_write_whole)(path, data)
        } else {
            std::fs::write(path, data)
        }
    }
}

pub(crate) mod swap {
    pub(crate) fn register(base: usize, name: &str, resolve: fn(&str) -> Option<usize>) {
        if let Some(h) = super::host() {
            (h.swap_register)(base, name, resolve);
        }
    }

    pub(crate) fn patch_imports() {
        if let Some(h) = super::host() {
            (h.swap_patch_imports)();
        }
    }
}

pub(crate) mod xboxlive {
    use std::sync::atomic::{AtomicU64, Ordering};

    use peerparty_core::PeerId;

    static FALLBACK_XUID: AtomicU64 = AtomicU64::new(0);

    pub(crate) fn learn(xuid: u64) {
        if let Some(h) = super::host() {
            (h.xboxlive_learn)(xuid);
        } else if xuid != 0 {
            FALLBACK_XUID.store(xuid, Ordering::Relaxed);
        }
    }

    pub(crate) fn my_xuid() -> Option<u64> {
        if let Some(h) = super::host() {
            (h.xboxlive_my_xuid)()
        } else {
            let v = FALLBACK_XUID.load(Ordering::Relaxed);
            (v != 0).then_some(v)
        }
    }

    pub(crate) fn peer_of(xuid: u64) -> Option<PeerId> {
        super::host().and_then(|h| (h.xboxlive_peer_of)(xuid))
    }
}
