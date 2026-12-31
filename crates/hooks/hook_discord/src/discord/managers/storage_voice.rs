use std::sync::Arc;

use peerparty_core::sync::traced::Mutex;

use super::*;

// ============================================================================
// IDiscordStorageManager
// ============================================================================

pub fn storage_vtable() -> IDiscordStorageManager {
    IDiscordStorageManager {
        read: storage_read,
        read_async: storage_read_async,
        read_async_partial: storage_read_async_partial,
        write: storage_write,
        write_async: storage_write_async,
        delete_: storage_delete,
        exists: storage_exists,
        count: storage_count,
        stat: storage_stat,
        stat_at: storage_stat_at,
        get_path: storage_get_path,
    }
}

pub(super) fn storage_file_path(core: &CoreObject, name: *const c_char) -> Result<PathBuf, i32> {
    if name.is_null() {
        return Err(DISCORD_RESULT_INVALID_FILENAME);
    }
    let raw = read_cstr(name);
    if raw.is_empty() || raw.contains("..") || raw.contains('/') || raw.contains('\\') {
        return Err(DISCORD_RESULT_INVALID_FILENAME);
    }
    let safe = crate::util::local_store::file_name(&raw).ok_or(DISCORD_RESULT_INVALID_FILENAME)?;
    let dir = lock_sdk(&core.state, "discord.storage")
        .storage_dir()
        .ok_or(DISCORD_RESULT_INTERNAL_ERROR)?;
    Ok(dir.join(safe))
}

pub(super) fn storage_list_files(core: &CoreObject) -> Vec<(String, u64, u64)> {
    let Some(dir) = lock_sdk(&core.state, "discord.storage").storage_dir() else {
        return Vec::new();
    };
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut files = Vec::new();
    for entry in rd.flatten() {
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs());
        files.push((name, meta.len(), mtime));
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    files
}

fn read_storage_bounded(path: &std::path::Path) -> Result<Vec<u8>, i32> {
    crate::util::local_store::read_bounded(path, MAX_STORAGE_WRITE_LEN as u64).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            DISCORD_RESULT_NOT_FOUND
        } else {
            DISCORD_RESULT_INTERNAL_ERROR
        }
    })
}

ffi_fn! {
    unsafe extern "C" fn storage_read(
        mgr: *mut IDiscordStorageManager,
        name: *const c_char,
        data: *mut u8,
        data_length: u32,
        read: *mut u32,
    ) -> i32 {
        // SAFETY: `mgr` is the `StorageManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<StorageManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        if data.is_null() && data_length > 0 {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        let path = match storage_file_path(core, name) {
            Ok(p) => p,
            Err(e) => return e,
        };
        let bytes = match read_storage_bounded(&path) {
            Ok(b) => b,
            Err(e) => return e,
        };
        let Ok(byte_len) = u32::try_from(bytes.len()) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        if byte_len > data_length {
            if !read.is_null() {
                // SAFETY: Non-null `read` is the out-parameter provided by the caller.
                unsafe { *read = byte_len };
            }
            return DISCORD_RESULT_INSUFFICIENT_BUFFER;
        }
        if !data.is_null() && !bytes.is_empty() {
            // SAFETY: Caller supplies a writable buffer of at least `data_length >= bytes.len()`.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), data, bytes.len()) };
        }
        if !read.is_null() {
            // SAFETY: Non-null `read` is the out-parameter provided by the caller.
            unsafe { *read = byte_len };
        }
        DISCORD_RESULT_OK
    }
}

const MAX_INFLIGHT_IO: usize = 16;
static INFLIGHT_IO: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

struct InflightIoGuard;
impl Drop for InflightIoGuard {
    fn drop(&mut self) {
        INFLIGHT_IO.fetch_sub(1, std::sync::atomic::Ordering::Release);
    }
}

fn try_acquire_io_slot() -> Option<InflightIoGuard> {
    let mut cur = INFLIGHT_IO.load(std::sync::atomic::Ordering::Acquire);
    loop {
        if cur >= MAX_INFLIGHT_IO {
            return None;
        }
        match INFLIGHT_IO.compare_exchange_weak(
            cur,
            cur + 1,
            std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Acquire,
        ) {
            Ok(_) => return Some(InflightIoGuard),
            Err(next) => cur = next,
        }
    }
}

