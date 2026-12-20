//! Title Storage and Player Data Storage, answered from disk: every call completes, the
//! way Epic's would (a game can wait on a TitleStorage read before it goes online,
//! and a call that never completes left it on "Connecting" for good).
//!
//! - Player Data Storage (the player's own cloud files) lives in
//!   `%LOCALAPPDATA%\peerparty\eos-storage\<product>\player\<LAN id>\`: writes, reads,
//!   queries, copies of metadata, duplicates and deletes all work there.
//! - Title Storage (files the developer uploads to Epic) is read from
//!   `...\<product>\title\`, empty unless someone puts files there; a missing file is
//!   EOS_NotFound, which games handle as "no such file", not as a hang.
//!
//! Layouts are the EOS SDK's (eos_titlestorage_types.h, eos_playerdatastorage_types.h);
//! read and write callbacks get chunks of the size the game asked for.

use std::ffi::c_char;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use super::abi::result::*;
use super::{call, hand_out, ids, lan, later, owned_str, release, trace};
use crate::util::crypto::md5_hex;

const CANCELED: i32 = 17;
const REQUEST_IN_PROGRESS: i32 = 39;
const FAILED: i32 = 38; // EOS_InvalidState

/// EOS_TitleStorage_EReadResult / EOS_PlayerDataStorage_EReadResult.
const READ_CONTINUE: i32 = 1;
const READ_CANCEL: i32 = 3;
/// EOS_PlayerDataStorage_EWriteResult.
const WRITE_CONTINUE: i32 = 1;
const WRITE_COMPLETE: i32 = 2;
const WRITE_CANCEL: i32 = 4;

pub fn resolve(name: &str) -> Option<usize> {
    let f: usize = match name {
        "EOS_TitleStorage_QueryFile" => title_query_file as *const () as usize,
        "EOS_PlayerDataStorage_QueryFile" => player_query_file as *const () as usize,
        "EOS_TitleStorage_QueryFileList" => title_query_list as *const () as usize,
        "EOS_PlayerDataStorage_QueryFileList" => player_query_list as *const () as usize,
        "EOS_TitleStorage_GetFileMetadataCount" => title_count as *const () as usize,
        "EOS_PlayerDataStorage_GetFileMetadataCount" => player_count as *const () as usize,
        "EOS_TitleStorage_CopyFileMetadataAtIndex" => title_copy_at as *const () as usize,
        "EOS_PlayerDataStorage_CopyFileMetadataAtIndex" => player_copy_at as *const () as usize,
        "EOS_TitleStorage_CopyFileMetadataByFilename" => title_copy_by_name as *const () as usize,
        "EOS_PlayerDataStorage_CopyFileMetadataByFilename" => {
            player_copy_by_name as *const () as usize
        }
        "EOS_TitleStorage_FileMetadata_Release" | "EOS_PlayerDataStorage_FileMetadata_Release" => {
            free as *const () as usize
        }
        "EOS_TitleStorage_ReadFile" => title_read as *const () as usize,
        "EOS_PlayerDataStorage_ReadFile" => player_read as *const () as usize,
        "EOS_PlayerDataStorage_WriteFile" => player_write as *const () as usize,
        "EOS_PlayerDataStorage_DeleteFile" => player_delete as *const () as usize,
        "EOS_PlayerDataStorage_DuplicateFile" => player_duplicate as *const () as usize,
        "EOS_TitleStorage_DeleteCache" | "EOS_PlayerDataStorage_DeleteCache" => {
            delete_cache as *const () as usize
        }
        "EOS_TitleStorageFileTransferRequest_GetFileRequestState"
        | "EOS_PlayerDataStorageFileTransferRequest_GetFileRequestState" => {
            request_state as *const () as usize
        }
        "EOS_TitleStorageFileTransferRequest_GetFilename"
        | "EOS_PlayerDataStorageFileTransferRequest_GetFilename" => {
            request_filename as *const () as usize
        }
        "EOS_TitleStorageFileTransferRequest_CancelRequest"
        | "EOS_PlayerDataStorageFileTransferRequest_CancelRequest" => {
            request_cancel as *const () as usize
        }
        "EOS_TitleStorageFileTransferRequest_Release"
        | "EOS_PlayerDataStorageFileTransferRequest_Release" => {
            request_release as *const () as usize
        }
        _ => return None,
    };
    Some(f)
}

