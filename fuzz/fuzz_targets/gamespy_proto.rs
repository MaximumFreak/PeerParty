#![no_main]

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};

use libfuzzer_sys::fuzz_target;
use peerparty_hook_gamespy::{crypto, ms, natneg, qr};

fuzz_target!(|data: &[u8]| {
    let _ = crypto::extract_kv_messages(data);
    let _ = ms::parse_v2_request(data);
    let _ = qr::parse_qr2_kv(data);

    let from = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 27901));
    let server = natneg::NatNegServer::new();
    let _ = server.handle_datagram(data, from);

    if let Ok(s) = std::str::from_utf8(data) {
        let _ = crypto::decode_gs_password(s);
    }
});
