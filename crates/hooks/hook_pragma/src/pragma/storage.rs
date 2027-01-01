//! Pragma Engine `PlayerDataRpc.*` (bounded atomic local JSON persistence per slot)
//! and `TelemetryRpc.*` (fast no-op ack).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use peerparty_core::sync::traced::Mutex;

use crate::config::HookConfig;
use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::json::Json;

use super::auth::{response_type_for, rpc_response};
use super::config;

/// Bounds on untrusted player data payloads.
pub const MAX_ENTITIES: usize = 256;
pub const MAX_COMPONENTS_PER_ENTITY: usize = 64;
pub const MAX_KEY_LEN: usize = 128;
pub const MAX_VALUE_LEN: usize = 16 * 1024;
pub const MAX_PERSIST_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Default)]
struct PlayerDataState {
    loaded: bool,
    version: i64,
    /// `entity_name` -> (`component_name` -> JSON value string).
    entities: BTreeMap<String, BTreeMap<String, String>>,
}

fn state() -> &'static Mutex<PlayerDataState> {
    static STATE: OnceLock<Mutex<PlayerDataState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("pragma.storage", PlayerDataState::default()))
}

fn persist_lock() -> &'static Mutex<i64> {
    static LOCK: OnceLock<Mutex<i64>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new("pragma.storage.persist", i64::MIN))
}

fn slot_file_path() -> Option<PathBuf> {
    let slot = HookConfig::global().split.player_slot.unwrap_or(0);
    Some(config::storage_dir()?.join(format!("player_data_slot{slot}.json")))
}

fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    crate::util::local_store::write_atomic_bounded(path, bytes, MAX_PERSIST_BYTES)
}

fn sanitize_key(raw: &str) -> Option<String> {
    let clean = crate::util::baas::clamp_trimmed_chars(raw, MAX_KEY_LEN);
    if clean.is_empty() { None } else { Some(clean) }
}

fn ensure_loaded(st: &mut PlayerDataState) {
    if st.loaded {
        return;
    }
    st.loaded = true;
    let Some(path) = slot_file_path() else {
        return;
    };
    let Ok(text) =
        crate::util::local_store::read_to_string_bounded(&path, MAX_PERSIST_BYTES as u64)
    else {
        return;
    };
    let Some(root) = Json::parse(&text) else {
        return;
    };
    st.version = root.get("version").as_i64().unwrap_or(0);
    for (ename, eval) in root.get("entities").as_obj() {
        let Some(ekey) = sanitize_key(ename) else {
            continue;
        };
        if st.entities.len() >= MAX_ENTITIES {
            break;
        }
        let mut comps = BTreeMap::new();
        for (cname, cval) in eval.as_obj() {
            let Some(ckey) = sanitize_key(cname) else {
                continue;
            };
            if comps.len() >= MAX_COMPONENTS_PER_ENTITY {
                break;
            }
            let s = cval
                .as_str()
                .map(String::from)
                .unwrap_or_else(|| cval.to_string());
            if s.len() <= MAX_VALUE_LEN {
                comps.insert(ckey, s);
            }
        }
        st.entities.insert(ekey, comps);
    }
}

fn summary_json(st: &PlayerDataState) -> Json {
    let entities_arr: Vec<Json> = st
        .entities
        .iter()
        .map(|(ename, comps)| {
            let mut comp_arr = Vec::with_capacity(comps.len());
            let mut comp_obj = Vec::with_capacity(comps.len());
            for (cname, cval) in comps {
                let parsed = Json::parse(cval).unwrap_or_else(|| Json::str(cval));
                comp_arr.push(Json::obj(vec![
                    ("name", Json::str(cname)),
                    ("data", parsed.clone()),
                ]));
                comp_obj.push((cname.clone(), parsed));
            }
            Json::obj(vec![
                ("instanceId", Json::str(ename)),
                ("name", Json::str(ename)),
                ("components", Json::Arr(comp_arr)),
                ("componentMap", Json::Obj(comp_obj)),
            ])
        })
        .collect();

    Json::obj(vec![
        ("version", Json::int(st.version)),
        ("entities", Json::Arr(entities_arr)),
    ])
}

fn persist(st: &PlayerDataState) -> std::io::Result<()> {
    let Some(path) = slot_file_path() else {
        return Ok(());
    };
    let mut ent_pairs = Vec::with_capacity(st.entities.len());
    for (ename, comps) in &st.entities {
        let cpairs: Vec<(String, Json)> = comps
            .iter()
            .map(|(k, v)| (k.clone(), Json::str(v)))
            .collect();
        ent_pairs.push((ename.clone(), Json::Obj(cpairs)));
    }
    let root = Json::obj(vec![
        ("version", Json::int(st.version)),
        ("entities", Json::Obj(ent_pairs)),
    ]);
    atomic_write(&path, root.to_string().as_bytes())
}

