#![no_main]

#[path = "../common.rs"]
mod common;

use libfuzzer_sys::fuzz_target;
use peerparty_hook_playfab::{api, is_host};

fuzz_target!(|data: &[u8]| {
    if let Ok(s) = std::str::from_utf8(data) {
        let _ = is_host(s);
        let req = common::http_request(s, "POST", "title.playfabapi.com");
        let _ = api::handle(&req);
    }
});
