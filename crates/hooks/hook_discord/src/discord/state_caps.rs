//! FIFO insertion-order tracking and capacity bounds for Discord Game SDK state maps.

use std::collections::{BTreeMap, HashSet, VecDeque};

use peerparty_core::PeerId;

use super::abi::{DiscordLobbyId, DiscordNetworkPeerId, DiscordUserId};
use super::state::{LocalLobby, PendingJoin, PendingSearch, State};
use crate::util::baas::bounded_fifo_insert;

pub(crate) const MAX_PENDING_INVITES: usize = 256;
pub(crate) const MAX_LOBBIES: usize = 256;
pub(crate) const MAX_PENDING_JOINS: usize = 128;
pub(crate) const MAX_PENDING_SEARCHES: usize = 64;
pub(crate) const MAX_CHANNELS: usize = 512;
pub(crate) const MAX_NET_PEERS: usize = 256;
pub(crate) const MAX_IDS: usize = 512;
pub(crate) const MAX_ACHIEVEMENTS: usize = 1024;
pub(crate) const MAX_VOICE_USERS: usize = 512;

#[derive(Default)]
pub(crate) struct StateOrder {
    pub(crate) pending_invites: VecDeque<DiscordUserId>,
    pub(crate) lobbies: VecDeque<DiscordLobbyId>,
    pub(crate) lan_to_discord_lobby: VecDeque<String>,
    pub(crate) pending_joins: VecDeque<String>,
    pub(crate) pending_searches: VecDeque<u64>,
    pub(crate) lobby_network_connected: VecDeque<DiscordLobbyId>,
    pub(crate) lobby_channels: VecDeque<(DiscordLobbyId, u8)>,
    pub(crate) net_peers: VecDeque<DiscordNetworkPeerId>,
    pub(crate) net_channels: VecDeque<(DiscordNetworkPeerId, u8)>,
    pub(crate) voice_local_mute: VecDeque<i64>,
    pub(crate) voice_local_volume: VecDeque<i64>,
    pub(crate) ids: VecDeque<DiscordUserId>,
    pub(crate) achievements: VecDeque<i64>,
}

fn fifo_set_insert<K: Eq + std::hash::Hash + Clone>(
    set: &mut HashSet<K>,
    order: &mut VecDeque<K>,
    key: K,
    max: usize,
) {
    if !set.contains(&key) {
        while set.len() >= max {
            let Some(oldest) = order.pop_front() else {
                break;
            };
            set.remove(&oldest);
        }
        order.push_back(key.clone());
    }
    set.insert(key);
}

fn fifo_btree_insert<K: Ord + Clone, V>(
    map: &mut BTreeMap<K, V>,
    order: &mut VecDeque<K>,
    key: K,
    val: V,
    max: usize,
) {
    if !map.contains_key(&key) {
        while map.len() >= max {
            let Some(oldest) = order.pop_front() else {
                break;
            };
            map.remove(&oldest);
        }
        order.push_back(key.clone());
    }
    map.insert(key, val);
}

impl State {
    pub(crate) fn insert_id(&mut self, user_id: DiscordUserId, peer: PeerId) {
        bounded_fifo_insert(
            &mut self.ids,
            &mut self.order.ids,
            user_id,
            peer,
            MAX_IDS,
            false,
        );
    }

    pub(crate) fn insert_pending_invite(&mut self, user_id: DiscordUserId, secret: String) {
        bounded_fifo_insert(
            &mut self.pending_invites,
            &mut self.order.pending_invites,
            user_id,
            secret,
            MAX_PENDING_INVITES,
            true,
        );
    }

    pub(crate) fn insert_lobby_map(&mut self, lan_id: String, lobby_id: DiscordLobbyId) {
        if !self.lan_to_discord_lobby.contains_key(&lan_id) {
            while self.lan_to_discord_lobby.len() >= MAX_LOBBIES {
                let Some(idx) = self.order.lan_to_discord_lobby.iter().position(|lid| {
                    self.lan_to_discord_lobby
                        .get(lid)
                        .and_then(|id| self.lobbies.get(id))
                        .is_none_or(|l| !l.connected)
                }) else {
                    break;
                };
                if let Some(oldest_lan) = self.order.lan_to_discord_lobby.remove(idx)
                    && let Some(evicted_id) = self.lan_to_discord_lobby.remove(&oldest_lan)
                    && self.lobbies.get(&evicted_id).is_none_or(|l| !l.connected)
                    && !self.lan_to_discord_lobby.values().any(|&v| v == evicted_id)
                {
                    self.lobbies.remove(&evicted_id);
                    self.order.lobbies.retain(|&id| id != evicted_id);
                }
            }
            if self.lan_to_discord_lobby.len() >= MAX_LOBBIES
                && self.lobbies.get(&lobby_id).is_none_or(|l| !l.connected)
            {
                return;
            }
            self.order.lan_to_discord_lobby.push_back(lan_id.clone());
        }
        self.lan_to_discord_lobby.insert(lan_id, lobby_id);
    }

