//! Disk-backed Hydra `AbstractDataApi` key/container storage plus local `ProsLeaderboardsApi`
//! and `RatingApi` stubs.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::OnceLock;

use peerparty_core::sync::traced::Mutex;

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::encoding::base64;
use crate::util::json::Json;

use super::pb::{PbReader, PbWriter, WIRE_LEN, WIRE_VARINT};

/// Maximum number of `(key, container)` records stored per process.
const MAX_RECORDS: usize = 512;
/// Maximum raw payload bytes per container record (512 KiB).
const MAX_RECORD_BYTES: usize = 512 * 1024;
/// Maximum on-disk `abstract_data.json` file size loaded (16 MiB).
const MAX_STORE_FILE_BYTES: u64 = 16 * 1024 * 1024;
/// Maximum key or container name length.
const MAX_NAME_LEN: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq)]
struct ContainerRecord {
    layout: i32,
    version: i32,
    data: Vec<u8>,
}

#[derive(Default)]
struct Store {
    loaded: bool,
    rev: u64,
    records: HashMap<(String, String), ContainerRecord>,
    key_revs: HashMap<(String, String), u64>,
}

fn store() -> &'static Mutex<Store> {
    static STATE: OnceLock<Mutex<Store>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("pros.storage", Store::default()))
}

/// Serializes on-disk `abstract_data.json` writes outside `store()` and tracks the latest
/// persisted revision so stale snapshots never overwrite newer ones.
fn persist_lock() -> &'static Mutex<u64> {
    static PERSIST: OnceLock<Mutex<u64>> = OnceLock::new();
    PERSIST.get_or_init(|| Mutex::new("pros.storage.persist", 0))
}

fn store_path() -> Option<PathBuf> {
    super::config::store_dir().map(|d| d.join("abstract_data.json"))
}

use crate::util::encoding::base64_decode as decode_base64;

fn load_records_from_disk() -> HashMap<(String, String), ContainerRecord> {
    let mut out = HashMap::new();
    let Some(path) = store_path() else {
        return out;
    };
    let Ok(text) = crate::util::local_store::read_to_string_bounded(&path, MAX_STORE_FILE_BYTES)
    else {
        return out;
    };
    let Some(root) = Json::parse(&text) else {
        return out;
    };
    for item in root.get("records").as_arr() {
        if out.len() >= MAX_RECORDS {
            break;
        }
        let Some(key) = item.get("key").as_str() else {
            continue;
        };
        let Some(container) = item.get("container").as_str() else {
            continue;
        };
        let Some(b64) = item.get("data_b64").as_str() else {
            continue;
        };
        let Some(data) = decode_base64(b64) else {
            continue;
        };
        if key.len() > MAX_NAME_LEN
            || container.len() > MAX_NAME_LEN
            || data.len() > MAX_RECORD_BYTES
        {
            continue;
        }
        let layout = item.get("layout").as_i64().unwrap_or(0) as i32;
        let version = item.get("version").as_i64().unwrap_or(1) as i32;
        out.insert(
            (key.to_string(), container.to_string()),
            ContainerRecord {
                layout,
                version,
                data,
            },
        );
    }
    out
}

fn ensure_loaded(st: &mut Store) {
    if st.loaded {
        return;
    }
    st.loaded = true;
    for (k, v) in load_records_from_disk() {
        st.records.entry(k).or_insert(v);
    }
}

fn serialize_records(records: &HashMap<(String, String), ContainerRecord>) -> String {
    let items: Vec<Json> = records
        .iter()
        .map(|((key, container), rec)| {
            Json::obj(vec![
                ("key", Json::Str(key.clone())),
                ("container", Json::Str(container.clone())),
                ("layout", Json::Int(i64::from(rec.layout))),
                ("version", Json::Int(i64::from(rec.version))),
                ("data_b64", Json::Str(base64(&rec.data))),
            ])
        })
        .collect();
    Json::obj(vec![("records", Json::Arr(items))]).to_string()
}

use crate::util::local_store::write_atomic;

fn validate_snapshot_size(payload_len: usize) -> std::io::Result<()> {
    if payload_len as u64 > MAX_STORE_FILE_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "pros storage snapshot exceeds {MAX_STORE_FILE_BYTES} byte limit ({payload_len} bytes)"
            ),
        ));
    }
    Ok(())
}

