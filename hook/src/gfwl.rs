pub use peerparty_hook_gfwl::{active, init, on_module_loaded, state, wanted};

pub fn register_host() {
    crate::register_host_services();
}
