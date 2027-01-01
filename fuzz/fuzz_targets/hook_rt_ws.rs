#![no_main]

use std::io::Cursor;

use libfuzzer_sys::fuzz_target;
use peerparty_hook_rt::util::ws;

fuzz_target!(|data: &[u8]| {
    if let Some((fin, opcode, payload, used)) = ws::parse_frame(data) {
        let _ = (fin, used);
        if opcode <= 0x0f {
            let re = ws::frame(opcode, &payload);
            let parsed = ws::parse_frame(&re);
            assert_eq!(parsed, Some((true, opcode, payload, re.len())));
        }
    }
    let mut cursor = Cursor::new(data);
    let _ = ws::read_frame(&mut cursor, 64 * 1024);
    if let Ok(s) = std::str::from_utf8(data) {
        let _ = ws::accept_key(s);
    }
});
