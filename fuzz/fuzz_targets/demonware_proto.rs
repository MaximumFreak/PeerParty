#![no_main]

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use libfuzzer_sys::fuzz_target;
use peerparty_hook_demonware::{Request, auth, crypto, is_host, lobby, stun};

fuzz_target!(|data: &[u8]| {
    let from = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 3074);
    let server = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(127, 80, 1, 2)), 3074);
    let _ = stun::answer(data, from, server);
    let _ = auth::read_app_ticket(data);
    let _ = lobby::session_key_in(data);

    if data.len() >= 32 {
        let mut key = [0u8; 16];
        let mut iv = [0u8; 16];
        key.copy_from_slice(&data[..16]);
        iv.copy_from_slice(&data[16..32]);
        let _ = crypto::cbc_decrypt(&key, &iv, &data[32..]);
        let _ = crypto::hmac_sha1(&key, &data[32..]);
        let _ = crypto::derive(&data[..24], &data[24..]);
    }

    if let Ok(s) = std::str::from_utf8(data) {
        let _ = is_host(s);
        let (method, rest) = s.split_once(' ').unwrap_or(("POST", s));
        let (path, body) = rest.split_once('\n').unwrap_or((rest, ""));
        let req = Request {
            method: method.to_string(),
            path: path.to_string(),
            headers: vec![(
                "Host".to_string(),
                "title-pc-auth3.prod.demonware.net".to_string(),
            )],
            body: body.as_bytes().to_vec(),
        };
        let _ = auth::handle(&req);
    }
});
