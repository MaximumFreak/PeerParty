#![no_main]

use libfuzzer_sys::fuzz_target;
use peerparty_hook_braincloud::{auth, lobbies, sdk_config, social, ws};

fuzz_target!(|data: &[u8]| {
    lobbies::on_lan_signal(peerparty_core::PeerId([1; 16]), data);
    social::on_lan_chat_packet(peerparty_core::PeerId([1; 16]), data);

    if let Ok(s) = std::str::from_utf8(data) {
        let _ = peerparty_hook_rt::util::http::percent_decode(s);
        let _ = auth::is_refused_http_path(s);
        let _ = auth::is_refused_service_op(s, "GET_SALES_INVENTORY");
        let _ = auth::truncate_utf8(s, 32);
        let _ = sdk_config::parse_config_hosts(s);
        let _ = sdk_config::sanitize_pattern(s);
        let _ = sdk_config::normalize_host(s);
        let _ = sdk_config::matches_pattern("api.braincloudservers.com", s);
        let _ = ws::handle_rtt_text_frame(s);
    }
});
