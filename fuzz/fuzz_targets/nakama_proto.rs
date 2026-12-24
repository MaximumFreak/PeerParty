#![no_main]

use libfuzzer_sys::fuzz_target;
use peerparty_hook_nakama::sdk_config;
use peerparty_hook_rt::host::https::server::Request;

fuzz_target!(|data: &[u8]| {
    if let Ok(s) = std::str::from_utf8(data) {
        let _ = sdk_config::parse_config_hosts(s);
        let _ = sdk_config::sanitize_pattern(s);
        let _ = sdk_config::normalize_host(s);
        let _ = sdk_config::matches_pattern("api.heroiclabs.com", s);

        let (method, rest) = s.split_once(' ').unwrap_or(("GET", s));
        let (path, body) = rest.split_once('\n').unwrap_or((rest, ""));
        // Skip /v2/match and /v2/party which start background pump/search threads.
        if !path.starts_with("/v2/match") && !path.starts_with("/v2/party") {
            let req = Request {
                method: method.to_string(),
                path: path.to_string(),
                headers: vec![("Host".to_string(), "cloud.heroiclabs.com".to_string())],
                body: body.as_bytes().to_vec(),
            };
            let _ = peerparty_hook_nakama::handle(&req);
        }
    }
});
