//! RallyHere HTTP, session, matchmaking, and config-harvest layer for PeerParty.

#![forbid(unsafe_code)]
#![deny(missing_docs)]
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable)
)]

peerparty_hook_rt::baas_hook_prelude!(log, sys, util);

pub(crate) use peerparty_hook_rt::host::{hub, modes};

mod rallyhere;

pub use peerparty_hook_rt::host::https::server::Request;
pub use peerparty_hook_rt::host::{HostServices as RallyHereHost, set_host};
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
