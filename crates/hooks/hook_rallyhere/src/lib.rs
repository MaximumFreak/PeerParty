//! RallyHere HTTP, session, matchmaking, and config-harvest layer for PeerParty.

#![forbid(unsafe_code)]
#![deny(missing_docs)]
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable)
)]

peerparty_hook_rt::baas_hook_prelude!(log, sys, util);

pub(crate) use peerparty_hook_rt::host::{hub, modes};

/// Narrow EOS identity callback wired by the Tier 3 composition root.
pub struct EosHooks {
    /// Returns the EOS product user ID string for the given [`peerparty_core::PeerId`].
    pub product_user_id: fn(peerparty_core::PeerId) -> String,
}

static EOS_HOOKS: std::sync::OnceLock<EosHooks> = std::sync::OnceLock::new();

/// Registers the EOS identity callback from the Tier 3 composition root.
///
/// Only the first registration takes effect; subsequent calls are ignored with a warning log.
pub fn set_eos_hooks(hooks: EosHooks) {
    if EOS_HOOKS.set(hooks).is_err() {
        crate::log!(
            "warning: hook_rallyhere::set_eos_hooks called more than once; ignoring duplicate"
        );
    }
}

pub(crate) mod eos {
    use peerparty_core::PeerId;

    pub fn product_user_id(peer: PeerId) -> String {
        super::EOS_HOOKS
            .get()
            .map_or_else(|| peer.hex(), |h| (h.product_user_id)(peer))
    }
}

mod rallyhere;

pub use peerparty_hook_rt::host::https::server::Request;
pub use peerparty_hook_rt::host::set_host;
pub use rallyhere::{handle, is_host, redirect, wanted};

/// RallyHere config-harvesting helpers.
pub mod harvest {
    pub use crate::rallyhere::harvest::{MAX_BODY, active, observed, watches};
    #[cfg(feature = "test-util")]
    pub use crate::rallyhere::harvest::{Resource, TEST, filter};
}

/// RallyHere session namespace and browser helpers.
pub mod session {
    pub use crate::rallyhere::session::NS;
    #[cfg(feature = "test-util")]
    pub use crate::rallyhere::session::{browser_entry, render};
}

#[cfg(feature = "test-util")]
pub use crate::rallyhere::{config as rh_config, tests_support};

peerparty_hook_rt::baas_conformance_test!(crate::handle);
