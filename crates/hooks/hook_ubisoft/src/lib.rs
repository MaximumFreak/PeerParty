//! Ubisoft Connect, Quazal, and Storm local LAN stand-in extracted from `peerparty_hook`.

#![forbid(unsafe_code)]

peerparty_hook_rt::baas_hook_prelude!(log, util);

mod ubisoft;
pub use ubisoft::agora::is_our_certificate;
pub use ubisoft::{NS, cert_names, handle, is_host, prudp, quazal, redirect, rmc, storm, wanted};

peerparty_hook_rt::baas_conformance_test!(crate::handle);
