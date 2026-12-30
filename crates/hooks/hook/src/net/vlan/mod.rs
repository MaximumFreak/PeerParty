//! Per-instance virtual LAN isolation for multi-instance and split-screen play.
//!
//! When several copies of a game run on one PC, built-in LAN multiplayer breaks in four
//! ways: (1) every copy shares one IP address, so games that key peers by IP collide past
//! two players; (2) fixed LAN UDP/TCP ports collide (`WSAEADDRINUSE`) or steal packets
//! under `SO_REUSEADDR`; (3) hardcoded loopback bridges (`127.0.x.y`, `127.3.x.y`)
//! collide across copies; and (4) adapter queries return identical IP and MAC addresses.
//!
//! This layer gives each local player slot a synthetic RFC1918 virtual LAN identity in
//! `10.240.0.0/12` (mask `255.240.0.0`, broadcast `10.255.255.255`) derived from its
//! PeerParty `PeerId`, backed 1:1 in the Windows kernel by a real loopback address
//! `127.100.0.<slot+1>` (zero admin rights, zero drivers, kernel-to-kernel speed).
//! Explicit loopback binds (`127.0..15.x.y`) are namespaced per slot into `127.0..63.x.y`
//! (and `127.128..175.x.y` for slots 4..15), keeping `127.80..95.x.y` (PeerParty's HTTPS
//! server) and `127.100.0.x` (virtual LAN backing) completely separate.
//!
//! Unbound TCP/UDP sockets to external servers stay completely untouched, TCP
//! `bind(0.0.0.0:0)` is deferred until `connect`/`ConnectEx`/`listen` so external
//! `ConnectEx` never breaks, and bound UDP sockets reaching external hosts transparently
//! use a lazy companion external socket. Active only when `PEERPARTY_MULTI_INSTANCE` is
//! set and not skipped (`PEERPARTY_SKIP=vlan`), including in Official Servers mode.

mod board;
mod caller;
mod ext_udp;
mod hooks;
mod init;
mod routing;
mod state;
#[cfg(test)]
mod tests;

pub(crate) use caller::{caller_is_peerparty, register_in_loader};
pub use hooks::{attach_iphlpapi, attach_winsock};
pub use init::init;
pub use routing::{
    ConnectAction, UdpSendAction, fix_interface_list, local_dns_ip, plan_udp_send, rewrite_connect,
    rewrite_inbound_addr, rewrite_local_addr,
};
pub(crate) use state::slot_of_backing;
pub use state::{
    ExtUdp, active, bypassed, enabled, enter_game_caller, is_tracked_socket, lan_wanted,
    leave_game_caller, note_dns_ips, note_own_socket, note_socket_owner, overlapped_sink_addr,
    own_socket_cached,
};
#[cfg(test)]
pub(crate) use state::{clear_own_socket, is_own_socket};

use std::net::Ipv4Addr;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use peerparty_core::PeerId;
use peerparty_core::fwd::{self, Forwarder};

use board::{unregister_from_board, with_snapshot};
use state::{RUNTIME, State};

/// This slot's virtual LAN IPv4 (`10.240.0.0/12`), when virtual LAN isolation is active.
pub fn own_virtual_ip() -> Option<Ipv4Addr> {
    state::state().map(|st| st.virtual_ip)
}

/// This slot's `(slot, peer_id, virtual_ip)`, when virtual LAN isolation is active.
pub fn own_slot_info() -> Option<(u32, PeerId, Ipv4Addr)> {
    state::state().map(|st| (st.slot, st.peer_id, st.virtual_ip))
}

/// Other live local player slots on the shared-memory virtual LAN board (`(slot, peer_id,
/// virtual_ip)`), sorted by slot. Works even when PeerParty's mesh isn't started (e.g.
/// Official Servers split-screen mode).
pub fn local_peers_snapshot() -> Vec<(u32, PeerId, Ipv4Addr)> {
    let Some(st) = state::state() else {
        return Vec::new();
    };
    let mut out: Vec<(u32, PeerId, Ipv4Addr)> = with_snapshot(st, false, |snap| {
        snap.iter()
            .filter(|e| e.slot != st.slot as usize)
            .map(|e| (e.slot as u32, e.peer_id, e.virtual_ip))
            .collect()
    });
    out.sort_by_key(|(slot, _, _)| *slot);
    out
}

