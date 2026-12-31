//! `entity` and `globalEntity` CRUD operations for the brainCloud LAN stand-in.

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::json::Json;

use super::super::auth::{
    REASON_BAD_REQUEST, REASON_NOT_FOUND, err_response, local_profile_id, now_ms, ok_response,
    truncate_utf8,
};
use super::{
    MAX_ENTITIES, MAX_ENTITY_BYTES, MAX_GLOBAL_ENTITIES, MAX_STATS, StorageState, StoredEntity,
    entity_to_json, lock_loaded, next_id, persist_snapshot, serialize_state, state,
};

pub(super) fn handle_entity(op: &str, data: &Json, global: bool) -> Json {
    let mut pending: Option<(u64, String, StorageState)> = None;
    let resp = {
        let mut st = lock_loaded();
        let cap = if global {
            MAX_GLOBAL_ENTITIES
        } else {
            MAX_ENTITIES
        };
        match op {
            "CREATE_ENTITY"
            | "CREATE_ENTITY_WITH_INDEXED_ID"
            | "UPDATE_ENTITY"
            | "UPDATE_SHARED_ENTITY"
            | "UPDATE_SINGLETON" => {
                handle_entity_upsert(&mut st, op, data, global, cap, &mut pending)
            }
            "DELETE_ENTITY"
            | "DELETE_SINGLETON"
            | "INCREMENT_USER_ENTITY_DATA"
            | "INCREMENT_GLOBAL_ENTITY_DATA" => {
                handle_entity_mutate(&mut st, op, data, global, &mut pending)
            }
            _ => handle_entity_read(&st, op, data, global),
        }
    };
    if let Some((my_rev, s, prev)) = pending
        && let Err(e) = persist_snapshot(my_rev, s)
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.storage");
        if st.rev == my_rev {
            *st = prev;
        }
        return err_response(500, REASON_BAD_REQUEST, &e.to_string());
    }
    resp
}

