//! Host-crate callbacks wired by `peerparty_hook` at initialization time.

use std::net::Ipv4Addr;
use std::sync::OnceLock;

use peerparty_core::{Event, Lan, PeerId};

/// Callbacks provided by the host `hook` crate.
#[derive(Clone, Copy)]
pub struct GfwlHost {
    pub child_sdk_loaded: fn(&str),
    pub net_enabled: fn() -> bool,
    pub net_skip: fn(&str) -> bool,
    pub net_lan: fn() -> Option<&'static Lan>,
    pub net_subscribe_gfwl: fn(),
    pub net_take_one_gfwl: fn(&dyn Fn(&Event) -> bool, &dyn Fn(&Event) -> bool) -> Option<Event>,
    pub net_vlan_active: fn() -> bool,
    pub net_vlan_ip_for_peer: fn(PeerId) -> Option<Ipv4Addr>,
    pub net_vlan_own_virtual_ip: fn() -> Option<Ipv4Addr>,
    pub net_vlan_enter_game_caller: fn(),
    pub net_vlan_leave_game_caller: fn(),
    pub saves_adopt_on: fn() -> bool,
    pub saves_own_saves: fn() -> bool,
    pub saves_arm_now: fn(),
}

static HOST: OnceLock<GfwlHost> = OnceLock::new();

/// Registers the host `hook` crate's callbacks. Safe to call more than once.
pub fn set_host(host: GfwlHost) {
    let _ = HOST.set(host);
}

#[inline]
fn host() -> Option<&'static GfwlHost> {
    HOST.get()
}

pub(crate) mod child {
    pub(crate) fn sdk_loaded(name: &str) {
        if let Some(h) = super::host() {
            (h.child_sdk_loaded)(name);
        }
    }
}

pub(crate) mod net {
    use peerparty_core::{Event, Lan};

    #[derive(Clone, Copy, PartialEq, Eq)]
    pub(crate) enum Front {
        Gfwl,
    }

    pub(crate) fn enabled() -> bool {
        super::host()
            .map_or_else(|| crate::config::HookConfig::global().active, |h| (h.net_enabled)())
    }

    pub(crate) fn skip(name: &str) -> bool {
        super::host().is_some_and(|h| (h.net_skip)(name))
    }

    pub(crate) fn lan() -> Option<&'static Lan> {
        super::host().and_then(|h| (h.net_lan)())
    }

    pub(crate) fn subscribe(_front: Front) {
        if let Some(h) = super::host() {
            (h.net_subscribe_gfwl)();
        }
    }

    pub(crate) fn take_one(
        _front: Front,
        want: impl Fn(&Event) -> bool,
        others: impl Fn(&Event) -> bool,
    ) -> Option<Event> {
        super::host().and_then(|h| (h.net_take_one_gfwl)(&want, &others))
    }

    pub(crate) mod vlan {
        use std::net::Ipv4Addr;

        use peerparty_core::PeerId;

        pub(crate) struct GameCallerGuard;

        impl GameCallerGuard {
            pub(crate) fn enter() -> Self {
                if let Some(h) = super::super::host() {
                    (h.net_vlan_enter_game_caller)();
                }
                GameCallerGuard
            }
        }

        impl Drop for GameCallerGuard {
            fn drop(&mut self) {
                if let Some(h) = super::super::host() {
                    (h.net_vlan_leave_game_caller)();
                }
            }
        }

        pub(crate) fn active() -> bool {
            super::super::host().is_some_and(|h| (h.net_vlan_active)())
        }

        pub(crate) fn vlan_ip_for_peer(peer: PeerId) -> Option<Ipv4Addr> {
            super::super::host().and_then(|h| (h.net_vlan_ip_for_peer)(peer))
        }

        pub(crate) fn own_virtual_ip() -> Option<Ipv4Addr> {
            super::super::host().and_then(|h| (h.net_vlan_own_virtual_ip)())
        }
    }
}

pub(crate) mod saves {
    pub(crate) fn adopt_on() -> bool {
        super::host().is_some_and(|h| (h.saves_adopt_on)())
    }

    pub(crate) fn own_saves() -> bool {
        super::host().is_some_and(|h| (h.saves_own_saves)())
    }

    pub(crate) fn arm_now() {
        if let Some(h) = super::host() {
            (h.saves_arm_now)();
        }
    }
}
