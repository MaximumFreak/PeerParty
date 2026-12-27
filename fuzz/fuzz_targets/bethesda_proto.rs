#![no_main]

#[path = "../common.rs"]
mod common;

use libfuzzer_sys::fuzz_target;
use peerparty_hook_bethesda::{handle, sdk_config};

fuzz_target!(|data: &[u8]| {
    if let Ok(s) = std::str::from_utf8(data) {
        let _ = sdk_config::is_host(s);
        let _ = sdk_config::peer_from_account_id(s);
        let _ = sdk_config::resolve_display_name(s);

        let mut req = common::http_request(s, "GET", "api.bethesda.net");
        req.headers
            .push(("Sec-WebSocket-Key".to_string(), s.to_string()));
        let _ = peerparty_hook_rt::util::ws::handshake_response(&req, true);
        let _ = handle(&req);
    }
});
