#![no_main]

use std::net::Ipv4Addr;

use libfuzzer_sys::fuzz_target;
use peerparty_core::fwd;
use peerparty_core::inet::{RoomCode, dht, public, relay, stun};
use peerparty_core::{fuzz_portmap, fuzz_wire_beacon, fuzz_wire_msg, redact};

fuzz_target!(|data: &[u8]| {
    fuzz_wire_msg(data);
    fuzz_wire_beacon(data);
    fuzz_portmap(data);
    if let Some(v) = dht::B::decode(data) {
        let _ = v.to_vec();
    }
    let _ = stun::parse_response(data);
    let _ = relay::decode(data);
    let _ = public::open_advert(data, &[0u8; 8], &[0u8; 48], &[0u8; 48]);
    let _ = fwd::parse_udp_frame(data);
    if let Ok(s) = std::str::from_utf8(data) {
        let _ = public::sanitize_name(s);
        let _ = RoomCode::parse(s);
        let stand_in = Ipv4Addr::new(198, 18, 0, 1);
        let _ = redact::scrub("server_ip", s, stand_in);
        let _ = redact::scrub("build_version", s, stand_in);
        let _ = redact::has_address(s);
        let _ = redact::log_line(s);
    }
});
