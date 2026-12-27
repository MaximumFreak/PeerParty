//! `IStorage`, `ICloudStorage`, and `ITelemetry` implementations split from `ext.rs`.

use super::*;

// ---- IStorage ----

fn storage_files() -> Vec<(String, u32, u32)> {
    listing(root().map(|r| r.join("storage")))
}

fn storage_entry(name: *const c_char) -> Option<(String, u32, u32)> {
    let n = safe(&s(name))?;
    storage_files().into_iter().find(|(f, ..)| *f == n)
}

fn storage_name_at(index: u32) -> String {
    storage_files()
        .into_iter()
        .nth(index as usize)
        .map(|e| e.0)
        .unwrap_or_default()
}

vtable_group! {
    pub fn storage() {
        "FileShare~1" => file_share_1;
        "DownloadSharedFile~1" => download_shared_1;

        "FileWrite" fn file_write(_this: usize, name: *const c_char, data: *const u8, size: u32) {
            ours();
            let n = s(name);
            if !write_file(storage_path(&n), bytes(data, size)) {
                log!("galaxy FileWrite {n}: couldn't write it");
            }
        }
        "FileRead" fn file_read(_this: usize, name: *const c_char, data: *mut u8, size: u32) -> u32 {
            ours();
            if data.is_null() || size == 0 {
                return 0;
            }
            let Some(p) = storage_path(&s(name)) else { return 0 };
            let Ok(f) = std::fs::File::open(p) else { return 0 };
            let cap = (size as usize).min(MAX_CLOUD_FILE);
            use std::io::Read;
            let mut got = Vec::new();
            if f.take(cap as u64).read_to_end(&mut got).is_err() {
                return 0;
            }
            let n = got.len().min(cap);
            if n > 0 {
                // SAFETY: `data` is non-null and caller guarantees at least `size >= n` writable bytes; `got` is a fresh Vec.
                unsafe { std::ptr::copy_nonoverlapping(got.as_ptr(), data, n) };
            }
            n as u32
        }
        "FileDelete" fn file_delete(_this: usize, name: *const c_char) {
            ours();
            if let Some(p) = storage_path(&s(name)) {
                let _ = std::fs::remove_file(p);
            }
        }
        "FileExists" fn file_exists(_this: usize, name: *const c_char) -> bool { ours(); storage_path(&s(name)).is_some_and(|p| p.is_file()) }
        "GetFileSize" fn file_size(_this: usize, name: *const c_char) -> u32 { ours(); storage_entry(name).map_or(0, |e| e.1) }
        "GetFileTimestamp" fn file_timestamp(_this: usize, name: *const c_char) -> u32 { ours(); storage_entry(name).map_or(0, |e| e.2) }
        "GetFileCount" fn file_count(_this: usize) -> u32 { ours(); storage_files().len() as u32 }
        "GetFileNameByIndex" fn file_name_at(_this: usize, index: u32) -> *const c_char { ours(); c_str(&storage_name_at(index)) }
        "GetFileNameCopyByIndex" fn file_name_copy_at(_this: usize, index: u32, buf: *mut c_char, len: u32) { ours(); copy_out(&storage_name_at(index), buf, len) }
        "FileShare" fn file_share(_this: usize, name: *const c_char, listener: usize) {
            ours();
            crate::log_gap!("galaxy", "FileShare (shared files answered as offline)");
            let n = owned(&s(name));
            notify(FILE_SHARE, listener, move |l| virt!(l, 2, fn(*const c_char, u32), n.as_ptr(), STATS_CONNECTION_FAILURE));
        }
        "DownloadSharedFile" fn download_shared(_this: usize, id: u64, listener: usize) {
            ours();
            crate::log_gap!("galaxy", "DownloadSharedFile (shared files answered as offline)");
            notify(SHARED_FILE_DOWNLOAD, listener, move |l| virt!(l, 2, fn(u64, u32), id, STATS_CONNECTION_FAILURE));
        }
        "GetSharedFileName" fn shared_name(_this: usize, _id: u64) -> *const c_char { ours(); c_str("") }
        "GetSharedFileNameCopy" fn shared_name_copy(_this: usize, _id: u64, buf: *mut c_char, len: u32) { ours(); copy_out("", buf, len) }
        "GetSharedFileSize" fn shared_size(_this: usize, _id: u64) -> u32 { ours(); 0 }
        "GetSharedFileOwner" fn shared_owner(_this: usize, ret: *mut u64, _id: u64) -> *mut u64 {
            ours();
            if !ret.is_null() {
                // SAFETY: caller provides a writable `GalaxyID` out-pointer when non-null.
                unsafe { *ret = 0 };
            }
            ret
        }
        "SharedFileRead" fn shared_read(_this: usize, _id: u64, _data: *mut u8, _size: u32, _offset: u32) -> u32 { ours(); 0 }
        "SharedFileClose" fn shared_close(_this: usize, _id: u64) { ours(); }
        "GetDownloadedSharedFileCount" fn downloaded_count(_this: usize) -> u32 { ours(); 0 }
        "GetDownloadedSharedFileByIndex" fn downloaded_at(_this: usize, _index: u32) -> u64 { ours(); 0 }
    }
}

