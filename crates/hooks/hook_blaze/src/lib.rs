//! EA Blaze / DirtySDK local LAN stand-in extracted from `peerparty_hook`.

#![forbid(unsafe_code)]
#![deny(missing_docs)]
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable)
)]

peerparty_hook_rt::baas_hook_prelude!(log, log_throttled);

mod blaze;
pub use blaze::{MSG_SOCK, NS, cert_names, frame, handle, is_host, qos, redirect, tdf, wanted};

peerparty_hook_rt::baas_conformance_test!(crate::handle);