    pub(crate) fn insert_lobby(&mut self, lobby_id: DiscordLobbyId, lobby: LocalLobby) {
        if !self.lobbies.contains_key(&lobby_id) {
            while self.lobbies.len() >= MAX_LOBBIES {
                let Some(idx) = self
                    .order
                    .lobbies
                    .iter()
                    .position(|id| self.lobbies.get(id).is_none_or(|l| !l.connected))
                else {
                    break;
                };
                if let Some(oldest) = self.order.lobbies.remove(idx)
                    && let Some(evicted) = self.lobbies.remove(&oldest)
                    && !evicted.lan_id.is_empty()
                    && self.lan_to_discord_lobby.get(&evicted.lan_id) == Some(&oldest)
                {
                    self.lan_to_discord_lobby.remove(&evicted.lan_id);
                    self.order
                        .lan_to_discord_lobby
                        .retain(|k| k != &evicted.lan_id);
                }
            }
            if self.lobbies.len() >= MAX_LOBBIES && !lobby.connected {
                return;
            }
            self.order.lobbies.push_back(lobby_id);
        }
        self.lobbies.insert(lobby_id, lobby);
    }

    pub(crate) fn push_pending_join(&mut self, lan_id: String, join: PendingJoin) {
        if !self.pending_joins.contains_key(&lan_id) {
            while self.pending_joins.len() >= MAX_PENDING_JOINS {
                let Some(oldest) = self.order.pending_joins.pop_front() else {
                    break;
                };
                if let Some(evicted) = self.pending_joins.remove(&oldest) {
                    for w in evicted {
                        let cb = w.callback;
                        let data = w.callback_data;
                        self.push_cb(move || {
                            if let Some(f) = cb {
                                let mut out = super::abi::DiscordLobby::default();
                                // SAFETY: Callback pointer and `data` come from the game; `out` is live.
                                unsafe {
                                    f(
                                        data as *mut std::ffi::c_void,
                                        super::abi::DISCORD_RESULT_INTERNAL_ERROR,
                                        &mut out,
                                    );
                                };
                            }
                        });
                    }
                }
            }
            self.order.pending_joins.push_back(lan_id.clone());
        }
        const MAX_WAITERS_PER_JOIN: usize = 64;
        let evicted = self
            .pending_joins
            .get_mut(&lan_id)
            .and_then(|v| (v.len() >= MAX_WAITERS_PER_JOIN).then(|| v.remove(0)));
        if let Some(w) = evicted {
            let cb = w.callback;
            let data = w.callback_data;
            self.push_cb(move || {
                if let Some(f) = cb {
                    let mut out = super::abi::DiscordLobby::default();
                    // SAFETY: Callback pointer and `data` come from the game; `out` is live.
                    unsafe {
                        f(
                            data as *mut std::ffi::c_void,
                            super::abi::DISCORD_RESULT_INTERNAL_ERROR,
                            &mut out,
                        );
                    };
                }
            });
        }
        self.pending_joins.entry(lan_id).or_default().push(join);
    }

    pub(crate) fn insert_pending_search(&mut self, sid: u64, search: PendingSearch) {
        bounded_fifo_insert(
            &mut self.pending_searches,
            &mut self.order.pending_searches,
            sid,
            search,
            MAX_PENDING_SEARCHES,
            false,
        );
    }

    pub(crate) fn mark_lobby_network_connected(&mut self, lobby_id: DiscordLobbyId) {
        fifo_set_insert(
            &mut self.lobby_network_connected,
            &mut self.order.lobby_network_connected,
            lobby_id,
            MAX_LOBBIES,
        );
    }

    pub(crate) fn open_lobby_channel(
        &mut self,
        lobby_id: DiscordLobbyId,
        channel_id: u8,
        reliable: bool,
    ) {
        bounded_fifo_insert(
            &mut self.lobby_channels,
            &mut self.order.lobby_channels,
            (lobby_id, channel_id),
            reliable,
            MAX_CHANNELS,
            false,
        );
    }

    pub(crate) fn insert_net_peer(
        &mut self,
        peer_id: DiscordNetworkPeerId,
        resolved: Option<PeerId>,
    ) {
        bounded_fifo_insert(
            &mut self.net_peers,
            &mut self.order.net_peers,
            peer_id,
            resolved,
            MAX_NET_PEERS,
            false,
        );
    }

    pub(crate) fn insert_achievement(&mut self, id: i64, val: (u8, String)) {
        fifo_btree_insert(
            &mut self.achievements,
            &mut self.order.achievements,
            id,
            val,
            MAX_ACHIEVEMENTS,
        );
    }

    pub(crate) fn open_net_channel(
        &mut self,
        peer_id: DiscordNetworkPeerId,
        channel_id: u8,
        reliable: bool,
    ) {
        bounded_fifo_insert(
            &mut self.net_channels,
            &mut self.order.net_channels,
            (peer_id, channel_id),
            reliable,
            MAX_CHANNELS,
            false,
        );
    }

    pub(crate) fn set_voice_local_mute(&mut self, user_id: i64, mute: bool) {
        bounded_fifo_insert(
            &mut self.voice_local_mute,
            &mut self.order.voice_local_mute,
            user_id,
            mute,
            MAX_VOICE_USERS,
            false,
        );
    }