// ---- ICloudStorage ----

type WriteFunc = unsafe extern "C" fn(usize, *const u8, i32) -> i32;
type ReadFunc = unsafe extern "C" fn(usize, *mut u8, i32) -> i32;
type RewindFunc = unsafe extern "C" fn(usize, u32) -> i32;
/// ICloudStorage::ReadPhase.
const CHECKSUM_CALCULATING: u32 = 0;
const UPLOADING: u32 = 1;

fn cloud_at<T>(index: u32, f: impl FnOnce(&(String, u32, u32, String)) -> T) -> Option<T> {
    crate::galaxy::lock_sdk(&X, "galaxy.ext.x")
        .cloud_list
        .get(index as usize)
        .map(f)
}

fn get_succeeded(container: &str, name: &str, size: u32, listener: usize) {
    let (c, n) = (owned(container), owned(name));
    let id = owned("");
    // Before 1.148.14 the success has four arguments (no savegame id).
    let short = crate::galaxy::sdk() < (1, 148, 14);
    notify(CLOUD_STORAGE_GET_FILE, listener, move |l| {
        if short {
            virt!(
                l,
                1,
                fn(*const c_char, *const c_char, u32, u32),
                c.as_ptr(),
                n.as_ptr(),
                size,
                0
            )
        } else {
            virt!(
                l,
                1,
                fn(*const c_char, *const c_char, u32, u32, *const c_char),
                c.as_ptr(),
                n.as_ptr(),
                size,
                0,
                id.as_ptr()
            )
        }
    });
}

fn get_failed(container: &str, name: &str, reason: u32, listener: usize) {
    let (c, n) = (owned(container), owned(name));
    notify(CLOUD_STORAGE_GET_FILE, listener, move |l| {
        virt!(
            l,
            2,
            fn(*const c_char, *const c_char, u32),
            c.as_ptr(),
            n.as_ptr(),
            reason
        )
    });
}

fn cloud_read(container: &str, name: &str) -> Option<Vec<u8>> {
    use std::io::Read;
    let f = std::fs::File::open(cloud_path(container, name)?).ok()?;
    let mut buf = Vec::new();
    f.take(MAX_CLOUD_FILE as u64 + 1)
        .read_to_end(&mut buf)
        .ok()?;
    (buf.len() <= MAX_CLOUD_FILE).then_some(buf)
}

fn put_done(container: &str, name: &str, data: Option<&[u8]>, listener: usize) {
    let ok = data.is_some_and(|d| write_file(cloud_path(container, name), d));
    let (c, n) = (owned(container), owned(name));
    let reason = if data.is_some() {
        CLOUD_PUT_CONNECTION_FAILURE
    } else {
        CLOUD_READ_FUNC_ERROR
    };
    notify(CLOUD_STORAGE_PUT_FILE, listener, move |l| {
        if ok {
            virt!(
                l,
                1,
                fn(*const c_char, *const c_char),
                c.as_ptr(),
                n.as_ptr()
            )
        } else {
            virt!(
                l,
                2,
                fn(*const c_char, *const c_char, u32),
                c.as_ptr(),
                n.as_ptr(),
                reason
            )
        }
    });
}