fn peer_for_vlan_ip_in(st: &State, ip: Ipv4Addr) -> Option<PeerId> {
    if !fwd::is_vlan_ip(ip) {
        return None;
    }
    if ip == st.virtual_ip {
        return Some(st.peer_id);
    }
    with_snapshot(st, false, |snap| {
        snap.iter().find(|e| e.virtual_ip == ip).map(|e| e.peer_id)
    })
    .or_else(|| {
        with_snapshot(st, true, |snap| {
            snap.iter().find(|e| e.virtual_ip == ip).map(|e| e.peer_id)
        })
    })
}

/// Resolves a local virtual LAN IP (`10.240.0.0/12`) to its slot's `PeerId`.
pub fn peer_for_vlan_ip(ip: Ipv4Addr) -> Option<PeerId> {
    peer_for_vlan_ip_in(state::state()?, ip)
}

fn vlan_ip_for_peer_in(st: &State, peer: PeerId) -> Option<Ipv4Addr> {
    if peer == st.peer_id {
        return Some(st.virtual_ip);
    }
    with_snapshot(st, false, |snap| {
        snap.iter()
            .find(|e| e.peer_id == peer)
            .map(|e| e.virtual_ip)
    })
    .or_else(|| {
        with_snapshot(st, true, |snap| {
            snap.iter()
                .find(|e| e.peer_id == peer)
                .map(|e| e.virtual_ip)
        })
    })
}

/// Resolves a local slot's `PeerId` to its virtual LAN IP (`10.240.0.0/12`).
pub fn vlan_ip_for_peer(peer: PeerId) -> Option<Ipv4Addr> {
    vlan_ip_for_peer_in(state::state()?, peer)
}

/// Resolves another local split-screen slot's kernel backing IP (`127.100.0.<slot+1>`)
/// to its `PeerId` (returns `None` for our own slot or non-backing addresses).
pub fn other_slot_peer_for_backing(ip: std::net::IpAddr) -> Option<PeerId> {
    let v4 = match ip {
        std::net::IpAddr::V4(v4) => v4,
        std::net::IpAddr::V6(v6) => v6.to_ipv4_mapped()?,
    };
    let slot = slot_of_backing(v4)?;
    let st = state::state()?;
    if slot == st.slot as usize {
        return None;
    }
    with_snapshot(st, false, |snap| {
        snap.iter().find(|e| e.slot == slot).map(|e| e.peer_id)
    })
    .or_else(|| {
        with_snapshot(st, true, |snap| {
            snap.iter().find(|e| e.slot == slot).map(|e| e.peer_id)
        })
    })
}

pub fn on_exit() {
    let Some(Some(st)) = RUNTIME.state.get() else {
        return;
    };
    if let Some(b) = &st.board {
        unregister_from_board(b, st.slot as usize);
    }
    let exts: Vec<Arc<ExtUdp>> = crate::sys::lock(&RUNTIME.ext_udp)
        .drain()
        .map(|(_, e)| e)
        .collect();
    for e in exts {
        e.dead.store(true, Ordering::Relaxed);
    }
}

/// Syncs `Forwarder` with virtual LAN mode and the current set of same-PC slot `PeerId`s
/// so `Forwarder` presents remote peers in `10.240.0.0/12` and skips duplicate broadcasts
/// to local slots.
pub fn sync_forwarder(f: &Arc<Forwarder>) {
    let Some(Some(st)) = RUNTIME.state.get() else {
        return;
    };
    if !f.vlan_mode() {
        f.set_vlan_mode(true);
    }
    let now_ms = RUNTIME
        .start_time
        .get_or_init(Instant::now)
        .elapsed()
        .as_millis() as u64;
    let prev = RUNTIME.last_fwd_sync_ms.load(Ordering::Relaxed);
    if now_ms.saturating_sub(prev) < 500 && prev != 0 {
        return;
    }
    RUNTIME.last_fwd_sync_ms.store(now_ms, Ordering::Relaxed);
    let locals: Vec<PeerId> =
        with_snapshot(st, false, |snap| snap.iter().map(|s| s.peer_id).collect());
    f.set_local_peers(&locals);
}