#[derive(Clone, Copy, PartialEq)]
enum Store {
    Title,
    Player,
}

fn dir(store: Store) -> Option<PathBuf> {
    let product = super::product_id();
    let product = if product.is_empty() {
        "unknown".to_string()
    } else {
        product
    };
    let root = crate::util::local_store::sdk_dir("eos-storage")?.join(local_store_name(&product)?);
    Some(match store {
        Store::Title => root.join("title"),
        Store::Player => root.join("player").join(lan()?.me().hex()),
    })
}

/// A file name the game gave, kept to one ordinary file (`local_store::file_name`).
fn safe_name(name: &str) -> Option<String> {
    crate::util::local_store::file_name(name)
}

/// The product id as one folder's name (it's the game's to say).
fn local_store_name(product: &str) -> Option<String> {
    crate::util::local_store::file_name(product)
}

fn path(store: Store, name: &str) -> Option<PathBuf> {
    Some(dir(store)?.join(safe_name(name)?))
}

/// The store's files, sorted by name.
fn files(store: Store) -> Vec<String> {
    let Some(d) = dir(store) else {
        return Vec::new();
    };
    let mut v: Vec<String> = std::fs::read_dir(d)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    v.sort();
    v
}

fn me_id() -> usize {
    lan().map_or(0, |l| ids::puid(l.me()))
}

unsafe fn text(p: *const c_char) -> String {
    unsafe { ids::text(p) }.unwrap_or_default()
}

// ---- options and callback infos ----

#[repr(C)]
struct NameOptions {
    api: i32,
    local: usize,
    filename: *const c_char,
}

#[repr(C)]
struct IndexOptions {
    api: i32,
    local: usize,
    index: u32,
}

#[repr(C)]
struct DuplicateOptions {
    api: i32,
    local: usize,
    source: *const c_char,
    destination: *const c_char,
}

#[repr(C)]
struct TransferOptions {
    api: i32,
    local: usize,
    filename: *const c_char,
    chunk: u32,
    data_callback: usize,
    progress_callback: usize,
}

#[repr(C)]
struct Done {
    result: i32,
    client_data: usize,
    local: usize,
}

#[repr(C)]
struct ListDone {
    result: i32,
    client_data: usize,
    local: usize,
    count: u32,
}

#[repr(C)]
struct FileDone {
    result: i32,
    client_data: usize,
    local: usize,
    filename: *const c_char,
}

#[repr(C)]
struct ReadData {
    client_data: usize,
    local: usize,
    filename: *const c_char,
    total: u32,
    last: i32,
    length: u32,
    data: *const u8,
}

#[repr(C)]
struct WriteData {
    client_data: usize,
    local: usize,
    filename: *const c_char,
    buffer_length: u32,
}

#[repr(C)]
struct Progress {
    client_data: usize,
    local: usize,
    filename: *const c_char,
    transferred: u32,
    total: u32,
}

#[repr(C)]
struct TitleMetadata {
    api: i32,
    size: u32,
    md5: *const c_char,
    filename: *const c_char,
    unencrypted: u32,
}

#[repr(C)]
struct PlayerMetadata {
    api: i32,
    size: u32,
    md5: *const c_char,
    filename: *const c_char,
    last_modified: i64,
    unencrypted: u32,
}

/// A file transfer handle: its name, and whether it has finished or was canceled.
struct Request {
    filename: String,
    done: AtomicBool,
    canceled: AtomicBool,
}

fn complete(cb: usize, info: Done) {
    later(move || unsafe { call(cb, &info) });
}

// ---- queries and metadata ----

