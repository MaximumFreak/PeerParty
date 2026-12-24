#![no_main]

use libfuzzer_sys::fuzz_target;
use peerparty_hook_ugs::{dtls, relay};

fuzz_target!(|data: &[u8]| {
    let _ = dtls::is_dtls(data);
    for (_, _, _, frag) in dtls::records(data) {
        let _ = dtls::handshake_msgs(frag);
    }
    let _ = dtls::check_hello(&[0u8; 16], &[127, 0, 0, 1], data);
    if let Ok(s) = std::str::from_utf8(data) {
        let _ = relay::parse_connection_data(s);
    }
});
