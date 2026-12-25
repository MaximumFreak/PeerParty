#![no_main]

use libfuzzer_sys::fuzz_target;
use peerparty_hook_pragma::{handle, sdk_config, ws};
use peerparty_hook_rt::host::https::server::Request;

fuzz_target!(|data: &[u8]| {
    if let Ok(s) = std::str::from_utf8(data) {
        let _ = sdk_config::parse_config_hosts(s);
        let _ = sdk_config::sanitize_pattern(s);
        let _ = sdk_config::normalize_host(s);
        let _ = sdk_config::matches_pattern("api.pragma.gg", s);
        let _ = sdk_config::is_host(s);
        let _ = ws::handle_ws_text_frame(s, "api.pragma.gg");

        let (method, rest) = s.split_once(' ').unwrap_or(("GET", s));
        let (path, body) = rest.split_once('\n').unwrap_or((rest, ""));
        let req = Request {
            method: method.to_string(),
            path: path.to_string(),
            headers: vec![("Host".to_string(), "api.pragma.gg".to_string())],
            body: body.as_bytes().to_vec(),
        };
        let _ = ws::extract_ws_token(&req);
        let _ = handle(&req);
    }
});
