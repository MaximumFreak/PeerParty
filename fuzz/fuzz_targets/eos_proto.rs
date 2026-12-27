#![no_main]

use libfuzzer_sys::fuzz_target;
use peerparty_core::PeerId;
use peerparty_hook_eos::{
    is_custom_invite, is_request_response, is_request_to_join, product_user_id,
};

fuzz_target!(|data: &[u8]| {
    if let Ok(s) = std::str::from_utf8(data) {
        let _ = is_custom_invite(s);
        let _ = is_request_to_join(s);
        let _ = is_request_response(s);
    }
    if let Some(chunk) = data.get(..16) {
        let mut id = [0u8; 16];
        id.copy_from_slice(chunk);
        let _ = product_user_id(PeerId(id));
    }
});
