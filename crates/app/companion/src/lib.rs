//! PeerParty Companion Screen: ultra-low-latency virtual Display 2 streaming to any
//! tablet, phone, laptop, or smart TV browser on LAN or USB-C.
//!
//! Combines VR wireless streaming techniques (latest-frame-only pacing, AIMD + queueing
//! delay Adaptive Bitrate, rolling intra-refresh, instant PLI recovery, NTP glass-to-glass
//! telemetry) with a zero-install WebGPU + WebCodecs + FidelityFX CAS PWA client,
//! single-port HTTP/HTTPS (RFC 8446 TLS 1.3) auto-multiplexing, and bidirectional
//! Gamepad / Touch / Keyboard / Mouse input routing back into `InputHub`.

#![deny(
    clippy::undocumented_unsafe_blocks,
    clippy::missing_safety_doc,
    missing_docs
)]
#![cfg_attr(not(test), deny(clippy::indexing_slicing))]

pub mod abr;
pub mod capture;
pub mod config;
pub mod encoder;
pub mod http;
pub mod input;
pub mod net;
pub mod protocol;
pub mod server;
pub mod tls;
pub mod web;
pub mod ws;

pub use capture::CompanionSource;
pub use config::{
    ActiveCodec, CompanionConfig, CompanionStatus, CompanionTelemetry, DEFAULT_PORT, QualityPreset,
    clamp_companion_viewport,
};
pub use input::{CompanionInputSnapshot, CompanionInputState, RumbleCommand, merge_into_snapshot};
pub use server::{CompanionEvent, CompanionServer};
