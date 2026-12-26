#![no_main]

#[path = "../common.rs"]
mod common;

use libfuzzer_sys::fuzz_target;
use peerparty_hook_coherence::{handle, sdk_config, ws};

fuzz_target!(|data: &[u8]| {
    if let Ok(s) = std::str::from_utf8(data) {
        let _ = sdk_config::parse_config_hosts(s);
        let _ = sdk_config::sanitize_pattern(s);
        let _ = sdk_config::normalize_host(s);
        let _ = sdk_config::matches_pattern("api.prod.coherence.io", s);
        let _ = ws::handle_ws_text_frame(s);

        let req = common::http_request(s, "GET", "api.prod.coherence.io");
        let _ = handle(&req);
    }
});