fn spawn_storage_io(
    state: Arc<Mutex<State>>,
    job: impl FnOnce() -> Result<Vec<u8>, i32> + Send + 'static,
    cb_data: usize,
    callback: ReadAsyncCallback,
) {
    let push_outcome = move |st: &Arc<Mutex<State>>, outcome: Result<Vec<u8>, i32>| {
        lock_sdk(st, "discord.storage").push_cb(move || {
            let Some(f) = callback else { return };
            let (res, mut buf) = match outcome {
                Ok(b) => match u32::try_from(b.len()) {
                    Ok(_) => (DISCORD_RESULT_OK, b),
                    Err(_) => (DISCORD_RESULT_INTERNAL_ERROR, Vec::new()),
                },
                Err(e) => (e, Vec::new()),
            };
            let (ptr, len) = if res == DISCORD_RESULT_OK {
                (buf.as_mut_ptr(), buf.len() as u32)
            } else {
                (std::ptr::null_mut(), 0)
            };
            // SAFETY: `buf` lives for the duration of the callback; `f` and `cb_data` come from the game.
            unsafe { f(cb_data as *mut c_void, res, ptr, len) };
        });
    };

    if let Some(guard) = try_acquire_io_slot() {
        let st_thread = Arc::clone(&state);
        if std::thread::Builder::new()
            .name("discord-storage-io".into())
            .spawn(move || {
                let _guard = guard;
                push_outcome(&st_thread, job());
            })
            .is_ok()
        {
            return;
        }
    }
    push_outcome(&state, Err(DISCORD_RESULT_INTERNAL_ERROR));
}

ffi_fn! {
    unsafe extern "C" fn storage_read_async(
        mgr: *mut IDiscordStorageManager,
        name: *const c_char,
        callback_data: *mut c_void,
        callback: ReadAsyncCallback,
    ) {
        // SAFETY: `mgr` is the `StorageManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<StorageManagerObj>(), |m| m.core) }) else {
            return;
        };
        let cb_data = callback_data as usize;
        let path = match storage_file_path(core, name) {
            Ok(p) => p,
            Err(e) => {
                lock_sdk(&core.state, "discord.storage").push_cb(move || {
                    if let Some(f) = callback {
                        // SAFETY: `f` and `cb_data` come from the game; error delivers null/0 buffer.
                        unsafe { f(cb_data as *mut c_void, e, std::ptr::null_mut(), 0) };
                    }
                });
                return;
            }
        };
        let state = Arc::clone(&core.state);
        spawn_storage_io(
            state,
            move || read_storage_bounded(&path),
            cb_data,
            callback,
        );
    }
}

ffi_fn! {
    unsafe extern "C" fn storage_read_async_partial(
        mgr: *mut IDiscordStorageManager,
        name: *const c_char,
        offset: u64,
        length: u64,
        callback_data: *mut c_void,
        callback: ReadAsyncCallback,
    ) {
        // SAFETY: `mgr` is the `StorageManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<StorageManagerObj>(), |m| m.core) }) else {
            return;
        };
        let cb_data = callback_data as usize;
        let path = match storage_file_path(core, name) {
            Ok(p) => p,
            Err(e) => {
                lock_sdk(&core.state, "discord.storage").push_cb(move || {
                    if let Some(f) = callback {
                        // SAFETY: `f` and `cb_data` come from the game; error delivers null/0 buffer.
                        unsafe { f(cb_data as *mut c_void, e, std::ptr::null_mut(), 0) };
                    }
                });
                return;
            }
        };
        let state = Arc::clone(&core.state);
        spawn_storage_io(
            state,
            move || {
                use std::io::{Read, Seek, SeekFrom};
                let mut file = std::fs::File::open(&path).map_err(|_| DISCORD_RESULT_NOT_FOUND)?;
                let file_len = file.metadata().map_err(|_| DISCORD_RESULT_NOT_FOUND)?.len();
                if offset >= file_len || length == 0 {
                    return Ok(Vec::new());
                }
                let to_read = length.min(file_len - offset);
                if to_read > MAX_STORAGE_WRITE_LEN as u64 || to_read > u64::from(u32::MAX) {
                    return Err(DISCORD_RESULT_INTERNAL_ERROR);
                }
                file.seek(SeekFrom::Start(offset))
                    .map_err(|_| DISCORD_RESULT_INTERNAL_ERROR)?;
                let Ok(cap) = usize::try_from(to_read) else {
                    return Err(DISCORD_RESULT_INTERNAL_ERROR);
                };
                let mut buf = Vec::with_capacity(cap);
                file.take(to_read)
                    .read_to_end(&mut buf)
                    .map_err(|_| DISCORD_RESULT_INTERNAL_ERROR)?;
                Ok(buf)
            },
            cb_data,
            callback,
        );
    }
}

