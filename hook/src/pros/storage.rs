//! Disk-backed Hydra `AbstractDataApi` key/container storage plus local `ProsLeaderboardsApi`
//! and `RatingApi` stubs.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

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

fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf: u32 = 0;
    let mut bits: u32 = 0;
    for b in input.bytes() {
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' | b'\n' | b'\r' | b' ' | b'\t' => continue,
            _ => return None,
        };
        buf = (buf << 6) | u32::from(val);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    Some(out)
}

fn ensure_loaded(st: &mut Store) {
    if st.loaded {
        return;
    }
    st.loaded = true;
    let Some(path) = store_path() else {
        return;
    };
    let Ok(meta) = std::fs::metadata(&path) else {
        return;
    };
    if meta.len() > MAX_STORE_FILE_BYTES {
        return;
    }
    let Ok(text) = std::fs::read_to_string(&path) else {
        return;
    };
    let Some(root) = Json::parse(&text) else {
        return;
    };
    for item in root.get("records").as_arr() {
        if st.records.len() >= MAX_RECORDS {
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
        st.records.insert(
            (key.to_string(), container.to_string()),
            ContainerRecord {
                layout,
                version,
                data,
            },
        );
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

/// Writes `payload` to `path` via a unique sibling temporary file and atomic rename,
/// falling back to copy-in-place if another split-screen process holds `path` open on
/// Windows.
fn write_atomic(path: &Path, payload: &[u8]) -> std::io::Result<()> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("abstract_data.json");
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_file_name(format!(".{name}.{}.{seq}.tmp", std::process::id()));
    if let Err(err) = std::fs::write(&tmp, payload) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = std::fs::rename(&tmp, path) {
        if std::fs::copy(&tmp, path).is_ok() {
            let _ = std::fs::remove_file(&tmp);
            return Ok(());
        }
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

fn persist_snapshot(rev: u64, payload: &str) {
    let Some(path) = store_path() else {
        return;
    };
    let mut last_rev = lock_ordered(persist_lock(), LockLevel::SdkState, "pros.storage.persist");
    if rev <= *last_rev {
        return;
    }
    if write_atomic(&path, payload.as_bytes()).is_ok() {
        *last_rev = rev;
    }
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
                            if let Some(s) = kr.read_string() {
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
                if !key.is_empty() {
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
                            if let Some(cb) = kr.read_bytes() {
                                let mut cname = String::new();
                                let mut rec = ContainerRecord {
                                    layout: 0,
                                    version: 1,
                                    data: Vec::new(),
                                };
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
                                                                rec.data = d.to_vec();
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
                                if !cname.is_empty() {
                                    containers.push((cname, rec));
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
                if !key.is_empty() {
                    updates.push((key, containers));
                }
            }
        } else if r.skip(wire).is_none() {
            break;
        }
    }

    let mut resp = PbWriter::new();
    let snapshot = {
        let mut st = lock_ordered(store(), LockLevel::SdkState, "pros.storage");
        ensure_loaded(&mut st);
        let mut mutated = false;

        for (key, containers) in updates {
            let mut kresp = PbWriter::new();
            kresp.write_string(1, &key);
            for (cname, rec) in containers {
                let ok = key.len() <= MAX_NAME_LEN
                    && cname.len() <= MAX_NAME_LEN
                    && rec.data.len() <= MAX_RECORD_BYTES
                    && (st.records.len() < MAX_RECORDS
                        || st.records.contains_key(&(key.clone(), cname.clone())));
                if ok {
                    st.records.insert((key.clone(), cname.clone()), rec);
                    mutated = true;
                }
                let mut cresp = PbWriter::new();
                cresp.write_string(1, &cname);
                // 0 = OK, 1 = ERROR
                if !ok {
                    cresp.write_i32(2, 1);
                }
                kresp.write_message_always(2, &cresp.into_bytes());
            }
            resp.write_message_always(1, &kresp.into_bytes());
        }

        if mutated {
            st.rev = st.rev.saturating_add(1);
            Some((st.rev, serialize_records(&st.records)))
        } else {
            None
        }
    };

    if let Some((rev, payload)) = snapshot {
        persist_snapshot(rev, &payload);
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
}
