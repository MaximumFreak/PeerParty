#![no_main]

use libfuzzer_sys::fuzz_target;
use peerparty_hook_pros::fuzz_pb;

fuzz_target!(|data: &[u8]| {
    fuzz_pb(data);
});
