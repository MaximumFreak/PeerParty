//! GalaxyID mapping and LAN rich presence helpers.

use std::sync::atomic::Ordering;

use peerparty_core::PeerId;

use super::{KEY_ID, KEY_RP, MAX_KNOWN_IDS, ME, S, fifo_insert, lan};
use crate::log;
use crate::net;

pub(super) fn lan_id(peer: PeerId) -> u64 {
    let bytes: [u8; 8] = peer
        .0
        .get(..8)
        .and_then(|s| s.try_into().ok())
        .unwrap_or([0; 8]);
    let v = u64::from_le_bytes(bytes) & 0x007F_FFFF_FFFF_FFFF;
    (2u64 << 56) | (1u64 << 55) | v
}

/// A LAN player's GalaxyID: its LAN one, made from its peer id. Ours for ourselves.
pub(super) fn galaxy_id(peer: PeerId) -> u64 {
    if lan().is_some_and(|l| l.me() == peer) {
        return my_id();
    }
    let told = lan()
        .and_then(|l| l.presence_value(peer, KEY_ID))
        .and_then(|v| v.parse::<u64>().ok());
    let id = id_of(peer, told);
    let mut st = crate::galaxy::lock_sdk(&S, "galaxy.s");
    let st = &mut *st;
    fifo_insert(&mut st.ids, &mut st.ids_order, id, peer, MAX_KNOWN_IDS);
    id
}

/// A player's GalaxyID, given the one it published (`KEY_ID`). Every copy publishes
/// the LAN id of its own peer id, so that's the only one taken: a published id is just
/// what the player says, and could be anyone's, the lobby owner's included.
pub(super) fn id_of(peer: PeerId, told: Option<u64>) -> u64 {
    let id = lan_id(peer);
    if told.is_some_and(|t| t != id) {
        log!(
            "galaxy: {peer} published GalaxyID {}, not its own; using {id}",
            told.unwrap_or_default()
        );
    }
    id
}

pub(super) fn peer_of(id: u64) -> Option<PeerId> {
    let lan = lan()?;
    if id != 0 && id == my_id() {
        return Some(lan.me());
    }
    if let Some(p) = crate::galaxy::lock_sdk(&S, "galaxy.s")
        .ids
        .get(&id)
        .copied()
    {
        return Some(p);
    }
    lan.peers()
        .into_iter()
        .map(|(p, _)| p)
        .find(|p| galaxy_id(*p) == id)
}

pub(super) fn my_id() -> u64 {
    let known = ME.load(Ordering::Relaxed);
    if known != 0 {
        return known;
    }
    let Some(lan) = lan() else { return 0 };
    let id = lan_id(lan.me());
    ME.store(id, Ordering::Relaxed);
    publish();
    id
}

pub(super) fn my_name() -> String {
    lan()
        .map(|l| l.name().to_string())
        .unwrap_or_else(|| "Player".into())
}

pub(super) fn friends_list() -> Vec<(PeerId, String)> {
    let mut v = lan().map(|l| l.peers()).unwrap_or_default();
    v.sort_by_key(|(id, _)| *id);
    v
}

pub(super) fn publish() {
    let me = ME.load(Ordering::Relaxed);
    let st = crate::galaxy::lock_sdk(&S, "galaxy.s");
    let mut kv = Vec::with_capacity(st.rich.len() + usize::from(me != 0));
    for (k, v) in &st.rich {
        let mut key = String::with_capacity(KEY_RP.len() + k.len());
        key.push_str(KEY_RP);
        key.push_str(k);
        kv.push((key, v.clone()));
    }
    drop(st);
    if me != 0 {
        kv.push((KEY_ID.into(), me.to_string()));
    }
    net::set_presence("galaxy", kv);
}

pub(super) fn presence_of(id: u64) -> Vec<(String, String)> {
    if id == 0 || id == my_id() {
        return crate::galaxy::lock_sdk(&S, "galaxy.s")
            .rich
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
    }
    let (Some(lan), Some(p)) = (lan(), peer_of(id)) else {
        return Vec::new();
    };
    lan.presence(p)
        .into_iter()
        .filter_map(|(mut k, v)| {
            if k.starts_with(KEY_RP) {
                k.drain(..KEY_RP.len());
                Some((k, v))
            } else {
                None
            }
        })
        .collect()
}

pub(super) fn presence_value_of(id: u64, key: &str) -> Option<String> {
    if id == 0 || id == my_id() {
        return crate::galaxy::lock_sdk(&S, "galaxy.s")
            .rich
            .get(key)
            .cloned();
    }
    let (Some(lan), Some(p)) = (lan(), peer_of(id)) else {
        return None;
    };
    lan.presence(p)
        .into_iter()
        .find_map(|(k, v)| (k.strip_prefix(KEY_RP) == Some(key)).then_some(v))
}

pub(super) fn presence_count_of(id: u64) -> usize {
    if id == 0 || id == my_id() {
        return crate::galaxy::lock_sdk(&S, "galaxy.s").rich.len();
    }
    let (Some(lan), Some(p)) = (lan(), peer_of(id)) else {
        return 0;
    };
    lan.presence(p)
        .into_iter()
        .filter(|(k, _)| k.starts_with(KEY_RP))
        .count()
}