fn apply_operation(st: &mut PlayerDataState, payload: &Json) {
    // Support both explicit `entityName` + `components` and `ext` / `operation` maps.
    let entity_name = payload
        .get_str("entityName")
        .or_else(|| payload.get_str("entityId"))
        .or_else(|| payload.get("ext").get_str("entityName"))
        .unwrap_or("default");

    if payload.get_bool("delete") == Some(true)
        || payload
            .get_str("operation")
            .is_some_and(|op| op.eq_ignore_ascii_case("delete"))
    {
        if let Some(ekey) = sanitize_key(entity_name)
            && st.entities.remove(&ekey).is_some()
        {
            st.version += 1;
        }
        return;
    }

    let Some(ekey) = sanitize_key(entity_name) else {
        return;
    };
    if st.entities.len() >= MAX_ENTITIES && !st.entities.contains_key(&ekey) {
        return;
    }

    let comps = st.entities.entry(ekey).or_default();
    let mut mutated = false;

    for (k, v) in payload.get("components").as_obj() {
        if let Some(ckey) = sanitize_key(k)
            && (comps.len() < MAX_COMPONENTS_PER_ENTITY || comps.contains_key(&ckey))
        {
            let serialized = v.to_string();
            if serialized.len() <= MAX_VALUE_LEN {
                comps.insert(ckey, serialized);
                mutated = true;
            }
        }
    }
    for (k, v) in payload.get("ext").as_obj() {
        if let Some(ckey) = sanitize_key(k)
            && (comps.len() < MAX_COMPONENTS_PER_ENTITY || comps.contains_key(&ckey))
        {
            let serialized = v.to_string();
            if serialized.len() <= MAX_VALUE_LEN {
                comps.insert(ckey, serialized);
                mutated = true;
            }
        }
    }
    if let (Some(k), Some(v)) = (payload.get_str("key"), payload.get_str("value"))
        && let Some(ckey) = sanitize_key(k)
        && (comps.len() < MAX_COMPONENTS_PER_ENTITY || comps.contains_key(&ckey))
    {
        let serialized = Json::str(v).to_string();
        if serialized.len() <= MAX_VALUE_LEN {
            comps.insert(ckey, serialized);
            mutated = true;
        }
    }

    if mutated {
        st.version += 1;
    }
}

fn persist_with_lock(
    last_ver: &mut i64,
    merged: &PlayerDataState,
    writer: impl FnOnce(&PlayerDataState) -> std::io::Result<()>,
) -> std::io::Result<()> {
    if merged.version > *last_ver {
        writer(merged)?;
        *last_ver = merged.version;
    }
    Ok(())
}

#[cfg(test)]
fn persist_merged_state(
    merged: &PlayerDataState,
    writer: impl FnOnce(&PlayerDataState) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let mut last_ver = lock_ordered(
        persist_lock(),
        LockLevel::SdkPersist,
        "pragma.storage.persist",
    );
    persist_with_lock(&mut last_ver, merged, writer)
}