fn persist_snapshot_locked(last_rev: &mut u64, rev: u64, payload: &str) -> std::io::Result<()> {
    validate_snapshot_size(payload.len())?;
    let Some(path) = store_path() else {
        return Ok(());
    };
    if rev <= *last_rev {
        return Ok(());
    }
    write_atomic(&path, payload.as_bytes())?;
    *last_rev = rev;
    Ok(())
}

/// Handles `Hydra.Api.AbstractData.AbstractDataApi/*`.
pub fn handle_abstract_data(method: &str, body: &[u8]) -> Vec<u8> {
    match method {
        "GetData" | "GetServerData" => handle_get_data(body),
        "SetData" | "SetServerData" => handle_set_data(body),
        _ => Vec::new(),
    }
}

fn handle_get_data(body: &[u8]) -> Vec<u8> {
    // GetDataRequest { 1: UserContext; 2: rep AbstractDataKeyContainerNames { 1: key; 2: rep container_names } }
    let mut queries: Vec<(String, Vec<String>)> = Vec::new();
    let mut r = PbReader::new(body);
    while let Some((f, wire)) = r.next_tag() {
        if f == 2 && wire == WIRE_LEN {
            if let Some(b) = r.read_bytes() {
                let mut key = String::new();
                let mut containers = Vec::new();
                let mut kr = PbReader::new(b);
                while let Some((kf, kw)) = kr.next_tag() {
                    match (kf, kw) {
                        (1, WIRE_LEN) => {
                            if let Some(s) = kr.read_string() {
                                key = s;
                            }
                        }
                        (2, WIRE_LEN) => {
                            if containers.len() < MAX_RECORDS
                                && let Some(s) = kr.read_string()
                            {
                                containers.push(s);
                            }
                        }
                        _ => {
                            if kr.skip(kw).is_none() {
                                break;
                            }
                        }
                    }
                }
                if !key.is_empty() && queries.len() < MAX_RECORDS {
                    queries.push((key, containers));
                }
            }
        } else if r.skip(wire).is_none() {
            break;
        }
    }

    let mut st = lock_ordered(store(), LockLevel::SdkState, "pros.storage");
    ensure_loaded(&mut st);

    let mut resp = PbWriter::new();
    for (key, containers) in queries {
        let mut kc = PbWriter::new();
        kc.write_string(1, &key);
        let mut found_any = false;
        for cname in containers {
            if let Some(rec) = st.records.get(&(key.clone(), cname.clone())) {
                let mut rbuf = PbWriter::new();
                rbuf.write_i32(1, rec.layout);
                rbuf.write_i32(2, rec.version);
                rbuf.write_bytes(3, &rec.data);

                let mut cdata = PbWriter::new();
                cdata.write_string(1, &cname);
                cdata.write_message_always(2, &rbuf.into_bytes());
                kc.write_message_always(2, &cdata.into_bytes());
                found_any = true;
            }
        }
        if found_any {
            resp.write_message_always(1, &kc.into_bytes());
        }
    }
    resp.into_bytes()
}