/// Everything `read` hands out, or None when it fails.
fn read_all(param: usize, read: usize) -> Option<Vec<u8>> {
    if read == 0 {
        return None;
    }
    // SAFETY: `read` is a non-null `ICloudStorage::ReadFunc` supplied by the caller.
    let read: ReadFunc = unsafe { std::mem::transmute(read) };
    let mut out = Vec::new();
    let mut chunk = vec![0u8; 64 << 10];
    loop {
        // SAFETY: `chunk` is a writable buffer of `chunk.len()` bytes; `param` is the caller's opaque context.
        let n = unsafe { read(param, chunk.as_mut_ptr(), chunk.len() as i32) };
        if n < 0 {
            return None;
        }
        if n == 0 {
            return Some(out);
        }
        let take = (n as usize).min(chunk.len());
        if out.len().saturating_add(take) > MAX_CLOUD_FILE {
            return None;
        }
        out.extend_from_slice(&chunk[..take]);
    }
}

/// Rewinds the caller's stream for `phase`; returns true when no rewind callback was
/// supplied or it returned 0 (success per ICloudStorage::RewindFunc).
fn rewind(param: usize, f: usize, phase: u32) -> bool {
    if f == 0 {
        return true;
    }
    // SAFETY: `f` is a non-null `ICloudStorage::RewindFunc` supplied by the caller.
    let f: RewindFunc = unsafe { std::mem::transmute(f) };
    // SAFETY: `param` is the caller's opaque callback context; `phase` is a valid `ReadPhase`.
    unsafe { f(param, phase) == 0 }
}

