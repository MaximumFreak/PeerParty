#![no_main]

use libfuzzer_sys::fuzz_target;
use peerparty_hook_photon::{enet, fusion, gp16, gp18, message, value, ws};

fuzz_target!(|data: &[u8]| {
    let _ = enet::parse(data);
    let mut r16 = value::Rd::new(data);
    let _ = gp16::read_value(&mut r16);
    let mut r18 = value::Rd::new(data);
    let _ = gp18::read_value(&mut r18);
    let _ = fusion::decode(data);
    let _ = message::parse_hello(data);
    let _ = ws::sort(data.to_vec(), message::Proto::V18, 0);
    let _ = ws::read_frame(&mut std::io::Cursor::new(data));
});
