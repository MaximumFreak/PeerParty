//! PROS / Hydra local LAN stand-in extracted from `peerparty_hook`.

#![forbid(unsafe_code)]
#![deny(missing_docs)]
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable)
)]

peerparty_hook_rt::baas_hook_prelude!(log, sys, util);

mod pros;
pub use pros::{
    CHAT_SOCK, INVITE_SOCK, PARTY_NS, SESSION_NS, SIG_SOCK, active, cert_names,
    config as sdk_config, handle, push_ws, redirect, wanted,
};

/// Exercises the PROS / Hydra Protobuf and gRPC framing parsers (for fuzz testing).
#[doc(hidden)]
pub fn fuzz_pb(data: &[u8]) {
    let payload = pros::pb::grpc_unframe(data).unwrap_or(data);
    let _ = pros::pb::ServiceVersion::decode(payload);
    let _ = pros::pb::ServiceIdentity::decode(payload);
    let _ = pros::pb::decode_title_id(payload);
    let mut r = pros::pb::PbReader::new(payload);
    let mut steps = 0usize;
    while steps < 64
        && let Some((_, wire)) = r.next_tag()
        && r.skip(wire).is_some()
    {
        steps += 1;
    }
}

#[cfg(test)]
mod adversarial_tests;

peerparty_hook_rt::baas_conformance_test!(crate::handle);
