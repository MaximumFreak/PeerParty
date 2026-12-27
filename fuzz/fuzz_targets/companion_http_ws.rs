#![no_main]

use std::io::Cursor;

use libfuzzer_sys::fuzz_target;
use peerparty_companion::{http, ws};

const MAX_FUZZ_WS_PAYLOAD: usize = 64 * 1024;

fuzz_target!(|data: &[u8]| {
    // 1. HTTP/1.1 request parser and header helpers.
    let mut http_cur = Cursor::new(data);
    if let Ok((req, leftover)) = http::read_request_buffered(&mut http_cur) {
        let _ = req.header("Host");
        let _ = req.header("Upgrade");
        let _ = req.header("sec-websocket-key");
        let _ = req.is_ws_upgrade();
        let _ = req.accepts_gzip();

        // Feed any pipelined trailing bytes directly into the WebSocket frame decoder.
        if !leftover.is_empty() {
            let mut ws_cur = Cursor::new(leftover.as_slice());
            let _ = ws::read_frame_with_ping(&mut ws_cur, MAX_FUZZ_WS_PAYLOAD, |_| {});
        }
    }

    // 2. Direct RFC 6455 WebSocket frame decoder (including continuation reassembly and pings).
    let mut ws_cur = Cursor::new(data);
    if let Ok(Some(frame)) = ws::read_frame_with_ping(&mut ws_cur, MAX_FUZZ_WS_PAYLOAD, |_| {}) {
        let mut sink = Vec::new();
        let _ = ws::write_frame(&mut sink, frame.opcode, &frame.payload);
    }

    // 3. RFC 6455 Sec-WebSocket-Accept derivation.
    if let Ok(s) = std::str::from_utf8(data) {
        let _ = ws::accept_key(s);
    }
});
