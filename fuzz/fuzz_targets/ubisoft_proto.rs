#![no_main]

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};

use libfuzzer_sys::fuzz_target;
use peerparty_hook_ubisoft::{
    fuzz_agora_bits, fuzz_quazal_classic_unwrap, fuzz_shared_matches,
    prudp::{PrudpPacket, PrudpVersion},
    quazal, rmc, storm,
};

fuzz_target!(|data: &[u8]| {
    if let Some(pkt) = PrudpPacket::parse(data) {
        let _ = pkt.infer_v0_checksum_key(data);
        let _ = pkt.verify_v0_checksum(data, 0);
        let _ = pkt.encode_with_csum_len(0, pkt.checksum_len == 4);
    }
    for hint in [
        Some(PrudpVersion::V0Classic),
        Some(PrudpVersion::V0Nex),
        Some(PrudpVersion::Lite),
        Some(PrudpVersion::V1),
    ] {
        let _ = PrudpPacket::parse_with_hints(data, hint, Some(true));
    }
    let _ = rmc::parse_rmc_request(data);
    let _ = rmc::parse_rmc_requests(data);
    let mut ddl = rmc::DdlReader::new(data);
    let _ = ddl.read_u16();
    let _ = ddl.read_u32();
    let _ = ddl.read_string();
    let _ = ddl.read_buffer();
    let _ = ddl.read_list_len();
    let _ = quazal::decode_session_ticket(data);
    let peer = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 21035));
    let _ = storm::handle_storm_udp(data, peer);
    fuzz_quazal_classic_unwrap(data);
    fuzz_agora_bits(data);
    fuzz_shared_matches(data);
});