fn query_file(store: Store, o: *const NameOptions, cd: usize, cb: usize) {
    let name = if o.is_null() {
        String::new()
    } else {
        unsafe { text((*o).filename) }
    };
    let found = path(store, &name).is_some_and(|p| p.is_file());
    trace("EOS_*Storage_QueryFile", || format!("{name} found={found}"));
    complete(
        cb,
        Done {
            result: if found { SUCCESS } else { NOT_FOUND },
            client_data: cd,
            local: me_id(),
        },
    );
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn title_query_file(_h: usize, o: *const NameOptions, cd: usize, cb: usize) {
        query_file(Store::Title, o, cd, cb);
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn player_query_file(_h: usize, o: *const NameOptions, cd: usize, cb: usize) {
        query_file(Store::Player, o, cd, cb);
    }
}

fn query_list(store: Store, cd: usize, cb: usize) {
    let count = files(store).len() as u32;
    later(move || {
        let info = ListDone {
            result: SUCCESS,
            client_data: cd,
            local: me_id(),
            count,
        };
        unsafe { call(cb, &info) };
    });
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn title_query_list(_h: usize, _o: usize, cd: usize, cb: usize) {
        query_list(Store::Title, cd, cb);
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn player_query_list(_h: usize, _o: usize, cd: usize, cb: usize) {
        query_list(Store::Player, cd, cb);
    }
}

crate::sys::ffi::ffi_fn! {
    /// TitleStorage returns the count itself.
    unsafe extern "system" fn title_count(_h: usize, _o: usize) -> u32 {
        files(Store::Title).len() as u32
    }
}

crate::sys::ffi::ffi_fn! {
    /// PlayerDataStorage returns a result and writes the count.
    unsafe extern "system" fn player_count(_h: usize, _o: usize, out: *mut i32) -> i32 {
        if out.is_null() {
            return INVALID_PARAMETERS;
        }
        unsafe { *out = files(Store::Player).len() as i32 };
        SUCCESS
    }
}

fn metadata(store: Store, name: &str) -> Option<usize> {
    let p = path(store, name)?;
    let data = std::fs::read(&p).ok()?;
    let mut keep = Vec::new();
    let md5 = owned_str(&mut keep, &md5_hex(&data));
    let filename = owned_str(&mut keep, name);
    let size = data.len() as u32;
    Some(match store {
        Store::Title => hand_out(
            TitleMetadata {
                api: 2,
                size,
                md5,
                filename,
                unencrypted: size,
            },
            keep,
        ),
        Store::Player => {
            let modified = std::fs::metadata(&p)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(-1, |d| d.as_secs() as i64);
            hand_out(
                PlayerMetadata {
                    api: 3,
                    size,
                    md5,
                    filename,
                    last_modified: modified,
                    unencrypted: size,
                },
                keep,
            )
        }
    })
}

fn copy_at(store: Store, o: *const IndexOptions, out: *mut usize) -> i32 {
    if out.is_null() || o.is_null() {
        return INVALID_PARAMETERS;
    }
    unsafe { *out = 0 };
    let Some(name) = files(store).into_iter().nth(unsafe { (*o).index } as usize) else {
        return NOT_FOUND;
    };
    match metadata(store, &name) {
        Some(m) => {
            unsafe { *out = m };
            SUCCESS
        }
        None => NOT_FOUND,
    }
}

fn copy_by_name(store: Store, o: *const NameOptions, out: *mut usize) -> i32 {
    if out.is_null() || o.is_null() {
        return INVALID_PARAMETERS;
    }
    unsafe { *out = 0 };
    match metadata(store, &unsafe { text((*o).filename) }) {
        Some(m) => {
            unsafe { *out = m };
            SUCCESS
        }
        None => NOT_FOUND,
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn title_copy_at(_h: usize, o: *const IndexOptions, out: *mut usize) -> i32 {
        copy_at(Store::Title, o, out)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn player_copy_at(_h: usize, o: *const IndexOptions, out: *mut usize) -> i32 {
        copy_at(Store::Player, o, out)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn title_copy_by_name(_h: usize, o: *const NameOptions, out: *mut usize) -> i32 {
        copy_by_name(Store::Title, o, out)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn player_copy_by_name(_h: usize, o: *const NameOptions, out: *mut usize) -> i32 {
        copy_by_name(Store::Player, o, out)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn free(p: usize) {
        release(p);
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn delete_cache(_h: usize, _o: usize, cd: usize, cb: usize) -> i32 {
        complete(cb, Done { result: SUCCESS, client_data: cd, local: me_id() });
        SUCCESS
    }
}

// ---- transfers ----

/// Transfers the game holds a handle to, by that handle. The handle is the request's
/// address, but nothing reads it as one: the game may release a handle while its
/// transfer is still running (the SDK allows it), and may hand back one it never got.
/// The transfer keeps its own share of the request, and a handle not in here is no
/// request at all.
static REQUESTS: peerparty_core::sync::traced::Mutex<Vec<std::sync::Arc<Request>>> =
    peerparty_core::sync::traced::Mutex::new("eos.storage.requests", Vec::new());

fn new_request(filename: &str) -> std::sync::Arc<Request> {
    let r = std::sync::Arc::new(Request {
        filename: filename.to_string(),
        done: AtomicBool::new(false),
        canceled: AtomicBool::new(false),
    });
    super::lock_sdk(&REQUESTS, "eos.storage.requests").push(r.clone());
    r
}

fn handle_of(r: &std::sync::Arc<Request>) -> usize {
    std::sync::Arc::as_ptr(r) as usize
}

fn request(h: usize) -> Option<std::sync::Arc<Request>> {
    super::lock_sdk(&REQUESTS, "eos.storage.requests")
        .iter()
        .find(|r| handle_of(r) == h)
        .cloned()
}

fn read(store: Store, o: *const TransferOptions, cd: usize, cb: usize) -> usize {
    if o.is_null() {
        return 0;
    }
    let o = unsafe { &*o };
    let name = unsafe { text(o.filename) };
    let (chunk, data_cb, progress_cb) = (
        if o.chunk == 0 { 4096 } else { o.chunk } as usize,
        o.data_callback,
        o.progress_callback,
    );
    let req = new_request(&name);
    let handle = handle_of(&req);
    let data = path(store, &name).and_then(|p| std::fs::read(p).ok());
    trace(
        if store == Store::Title {
            "EOS_TitleStorage_ReadFile"
        } else {
            "EOS_PlayerDataStorage_ReadFile"
        },
        || {
            format!(
                "{name}: {}",
                data.as_ref()
                    .map_or("not found".to_string(), |d| format!("{} bytes", d.len()))
            )
        },
    );
    later(move || {
        let c_name = std::ffi::CString::new(name.replace('\0', "")).unwrap_or_default();
        let local = me_id();
        let canceled = || req.canceled.load(Ordering::Relaxed);
        let result = match &data {
            None => NOT_FOUND,
            Some(d) => match u32::try_from(d.len()) {
                Err(_) => LIMIT_EXCEEDED,
                Ok(total) => {
                    let mut at = 0usize;
                    let mut result = SUCCESS;
                    loop {
                        if canceled() {
                            result = CANCELED;
                            break;
                        }
                        let end = at.saturating_add(chunk).min(d.len());
                        let info = ReadData {
                            client_data: cd,
                            local,
                            filename: c_name.as_ptr(),
                            total,
                            last: (end == d.len()) as i32,
                            length: (end - at) as u32,
                            data: if end == at {
                                std::ptr::null()
                            } else {
                                d[at..].as_ptr()
                            },
                        };
                        let answer = if data_cb == 0 {
                            READ_CONTINUE
                        } else {
                            let f: unsafe extern "system" fn(*const ReadData) -> i32 =
                                unsafe { std::mem::transmute(data_cb) };
                            unsafe { f(&info) }
                        };
                        if progress_cb != 0 {
                            let p = Progress {
                                client_data: cd,
                                local,
                                filename: c_name.as_ptr(),
                                transferred: end as u32,
                                total,
                            };
                            unsafe { call(progress_cb, &p) };
                        }
                        if answer != READ_CONTINUE {
                            result = if answer == READ_CANCEL {
                                CANCELED
                            } else {
                                FAILED
                            };
                            break;
                        }
                        if canceled() {
                            result = CANCELED;
                            break;
                        }
                        at = end;
                        if at >= d.len() {
                            break;
                        }
                    }
                    result
                }
            },
        };
        req.done.store(true, Ordering::Relaxed);
        let info = FileDone {
            result,
            client_data: cd,
            local,
            filename: c_name.as_ptr(),
        };
        unsafe { call(cb, &info) };
    });
    handle
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn title_read(_h: usize, o: *const TransferOptions, cd: usize, cb: usize) -> usize {
        read(Store::Title, o, cd, cb)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn player_read(_h: usize, o: *const TransferOptions, cd: usize, cb: usize) -> usize {
        read(Store::Player, o, cd, cb)
    }
}

/// Bound per-chunk write buffer allocation so a corrupt or oversized chunk size cannot OOM.
const MAX_WRITE_CHUNK: usize = 1024 * 1024;

fn write_chunk_size(requested: u32) -> usize {
    if requested == 0 {
        4096
    } else {
        (requested as usize).min(MAX_WRITE_CHUNK)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn player_write(_h: usize, o: *const TransferOptions, cd: usize, cb: usize) -> usize {
        if o.is_null() {
            return 0;
        }
        let o = unsafe { &*o };
        let name = unsafe { text(o.filename) };
        let (chunk, data_cb, progress_cb) = (write_chunk_size(o.chunk), o.data_callback, o.progress_callback);
        let req = new_request(&name);
        let handle = handle_of(&req);
        trace("EOS_PlayerDataStorage_WriteFile", || name.clone());
        later(move || {
            let c_name = std::ffi::CString::new(name.replace('\0', "")).unwrap_or_default();
            let local = me_id();
            let mut contents = Vec::new();
            let mut buf = vec![0u8; chunk];
            let mut result = SUCCESS;
            loop {
                if req.canceled.load(Ordering::Relaxed) {
                    result = CANCELED;
                    break;
                }
                let info = WriteData { client_data: cd, local, filename: c_name.as_ptr(), buffer_length: chunk as u32 };
                let mut written = 0u32;
                let answer = if data_cb == 0 {
                    WRITE_COMPLETE
                } else {
                    let f: unsafe extern "system" fn(*const WriteData, *mut u8, *mut u32) -> i32 = unsafe { std::mem::transmute(data_cb) };
                    unsafe { f(&info, buf.as_mut_ptr(), &mut written) }
                };
                contents.extend_from_slice(&buf[..(written as usize).min(chunk)]);
                if progress_cb != 0 {
                    let p = Progress { client_data: cd, local, filename: c_name.as_ptr(), transferred: contents.len() as u32, total: contents.len() as u32 };
                    unsafe { call(progress_cb, &p) };
                }
                if req.canceled.load(Ordering::Relaxed) {
                    result = CANCELED;
                    break;
                }
                match answer {
                    WRITE_CONTINUE => continue,
                    WRITE_COMPLETE => break,
                    WRITE_CANCEL => {
                        result = CANCELED;
                        break;
                    }
                    _ => {
                        result = FAILED;
                        break;
                    }
                }
            }
            if result == SUCCESS {
                let saved = path(Store::Player, &name).and_then(|p| {
                    std::fs::create_dir_all(p.parent()?).ok()?;
                    crate::ipc::local_store("EOS", &p);
                    crate::saves::write_whole(&p, &contents).ok()
                });
                if saved.is_none() {
                    result = FAILED;
                }
            }
            req.done.store(true, Ordering::Relaxed);
            let info = FileDone { result, client_data: cd, local, filename: c_name.as_ptr() };
            unsafe { call(cb, &info) };
        });
        handle
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn player_delete(_h: usize, o: *const NameOptions, cd: usize, cb: usize) {
        let name = if o.is_null() { String::new() } else { unsafe { text((*o).filename) } };
        let ok = path(Store::Player, &name).is_some_and(|p| std::fs::remove_file(p).is_ok());
        complete(cb, Done { result: if ok { SUCCESS } else { NOT_FOUND }, client_data: cd, local: me_id() });
    }
}

fn duplicate_file(src: &std::path::Path, dst: &std::path::Path) -> bool {
    if src == dst {
        return src.is_file();
    }
    let Ok(bytes) = std::fs::read(src) else {
        return false;
    };
    crate::saves::write_whole(dst, &bytes).is_ok()
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn player_duplicate(_h: usize, o: *const DuplicateOptions, cd: usize, cb: usize) {
        let ok = !o.is_null() && {
            let (src, dst) = unsafe { (text((*o).source), text((*o).destination)) };
            matches!((path(Store::Player, &src), path(Store::Player, &dst)), (Some(s), Some(d)) if duplicate_file(&s, &d))
        };
        complete(cb, Done { result: if ok { SUCCESS } else { NOT_FOUND }, client_data: cd, local: me_id() });
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn request_state(h: usize) -> i32 {
        match request(h) {
            Some(r) if r.canceled.load(Ordering::Relaxed) => CANCELED,
            Some(r) if r.done.load(Ordering::Relaxed) => SUCCESS,
            Some(_) => REQUEST_IN_PROGRESS,
            None => INVALID_PARAMETERS,
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn request_filename(h: usize, size: u32, out: *mut c_char, out_len: *mut i32) -> i32 {
        let Some(r) = request(h) else { return INVALID_PARAMETERS };
        let bytes = r.filename.as_bytes();
        let Some(need_usize) = bytes.len().checked_add(1) else {
            return LIMIT_EXCEEDED;
        };
        let Ok(need_i32) = i32::try_from(need_usize) else {
            return LIMIT_EXCEEDED;
        };
        if !out_len.is_null() {
            unsafe { *out_len = need_i32 };
        }
        if out.is_null() || (size as usize) < need_usize {
            return LIMIT_EXCEEDED;
        }
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), out as *mut u8, bytes.len());
            *out.add(bytes.len()) = 0;
        }
        SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn request_cancel(h: usize) -> i32 {
        match request(h) {
            Some(r) => {
                r.canceled.store(true, Ordering::Relaxed);
                SUCCESS
            }
            None => INVALID_PARAMETERS,
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn request_release(h: usize) {
        super::lock_sdk(&REQUESTS, "eos.storage.requests").retain(|r| handle_of(r) != h);
    }
}

#[cfg(test)]
mod tests {
    /// A handle is looked up, never read as an address: one the game released (the SDK
    /// lets it, mid-transfer) or never had is no request, and the transfer's own share
    /// of a released request is still good.
    #[test]
    fn released_and_made_up_transfer_handles_are_refused() {
        use super::*;
        let req = new_request("save.dat");
        let h = handle_of(&req);
        unsafe {
            assert_eq!(request_state(h), REQUEST_IN_PROGRESS);
            assert_eq!(request_state(0), INVALID_PARAMETERS);
            assert_eq!(request_state(0xdead_beef), INVALID_PARAMETERS);
            assert_eq!(request_cancel(0x1000), INVALID_PARAMETERS);
            request_release(h);
            assert_eq!(request_state(h), INVALID_PARAMETERS);
            assert_eq!(request_cancel(h), INVALID_PARAMETERS);
            let mut len = 0i32;
            assert_eq!(
                request_filename(h, 0, std::ptr::null_mut(), &mut len),
                INVALID_PARAMETERS
            );
        }
        // What the running transfer holds outlives the handle.
        req.done.store(true, Ordering::Relaxed);
        assert_eq!(req.filename, "save.dat");
    }

    #[test]
    fn title_and_player_query_file_resolve_to_distinct_handlers() {
        use super::*;
        let title = resolve("EOS_TitleStorage_QueryFile");
        let player = resolve("EOS_PlayerDataStorage_QueryFile");
        assert!(title.is_some() && player.is_some() && title != player);
    }

    #[test]
    fn request_lifecycle_filename_bounds_and_cancel() {
        use super::*;
        let req = new_request("slot_01.sav");
        let h = handle_of(&req);
        let mut buf = [0 as c_char; 32];
        let mut out_len = 0i32;

        unsafe {
            assert_eq!(request_state(h), REQUEST_IN_PROGRESS);
            // Too small buffer -> LIMIT_EXCEEDED and reports required size (12).
            assert_eq!(
                request_filename(h, 4, buf.as_mut_ptr(), &mut out_len),
                LIMIT_EXCEEDED
            );
            assert_eq!(out_len, 12);
            // Null buffer -> LIMIT_EXCEEDED.
            assert_eq!(
                request_filename(h, 32, std::ptr::null_mut(), &mut out_len),
                LIMIT_EXCEEDED
            );
            // Exact fit -> SUCCESS + NUL-terminated string.
            assert_eq!(
                request_filename(h, 12, buf.as_mut_ptr(), &mut out_len),
                SUCCESS
            );
            assert_eq!(
                std::ffi::CStr::from_ptr(buf.as_ptr()).to_str().unwrap(),
                "slot_01.sav"
            );
            // Null out_len is still tolerated safely.
            assert_eq!(
                request_filename(h, 12, buf.as_mut_ptr(), std::ptr::null_mut()),
                SUCCESS
            );

            assert_eq!(request_cancel(h), SUCCESS);
            assert_eq!(request_state(h), CANCELED);
            request_release(h);
        }

        let req2 = new_request("done.sav");
        let h2 = handle_of(&req2);
        req2.done.store(true, Ordering::Relaxed);
        assert_eq!(unsafe { request_state(h2) }, SUCCESS);
        unsafe { request_release(h2) };
    }

    #[test]
    fn safe_name_and_null_option_guards_and_delete_cache() {
        let _guard = super::super::test_lock();
        use super::*;
        use std::sync::atomic::AtomicI32;

        assert!(safe_name("save_01.dat").is_some());
        assert!(safe_name("").is_none());
        assert!(safe_name(".").is_none());
        assert!(safe_name("..").is_none());
        assert_eq!(safe_name("../escape").as_deref(), Some(".._escape"));
        assert_eq!(safe_name("sub/file").as_deref(), Some("sub_file"));
        assert_eq!(safe_name("sub\\file").as_deref(), Some("sub_file"));

        let mut out = 0usize;
        assert_eq!(
            unsafe { player_count(0, 0, std::ptr::null_mut()) },
            INVALID_PARAMETERS
        );
        assert_eq!(
            unsafe { title_copy_at(0, std::ptr::null(), &mut out) },
            INVALID_PARAMETERS
        );
        assert_eq!(
            unsafe { player_copy_at(0, std::ptr::null(), &mut out) },
            INVALID_PARAMETERS
        );
        assert_eq!(
            unsafe { title_copy_by_name(0, std::ptr::null(), &mut out) },
            INVALID_PARAMETERS
        );
        assert_eq!(
            unsafe { player_copy_by_name(0, std::ptr::null(), &mut out) },
            INVALID_PARAMETERS
        );
        assert_eq!(unsafe { title_read(0, std::ptr::null(), 0, 0) }, 0);
        assert_eq!(unsafe { player_read(0, std::ptr::null(), 0, 0) }, 0);
        assert_eq!(unsafe { player_write(0, std::ptr::null(), 0, 0) }, 0);

        static DEL_RES: AtomicI32 = AtomicI32::new(-1);
        unsafe extern "system" fn on_del(info: *const Done) {
            DEL_RES.store(unsafe { (*info).result }, Ordering::SeqCst);
        }
        assert_eq!(
            unsafe { delete_cache(0, 0, 0x33, on_del as *const () as usize) },
            SUCCESS
        );
        super::super::run_later();
        assert_eq!(DEL_RES.load(Ordering::SeqCst), SUCCESS);
    }

    #[test]
    fn write_chunk_size_clamps_default_and_oversized_requests() {
        use super::*;
        assert_eq!(write_chunk_size(0), 4096);
        assert_eq!(write_chunk_size(8192), 8192);
        assert_eq!(write_chunk_size(u32::MAX), MAX_WRITE_CHUNK);
    }

    #[test]
    fn duplicate_file_preserves_self_copy_and_copies_to_new_destination() {
        use super::*;
        let dir =
            std::env::temp_dir().join(format!("peerparty-eos-storage-dup-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let src = dir.join("slot1.sav");
        let dst = dir.join("slot2.sav");
        let missing = dir.join("missing.sav");
        std::fs::write(&src, b"save-payload-123").unwrap();

        // Duplicating a file onto itself must not truncate it.
        assert!(duplicate_file(&src, &src));
        assert_eq!(std::fs::read(&src).unwrap(), b"save-payload-123");

        // Self-duplicating a nonexistent file fails.
        assert!(!duplicate_file(&missing, &missing));

        // Duplicating to a distinct destination copies full contents.
        assert!(duplicate_file(&src, &dst));
        assert_eq!(std::fs::read(&dst).unwrap(), b"save-payload-123");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
