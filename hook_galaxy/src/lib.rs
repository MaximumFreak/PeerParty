//! GOG Galaxy SDK interception, matchmaking, friends, P2P networking, and storage layer for PeerParty.

#[allow(unused_imports)]
pub(crate) use peerparty_hook_rt::{config, log, log_gap, log_throttled, sys, util};

mod host;
pub(crate) use host::{invite, ipc, net, overlay, saves};

#[cfg(test)]
pub(crate) fn skip(why: &str) {
    if std::env::var("PPTEST_REQUIRE").is_ok_and(|v| v == "1") {
        panic!("required but skipped: {why}");
    }
    eprintln!("skipped: {why}");
}

mod galaxy;

pub use galaxy::{NS, attach, my_connect, overlay_changed, takes_joins};
pub use host::{GalaxyHost, InviteDecision, set_host};
