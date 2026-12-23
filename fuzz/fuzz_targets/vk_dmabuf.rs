#![no_main]

use libfuzzer_sys::fuzz_target;
use peerparty_vk_proto::dmabuf::{
    DmabufMsg, vk_color_space_to_dxgi, vk_format_dxgi_and_bpp, vk_format_raw_unorm,
    vk_format_to_dxgi,
};

fuzz_target!(|data: &[u8]| {
    if let Some(msg) = DmabufMsg::decode(data) {
        let _ = msg.expected_fds();
        let re = msg.encode();
        assert_eq!(DmabufMsg::decode(&re), Some(msg));
    }
    if data.len() >= 4 {
        let fmt = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
        let _ = vk_format_raw_unorm(fmt);
        let _ = vk_format_to_dxgi(fmt);
        let _ = vk_format_dxgi_and_bpp(fmt);
        let _ = vk_color_space_to_dxgi(fmt);
    }
});
