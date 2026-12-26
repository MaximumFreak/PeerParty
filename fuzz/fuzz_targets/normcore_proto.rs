#![no_main]

#[path = "../common.rs"]
mod common;

use libfuzzer_sys::fuzz_target;
use peerparty_hook_normcore::{handle, sdk_config};

fuzz_target!(|data: &[u8]| {
    if let Ok(s) = std::str::from_utf8(data) {
        let _ = sdk_config::sanitize_pattern(s);
        let _ = sdk_config::normalize_host(s);
        let _ = sdk_config::matches_pattern("normcore-matcher.normcore.io", s);
        let _ = sdk_config::is_host(s);

        let req = common::http_request(s, "GET", "normcore-matcher.normcore.io");
        let _ = handle(&req);
    }
});
