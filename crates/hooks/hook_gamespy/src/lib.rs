//! GameSpy local LAN stand-in extracted from `peerparty_hook`.

#![forbid(unsafe_code)]
#![deny(missing_docs)]
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable)
)]

peerparty_hook_rt::baas_hook_prelude!(log);

mod gamespy;
pub use gamespy::{
    BUDDY_SOCK, NS, cert_names, crypto, gp, handle, is_host, ms, natneg, qr, redirect, wanted,
};

peerparty_hook_rt::baas_conformance_test!(crate::handle);
