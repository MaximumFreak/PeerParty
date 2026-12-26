#![no_main]

#[path = "../common.rs"]
mod common;

use libfuzzer_sys::fuzz_target;
use peerparty_hook_lootlocker::{auth, handle, sdk_config};

fuzz_target!(|data: &[u8]| {
    if let Ok(s) = std::str::from_utf8(data) {
        let _ = sdk_config::parse_config_hosts(s);
        let _ = sdk_config::sanitize_pattern(s);
        let _ = sdk_config::normalize_host(s);
        let _ = sdk_config::matches_pattern("api.lootlocker.io", s);
        let _ = sdk_config::is_host(s);
        let _ = auth::percent_decode(s);
        let _ = auth::is_refused_path(s);
        let _ = auth::query_param(s, "session_token");
        let _ = auth::query_params_all(s, "ids");

        let req = common::http_request(s, "GET", "api.lootlocker.io");
        let _ = handle(&req);
    }
});
