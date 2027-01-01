use std::fs;
use std::time::UNIX_EPOCH;

use super::super::wire::Reader;
use super::{
    MAX_FILE_SIZE, MAX_LIST, NO_FILE, StorageDirs, StorageReply, account_for,
    encode_context_file_info, encode_file_data, encode_file_info, encode_file2,
    encode_query_result, is_ignored_cache_file, list_publisher_files_in,
    log_missing_publisher_hint_in, read_publisher_file_in, read_user_file_in, unix_now,
    user_dir_in, write_user_file_in,
};

pub(super) fn set_user_file(dw: Option<&std::path::Path>, r: &mut Reader<'_>) -> StorageReply {
    let _context = r.string();
    let Some(name_b) = r.string() else {
        return StorageReply::Unhandled;
    };
    let name = String::from_utf8_lossy(name_b).into_owned();
    let priv_flag = r.bool().unwrap_or(false);
    let Some(data) = r.blob() else {
        return StorageReply::Unhandled;
    };
    let owner = r.u64().unwrap_or(0);
    let now = unix_now();
    if write_user_file_in(dw, owner, &name, data).is_none() {
        return StorageReply::Error {
            code: 1,
            detail: name.clone(),
            why: format!("user file {name:?}: not saved ({} bytes)", data.len()),
        };
    }
    let note = format!("user file {name:?}: saved ({} bytes)", data.len());
    let info = encode_file_info(
        &name,
        data.len() as u32,
        now,
        now,
        priv_flag,
        account_for(owner),
    );
    StorageReply::Results {
        results: vec![info],
        detail: name,
        note,
    }
}

pub(super) fn get_user_file(dw: Option<&std::path::Path>, r: &mut Reader<'_>) -> StorageReply {
    let _context = r.string();
    let Some(name_b) = r.string() else {
        return StorageReply::Unhandled;
    };
    let name = String::from_utf8_lossy(name_b).into_owned();
    let owner = r.u64().unwrap_or(0);
    match read_user_file_in(dw, owner, &name) {
        Some(bytes) => {
            let note = format!("user file {name:?}: served ({} bytes)", bytes.len());
            StorageReply::Results {
                results: vec![encode_file_data(&bytes)],
                detail: name,
                note,
            }
        }
        None => StorageReply::Error {
            code: NO_FILE,
            detail: name.clone(),
            why: format!("user file {name:?}: not here (BD_NO_FILE)"),
        },
    }
}

pub(super) fn get_user_file_list(dw: Option<&std::path::Path>, r: &mut Reader<'_>) -> StorageReply {
    let _context = r.string();
    let owner = r.u64().unwrap_or(0);
    let mut results = Vec::new();
    if let Some(dir) = user_dir_in(dw, owner)
        && let Ok(rd) = fs::read_dir(dir)
    {
        let mut list: Vec<(String, u32, u32)> = rd
            .flatten()
            .filter_map(|e| {
                let meta = e.metadata().ok()?;
                if !meta.is_file() || meta.len() > MAX_FILE_SIZE as u64 {
                    return None;
                }
                let name = e.file_name().to_string_lossy().into_owned();
                if is_ignored_cache_file(&name) {
                    return None;
                }
                let ts = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs() as u32)
                    .unwrap_or(0);
                Some((name, meta.len() as u32, ts))
            })
            .collect();
        list.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, size, ts) in list.into_iter().take(MAX_LIST) {
            results.push(encode_file_info(
                &name,
                size,
                ts,
                ts,
                false,
                account_for(owner),
            ));
        }
    }
    let note = format!("user file list: {} file(s)", results.len());
    StorageReply::Results {
        results,
        detail: String::new(),
        note,
    }
}

