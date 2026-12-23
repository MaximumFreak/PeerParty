#![no_main]

use libfuzzer_sys::fuzz_target;
use peerparty_core::inet::{dht, public, relay, stun};
use peerparty_core::{fuzz_wire_beacon, fuzz_wire_msg};

fuzz_target!(|data: &[u8]| {
    fuzz_wire_msg(data);
    fuzz_wire_beacon(data);
    if let Some(v) = dht::B::decode(data) {
        let _ = v.to_vec();
    }
    let _ = stun::parse_response(data);
    let _ = relay::decode(data);
    let _ = public::open_advert(data, &[0u8; 8], &[0u8; 48], &[0u8; 48]);
    if let Ok(s) = std::str::from_utf8(data) {
        let _ = public::sanitize_name(s);
    }
});
