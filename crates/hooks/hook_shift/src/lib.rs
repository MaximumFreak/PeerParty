//! Gearbox SHiFT / Spark stand-in extracted from `peerparty_hook`.

#![forbid(unsafe_code)]

mod shift;

pub use peerparty_hook_rt::{config, host, log, util};

pub use shift::{
    HOST_EXACT, HOST_EXACT_GBX, HOST_SUFFIX, HOST_SUFFIX_GBX, Subdomain, active, discovery, handle,
    is_host, redirect, session, subdomain_of, trace, wanted, whisper, xmpp,
};

#[cfg(test)]
pub use shift::set_active;

#[cfg(test)]
mod conformance_tests {
    #[test]
    fn baas_http_conformance() {
        peerparty_hook_rt::conformance::assert_baas_http_conformance(
            "conformance.example.test",
            crate::handle,
        );
    }
}