fn handle_entity_upsert(
    st: &mut StorageState,
    op: &str,
    data: &Json,
    global: bool,
    cap: usize,
    pending: &mut Option<(u64, String, StorageState)>,
) -> Json {
    match op {
        "CREATE_ENTITY" | "CREATE_ENTITY_WITH_INDEXED_ID" => {
            let len = if global {
                st.global_entities.len()
            } else {
                st.entities.len()
            };
            if len >= cap {
                return err_response(400, REASON_BAD_REQUEST, "entity storage limit reached");
            }
            let entity_type =
                truncate_utf8(data.get_str("entityType").unwrap_or("default"), 128).to_string();
            let indexed_id =
                truncate_utf8(data.get_str("indexedId").unwrap_or(""), 128).to_string();
            let payload = data.get("data").clone();
            if payload.to_string().len() > MAX_ENTITY_BYTES {
                return err_response(400, REASON_BAD_REQUEST, "entity payload too large");
            }
            let prev = st.clone();
            let id = format!("bc-{}-{}", if global { "gent" } else { "ent" }, next_id());
            let now = now_ms();
            let acl = match data.get("acl") {
                Json::Null => Json::obj(vec![("other", Json::int(0))]),
                other => other.clone(),
            };
            let ent = StoredEntity {
                entity_id: id.clone(),
                entity_type,
                indexed_id,
                owner_id: local_profile_id(),
                version: 1,
                data: payload,
                acl,
                created_at: now,
                updated_at: now,
            };
            let out = entity_to_json(&ent);
            if global {
                st.global_entities.insert(id, ent);
            } else {
                st.entities.insert(id, ent);
            }
            st.rev = st.rev.saturating_add(1);
            *pending = Some((st.rev, serialize_state(st), prev));
            ok_response(out)
        }
        "UPDATE_ENTITY" | "UPDATE_SHARED_ENTITY" => {
            let entity_id = data.get_str("entityId").unwrap_or("");
            let payload = data.get("data").clone();
            if payload.to_string().len() > MAX_ENTITY_BYTES {
                return err_response(400, REASON_BAD_REQUEST, "entity payload too large");
            }
            let exists = if global {
                st.global_entities.contains_key(entity_id)
            } else {
                st.entities.contains_key(entity_id)
            };
            if !exists {
                return err_response(404, REASON_NOT_FOUND, "entity not found");
            }
            let prev = st.clone();
            let map = if global {
                &mut st.global_entities
            } else {
                &mut st.entities
            };
            let Some(ent) = map.get_mut(entity_id) else {
                return err_response(404, REASON_NOT_FOUND, "entity not found");
            };
            ent.data = payload;
            ent.version += 1;
            ent.updated_at = now_ms();
            if let Some(et) = data.get_str("entityType")
                && !et.is_empty()
            {
                ent.entity_type = truncate_utf8(et, 128).to_string();
            }
            let out = entity_to_json(ent);
            st.rev = st.rev.saturating_add(1);
            *pending = Some((st.rev, serialize_state(st), prev));
            ok_response(out)
        }
        _ => {
            let entity_type =
                truncate_utf8(data.get_str("entityType").unwrap_or("singleton"), 128).to_string();
            let payload = data.get("data").clone();
            if payload.to_string().len() > MAX_ENTITY_BYTES {
                return err_response(400, REASON_BAD_REQUEST, "entity payload too large");
            }
            let (existing_id, len) = {
                let map = if global {
                    &st.global_entities
                } else {
                    &st.entities
                };
                (
                    map.values()
                        .find(|e| e.entity_type == entity_type)
                        .map(|e| e.entity_id.clone()),
                    map.len(),
                )
            };
            if existing_id.is_none() && len >= cap {
                return err_response(400, REASON_BAD_REQUEST, "entity storage limit reached");
            }
            let prev = st.clone();
            let now = now_ms();
            let map = if global {
                &mut st.global_entities
            } else {
                &mut st.entities
            };
            let out = if let Some(eid) = existing_id
                && let Some(ent) = map.get_mut(&eid)
            {
                ent.data = payload;
                ent.version += 1;
                ent.updated_at = now;
                entity_to_json(ent)
            } else {
                let id = format!("bc-singleton-{}", next_id());
                let ent = StoredEntity {
                    entity_id: id.clone(),
                    entity_type,
                    indexed_id: String::new(),
                    owner_id: local_profile_id(),
                    version: 1,
                    data: payload,
                    acl: Json::obj(vec![("other", Json::int(0))]),
                    created_at: now,
                    updated_at: now,
                };
                let j = entity_to_json(&ent);
                map.insert(id, ent);
                j
            };
            st.rev = st.rev.saturating_add(1);
            *pending = Some((st.rev, serialize_state(st), prev));
            ok_response(out)
        }
    }
}

fn handle_entity_read(st: &StorageState, op: &str, data: &Json, global: bool) -> Json {
    let map = if global {
        &st.global_entities
    } else {
        &st.entities
    };
    match op {
        "GET_ENTITY" | "READ_ENTITY" | "GET_SHARED_ENTITY_FOR_PROFILE_ID" => {
            let entity_id = data.get_str("entityId").unwrap_or("");
            if let Some(ent) = map.get(entity_id) {
                ok_response(entity_to_json(ent))
            } else {
                err_response(404, REASON_NOT_FOUND, "entity not found")
            }
        }
        "GET_SINGLETON" => {
            let entity_type = data.get_str("entityType").unwrap_or("");
            if let Some(ent) = map.values().find(|e| e.entity_type == entity_type) {
                ok_response(entity_to_json(ent))
            } else {
                ok_response(Json::obj(vec![]))
            }
        }
        "GET_ENTITIES_BY_TYPE"
        | "READ_BY_TYPE"
        | "GET_LIST"
        | "GET_LIST_BY_INDEXED_ID"
        | "GET_SHARED_ENTITIES_FOR_PROFILE_ID"
        | "GET_SHARED_ENTITIES_LIST_FOR_PROFILE_ID" => {
            let filter_type = data
                .get_str("entityType")
                .or_else(|| data.get("where").get_str("entityType"));
            let filter_indexed = data.get_str("entityIndexedId");
            let items: Vec<Json> = map
                .values()
                .filter(|e| {
                    filter_type.is_none_or(|t| t.is_empty() || e.entity_type == t)
                        && filter_indexed.is_none_or(|i| i.is_empty() || e.indexed_id == i)
                })
                .map(entity_to_json)
                .collect();
            let count = items.len() as i64;
            ok_response(Json::obj(vec![
                ("entities", Json::Arr(items.clone())),
                ("entityList", Json::Arr(items)),
                ("entityListCount", Json::int(count)),
            ]))
        }
        "GET_LIST_COUNT" => {
            let filter_type = data.get("where").get_str("entityType");
            let count = map
                .values()
                .filter(|e| filter_type.is_none_or(|t| t.is_empty() || e.entity_type == t))
                .count();
            ok_response(Json::obj(vec![(
                "entityListCount",
                Json::int(count as i64),
            )]))
        }
        "GET_PAGE" | "GET_PAGE_OFFSET" => {
            let items: Vec<Json> = map.values().map(entity_to_json).collect();
            let count = items.len() as i64;
            ok_response(Json::obj(vec![
                ("context", Json::str("local")),
                (
                    "results",
                    Json::obj(vec![
                        ("count", Json::int(count)),
                        ("page", Json::int(1)),
                        ("items", Json::Arr(items)),
                        ("moreAfter", Json::Bool(false)),
                        ("moreBefore", Json::Bool(false)),
                    ]),
                ),
            ]))
        }
        _ => err_response(404, REASON_NOT_FOUND, "unsupported entity operation"),
    }
}

