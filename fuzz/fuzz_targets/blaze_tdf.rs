#![no_main]

use libfuzzer_sys::fuzz_target;
use peerparty_hook_blaze::tdf;

fuzz_target!(|data: &[u8]| {
    let _ = tdf::decode_fields(data);
    let mut pos = 0;
    let _ = tdf::decode_varint(data, &mut pos);
});
