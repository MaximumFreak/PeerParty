#![no_main]

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};

use libfuzzer_sys::fuzz_target;
use peerparty_hook_shift::xmpp;

fuzz_target!(|data: &[u8]| {
    let mut buf = data.to_vec();
    let mut steps = 0usize;
    while steps < 32 && xmpp::next_xml_event(&mut buf).is_some() {
        steps += 1;
    }
    if let Ok(s) = std::str::from_utf8(data) {
        let _ = xmpp::extract_attr(s, "id");
        let _ = xmpp::extract_attr(s, "to");
        let _ = xmpp::extract_attr(s, "from");
        let _ = xmpp::extract_attr(s, "type");
        let _ = xmpp::xml_escape(s);
    }
    let from = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 3478));
    let _ = xmpp::stun_binding_response(data, from);
});
