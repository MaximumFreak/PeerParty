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
use crate::util::crypto::md5_hex_reader;
use crate::util::local_store::read_bounded;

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
        "unknown"
    } else {
        product.as_str()
    };
    let root = crate::util::local_store::sdk_dir("eos-storage")?
        .join(crate::util::local_store::file_name(product)?);
    Some(match store {
        Store::Title => root.join("title"),
        Store::Player => root.join("player").join(lan()?.me().hex()),
    })
}

fn path(store: Store, name: &str) -> Option<PathBuf> {
    Some(dir(store)?.join(crate::util::local_store::file_name(name)?))
}

/// Counts the store's files without allocating or sorting filenames.
fn file_count(store: Store) -> usize {
    let Some(d) = dir(store) else {
        return 0;
    };
    std::fs::read_dir(d)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter(|e| e.file_name().into_string().is_ok())
        .count()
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

/// Reads a caller-provided EOS C string, defaulting to empty on null/unreadable input.
///
/// # Safety
/// If `p` is non-null, it must satisfy the safety contract of [`ids::text`].
unsafe fn text(p: *const c_char) -> String {
    // SAFETY: Caller guarantees `p` is null or satisfies `ids::text`.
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
    // SAFETY: `cb` is the game's EOS completion callback for `Done`.
    later(move || unsafe { call(cb, &info) });
}

// ---- queries and metadata ----

fn query_file(store: Store, o: *const NameOptions, cd: usize, cb: usize) {
    let name = if o.is_null() {
        String::new()
    } else {
        // SAFETY: `o` is non-null and `o.filename` is read via `ids::text`.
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
    let count = file_count(store) as u32;
    later(move || {
        let info = ListDone {
            result: SUCCESS,
            client_data: cd,
            local: me_id(),
            count,
        };
        // SAFETY: `cb` is the game's EOS completion callback for `ListDone`.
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
        file_count(Store::Title) as u32
    }
}

crate::sys::ffi::ffi_fn! {
    /// PlayerDataStorage returns a result and writes the count.
    unsafe extern "system" fn player_count(_h: usize, _o: usize, out: *mut i32) -> i32 {
        if out.is_null() {
            return INVALID_PARAMETERS;
        }
        // SAFETY: `out` was checked non-null and caller guarantees it is writable.
        unsafe { *out = file_count(Store::Player) as i32 };
        SUCCESS
    }
}

fn metadata(store: Store, name: &str) -> Option<usize> {
    const MAX_METADATA_FILE: u64 = 200 << 20;
    let p = path(store, name)?;
    let meta = std::fs::metadata(&p).ok()?;
    if !meta.is_file() || meta.len() > MAX_METADATA_FILE {
        return None;
    }
    let size = u32::try_from(meta.len()).ok()?;
    let md5_hex = md5_hex_reader(std::fs::File::open(&p).ok()?, MAX_METADATA_FILE).ok()?;
    let mut keep = Vec::new();
    let md5 = owned_str(&mut keep, &md5_hex);
    let filename = owned_str(&mut keep, name);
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
            let modified = meta
                .modified()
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
    // SAFETY: `out` was checked non-null and caller guarantees it is writable.
    unsafe { *out = 0 };
    // SAFETY: `o` was checked non-null and points to a caller-provided `IndexOptions`.
    let Some(name) = files(store).into_iter().nth(unsafe { (*o).index } as usize) else {
        return NOT_FOUND;
    };
    match metadata(store, &name) {
        Some(0) => LIMIT_EXCEEDED,
        Some(m) => {
            // SAFETY: `out` was checked non-null and caller guarantees it is writable.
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
    // SAFETY: `out` was checked non-null and caller guarantees it is writable.
    unsafe { *out = 0 };
    // SAFETY: `o` was checked non-null and `o.filename` is read via `ids::text`.
    match metadata(store, &unsafe { text((*o).filename) }) {
        Some(0) => LIMIT_EXCEEDED,
        Some(m) => {
            // SAFETY: `out` was checked non-null and caller guarantees it is writable.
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

/// Maximum player/title storage file size accepted by read, write, and duplicate (200 MiB).
const MAX_PLAYER_FILE: usize = 200 << 20;
/// Maximum tracked file transfer request handles before rejecting new transfers when all are live.
const MAX_REQUESTS: usize = 512;

fn new_request(filename: &str) -> Option<std::sync::Arc<Request>> {
    let mut reqs = super::lock_sdk(&REQUESTS, "eos.storage.requests");
    while reqs.len() >= MAX_REQUESTS {
        let pos = reqs
            .iter()
            .position(|x| x.done.load(Ordering::Relaxed) || x.canceled.load(Ordering::Relaxed))?;
        reqs.remove(pos);
    }
    let r = std::sync::Arc::new(Request {
        filename: filename.to_string(),
        done: AtomicBool::new(false),
        canceled: AtomicBool::new(false),
    });
    reqs.push(r.clone());
    Some(r)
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
    // SAFETY: Caller verified `o` is non-null; it must point to a valid `TransferOptions`.
    let o = unsafe { &*o };
    // SAFETY: `o.filename` is a game-supplied C string pointer from `TransferOptions`.
    let name = unsafe { text(o.filename) };
    let (chunk, data_cb, progress_cb) = (
        if o.chunk == 0 { 4096 } else { o.chunk } as usize,
        o.data_callback,
        o.progress_callback,
    );
    let Some(req) = new_request(&name) else {
        later(move || {
            let c_name = std::ffi::CString::new(name.replace('\0', "")).unwrap_or_default();
            let info = FileDone {
                result: LIMIT_EXCEEDED,
                client_data: cd,
                local: me_id(),
                filename: c_name.as_ptr(),
            };
            // SAFETY: Caller supplied completion callback `cb` and `info` lives for the call.
            unsafe { call(cb, &info) };
        });
        return 0;
    };
    let handle = handle_of(&req);
    let data = match path(store, &name) {
        Some(p) => match read_bounded(&p, MAX_PLAYER_FILE as u64) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => Err(()),
            Err(_) => Ok(None),
        },
        None => Ok(None),
    };
    trace(
        if store == Store::Title {
            "EOS_TitleStorage_ReadFile"
        } else {
            "EOS_PlayerDataStorage_ReadFile"
        },
        || {
            format!(
                "{name}: {}",
                match &data {
                    Ok(Some(d)) => format!("{} bytes", d.len()),
                    Ok(None) => "not found".to_string(),
                    Err(()) => "oversized".to_string(),
                }
            )
        },
    );
    later(move || {
        let c_name = std::ffi::CString::new(name.replace('\0', "")).unwrap_or_default();
        let local = me_id();
        let canceled = || req.canceled.load(Ordering::Relaxed);
        let result = match &data {
            Ok(None) => NOT_FOUND,
            Err(()) => LIMIT_EXCEEDED,
            Ok(Some(d)) => match u32::try_from(d.len()) {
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
                                d.get(at..).map_or(std::ptr::null(), <[u8]>::as_ptr)
                            },
                        };
                        let answer = if data_cb == 0 {
                            READ_CONTINUE
                        } else {
                            // SAFETY: Caller supplied `data_cb` matching the EOS read data callback ABI.
                            let f: unsafe extern "system" fn(*const ReadData) -> i32 =
                                unsafe { std::mem::transmute(data_cb) };
                            // SAFETY: `info` lives on the stack for the duration of the callback.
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
                            // SAFETY: Caller supplied `progress_cb` and `p` lives for the call.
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
        // SAFETY: Caller supplied completion callback `cb` and `info` lives for the call.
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

const MAX_ZERO_BYTE_CONTINUES: usize = 64;

fn exceeded_zero_byte_writes(zero_continues: &mut usize, take: usize) -> bool {
    if take == 0 {
        *zero_continues = zero_continues.saturating_add(1);
        *zero_continues >= MAX_ZERO_BYTE_CONTINUES
    } else {
        *zero_continues = 0;
        false
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn player_write(_h: usize, o: *const TransferOptions, cd: usize, cb: usize) -> usize {
        if o.is_null() {
            return 0;
        }
        // SAFETY: `o` was checked non-null above and points to a game-supplied `TransferOptions`.
        let o = unsafe { &*o };
        // SAFETY: `o.filename` is a game-supplied C string pointer from `TransferOptions`.
        let name = unsafe { text(o.filename) };
        let (chunk, data_cb, progress_cb) = (write_chunk_size(o.chunk), o.data_callback, o.progress_callback);
        let Some(req) = new_request(&name) else {
            later(move || {
                let c_name = std::ffi::CString::new(name.replace('\0', "")).unwrap_or_default();
                let info = FileDone {
                    result: LIMIT_EXCEEDED,
                    client_data: cd,
                    local: me_id(),
                    filename: c_name.as_ptr(),
                };
                // SAFETY: Caller supplied completion callback `cb` and `info` lives for the call.
                unsafe { call(cb, &info) };
            });
            return 0;
        };
        let handle = handle_of(&req);
        trace("EOS_PlayerDataStorage_WriteFile", || name.clone());
        later(move || {
            let c_name = std::ffi::CString::new(name.replace('\0', "")).unwrap_or_default();
            let local = me_id();
            let mut contents = Vec::new();
            let mut buf = vec![0u8; chunk];
            let mut result = SUCCESS;
            let mut zero_continues = 0usize;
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
                    // SAFETY: Caller supplied `data_cb` matching the EOS write data callback ABI.
                    let f: unsafe extern "system" fn(*const WriteData, *mut u8, *mut u32) -> i32 = unsafe { std::mem::transmute(data_cb) };
                    // SAFETY: `info`, `buf` (len `chunk`), and `written` are valid for the call.
                    unsafe { f(&info, buf.as_mut_ptr(), &mut written) }
                };
                let take = (written as usize).min(chunk);
                if contents.len().saturating_add(take) > MAX_PLAYER_FILE {
                    result = LIMIT_EXCEEDED;
                    break;
                }
                if let Some(chunk_bytes) = buf.get(..take) {
                    contents.extend_from_slice(chunk_bytes);
                }
                if progress_cb != 0 {
                    let p = Progress { client_data: cd, local, filename: c_name.as_ptr(), transferred: contents.len() as u32, total: contents.len() as u32 };
                    // SAFETY: Caller supplied `progress_cb` and `p` lives for the call.
                    unsafe { call(progress_cb, &p) };
                }
                if req.canceled.load(Ordering::Relaxed) {
                    result = CANCELED;
                    break;
                }
                match answer {
                    WRITE_CONTINUE => {
                        if exceeded_zero_byte_writes(&mut zero_continues, take) {
                            result = FAILED;
                            break;
                        }
                        continue;
                    }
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
            // SAFETY: Caller supplied completion callback `cb` and `info` lives for the call.
            unsafe { call(cb, &info) };
        });
        handle
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn player_delete(_h: usize, o: *const NameOptions, cd: usize, cb: usize) {
        // SAFETY: `o` is checked non-null before reading `filename`.
        let name = if o.is_null() { String::new() } else { unsafe { text((*o).filename) } };
        let ok = path(Store::Player, &name).is_some_and(|p| std::fs::remove_file(p).is_ok());
        complete(cb, Done { result: if ok { SUCCESS } else { NOT_FOUND }, client_data: cd, local: me_id() });
    }
}

fn duplicate_file(src: &std::path::Path, dst: &std::path::Path) -> bool {
    if src == dst {
        return src.is_file();
    }
    let Ok(bytes) = read_bounded(src, MAX_PLAYER_FILE as u64) else {
        return false;
    };
    crate::saves::write_whole(dst, &bytes).is_ok()
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn player_duplicate(_h: usize, o: *const DuplicateOptions, cd: usize, cb: usize) {
        let ok = !o.is_null() && {
            // SAFETY: `o` was checked non-null above; both fields are game-supplied C strings.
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
        // SAFETY: Caller upholds `ids::copy_cstr_sized`'s buffer/length contract.
        unsafe { super::ids::copy_cstr_sized(&r.filename, size, out, out_len) }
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
#[path = "storage_tests.rs"]
mod tests;
