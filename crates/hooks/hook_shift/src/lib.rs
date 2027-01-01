//! Gearbox SHiFT / Spark stand-in extracted from `peerparty_hook`.

#![forbid(unsafe_code)]
#![deny(missing_docs)]
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable)
)]

mod shift;

pub use peerparty_hook_rt::{config, host, log, util};

pub use shift::{
    HOST_EXACT, HOST_EXACT_GBX, HOST_SUFFIX, HOST_SUFFIX_GBX, Subdomain, active, discovery, handle,
    is_host, redirect, session, subdomain_of, trace, wanted, whisper, xmpp,
};

#[cfg(test)]
pub use shift::set_active;

peerparty_hook_rt::baas_conformance_test!(crate::handle);
