#![no_main]

#[path = "../common.rs"]
mod common;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use libfuzzer_sys::fuzz_target;
use peerparty_hook_demonware::{auth, crypto, is_host, lobby, stun};

fuzz_target!(|data: &[u8]| {
    let from = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 3074);
    let server = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(127, 80, 1, 2)), 3074);
    let _ = stun::answer(data, from, server);
    let _ = auth::read_app_ticket(data);
    let _ = lobby::session_key_in(data);

    if let Some((key_iv, tail)) = data.split_at_checked(32)
        && let Some((key_slice, iv_slice)) = key_iv.split_at_checked(16)
    {
        let mut key = [0u8; 16];
        let mut iv = [0u8; 16];
        key.copy_from_slice(key_slice);
        iv.copy_from_slice(iv_slice);
        let _ = crypto::cbc_decrypt(&key, &iv, tail);
        let _ = crypto::hmac_sha1(&key, tail);
        // Kept as split_at_checked to satisfy -D clippy::indexing_slicing (LLVM elides the check).
        if let Some((derive_a, derive_b)) = data.split_at_checked(24) {
            let _ = crypto::derive(derive_a, derive_b);
        }
    }

    if let Ok(s) = std::str::from_utf8(data) {
        let _ = is_host(s);
        let req = common::http_request(s, "POST", "title-pc-auth3.prod.demonware.net");
        let _ = auth::handle(&req);
    }
});
