//! Leaf MPSD constants, handle record type, and JSON/attribute helpers shared across
//! `mpsd`, `crud`, `handles`, and `render` without import cycles.

use std::time::Duration;

use peerparty_core::{Attr, Lobby, PeerId, Permission, Value, find_attr};

use crate::util::json::Json;

/// LAN lobby namespace used by Xbox Live MPSD sessions.
pub const NS: &str = "xboxlive.mpsd";
pub(super) const CONTRACT_VERSION: u64 = 107;
pub(super) const SEARCH_WAIT: Duration = Duration::from_secs(2);
pub(super) const JOIN_WAIT: Duration = Duration::from_secs(8);
const MAX_JSON_DEPTH: usize = 32;

#[derive(Clone, Debug)]
pub(super) struct StoredHandle {
    pub(super) id: String,
    pub(super) scid: String,
    pub(super) template: String,
    pub(super) name: String,
}

// ---- JSON helpers ----

pub(crate) fn session_id(scid: &str, template: &str, name: &str) -> String {
    let mut out = String::with_capacity(scid.len() + template.len() + name.len() + 2);
    out.push_str(scid);
    out.push('~');
    out.push_str(template);
    out.push('~');
    out.push_str(name);
    out.make_ascii_lowercase();
    out
}

pub(super) fn jattr(attrs: &[Attr], key: &str) -> Json {
    find_attr(attrs, key)
        .and_then(|a| Json::parse(&a.value.text()))
        .unwrap_or(Json::Null)
}

pub(super) fn attr_json(key: &str, json: &Json, public: bool) -> Attr {
    Attr {
        key: key.into(),
        value: Value::Str(json.to_string()),
        public,
    }
}

pub(super) fn meta(l: &Lobby) -> Json {
    jattr(&l.attrs, "mpsd")
}

pub(super) fn text(j: &Json, key: &str) -> String {
    j.get(key).as_str().unwrap_or_default().to_string()
}

pub(super) fn set_field(obj: &mut Json, key: &str, value: Json) {
    if let Json::Obj(p) = obj {
        match p.iter_mut().find(|(k, _)| k == key) {
            Some((_, v)) => *v = value,
            None => p.push((key.into(), value)),
        }
    }
}

/// RFC 7396 / MPSD JSON merge-patch: merges object fields recursively and deletes keys
/// mapped to `null`.
pub(crate) fn merge_json(target: &mut Json, patch: &Json) {
    merge_json_depth(target, patch, 0);
}

fn merge_json_depth(target: &mut Json, patch: &Json, depth: usize) {
    if depth >= MAX_JSON_DEPTH {
        return;
    }
    let Json::Obj(patch_entries) = patch else {
        *target = patch.clone();
        return;
    };
    if !matches!(target, Json::Obj(_)) {
        *target = Json::Obj(Vec::new());
    }
    let Json::Obj(target_entries) = target else {
        return;
    };
    for (k, v) in patch_entries {
        if v.is_null() {
            target_entries.retain(|(tk, _)| tk != k);
            continue;
        }
        if let Some((_, existing)) = target_entries.iter_mut().find(|(tk, _)| tk == k) {
            if matches!(existing, Json::Obj(_)) && matches!(v, Json::Obj(_)) {
                merge_json_depth(existing, v, depth + 1);
            } else {
                let mut clean = Json::Obj(Vec::new());
                if matches!(v, Json::Obj(_)) {
                    merge_json_depth(&mut clean, v, depth + 1);
                    *existing = clean;
                } else {
                    *existing = v.clone();
                }
            }
        } else if matches!(v, Json::Obj(_)) {
            let mut clean = Json::Obj(Vec::new());
            merge_json_depth(&mut clean, v, depth + 1);
            target_entries.push((k.clone(), clean));
        } else {
            target_entries.push((k.clone(), v.clone()));
        }
    }
}

pub(super) fn peer_device_token(peer: PeerId) -> String {
    let mut out = String::with_capacity(32);
    out.push_str(&crate::util::encoding::hex(&peer.0[..8]));
    out.push_str("0000000000000000");
    out
}

pub(crate) fn json_xuid(j: &Json) -> Option<u64> {
    j.as_str()
        .and_then(super::super::mpa::parse_user_id)
        .or_else(|| j.as_u64())
}

pub(super) fn permission_from_visibility(constants: &Json) -> Permission {
    let v = constants
        .get("system")
        .get("visibility")
        .as_str()
        .unwrap_or("open");
    if v.eq_ignore_ascii_case("private") || v.eq_ignore_ascii_case("local") {
        Permission::Unlisted
    } else {
        Permission::Public
    }
}

pub(super) fn max_members_from_constants(constants: &Json) -> u32 {
    constants
        .get("system")
        .get("maxMembersCount")
        .as_u64()
        .map(|n| n.clamp(1, 100) as u32)
        .unwrap_or(16)
}

pub(super) fn strip_etag_quotes(raw: &str) -> &str {
    let s = raw.trim();
    let s = s.strip_prefix("W/").unwrap_or(s);
    s.strip_prefix('"')
        .and_then(|t| t.strip_suffix('"'))
        .unwrap_or(s)
}
