#![no_main]

use libfuzzer_sys::fuzz_target;
use peerparty_companion::protocol;

fuzz_target!(|data: &[u8]| {
    // Decode arbitrary PPCS v1 binary/JSON client messages.
    let _ = protocol::decode_client_msg(data);

    // Also exercise fixed-tag decoding across every client message tag on slices
    // stripped of their first byte to quickly reach deeper JSON/binary branches.
    if let Some((_, body)) = data.split_first()
        && !body.is_empty()
    {
        let mut buf = Vec::with_capacity(body.len().min(protocol::MAX_CLIENT_MSG_BYTES) + 1);
        for &tag in &[
            protocol::MSG_HELLO,
            protocol::MSG_PING,
            protocol::MSG_TELEMETRY,
            protocol::MSG_PLI,
            protocol::MSG_INPUT_PAD,
            protocol::MSG_INPUT_MOUSE,
            protocol::MSG_INPUT_KEY,
            protocol::MSG_RESIZE,
        ] {
            buf.clear();
            buf.push(tag);
            let take = body.len().min(protocol::MAX_CLIENT_MSG_BYTES - 1);
            if let Some(chunk) = body.get(..take) {
                buf.extend_from_slice(chunk);
            }
            let _ = protocol::decode_client_msg(&buf);
        }
    }
});
