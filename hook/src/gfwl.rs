pub use peerparty_hook_gfwl::{active, init, on_module_loaded, state, wanted};

pub fn register_host() {
    peerparty_hook_gfwl::set_host(peerparty_hook_gfwl::GfwlHost {
        child_sdk_loaded: crate::child::sdk_loaded,
        net_enabled: crate::net::enabled,
        net_skip: crate::net::skip,
        net_lan: crate::net::lan,
        net_subscribe_gfwl: || crate::net::subscribe(crate::net::Front::Gfwl),
        net_take_one_gfwl: |want, others| crate::net::take_one(crate::net::Front::Gfwl, want, others),
        net_vlan_active: crate::net::vlan::active,
        net_vlan_ip_for_peer: crate::net::vlan::vlan_ip_for_peer,
        net_vlan_own_virtual_ip: crate::net::vlan::own_virtual_ip,
        net_vlan_enter_game_caller: crate::net::vlan::enter_game_caller,
        net_vlan_leave_game_caller: crate::net::vlan::leave_game_caller,
        saves_adopt_on: crate::saves::adopt_on,
        saves_own_saves: crate::saves::own_saves,
        saves_arm_now: crate::saves::arm_now,
    });
}
