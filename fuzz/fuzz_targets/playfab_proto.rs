#![no_main]

use libfuzzer_sys::fuzz_target;
use peerparty_hook_playfab::{api, is_host};
use peerparty_hook_rt::host::https::server::Request;

fuzz_target!(|data: &[u8]| {
    if let Ok(s) = std::str::from_utf8(data) {
        let _ = is_host(s);
        let (head, body) = s.split_once('\n').unwrap_or((s, ""));
        let mut parts = head.split_whitespace();
        let (method, host, path) = match (parts.next(), parts.next(), parts.next()) {
            (Some(m), Some(h), Some(p)) => (m, h, p),
            (Some(m), Some(p), None) => (m, "title.playfabapi.com", p),
            (Some(only), None, None) => ("POST", only, "/"),
            _ => ("POST", "title.playfabapi.com", "/"),
        };
        let _ = is_host(host);
        let req = Request {
            method: method.to_string(),
            path: path.to_string(),
            headers: vec![("Host".to_string(), host.to_string())],
            body: body.as_bytes().to_vec(),
        };
        let _ = api::handle(&req);
    }
});
