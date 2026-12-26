#![no_main]

#[path = "../common.rs"]
mod common;

use libfuzzer_sys::fuzz_target;
use peerparty_hook_hydra::{handle, sdk_config};

fuzz_target!(|data: &[u8]| {
    if let Ok(s) = std::str::from_utf8(data) {
        let _ = sdk_config::parse_config_hosts(s);
        let _ = sdk_config::sanitize_pattern(s);
        let _ = sdk_config::normalize_host(s);
        let _ = sdk_config::matches_pattern("wb-hydra.wbgames.com", s);
        let _ = sdk_config::is_host(s);
        let _ = sdk_config::peer_from_account_id(s);
        let _ = sdk_config::resolve_display_name(s);

        let req = common::http_request(s, "GET", "wb-hydra.wbgames.com");
        let _ = handle(&req);
    }
});
