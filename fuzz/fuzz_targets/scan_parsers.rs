#![no_main]

use std::path::Path;

use libfuzzer_sys::fuzz_target;
use peerparty_scan::{lnk, xml_config};
use peerparty_sys::pe_icon;

fuzz_target!(|data: &[u8]| {
    pe_icon::fuzz_pe_icon(data);
    if let Ok(s) = std::str::from_utf8(data) {
        let _ = xml_config::executables(s);
        let _ = xml_config::main_program(s);
        let _ = xml_config::tags(s, "Executable");
        let _ = xml_config::attr(s, "Name");
        let _ = lnk::norm_path(Path::new(s));
    }
});