vtable_group! {
    pub fn cloud_storage() {
        // 1.148.6 (metadata keys and values) and 1.148.14 (savegame type and time): one argument fewer.
        "PutFile~7@4" => cloud_put_buffer_7;
        "PutFile~8@5" => cloud_put_func_8;
        // 1.148.x: no expected hash.
        "DeleteFile~3@2" => cloud_delete_3;

        "OpenSavegame" | "CloseSavegame" fn nothing(_this: usize) { ours(); }
        "GetFileList" fn cloud_list(_this: usize, container: *const c_char, listener: usize) {
            ours();
            let c = s(container);
            let files: Vec<(String, u32, u32, String)> = listing(root().zip(safe(&c)).map(|(r, c)| r.join("cloud").join(c)))
                .into_iter()
                .map(|(n, size, t)| {
                    let hash = cloud_path(&c, &n)
                        .and_then(|p| {
                            use std::io::Read;
                            let f = std::fs::File::open(p).ok()?;
                            let len = f.metadata().ok()?.len();
                            if len > MAX_CLOUD_FILE as u64 {
                                return None;
                            }
                            let mut buf = Vec::with_capacity(len as usize);
                            f.take(MAX_CLOUD_FILE as u64).read_to_end(&mut buf).ok()?;
                            Some(buf)
                        })
                        .map(|d| crate::util::crypto::md5_hex(&d))
                        .unwrap_or_default();
                    (n, size, t, hash)
                })
                .collect();
            let count = files.len() as u32;
            let used = files.iter().fold(0u32, |a, f| a.saturating_add(f.1));
            crate::galaxy::lock_sdk(&X, "galaxy.ext.x").cloud_list = files;
            // GOG's default quota is 200 MB a game.
            notify(CLOUD_STORAGE_GET_FILE_LIST, listener, move |l| virt!(l, 1, fn(u32, u32, u32), count, 200 << 20, used));
        }
        "GetFileNameByIndex" fn cloud_name_at(_this: usize, index: u32) -> *const c_char { ours(); c_str(&cloud_at(index, |e| e.0.clone()).unwrap_or_default()) }
        "GetFileSizeByIndex" fn cloud_size_at(_this: usize, index: u32) -> u32 { ours(); cloud_at(index, |e| e.1).unwrap_or(0) }
        "GetFileTimestampByIndex" fn cloud_time_at(_this: usize, index: u32) -> u32 { ours(); cloud_at(index, |e| e.2).unwrap_or(0) }
        "GetFileHashByIndex" fn cloud_hash_at(_this: usize, index: u32) -> *const c_char { ours(); c_str(&cloud_at(index, |e| e.3.clone()).unwrap_or_default()) }
        // MSVC puts overloads in reverse order: the buffer forms come first.
        "GetFile~5@4#1" fn cloud_get_buffer(_this: usize, container: *const c_char, name: *const c_char, buf: *mut u8, len: u32, listener: usize) {
            ours();
            let (c, n) = (s(container), s(name));
            match cloud_read(&c, &n) {
                None => get_failed(&c, &n, CLOUD_NOT_FOUND, listener),
                Some(d) if d.len() > len as usize || (!d.is_empty() && buf.is_null()) => {
                    get_failed(&c, &n, CLOUD_BUFFER_TOO_SMALL, listener)
                }
                Some(d) => {
                    if !d.is_empty() {
                        // SAFETY: `d.len() <= len` and `buf` was checked non-null above; `d` is a fresh Vec.
                        unsafe { std::ptr::copy_nonoverlapping(d.as_ptr(), buf, d.len()) };
                    }
                    get_succeeded(&c, &n, d.len() as u32, listener);
                }
            }
        }
        "GetFile~5@4#2" fn cloud_get_func(_this: usize, container: *const c_char, name: *const c_char, param: usize, write: usize, listener: usize) {
            ours();
            let (c, n) = (s(container), s(name));
            let Some(d) = cloud_read(&c, &n) else { return get_failed(&c, &n, CLOUD_NOT_FOUND, listener) };
            if !d.is_empty() && write == 0 {
                return get_failed(&c, &n, CLOUD_WRITE_FUNC_ERROR, listener);
            }
            if write != 0 {
                // SAFETY: `write` is a non-null `ICloudStorage::WriteFunc` supplied by the caller.
                let write: WriteFunc = unsafe { std::mem::transmute(write) };
                for chunk in d.chunks(64 << 10) {
                    // SAFETY: `chunk` is a valid readable slice and `param` is the caller's opaque context.
                    if unsafe { write(param, chunk.as_ptr(), chunk.len() as i32) } < 0 {
                        return get_failed(&c, &n, CLOUD_WRITE_FUNC_ERROR, listener);
                    }
                }
            }
            get_succeeded(&c, &n, d.len() as u32, listener);
        }
        "GetFileMetadata" fn cloud_metadata(_this: usize, container: *const c_char, name: *const c_char, listener: usize) {
            ours();
            let (c, n) = (s(container), s(name));
            match cloud_path(&c, &n)
                .and_then(|p| std::fs::metadata(p).ok())
                .filter(|m| m.is_file() && m.len() <= MAX_CLOUD_FILE as u64)
                .and_then(|m| u32::try_from(m.len()).ok())
            {
                Some(len) => get_succeeded(&c, &n, len, listener),
                None => get_failed(&c, &n, CLOUD_NOT_FOUND, listener),
            }
        }
        "PutFile~8@4" fn cloud_put_buffer(_this: usize, container: *const c_char, name: *const c_char, buf: *const u8, len: u32, listener: usize, _kind: u32, _time: u32, _hash: *const c_char) {
            ours();
            put_done(&s(container), &s(name), Some(bytes(buf, len)), listener);
        }
        "PutFile~9@5" fn cloud_put_func(_this: usize, container: *const c_char, name: *const c_char, param: usize, read: usize, rewind_f: usize, listener: usize, _kind: u32, _time: u32, _hash: *const c_char) {
            ours();
            let data = if rewind(param, rewind_f, UPLOADING) { read_all(param, read) } else { None };
            put_done(&s(container), &s(name), data.as_deref(), listener);
        }
        "CalculateHash~4" fn hash_buffer(_this: usize, buf: *const u8, len: u32, out: *mut c_char, size: u32) {
            ours();
            copy_out(&crate::util::crypto::md5_hex(bytes(buf, len)), out, size);
        }
        "CalculateHash~5" fn hash_func(_this: usize, param: usize, read: usize, rewind_f: usize, out: *mut c_char, size: u32) {
            ours();
            if !rewind(param, rewind_f, CHECKSUM_CALCULATING) {
                copy_out("", out, size);
                return;
            }
            let Some(data) = read_all(param, read) else {
                copy_out("", out, size);
                return;
            };
            copy_out(&crate::util::crypto::md5_hex(&data), out, size);
        }
        "DeleteFile" fn cloud_delete(_this: usize, container: *const c_char, name: *const c_char, listener: usize, _hash: *const c_char) {
            ours();
            let (c, n) = (s(container), s(name));
            let ok = cloud_path(&c, &n).is_some_and(|p| std::fs::remove_file(p).is_ok());
            let (cc, nn) = (owned(&c), owned(&n));
            notify(CLOUD_STORAGE_DELETE_FILE, listener, move |l| {
                if ok {
                    virt!(l, 1, fn(*const c_char, *const c_char), cc.as_ptr(), nn.as_ptr())
                } else {
                    virt!(l, 2, fn(*const c_char, *const c_char, u32), cc.as_ptr(), nn.as_ptr(), CLOUD_NOT_FOUND)
                }
            });
        }
    }
}

