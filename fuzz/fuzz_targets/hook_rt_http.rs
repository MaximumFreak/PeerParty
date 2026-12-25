#![no_main]

use libfuzzer_sys::fuzz_target;
use peerparty_hook_rt::util::http;

fuzz_target!(|data: &[u8]| {
    let mut dechunk = http::Dechunk::new(64 * 1024);
    let mut buf = data.to_vec();
    let _ = dechunk.feed(&mut buf);
    let _ = dechunk.body();

    // Also exercise incremental byte-by-byte feeding on small inputs.
    if data.len() <= 256 {
        let mut inc = http::Dechunk::new(64 * 1024);
        let mut stream = Vec::with_capacity(data.len());
        for &b in data {
            stream.push(b);
            if inc.feed(&mut stream).is_err() {
                break;
            }
        }
    }

    let _ = http::find(data, b"\r\n\r\n");

    if let Ok(s) = std::str::from_utf8(data) {
        let _ = http::percent_decode(s);
        let _ = http::url_decode(s);
        let _ = http::parse_form(s);
        let (_path, pairs) = http::split_path_query(s);
        let _ = http::query_one(&pairs, "ids");
        let _ = http::query_one_ignore_case(&pairs, "username");
        let _ = http::query_all(&pairs, "ids");
    }
});
