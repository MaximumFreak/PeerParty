//! Bethesda.net local LAN stand-in.
//!
//! Answers Bethesda.net HTTPS/HTTP REST endpoints (`*.bethesda.net`) for local
//! authentication, accounts, legal documents, presence, friends (backed by PeerParty
//! LAN peers), auxiliary non-commerce endpoints, and RFC 6455 notification WebSockets.
//! Commerce, entitlement, fulfillment, and wallet endpoints return `503` so ownership
//! and DLC checks remain with the store (`LEGAL.md`).

#![forbid(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable)
)]

peerparty_hook_rt::baas_hook_prelude!(log, sys, util);

pub(crate) mod auth;
mod bethesda;
#[path = "config.rs"]
pub mod sdk_config;
pub(crate) mod social;
pub mod ws;

pub use bethesda::{handle, redirect, wanted};

#[cfg(test)]
mod tests;

peerparty_hook_rt::baas_conformance_test!(crate::handle);