ffi_fn! {
    unsafe extern "C" fn storage_write(
        mgr: *mut IDiscordStorageManager,
        name: *const c_char,
        data: *mut u8,
        data_length: u32,
    ) -> i32 {
        // SAFETY: `mgr` is the `StorageManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<StorageManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        // SAFETY: `bounded_payload` checks null, length, and readability before creating a slice.
        let Some(bytes) = (unsafe { bounded_payload(data, data_length, MAX_STORAGE_WRITE_LEN) })
        else {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        };
        let path = match storage_file_path(core, name) {
            Ok(p) => p,
            Err(e) => return e,
        };
        if let Some(parent) = path.parent() {
            if std::fs::create_dir_all(parent).is_err() {
                return DISCORD_RESULT_INTERNAL_ERROR;
            }
            ipc::local_store("Discord", parent);
        }
        if crate::util::local_store::write_atomic(&path, bytes).is_err() {
            return DISCORD_RESULT_INTERNAL_ERROR;
        }
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn storage_write_async(
        mgr: *mut IDiscordStorageManager,
        name: *const c_char,
        data: *mut u8,
        data_length: u32,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        // SAFETY: `mgr` is the `StorageManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<StorageManagerObj>(), |m| m.core) }) else {
            return;
        };
        let cb_data = callback_data as usize;
        // SAFETY: `bounded_payload` checks null, length, and readability before creating a slice.
        let Some(bytes) = (unsafe { bounded_payload(data, data_length, MAX_STORAGE_WRITE_LEN) })
        else {
            lock_sdk(&core.state, "discord.storage").push_cb(move || {
                invoke_result(callback, cb_data, DISCORD_RESULT_INVALID_PAYLOAD);
            });
            return;
        };
        let path = match storage_file_path(core, name) {
            Ok(p) => p,
            Err(e) => {
                lock_sdk(&core.state, "discord.storage").push_cb(move || {
                    invoke_result(callback, cb_data, e);
                });
                return;
            }
        };
        let owned = bytes.to_vec();
        let state = Arc::clone(&core.state);
        if let Some(guard) = try_acquire_io_slot() {
            let st_thread = Arc::clone(&state);
            let spawned = std::thread::Builder::new()
                .name("discord-storage-io".into())
                .spawn(move || {
                    let _guard = guard;
                    let res = if let Some(parent) = path.parent() {
                        if std::fs::create_dir_all(parent).is_err() {
                            DISCORD_RESULT_INTERNAL_ERROR
                        } else {
                            ipc::local_store("Discord", parent);
                            if crate::util::local_store::write_atomic(&path, &owned).is_err() {
                                DISCORD_RESULT_INTERNAL_ERROR
                            } else {
                                DISCORD_RESULT_OK
                            }
                        }
                    } else if crate::util::local_store::write_atomic(&path, &owned).is_err() {
                        DISCORD_RESULT_INTERNAL_ERROR
                    } else {
                        DISCORD_RESULT_OK
                    };
                    lock_sdk(&st_thread, "discord.storage").push_cb(move || {
                        invoke_result(callback, cb_data, res);
                    });
                });
            if spawned.is_ok() {
                return;
            }
        }
        lock_sdk(&state, "discord.storage").push_cb(move || {
            invoke_result(callback, cb_data, DISCORD_RESULT_INTERNAL_ERROR);
        });
    }
}

