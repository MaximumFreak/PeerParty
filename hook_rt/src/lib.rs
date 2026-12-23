//! Shared runtime infrastructure for PeerParty's injected hook crates:
//! configuration, logging, Windows/PE/detour/vtable plumbing, and small utilities.

#![deny(
    missing_docs,
    clippy::undocumented_unsafe_blocks,
    clippy::missing_safety_doc
)]

pub mod config;
#[cfg(any(test, feature = "test-util"))]
pub mod conformance;
pub mod host;
pub mod log;
pub mod sys;
pub mod util;