fn handle_set_data(body: &[u8]) -> Vec<u8> {
    // SetDataRequest { 1: UserContext; 2: rep AbstractDataKeyContainers }
    let mut updates: Vec<(String, Vec<(String, ContainerRecord)>)> = Vec::new();
    let mut total_entries: usize = 0;
    let mut r = PbReader::new(body);
    while let Some((f, wire)) = r.next_tag() {
        if f == 2 && wire == WIRE_LEN {
            if total_entries >= MAX_RECORDS {
                if r.skip(wire).is_none() {
                    break;
                }
                continue;
            }
            if let Some(b) = r.read_bytes() {
                let mut key = String::new();
                let mut containers = Vec::new();
                let mut kr = PbReader::new(b);
                while let Some((kf, kw)) = kr.next_tag() {
                    match (kf, kw) {
                        (1, WIRE_LEN) => {
                            if let Some(s) = kr.read_string() {
                                key = s;
                            }
                        }
                        (2, WIRE_LEN) => {
                            if total_entries >= MAX_RECORDS {
                                if kr.skip(kw).is_none() {
                                    break;
                                }
                                continue;
                            }
                            if let Some(cb) = kr.read_bytes() {
                                let mut cname = String::new();
                                let mut rec = ContainerRecord {
                                    layout: 0,
                                    version: 1,
                                    data: Vec::new(),
                                };
                                let mut oversized = false;
                                let mut cr = PbReader::new(cb);
                                while let Some((cf, cw)) = cr.next_tag() {
                                    match (cf, cw) {
                                        (1, WIRE_LEN) => {
                                            if let Some(s) = cr.read_string() {
                                                cname = s;
                                            }
                                        }
                                        (2, WIRE_LEN) => {
                                            if let Some(rb) = cr.read_bytes() {
                                                let mut rr = PbReader::new(rb);
                                                while let Some((rf, rw)) = rr.next_tag() {
                                                    match (rf, rw) {
                                                        (1, WIRE_VARINT) => {
                                                            if let Some(v) = rr.read_i32() {
                                                                rec.layout = v;
                                                            }
                                                        }
                                                        (2, WIRE_VARINT) => {
                                                            if let Some(v) = rr.read_i32() {
                                                                rec.version = v;
                                                            }
                                                        }
                                                        (3, WIRE_LEN) => {
                                                            if let Some(d) = rr.read_bytes() {
                                                                if d.len() <= MAX_RECORD_BYTES {
                                                                    rec.data = d.to_vec();
                                                                } else {
                                                                    oversized = true;
                                                                }
                                                            }
                                                        }
                                                        _ => {
                                                            if rr.skip(rw).is_none() {
                                                                break;
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                        _ => {
                                            if cr.skip(cw).is_none() {
                                                break;
                                            }
                                        }
                                    }
                                }
                                if total_entries < MAX_RECORDS
                                    && !cname.is_empty()
                                    && cname.len() <= MAX_NAME_LEN
                                    && !oversized
                                    && containers.len() < MAX_RECORDS
                                {
                                    containers.push((cname, rec));
                                    total_entries += 1;
                                }
                            }
                        }
                        _ => {
                            if kr.skip(kw).is_none() {
                                break;
                            }
                        }
                    }
                }
                if !key.is_empty() && key.len() <= MAX_NAME_LEN && updates.len() < MAX_RECORDS {
                    updates.push((key, containers));
                }
            }
        } else if r.skip(wire).is_none() {
            break;
        }
    }

    // Hold `persist_lock` across mutation, disk write, and rollback (strict order:
    // `pros.storage.persist` -> `pros.storage`) while dropping `store()` across
    // disk I/O so readers never block on persistence.
    let mut last_rev = persist_lock().lock();
    let mut resp = PbWriter::new();
    let mut prev_entries = Vec::new();
    let mut status_ok: Vec<(String, Vec<(String, bool)>)> = Vec::new();
    let snapshot = {
        let mut st = lock_ordered(store(), LockLevel::SdkState, "pros.storage");
        ensure_loaded(&mut st);
        let next_rev = st.rev.saturating_add(1);
        let mut mutated = false;

        for (key, containers) in updates {
            let mut cstatuses = Vec::new();
            for (cname, rec) in containers {
                let k = (key.clone(), cname.clone());
                let ok = st.records.len() < MAX_RECORDS || st.records.contains_key(&k);
                if ok {
                    let prev = st.records.insert(k.clone(), rec);
                    let prev_key_rev = st.key_revs.insert(k.clone(), next_rev);
                    prev_entries.push((k, prev, prev_key_rev));
                    mutated = true;
                }
                cstatuses.push((cname, ok));
            }
            status_ok.push((key, cstatuses));
        }

        if mutated {
            st.rev = next_rev;
            Some((st.rev, serialize_records(&st.records)))
        } else {
            None
        }
    };

    let persist_failed = if let Some((rev, payload)) = snapshot {
        if let Err(e) = persist_snapshot_locked(&mut last_rev, rev, &payload) {
            crate::log!("pros storage: persist_snapshot failed: {e}");
            let mut st = lock_ordered(store(), LockLevel::SdkState, "pros.storage");
            for (k, prev, prev_key_rev) in prev_entries.into_iter().rev() {
                if st.key_revs.get(&k) != Some(&rev) {
                    continue;
                }
                match prev {
                    Some(old) => {
                        st.records.insert(k.clone(), old);
                        match prev_key_rev {
                            Some(kr) => {
                                st.key_revs.insert(k, kr);
                            }
                            None => {
                                st.key_revs.remove(&k);
                            }
                        }
                    }
                    None => {
                        st.records.remove(&k);
                        st.key_revs.remove(&k);
                    }
                }
            }
            true
        } else {
            false
        }
    } else {
        false
    };

    for (key, cstatuses) in status_ok {
        let mut kresp = PbWriter::new();
        kresp.write_string(1, &key);
        for (cname, ok) in cstatuses {
            let mut cresp = PbWriter::new();
            cresp.write_string(1, &cname);
            // 0 = OK, 1 = ERROR
            if !ok || persist_failed {
                cresp.write_i32(2, 1);
            }
            kresp.write_message_always(2, &cresp.into_bytes());
        }
        resp.write_message_always(1, &kresp.into_bytes());
    }

    resp.into_bytes()
}

/// Handles `Pros.Api.Leaderboards.ProsLeaderboardsApi/*` and `Hydra.Api.Rating.RatingApi/*`.
pub fn handle_leaderboards_or_rating(_method: &str, _body: &[u8]) -> Vec<u8> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_and_get_abstract_data_round_trip() {
        // Build SetDataRequest with one key/container.
        let mut rec = PbWriter::new();
        rec.write_i32(1, 2);
        rec.write_i32(2, 7);
        rec.write_bytes(3, b"\x01\x02hello\xFF");

        let mut cdata = PbWriter::new();
        cdata.write_string(1, "save_slot_0");
        cdata.write_message_always(2, &rec.into_bytes());

        let mut kc = PbWriter::new();
        kc.write_string(1, "player_profile");
        kc.write_message_always(2, &cdata.into_bytes());

        let mut set_req = PbWriter::new();
        set_req.write_message_always(2, &kc.into_bytes());
        let set_resp = handle_abstract_data("SetData", &set_req.into_bytes());
        assert!(!set_resp.is_empty());

        // Now read it back via GetData.
        let mut qk = PbWriter::new();
        qk.write_string(1, "player_profile");
        qk.write_string(2, "save_slot_0");
        let mut get_req = PbWriter::new();
        get_req.write_message_always(2, &qk.into_bytes());

        let get_resp = handle_abstract_data("GetData", &get_req.into_bytes());
        assert!(!get_resp.is_empty());

        let mut r = PbReader::new(&get_resp);
        assert_eq!(r.next_tag(), Some((1, WIRE_LEN)));
        let kc_bytes = r.read_bytes().unwrap();
        let mut kr = PbReader::new(kc_bytes);
        assert_eq!(kr.next_tag(), Some((1, WIRE_LEN)));
        assert_eq!(kr.read_string().as_deref(), Some("player_profile"));
        assert_eq!(kr.next_tag(), Some((2, WIRE_LEN)));
        let cd_bytes = kr.read_bytes().unwrap();
        let mut cr = PbReader::new(cd_bytes);
        assert_eq!(cr.next_tag(), Some((1, WIRE_LEN)));
        assert_eq!(cr.read_string().as_deref(), Some("save_slot_0"));
        assert_eq!(cr.next_tag(), Some((2, WIRE_LEN)));
        let rb = cr.read_bytes().unwrap();
        let mut rr = PbReader::new(rb);
        assert_eq!(rr.next_tag(), Some((1, WIRE_VARINT)));
        assert_eq!(rr.read_i32(), Some(2));
        assert_eq!(rr.next_tag(), Some((2, WIRE_VARINT)));
        assert_eq!(rr.read_i32(), Some(7));
        assert_eq!(rr.next_tag(), Some((3, WIRE_LEN)));
        assert_eq!(rr.read_bytes(), Some(&b"\x01\x02hello\xFF"[..]));
    }

    #[test]
    fn base64_decode_round_trips_arbitrary_bytes() {
        let raw: Vec<u8> = (0u8..=255).collect();
        let enc = base64(&raw);
        assert_eq!(decode_base64(&enc), Some(raw));
    }

    #[test]
    fn write_atomic_overwrites_without_leaving_temp_files() {
        let dir =
            std::env::temp_dir().join(format!("peerparty-pros-atomic-{}", std::process::id()));
        let path = dir.join("abstract_data.json");
        write_atomic(&path, br#"{"records":[1]}"#).unwrap();
        write_atomic(&path, br#"{"records":[1,2]}"#).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            r#"{"records":[1,2]}"#
        );
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn validate_snapshot_size_rejects_oversized_payload() {
        assert!(validate_snapshot_size(MAX_STORE_FILE_BYTES as usize).is_ok());
        let err = validate_snapshot_size(MAX_STORE_FILE_BYTES as usize + 1).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    }
}
