#![no_main]

#[path = "../common.rs"]
mod common;

use libfuzzer_sys::fuzz_target;
use peerparty_hook_xboxlive::{handle, is_host, own_xuid_in, service_of, shape};

fuzz_target!(|data: &[u8]| {
    if let Ok(s) = std::str::from_utf8(data) {
        let _ = is_host(s);
        let _ = service_of(s);
        let _ = own_xuid_in("social.xboxlive.com", s);
        let _ = shape(s);

        let req = common::http_request(s, "GET", "social.xboxlive.com");
        let _ = handle(&req);
    }
});