/// Dispatches `PlayerDataRpc.*` and `TelemetryRpc.*`.
pub fn handle_rpc(request_id: u64, rpc_type: &str, payload: &Json) -> (u16, String) {
    let resp_type = response_type_for(rpc_type);

    if rpc_type.starts_with("TelemetryRpc.") {
        return (200, rpc_response(request_id, &resp_type, Json::obj(vec![])));
    }

    if rpc_type == "PlayerDataRpc.DoOperationV1Request" {
        // Hold `persist_lock` across read, disk write, and commit (strict order:
        // `pragma.storage.persist` -> `pragma.storage`) so concurrent writers cannot
        // persist conflicting same-version states or return 200 for an unpersisted state.
        // `state()` is dropped across disk I/O so readers never block on persistence.
        let mut last_ver = lock_ordered(
            persist_lock(),
            LockLevel::SdkPersist,
            "pragma.storage.persist",
        );
        let next = {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.storage");
            ensure_loaded(&mut st);
            let mut next = st.clone();
            apply_operation(&mut next, payload);
            if next.version == st.version {
                let sum = summary_json(&st);
                let body = Json::obj(vec![("summary", sum.clone()), ("playerDataSummary", sum)]);
                return (200, rpc_response(request_id, &resp_type, body));
            }
            next
        };
        if let Err(e) = persist_with_lock(&mut last_ver, &next, persist) {
            crate::log!("pragma storage: persist failed: {e}");
            return (
                500,
                rpc_response(
                    request_id,
                    &resp_type,
                    Json::obj(vec![("error", Json::str("storage write failed"))]),
                ),
            );
        }
        let sum = {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.storage");
            *st = next;
            summary_json(&st)
        };
        let body = Json::obj(vec![("summary", sum.clone()), ("playerDataSummary", sum)]);
        return (200, rpc_response(request_id, &resp_type, body));
    }

    let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.storage");
    ensure_loaded(&mut st);

    match rpc_type {
        "PlayerDataRpc.GetV1Request" | "PlayerDataRpc.SyncV1Request" => {
            let sum = summary_json(&st);
            let body = Json::obj(vec![("summary", sum.clone()), ("playerDataSummary", sum)]);
            (200, rpc_response(request_id, &resp_type, body))
        }
        _ => (
            200,
            rpc_response(
                request_id,
                &resp_type,
                Json::obj(vec![("summary", summary_json(&st))]),
            ),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn player_data_operation_and_sync_roundtrip() {
        let op_payload = Json::obj(vec![
            ("entityName", Json::str("profile")),
            (
                "components",
                Json::obj(vec![
                    ("level", Json::int(12)),
                    ("title", Json::str("Explorer")),
                ]),
            ),
        ]);
        let (c1, b1) = handle_rpc(1, "PlayerDataRpc.DoOperationV1Request", &op_payload);
        assert_eq!(c1, 200);
        let j1 = Json::parse(&b1).expect("json");
        assert!(
            j1.get("response")
                .get("payload")
                .get("summary")
                .get("version")
                .as_i64()
                .unwrap_or(0)
                >= 1
        );

        let (c2, b2) = handle_rpc(2, "PlayerDataRpc.SyncV1Request", &Json::obj(vec![]));
        assert_eq!(c2, 200);
        let j2 = Json::parse(&b2).expect("json");
        let entities = j2
            .get("response")
            .get("payload")
            .get("summary")
            .get("entities")
            .as_arr();
        assert!(
            entities
                .iter()
                .any(|e| e.get_str("name") == Some("profile"))
        );
    }

    #[test]
    fn telemetry_rpc_returns_fast_ack() {
        let (c, b) = handle_rpc(
            9,
            "TelemetryRpc.PlayerEventsV1Request",
            &Json::obj(vec![("events", Json::Arr(Vec::new()))]),
        );
        assert_eq!(c, 200);
        let j = Json::parse(&b).expect("json");
        assert_eq!(
            j.get("response").get_str("type"),
            Some("TelemetryRpc.PlayerEventsV1Response")
        );
    }

    #[test]
    fn enforces_entity_and_component_bounds() {
        let mut st = PlayerDataState {
            loaded: true,
            ..Default::default()
        };
        for i in 0..(MAX_ENTITIES + 20) {
            let p = Json::obj(vec![
                ("entityName", Json::str(format!("ent_{i}"))),
                ("key", Json::str("k")),
                ("value", Json::str("v")),
            ]);
            apply_operation(&mut st, &p);
        }
        assert_eq!(st.entities.len(), MAX_ENTITIES);
    }

    #[test]
    fn persist_merged_state_leaves_last_ver_unchanged_on_error() {
        let prev = *lock_ordered(
            persist_lock(),
            LockLevel::SdkPersist,
            "pragma.storage.persist",
        );
        let merged = PlayerDataState {
            loaded: true,
            version: prev.saturating_add(100),
            entities: BTreeMap::new(),
        };
        let res = persist_merged_state(&merged, |_| {
            Err(std::io::Error::other("simulated disk failure"))
        });
        assert!(res.is_err());
        let after = *lock_ordered(
            persist_lock(),
            LockLevel::SdkPersist,
            "pragma.storage.persist",
        );
        assert_eq!(after, prev);
    }

    #[test]
    fn delete_missing_does_not_bump_version_and_escape_expansion_is_bounded() {
        let mut st = PlayerDataState {
            loaded: true,
            version: 5,
            entities: BTreeMap::new(),
        };
        let del_missing = Json::obj(vec![
            ("entityName", Json::str("does_not_exist")),
            ("delete", Json::Bool(true)),
        ]);
        apply_operation(&mut st, &del_missing);
        assert_eq!(st.version, 5);

        let quotes = "\"".repeat(MAX_VALUE_LEN);
        let too_big_after_escape = Json::obj(vec![
            ("entityName", Json::str("ent")),
            ("key", Json::str("k")),
            ("value", Json::str(quotes)),
        ]);
        apply_operation(&mut st, &too_big_after_escape);
        assert_eq!(st.version, 5);
    }
}