pub(super) fn get_files(dw: Option<&std::path::Path>, r: &mut Reader<'_>) -> StorageReply {
    let _context = r.string();
    let Some(user_count) = r.u32() else {
        return StorageReply::Unhandled;
    };
    let mut users = Vec::new();
    for _ in 0..(user_count as usize).min(MAX_LIST) {
        let (Some(uid), Some(plat)) = (r.u64(), r.string()) else {
            break;
        };
        users.push((uid, plat.to_vec()));
    }
    let Some(file_count) = r.u32() else {
        return StorageReply::Unhandled;
    };
    let mut results = Vec::new();
    let mut names = Vec::new();
    for i in 0..(file_count as usize).min(MAX_LIST) {
        let Some(name_b) = r.string() else { break };
        let name = String::from_utf8_lossy(name_b).into_owned();
        let (uid, plat) = users
            .get(i)
            .or_else(|| users.first())
            .map(|(u, p)| (*u, p.as_slice()))
            .unwrap_or((0, b""));
        match read_user_file_in(dw, uid, &name) {
            Some(bytes) => results.push(encode_query_result(uid, plat, &name, 0, &bytes)),
            None => results.push(encode_query_result(uid, plat, &name, NO_FILE, &[])),
        }
        names.push(name);
    }
    let detail = names.join(",");
    let note = format!(
        "batch user files ({}): {} entry(ies)",
        detail,
        results.len()
    );
    StorageReply::Results {
        results,
        detail,
        note,
    }
}

pub(super) fn upload_files(
    dw: Option<&std::path::Path>,
    task: u8,
    r: &mut Reader<'_>,
) -> StorageReply {
    let _context = r.string();
    let Some(owner) = r.u64() else {
        return StorageReply::Unhandled;
    };
    let Some(platform) = r.string() else {
        return StorageReply::Unhandled;
    };
    let Some(count) = r.u32() else {
        return StorageReply::Unhandled;
    };
    let now = unix_now();
    let mut results = Vec::new();
    let mut names = Vec::new();
    for _ in 0..(count as usize).min(MAX_LIST) {
        let Some(name_b) = r.string() else { break };
        let Some(data) = r.blob() else { break };
        let _ver = r.u32();
        let priv_flag = r.bool().unwrap_or(false);
        let name = String::from_utf8_lossy(name_b).into_owned();
        if write_user_file_in(dw, owner, &name, data).is_none() {
            crate::log!("demonware storage: write_user_file_in({name}) failed");
            continue;
        }
        if task == 18 {
            results.push(encode_context_file_info(
                now,
                now,
                priv_flag,
                account_for(owner),
                platform,
                &name,
            ));
        } else {
            results.push(encode_file2(
                priv_flag,
                account_for(owner),
                platform,
                &name,
                data,
            ));
        }
        names.push(name);
    }
    let detail = names.join(",");
    let note = format!("uploaded {} user file(s): {detail}", results.len());
    StorageReply::Results {
        results,
        detail,
        note,
    }
}

pub(super) fn list_publisher_files(storage: &StorageDirs, r: &mut Reader<'_>) -> StorageReply {
    let _context = r.string();
    let _date = r.u32();
    let num_results = r.u16().unwrap_or(0) as usize;
    let offset = r.u16().unwrap_or(0) as usize;
    let pattern = r
        .string()
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .unwrap_or_default();
    let results = list_publisher_files_in(storage, &pattern, num_results, offset);
    let note = format!(
        "list publisher files {pattern:?}: {} match(es)",
        results.len()
    );
    StorageReply::Results {
        results,
        detail: pattern,
        note,
    }
}

pub(super) fn get_publisher_file(
    storage: &StorageDirs,
    dw: Option<&std::path::Path>,
    r: &mut Reader<'_>,
) -> StorageReply {
    let _context = r.string();
    let name = r
        .string()
        .map(|n| String::from_utf8_lossy(n).into_owned())
        .unwrap_or_default();
    match read_publisher_file_in(storage, &name) {
        Some((bytes, path)) => {
            let note = format!(
                "publisher file {name:?}: served {} bytes from {}",
                bytes.len(),
                path.display()
            );
            StorageReply::Results {
                results: vec![encode_file_data(&bytes)],
                detail: name,
                note,
            }
        }
        None => {
            log_missing_publisher_hint_in(dw);
            StorageReply::Error {
                code: NO_FILE,
                detail: name.clone(),
                why: format!("publisher file {name:?}: not here (BD_NO_FILE)"),
            }
        }
    }
}
