//! LootLocker Game API local LAN stand-in extracted from `peerparty_hook`.

#![forbid(unsafe_code)]
#![deny(missing_docs)]
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable)
)]

peerparty_hook_rt::baas_hook_prelude!(sys, util);

mod lootlocker;
pub use lootlocker::{auth, cert_names, config as sdk_config, handle, redirect, wanted};

peerparty_hook_rt::baas_conformance_test!(crate::handle);
