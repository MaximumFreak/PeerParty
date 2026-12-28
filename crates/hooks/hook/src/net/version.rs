//! PeerParty version logging, game build fingerprinting, and compatibility comparisons.

use std::collections::VecDeque;

use peerparty_core::Lan;

use crate::log;

use super::{STATE, is_server_peer, lan_if_started};

/// The presence key carrying each copy's game build (`build_id`).
pub const BUILD_KEY: &str = "peerparty:build";

/// The presence key carrying each copy's PeerParty version (`version`). Only logged:
/// the wire protocol's own version (the handshake) decides who can talk.
pub const VERSION_KEY: &str = "peerparty:version";

/// Which PeerParty this is: the launcher's version and commit (`PEERPARTY_VERSION`,
/// which it sets for the game), else the hook's package version.
pub fn version() -> String {
    crate::config::HookConfig::global()
        .process
        .version
        .clone()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string())
}

/// Whether `peer` runs this PeerParty version or newer (what it says in its presence;
/// one that says none is older): messages older copies would take for something else go
/// only to newer ones.
pub fn peer_at_least(lan: &Lan, peer: peerparty_core::PeerId, at_least: (u32, u32, u32)) -> bool {
    let theirs = lan.presence_value(peer, VERSION_KEY);
    theirs
        .as_deref()
        .and_then(version_numbers)
        .is_some_and(|v| v >= at_least)
}

/// The numbers a version string starts with ("0.4.7 (abc1234)" is 0, 4, 7).
pub(super) fn version_numbers(v: &str) -> Option<(u32, u32, u32)> {
    let head = v
        .trim()
        .split(|c: char| !(c.is_ascii_digit() || c == '.'))
        .next()?;
    let mut n = head.split('.').map(|p| p.parse::<u32>().ok());
    Some((n.next()??, n.next()??, n.next().flatten().unwrap_or(0)))
}

/// Logs whether a peer runs the same PeerParty as us, so a log shows mismatched copies:
/// when it first says, and the few times it says something else (a version doesn't
/// change while a copy runs; a peer that keeps changing it gets no more lines).
pub(super) fn check_version(lan: &Lan, peer: peerparty_core::PeerId) {
    let theirs = lan.presence_value(peer, VERSION_KEY);
    let here = peer != lan.me() && lan.has_peer(peer);
    if !says_version(here, theirs.as_deref()) {
        return;
    }
    if !note_version(&mut crate::sys::lock(&STATE.seen_versions), peer, &theirs) {
        return;
    }
    let mine = version();
    match theirs {
        Some(t) if t == mine => log!("lan: {peer} runs the same peerparty ({t})"),
        Some(t) => log!("lan: {peer} runs a different peerparty: {t} (this copy: {mine})"),
        None => {
            log!("lan: {peer} doesn't say its peerparty version (older than this copy: {mine})");
        }
    }
}

/// What a peer last said its version was, and how many different things it has said.
pub(super) struct Said {
    pub(super) peer: peerparty_core::PeerId,
    version: Option<String>,
    times: u32,
}

/// Versions logged per peer, and peers remembered (the oldest are forgotten).
pub(super) const VERSION_LINES: u32 = 4;
pub(super) const VERSION_PEERS: usize = 1024;

/// Records what `peer` says its version is. Whether to log it: it's new for that peer,
/// and the peer hasn't used up its lines.
pub(super) fn note_version(
    seen: &mut VecDeque<Said>,
    peer: peerparty_core::PeerId,
    theirs: &Option<String>,
) -> bool {
    if let Some(s) = seen.iter_mut().find(|s| s.peer == peer) {
        if s.version == *theirs {
            return false;
        }
        s.version = theirs.clone();
        s.times = s.times.saturating_add(1);
        return s.times <= VERSION_LINES;
    }
    if seen.len() >= VERSION_PEERS {
        seen.pop_front();
    }
    seen.push_back(Said {
        peer,
        version: theirs.clone(),
        times: 1,
    });
    true
}

/// Whether a presence change tells us anything about a peer's version. A peer that left
/// has its presence cleared (a `PresenceChanged` comes just before `PeerLeft`), which
/// isn't the peer saying no version: only one still connected can be "older".
pub(super) fn says_version(connected: bool, theirs: Option<&str>) -> bool {
    connected || theirs.is_some()
}

/// A fingerprint of the game's version: the sizes of the files that change between
/// versions (the exe, and for Unity games GameAssembly.dll / Assembly-CSharp.dll, whose
/// player exe never changes). Sizes, not dates, so copies of one install agree.
pub fn build_id() -> String {
    let Ok(exe) = std::env::current_exe() else {
        return String::new();
    };
    let dir = exe
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_default();
    let stem = exe
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let files = [
        exe.clone(),
        dir.join("GameAssembly.dll"),
        dir.join(format!("{stem}_Data"))
            .join("Managed")
            .join("Assembly-CSharp.dll"),
    ];
    let mut h = peerparty_core::hash::Fnv1a64::new();
    for f in files {
        let len = std::fs::metadata(&f).map(|m| m.len()).unwrap_or(0);
        h.write_bytes(&len.to_le_bytes());
    }
    format!("{:016x}", h.finish_u64())
}

/// Whether a peer runs the same game build (unknown counts as the same: an older
/// PeerParty doesn't say). A dedicated server and its clients are different programs,
/// so their builds are never compared.
pub fn same_build(peer: peerparty_core::PeerId) -> bool {
    let Some(lan) = lan_if_started() else {
        return true;
    };
    if lan.server() || is_server_peer(peer) {
        return true;
    }
    let theirs = lan.presence_value(peer, BUILD_KEY);
    let mine = crate::sys::lock(&STATE.presence)
        .get("build")
        .and_then(|v| v.first().map(|(_, b)| b.clone()));
    match (theirs, mine) {
        (Some(t), Some(m)) => t == m,
        _ => true,
    }
}
