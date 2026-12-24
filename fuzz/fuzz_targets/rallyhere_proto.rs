#![no_main]

use libfuzzer_sys::fuzz_target;
use peerparty_hook_rallyhere::{Request, handle, is_host};

fuzz_target!(|data: &[u8]| {
    if let Ok(s) = std::str::from_utf8(data) {
        let _ = is_host(s);
        let (method, rest) = s.split_once(' ').unwrap_or(("GET", s));
        let (path, body) = rest.split_once('\n').unwrap_or((rest, ""));
        let req = Request {
            method: method.to_string(),
            path: path.to_string(),
            headers: vec![("Host".to_string(), "rallyhere.example.test".to_string())],
            body: body.as_bytes().to_vec(),
        };
        let _ = handle(&req);
    }
});