ffi_fn! {
    unsafe extern "C" fn storage_delete(
        mgr: *mut IDiscordStorageManager,
        name: *const c_char,
    ) -> i32 {
        // SAFETY: `mgr` is the `StorageManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<StorageManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let path = match storage_file_path(core, name) {
            Ok(p) => p,
            Err(e) => return e,
        };
        match std::fs::remove_file(&path) {
            Ok(()) => DISCORD_RESULT_OK,
            Err(_) => DISCORD_RESULT_NOT_FOUND,
        }
    }
}

ffi_fn! {
    unsafe extern "C" fn storage_exists(
        mgr: *mut IDiscordStorageManager,
        name: *const c_char,
        exists: *mut bool,
    ) -> i32 {
        if exists.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        // SAFETY: `mgr` is the `StorageManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<StorageManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let path = match storage_file_path(core, name) {
            Ok(p) => p,
            Err(e) => return e,
        };
        // SAFETY: Non-null `exists` is the out-parameter provided by the caller.
        unsafe { *exists = path.is_file() };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn storage_count(mgr: *mut IDiscordStorageManager, count: *mut i32) {
        if count.is_null() {
            return;
        }
        // SAFETY: `mgr` is the `StorageManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<StorageManagerObj>(), |m| m.core) }) else {
            // SAFETY: Non-null `count` is the out-parameter provided by the caller.
            unsafe { *count = 0 };
            return;
        };
        let n = lock_sdk(&core.state, "discord.storage")
            .storage_dir()
            .and_then(|dir| std::fs::read_dir(dir).ok())
            .map_or(0, |rd| {
                rd.flatten()
                    .filter(|e| e.metadata().is_ok_and(|m| m.is_file()))
                    .count()
            });
        // SAFETY: Non-null `count` is the out-parameter provided by the caller.
        unsafe { *count = n as i32 };
    }
}

ffi_fn! {
    unsafe extern "C" fn storage_stat(
        mgr: *mut IDiscordStorageManager,
        name: *const c_char,
        stat: *mut DiscordFileStat,
    ) -> i32 {
        if stat.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        // SAFETY: `mgr` is the `StorageManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<StorageManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let path = match storage_file_path(core, name) {
            Ok(p) => p,
            Err(e) => return e,
        };
        let Ok(meta) = std::fs::metadata(&path) else {
            return DISCORD_RESULT_NOT_FOUND;
        };
        if !meta.is_file() {
            return DISCORD_RESULT_NOT_FOUND;
        }
        let mut out = DiscordFileStat {
            size: meta.len(),
            last_modified: meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs()),
            ..Default::default()
        };
        let fname = path
            .file_name()
            .map_or(std::borrow::Cow::Borrowed(""), std::ffi::OsStr::to_string_lossy);
        write_fixed_cstr(&mut out.filename, &fname);
        // SAFETY: Non-null `stat` is the out-parameter provided by the caller.
        unsafe { *stat = out };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn storage_stat_at(
        mgr: *mut IDiscordStorageManager,
        index: i32,
        stat: *mut DiscordFileStat,
    ) -> i32 {
        if stat.is_null() || index < 0 {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        // SAFETY: `mgr` is the `StorageManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<StorageManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let files = storage_list_files(core);
        let Some((name, size, mtime)) = files.get(index as usize) else {
            return DISCORD_RESULT_NOT_FOUND;
        };
        let mut out = DiscordFileStat {
            size: *size,
            last_modified: *mtime,
            ..Default::default()
        };
        write_fixed_cstr(&mut out.filename, name);
        // SAFETY: Non-null `stat` is the out-parameter provided by the caller.
        unsafe { *stat = out };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn storage_get_path(
        mgr: *mut IDiscordStorageManager,
        path: *mut c_char,
    ) -> i32 {
        if path.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        // SAFETY: `mgr` is the `StorageManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<StorageManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let Some(dir) = lock_sdk(&core.state, "discord.storage").storage_dir() else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        copy_cstr_out(path, DISCORD_PATH_LEN, &dir.to_string_lossy());
        DISCORD_RESULT_OK
    }
}
