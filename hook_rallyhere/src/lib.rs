//! RallyHere HTTP, session, matchmaking, and config-harvest layer for PeerParty.

#![forbid(unsafe_code)]

pub(crate) use peerparty_hook_rt::{config, log, sys, util};

pub(crate) use peerparty_hook_rt::host::{https, hub, modes, net};

/// Cross-SDK bridge wired by `peerparty_hook` for EOS product user ID lookups.
#[derive(Clone, Copy)]
pub struct EosBridge {
    pub product_user_id: fn(peerparty_core::PeerId) -> String,
}

pub(crate) mod eos {
    use peerparty_core::PeerId;

    pub fn product_user_id(peer: PeerId) -> String {
        peerparty_hook_rt::host::bridge::<super::EosBridge>()
            .map_or_else(|| peer.hex(), |b| (b.product_user_id)(peer))
    }
}

mod rallyhere;

pub use peerparty_hook_rt::host::https::server::Request;
pub use peerparty_hook_rt::host::{HostServices as RallyHereHost, set_host};
pub use rallyhere::{handle, is_host, redirect, wanted};

pub mod harvest {
    pub use crate::rallyhere::harvest::{MAX_BODY, active, observed, watches};
    #[cfg(feature = "test-util")]
    pub use crate::rallyhere::harvest::{Resource, TEST, filter};
}

pub mod session {
    pub use crate::rallyhere::session::NS;
    #[cfg(feature = "test-util")]
    pub use crate::rallyhere::session::{browser_entry, render};
}

#[cfg(feature = "test-util")]
pub use crate::rallyhere::{config as rh_config, tests_support};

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
