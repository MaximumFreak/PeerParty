//! Ubisoft Connect, Quazal, and Storm local LAN stand-in extracted from `peerparty_hook`.

#![forbid(unsafe_code)]
#![deny(missing_docs)]
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable)
)]

peerparty_hook_rt::baas_hook_prelude!(log, util);

mod ubisoft;
pub use ubisoft::agora::is_our_certificate;
pub use ubisoft::{
    NS, cert_names, handle, invites, is_host, prudp, quazal, redirect, rmc, storm, wanted,
};

/// Exercises the classic Quazal RC4 + zlib payload unwrap helper (for fuzz testing).
#[doc(hidden)]
pub fn fuzz_quazal_classic_unwrap(data: &[u8]) {
    let _ = ubisoft::quazal::classic::unwrap(data);
}

/// Exercises the Agora bit-buffer reader and value decoder (for fuzz testing).
#[doc(hidden)]
pub fn fuzz_agora_bits(data: &[u8]) {
    if let Some(mut r) = ubisoft::agora::bits::Reader::new(data) {
        let _ = r.values();
    }
    if let Ok(s) = std::str::from_utf8(data) {
        let _ = ubisoft::agora::bits::Value::decode(s);
    }
}

/// Exercises the readers of the matches other players share (for fuzz testing).
#[doc(hidden)]
pub fn fuzz_shared_matches(data: &[u8]) {
    let text = String::from_utf8_lossy(data);
    ubisoft::quazal::classic::matches::fuzz_decode(&text);
    ubisoft::agora::sessions::fuzz_decode(&text);
}

peerparty_hook_rt::baas_conformance_test!(crate::handle);