// ---- ITelemetry ----

fn visit() -> String {
    let mut x = crate::galaxy::lock_sdk(&X, "galaxy.ext.x");
    if x.visit.is_empty() {
        x.visit = format!("{:016x}", *SESSION ^ now() as u64);
    }
    x.visit.clone()
}

vtable_group! {
    pub fn telemetry() {
        "AddObjectParam" => noop_for_name;
        "AddArrayParam" => noop_for_name;
        "CloseParam" => nothing;
        "ClearParams" => nothing;
        "SetSamplingClass" => noop_for_name;

        "AddStringParam" fn param_2(_this: usize, _name: *const c_char, _value: *const c_char) { ours(); }
        "AddIntParam" fn param_int(_this: usize, _name: *const c_char, _value: i32) { ours(); }
        "AddFloatParam" fn param_float(_this: usize, _name: *const c_char, _value: f64) { ours(); }
        "AddBoolParam" fn param_bool(_this: usize, _name: *const c_char, _value: bool) { ours(); }
        "SendTelemetryEvent" | "SendAnonymousTelemetryEvent" fn send_event(_this: usize, kind: *const c_char, listener: usize) -> u32 {
            ours();
            let index = NEXT_INDEX.fetch_add(1, Ordering::Relaxed);
            let k = owned(&s(kind));
            notify(TELEMETRY_EVENT_SEND, listener, move |l| virt!(l, 1, fn(*const c_char, u32), k.as_ptr(), index));
            index
        }
        "GetVisitID" fn visit_id(_this: usize) -> *const c_char { ours(); c_str(&visit()) }
        "GetVisitIDCopy" fn visit_id_copy(_this: usize, buf: *mut c_char, len: u32) { ours(); copy_out(&visit(), buf, len) }
        "ResetVisitID" fn reset_visit(_this: usize) { ours(); crate::galaxy::lock_sdk(&X, "galaxy.ext.x").visit.clear(); }
    }
}

vmethod! { fn noop_for_name(_this: usize, _name: *const c_char) { ours(); } }

legacy_forward! {
    fn file_share_1(name: *const c_char) => file_share(..., 0);
    fn download_shared_1(id: u64) => download_shared(..., 0);
    fn cloud_put_buffer_7(this: usize, container: *const c_char, name: *const c_char, buf: *const u8, len: u32, listener: usize, _a: usize, _b: usize) => cloud_put_buffer(this, container, name, buf, len, listener, 0, 0, std::ptr::null());
    fn cloud_put_func_8(this: usize, container: *const c_char, name: *const c_char, param: usize, read: usize, rewind_f: usize, listener: usize, _a: usize, _b: usize) => cloud_put_func(this, container, name, param, read, rewind_f, listener, 0, 0, std::ptr::null());
    fn cloud_delete_3(this: usize, container: *const c_char, name: *const c_char, listener: usize) => cloud_delete(this, container, name, listener, std::ptr::null());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_all_rejects_null_read_func() {
        assert!(read_all(0, 0).is_none());
    }
}
