//! Gearbox SHiFT / Spark stand-in extracted from `peerparty_hook`.

mod shift;

pub use peerparty_hook_rt::{config, host, log, util};

pub use shift::{
    HOST_EXACT, HOST_SUFFIX, Subdomain, active, discovery, handle, is_host, redirect, session,
    subdomain_of, trace, wanted, whisper,
};

#[cfg(test)]
pub use shift::set_active;