fn handle_entity_mutate(
    st: &mut StorageState,
    op: &str,
    data: &Json,
    global: bool,
    pending: &mut Option<(u64, String, StorageState)>,
) -> Json {
    match op {
        "DELETE_ENTITY" => {
            let entity_id = data.get_str("entityId").unwrap_or("");
            let exists = if global {
                st.global_entities.contains_key(entity_id)
            } else {
                st.entities.contains_key(entity_id)
            };
            if exists {
                let prev = st.clone();
                if global {
                    st.global_entities.remove(entity_id);
                } else {
                    st.entities.remove(entity_id);
                }
                st.rev = st.rev.saturating_add(1);
                *pending = Some((st.rev, serialize_state(st), prev));
            }
            ok_response(Json::obj(vec![]))
        }
        "DELETE_SINGLETON" => {
            let entity_type = data.get_str("entityType").unwrap_or("");
            let exists = if global {
                st.global_entities
                    .values()
                    .any(|e| e.entity_type == entity_type)
            } else {
                st.entities.values().any(|e| e.entity_type == entity_type)
            };
            if exists {
                let prev = st.clone();
                let map = if global {
                    &mut st.global_entities
                } else {
                    &mut st.entities
                };
                map.retain(|_, e| e.entity_type != entity_type);
                st.rev = st.rev.saturating_add(1);
                *pending = Some((st.rev, serialize_state(st), prev));
            }
            ok_response(Json::obj(vec![]))
        }
        _ => {
            let entity_id = data.get_str("entityId").unwrap_or("");
            let map = if global {
                &st.global_entities
            } else {
                &st.entities
            };
            let Some(existing_ent) = map.get(entity_id) else {
                return err_response(404, REASON_NOT_FOUND, "entity not found");
            };
            let mut candidate = existing_ent.data.clone();
            if let (Json::Obj(target), Json::Obj(deltas)) = (&mut candidate, data.get("data")) {
                for (k, dv) in deltas.iter().take(MAX_STATS) {
                    if let Some(delta) = dv.as_i64() {
                        if let Some((_, existing)) = target.iter_mut().find(|(tk, _)| tk == k) {
                            let cur = existing.as_i64().unwrap_or(0);
                            *existing = Json::int(cur.saturating_add(delta));
                        } else {
                            target.push((k.clone(), Json::int(delta)));
                        }
                    }
                }
            }
            if candidate.to_string().len() > MAX_ENTITY_BYTES {
                return err_response(400, REASON_BAD_REQUEST, "entity payload too large");
            }
            let prev = st.clone();
            let map = if global {
                &mut st.global_entities
            } else {
                &mut st.entities
            };
            let Some(ent) = map.get_mut(entity_id) else {
                return err_response(404, REASON_NOT_FOUND, "entity not found");
            };
            ent.data = candidate;
            ent.version += 1;
            ent.updated_at = now_ms();
            let out = entity_to_json(ent);
            st.rev = st.rev.saturating_add(1);
            *pending = Some((st.rev, serialize_state(st), prev));
            ok_response(out)
        }
    }
}
