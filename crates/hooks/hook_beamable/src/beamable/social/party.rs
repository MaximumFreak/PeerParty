use crate::sys::lock_order::{LockLevel, lock_ordered};

use super::super::auth::error_json;
use super::{emit_party_event, publish_party_to_lan, state, sync_party_lan_id};

pub(super) fn remove_member_from_party(
    id: &str,
    target: &str,
    actor: &str,
    kicked: bool,
) -> (u16, String) {
    let (left_lan_id, destroy_lan_id, snap) = {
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
        p.members.retain(|m| m != target);
        if p.members.is_empty() {
            let removed = st.parties.remove(id);
            (None, removed.and_then(|r| r.lan_id), None)
        } else if !kicked {
            let removed = st.parties.remove(id);
            (removed.and_then(|r| r.lan_id), None, None)
        } else {
            if p.leader == target
                && let Some(first) = p.members.first()
            {
                p.leader = first.clone();
            }
            (None, None, Some(p.clone()))
        }
    };
    if let Some(lid) = destroy_lan_id
        && let Some(lan) = crate::net::lan_if_started()
    {
        let _ = lan.destroy(&lid);
    } else if let Some(lid) = left_lan_id
        && let Some(lan) = crate::net::lan_if_started()
    {
        let _ = lan.leave(&lid);
    } else if let Some(mut s) = snap {
        publish_party_to_lan(&mut s);
        sync_party_lan_id(id, s.lan_id.as_deref());
    }
    emit_party_event(if kicked { "PlayerKicked" } else { "PlayerLeft" }, id);
    (200, "{}".to_string())
}
