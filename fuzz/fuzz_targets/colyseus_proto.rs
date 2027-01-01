#![no_main]

use libfuzzer_sys::fuzz_target;
use peerparty_hook_colyseus::protocol;

fuzz_target!(|data: &[u8]| {
    let _ = protocol::parse_client_frame(data);
    let _ = protocol::decode_join_room(data);
    if let Some((room_id, frame)) = protocol::decode_lan_relay(data) {
        let re = protocol::encode_lan_relay(room_id, frame);
        assert_eq!(protocol::decode_lan_relay(&re), Some((room_id, frame)));
    }

    if let Ok(s) = std::str::from_utf8(data) {
        let _ = protocol::percent_decode(s);
        let _ = protocol::percent_decode_path(s);
        let _ = protocol::is_refused_path(s);
        let _ = protocol::error_json(protocol::ERR_MATCHMAKE_UNAUTHORIZED, s);
        let encoded = protocol::encode_join_room(s, "none");
        let _ = protocol::decode_join_room(&encoded);
        let _ = protocol::encode_error(4000, s);
    }
});
