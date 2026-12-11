pub use peerparty_hook_voice::*;

/// Wires the host `hook` crate's callbacks into `peerparty_hook_voice`.
pub(crate) fn register_host() {
    peerparty_hook_voice::set_host(peerparty_hook_voice::VoiceHost {
        ipc_on_this_pc: crate::ipc::on_this_pc,
        net_enabled: crate::net::enabled,
        net_skip: crate::net::skip,
        net_lan: crate::net::lan,
        net_subscribe_vivox: || crate::net::subscribe(crate::net::Front::Vivox),
        net_take_vivox: || crate::net::take(crate::net::Front::Vivox),
        swap_register: crate::sys::swap::register,
        swap_patch_imports: crate::sys::swap::patch_imports,
        swap_importers_patched: crate::sys::swap::importers_patched,
        ugs_wanted: crate::ugs::wanted,
        window_session_slot: crate::window::session_slot,
    });
}
