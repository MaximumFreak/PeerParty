#![no_main]

#[path = "../common.rs"]
mod common;

use libfuzzer_sys::fuzz_target;
use peerparty_hook_nakama::sdk_config;

fuzz_target!(|data: &[u8]| {
    if let Ok(s) = std::str::from_utf8(data) {
        let _ = sdk_config::parse_config_hosts(s);
        let _ = sdk_config::sanitize_pattern(s);
        let _ = sdk_config::normalize_host(s);
        let _ = sdk_config::matches_pattern("api.heroiclabs.com", s);

        let req = common::http_request(s, "GET", "cloud.heroiclabs.com");
        // Skip /v2/match and /v2/party which start background pump/search threads.
        if !req.path.starts_with("/v2/match") && !req.path.starts_with("/v2/party") {
            let _ = peerparty_hook_nakama::handle(&req);
        }
    }
});
