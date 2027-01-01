//! Shared runtime infrastructure for PeerParty's injected hook crates:
//! configuration, logging, Windows/PE/detour/vtable plumbing, and small utilities.

#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable)
)]

pub mod config;
#[cfg(any(test, feature = "test-util"))]
pub mod conformance;
pub mod host;
pub mod log;
pub mod sys;
pub mod util;

/// Marks a test as skipped when an optional external resource is unavailable, or panics
/// when `PPTEST_REQUIRE=1`.
#[doc(hidden)]
#[cfg_attr(
    not(test),
    expect(
        clippy::panic,
        reason = "test-skip helper intentionally panics when PPTEST_REQUIRE=1"
    )
)]
pub fn skip_test(why: &str) {
    if std::env::var("PPTEST_REQUIRE").is_ok_and(|v| v == "1") {
        panic!("required but skipped: {why}");
    }
    eprintln!("skipped: {why}");
}

/// Defines the standard crate-internal runtime prelude (`net`, `config`, `https`,
/// and any requested `peerparty_hook_rt` re-exports) shared by BaaS hook crates.
#[macro_export]
macro_rules! baas_hook_prelude {
    ($($item:ident),* $(,)?) => {
        pub(crate) use $crate::host::net;
        $(pub(crate) use $crate::$item;)*

        pub(crate) mod config {
            pub use $crate::config::{
                HookConfig, LoggingConfig, NetworkConfig, ProcessConfig, SavesConfig, SdkConfig,
                SplitScreenConfig, hooks, screen_on, settings,
            };
            pub use $crate::host::modes;
        }

        pub(crate) mod https {
            pub use $crate::host::https::server::{HttpResponse, Request};
            pub use $crate::host::https::{
                client, learn, schannel_active, schannel_host, server, serving, spawn_accept_loop,
                spawn_auto_listener, tls,
            };
        }
    };
}

/// Defines a `#[cfg(test)] mod conformance_tests` module running
/// `peerparty_hook_rt::conformance::assert_baas_http_conformance` against `$handler`.
#[macro_export]
macro_rules! baas_conformance_test {
    ($handler:path) => {
        #[cfg(test)]
        mod conformance_tests {
            #[test]
            fn baas_http_conformance() {
                $crate::conformance::assert_baas_http_conformance(
                    "conformance.example.test",
                    $handler,
                );
            }
        }
    };
}
