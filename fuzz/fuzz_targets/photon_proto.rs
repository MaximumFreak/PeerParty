#![no_main]

use libfuzzer_sys::fuzz_target;
use peerparty_hook_photon::{enet, gp16, gp18, value};

fuzz_target!(|data: &[u8]| {
    let _ = enet::parse(data);
    let mut r16 = value::Rd::new(data);
    let _ = gp16::read_value(&mut r16);
    let mut r18 = value::Rd::new(data);
    let _ = gp18::read_value(&mut r18);
});
