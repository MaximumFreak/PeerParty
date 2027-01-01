use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::baas::leave_lan_lobbies;

use super::super::LanSyncError;
use super::super::auth::error_json;
use super::{
    ChatRoomRec, MAX_CHAT_ROOMS, MAX_PARTIES, MAX_PRESENCE, PartyRec, PresenceRec, SocialState,
    emit_party_event, publish_party_to_lan, state,
};

pub(super) fn sync_party_lan_id(party_id: &str, lan_id: Option<&str>) {
    let Some(lid) = lan_id else {
        return;
    };
    let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.social");
    if let Some(party) = st.parties.get_mut(party_id)
        && party.lan_id.is_none()
    {
        party.lan_id = Some(lid.to_string());
    }
}

impl SocialState {
    pub(super) fn insert_party(&mut self, id: String, rec: PartyRec) -> Vec<String> {
        let mut evicted = Vec::new();
        if !self.parties.contains_key(&id) {
            while self.parties.len() >= MAX_PARTIES {
                let Some(oldest) = self.party_order.pop_front() else {
                    break;
                };
                if let Some(lid) = self.parties.remove(&oldest).and_then(|r| r.lan_id) {
                    evicted.push(lid);
                }
            }
            self.party_order.push_back(id.clone());
        }
        self.parties.insert(id, rec);
        evicted
    }

    pub(super) fn remove_party(&mut self, id: &str) -> Option<PartyRec> {
        let removed = self.parties.remove(id);
        if removed.is_some() {
            self.party_order.retain(|k| k != id);
        }
        removed
    }

    pub(super) fn insert_presence(&mut self, pid: String, rec: PresenceRec) {
        crate::util::baas::bounded_fifo_insert(
            &mut self.presence,
            &mut self.presence_order,
            pid,
            rec,
            MAX_PRESENCE,
            false,
        );
    }

    pub(super) fn presence_entry_mut(&mut self, pid: &str) -> &mut PresenceRec {
        if !self.presence.contains_key(pid) {
            while self.presence.len() >= MAX_PRESENCE {
                let Some(oldest) = self.presence_order.pop_front() else {
                    break;
                };
                self.presence.remove(&oldest);
            }
            self.presence_order.push_back(pid.to_string());
        }
        self.presence.entry(pid.to_string()).or_default()
    }

    pub(super) fn insert_chat_room(&mut self, id: String, rec: ChatRoomRec) {
        crate::util::baas::bounded_fifo_insert(
            &mut self.chat_rooms,
            &mut self.chat_room_order,
            id,
            rec,
            MAX_CHAT_ROOMS,
            false,
        );
    }

    pub(super) fn remove_chat_room(&mut self, id: &str) -> Option<ChatRoomRec> {
        let removed = self.chat_rooms.remove(id);
        if removed.is_some() {
            self.chat_room_order.retain(|k| k != id);
        }
        removed
    }
}

pub(super) fn remove_member_from_party(
    id: &str,
    target: &str,
    actor: &str,
    kicked: bool,
) -> (u16, String) {
    remove_member_from_party_with(id, target, actor, kicked, publish_party_to_lan)
}

pub(super) fn remove_member_from_party_with(
    id: &str,
    target: &str,
    actor: &str,
    kicked: bool,
    publish: impl FnOnce(&mut PartyRec) -> Result<(), LanSyncError>,
) -> (u16, String) {
    let (left_lan_id, destroy_lan_id, prev_snap, snap) = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.social");
        let Some(p) = st.parties.get_mut(id) else {
            return (
                404,
                error_json(404, "ERR_PARTY_NOT_FOUND", "party not found"),
            );
        };
        if kicked && p.leader != actor {
            return (
                403,
                error_json(403, "ERR_FORBIDDEN", "only party leader can kick members"),
            );
        }
        let prev = p.clone();
        p.members.retain(|m| m != target);
        if p.members.is_empty() {
            let removed = st.remove_party(id);
            (None, removed.and_then(|r| r.lan_id), None, None)
        } else {
            if p.leader == target
                && let Some(first) = p.members.first()
            {
                p.leader = first.clone();
            }
            if !kicked {
                let updated = p.clone();
                let removed = st.remove_party(id);
                (removed.and_then(|r| r.lan_id), None, None, Some(updated))
            } else {
                (None, None, Some(prev), Some(p.clone()))
            }
        }
    };
    if let Some(lid) = destroy_lan_id
        && let Some(lan) = crate::net::lan_if_started()
    {
        let _ = lan.destroy(&lid);
    } else if !kicked {
        if let Some(mut s) = snap
            && s.lan_id.is_some()
            && let Err(err) = publish(&mut s)
        {
            crate::log!("beamable social: leave publish failed for {id}: {err}");
        }
        if let Some(lid) = left_lan_id
            && let Some(lan) = crate::net::lan_if_started()
        {
            let _ = lan.leave(&lid);
        }
    } else if let Some(mut s) = snap {
        if let Err(err) = publish(&mut s) {
            if let Some(prev) = prev_snap {
                let evicted = {
                    let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.social");
                    st.insert_party(id.to_string(), prev)
                };
                leave_lan_lobbies(evicted);
            }
            return (
                500,
                error_json(
                    500,
                    "ERR_LAN_SYNC_FAILED",
                    &format!("failed to sync kick: {err}"),
                ),
            );
        }
        sync_party_lan_id(id, s.lan_id.as_deref());
    }
    emit_party_event(if kicked { "PlayerKicked" } else { "PlayerLeft" }, id);
    (200, "{}".to_string())
}