    pub(crate) fn set_voice_local_volume(&mut self, user_id: i64, volume: u8) {
        bounded_fifo_insert(
            &mut self.voice_local_volume,
            &mut self.order.voice_local_volume,
            user_id,
            volume,
            MAX_VOICE_USERS,
            false,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn make_lobby(id: DiscordLobbyId, connected: bool) -> LocalLobby {
        LocalLobby {
            id,
            lan_id: id.to_string(),
            r#type: 1,
            owner_id: 1,
            secret: String::new(),
            capacity: 4,
            locked: false,
            metadata: BTreeMap::new(),
            members: Vec::new(),
            member_names: HashMap::new(),
            member_metadata: HashMap::new(),
            connected,
        }
    }

    #[test]
    fn insert_lobby_skips_connected_entries_on_eviction() {
        let mut st = State::new(3, 1);
        st.insert_lobby(1, make_lobby(1, true));
        st.insert_lobby(2, make_lobby(2, false));
        for id in 3..=(MAX_LOBBIES as DiscordLobbyId) {
            st.insert_lobby(id, make_lobby(id, false));
        }
        assert_eq!(st.lobbies.len(), MAX_LOBBIES);

        let overflow = MAX_LOBBIES as DiscordLobbyId + 1;
        st.insert_lobby(overflow, make_lobby(overflow, false));
        assert_eq!(st.lobbies.len(), MAX_LOBBIES);
        assert!(
            st.lobbies.contains_key(&1),
            "connected lobby must not be evicted"
        );
        assert!(
            !st.lobbies.contains_key(&2),
            "oldest disconnected lobby should be evicted"
        );
    }

    #[test]
    fn insert_lobby_drops_search_entry_when_all_slots_connected() {
        let mut st = State::new(3, 1);
        for id in 1..=(MAX_LOBBIES as DiscordLobbyId) {
            st.insert_lobby(id, make_lobby(id, true));
        }
        let overflow = MAX_LOBBIES as DiscordLobbyId + 1;
        st.insert_lobby(overflow, make_lobby(overflow, false));
        assert_eq!(st.lobbies.len(), MAX_LOBBIES);
        assert!(!st.lobbies.contains_key(&overflow));
    }

    #[test]
    fn insert_lobby_map_skips_connected_entries_on_eviction() {
        let mut st = State::new(3, 1);
        st.insert_lobby(1, make_lobby(1, true));
        st.insert_lobby_map("1".into(), 1);
        for id in 2..=(MAX_LOBBIES as DiscordLobbyId) {
            st.insert_lobby(id, make_lobby(id, false));
            st.insert_lobby_map(id.to_string(), id);
        }
        assert_eq!(st.lan_to_discord_lobby.len(), MAX_LOBBIES);

        let overflow = MAX_LOBBIES as DiscordLobbyId + 1;
        st.insert_lobby(overflow, make_lobby(overflow, false));
        st.insert_lobby_map(overflow.to_string(), overflow);
        assert_eq!(st.lan_to_discord_lobby.len(), MAX_LOBBIES);
        assert_eq!(
            st.lan_to_discord_lobby.get("1"),
            Some(&1),
            "connected lobby map entry must not be evicted"
        );
        assert!(
            !st.lan_to_discord_lobby.contains_key("2"),
            "oldest disconnected lobby map entry should be evicted"
        );
        assert!(
            !st.lobbies.contains_key(&2),
            "evicted disconnected lobby should stay removed"
        );
        assert_eq!(
            st.lan_to_discord_lobby.get(&overflow.to_string()),
            Some(&overflow)
        );
    }

    #[test]
    fn insert_lobby_map_drops_disconnected_entry_when_all_slots_connected() {
        let mut st = State::new(3, 1);
        for id in 1..=(MAX_LOBBIES as DiscordLobbyId) {
            st.insert_lobby(id, make_lobby(id, true));
            st.insert_lobby_map(id.to_string(), id);
        }
        let overflow = MAX_LOBBIES as DiscordLobbyId + 1;
        st.insert_lobby_map(overflow.to_string(), overflow);
        assert_eq!(st.lan_to_discord_lobby.len(), MAX_LOBBIES);
        assert!(!st.lan_to_discord_lobby.contains_key(&overflow.to_string()));
    }

    #[test]
    fn insert_connected_lobby_then_map_preserves_mapping_when_full() {
        let mut st = State::new(3, 1);
        for id in 1..=(MAX_LOBBIES as DiscordLobbyId) {
            st.insert_lobby(id, make_lobby(id, true));
            st.insert_lobby_map(id.to_string(), id);
        }
        let overflow = MAX_LOBBIES as DiscordLobbyId + 1;
        st.insert_lobby(overflow, make_lobby(overflow, true));
        st.insert_lobby_map(overflow.to_string(), overflow);
        assert_eq!(st.lobbies.len(), MAX_LOBBIES + 1);
        assert_eq!(
            st.lan_to_discord_lobby.get(&overflow.to_string()),
            Some(&overflow),
            "connected lobby mapping must be kept when insert_lobby runs first"
        );
    }
}
