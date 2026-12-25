#![no_main]

use libfuzzer_sys::fuzz_target;
use peerparty_hook_hydra::{handle, sdk_config};
use peerparty_hook_rt::host::https::server::Request;

fuzz_target!(|data: &[u8]| {
    if let Ok(s) = std::str::from_utf8(data) {
        let _ = sdk_config::parse_config_hosts(s);
        let _ = sdk_config::sanitize_pattern(s);
        let _ = sdk_config::normalize_host(s);
        let _ = sdk_config::matches_pattern("wb-hydra.wbgames.com", s);
        let _ = sdk_config::is_host(s);
        let _ = sdk_config::peer_from_account_id(s);
        let _ = sdk_config::resolve_display_name(s);

        let (method, rest) = s.split_once(' ').unwrap_or(("GET", s));
        let (path, body) = rest.split_once('\n').unwrap_or((rest, ""));
        let req = Request {
            method: method.to_string(),
            path: path.to_string(),
            headers: vec![("Host".to_string(), "wb-hydra.wbgames.com".to_string())],
            body: body.as_bytes().to_vec(),
        };
        let _ = handle(&req);
    }
});
