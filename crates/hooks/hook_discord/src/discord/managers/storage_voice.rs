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
        let path = storage_file_path(core, name);
        let state = Arc::clone(&core.state);
        spawn_storage_io(
            state,
            move || path.and_then(|p| read_storage_bounded(&p)),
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
        let path = storage_file_path(core, name);
        let state = Arc::clone(&core.state);
        spawn_storage_io(
            state,
            move || {
                path.and_then(|p| {
                    use std::io::{Read, Seek, SeekFrom};
                    let mut file = std::fs::File::open(&p).map_err(|_| DISCORD_RESULT_NOT_FOUND)?;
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
                })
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
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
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

// ============================================================================
// IDiscordStoreManager (never unlocks SKUs or entitlements)
// ============================================================================

pub fn store_vtable() -> IDiscordStoreManager {
    IDiscordStoreManager {
        fetch_skus: store_fetch_skus,
        count_skus: store_count_skus,
        get_sku: store_get_sku,
        get_sku_at: store_get_sku_at,
        fetch_entitlements: store_fetch_entitlements,
        count_entitlements: store_count_entitlements,
        get_entitlement: store_get_entitlement,
        get_entitlement_at: store_get_entitlement_at,
        has_sku_entitlement: store_has_sku_entitlement,
        start_purchase: store_start_purchase,
    }
}

ffi_fn! {
    unsafe extern "C" fn store_fetch_skus(
        mgr: *mut IDiscordStoreManager,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        let data = callback_data as usize;
        // SAFETY: `mgr` is the `StoreManagerObj` vtable pointer returned by `IDiscordCore`.
        if let Some(core) = unsafe { core_of_mgr(mgr.cast::<StoreManagerObj>(), |m| m.core) } {
            lock_sdk(&core.state, "discord.store").push_cb(move || {
                invoke_result(callback, data, DISCORD_RESULT_SERVICE_UNAVAILABLE);
            });
        }
    }
}

ffi_fn! {
    unsafe extern "C" fn store_count_skus(_mgr: *mut IDiscordStoreManager, count: *mut i32) {
        if !count.is_null() {
            // SAFETY: Non-null `count` is the out-parameter provided by the caller.
            unsafe { *count = 0 };
        }
    }
}

ffi_fn! {
    unsafe extern "C" fn store_get_sku(
        _mgr: *mut IDiscordStoreManager,
        _sku_id: DiscordSnowflake,
        _sku: *mut DiscordSku,
    ) -> i32 {
        DISCORD_RESULT_NOT_FOUND
    }
}

ffi_fn! {
    unsafe extern "C" fn store_get_sku_at(
        _mgr: *mut IDiscordStoreManager,
        _index: i32,
        _sku: *mut DiscordSku,
    ) -> i32 {
        DISCORD_RESULT_NOT_FOUND
    }
}

ffi_fn! {
    unsafe extern "C" fn store_fetch_entitlements(
        mgr: *mut IDiscordStoreManager,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        let data = callback_data as usize;
        // SAFETY: `mgr` is the `StoreManagerObj` vtable pointer returned by `IDiscordCore`.
        if let Some(core) = unsafe { core_of_mgr(mgr.cast::<StoreManagerObj>(), |m| m.core) } {
            lock_sdk(&core.state, "discord.store").push_cb(move || {
                invoke_result(callback, data, DISCORD_RESULT_SERVICE_UNAVAILABLE);
            });
        }
    }
}

ffi_fn! {
    unsafe extern "C" fn store_count_entitlements(
        _mgr: *mut IDiscordStoreManager,
        count: *mut i32,
    ) {
        if !count.is_null() {
            // SAFETY: Non-null `count` is the out-parameter provided by the caller.
            unsafe { *count = 0 };
        }
    }
}

ffi_fn! {
    unsafe extern "C" fn store_get_entitlement(
        _mgr: *mut IDiscordStoreManager,
        _entitlement_id: DiscordSnowflake,
        _entitlement: *mut DiscordEntitlement,
    ) -> i32 {
        DISCORD_RESULT_NOT_FOUND
    }
}

ffi_fn! {
    unsafe extern "C" fn store_get_entitlement_at(
        _mgr: *mut IDiscordStoreManager,
        _index: i32,
        _entitlement: *mut DiscordEntitlement,
    ) -> i32 {
        DISCORD_RESULT_NOT_FOUND
    }
}

ffi_fn! {
    unsafe extern "C" fn store_has_sku_entitlement(
        _mgr: *mut IDiscordStoreManager,
        _sku_id: DiscordSnowflake,
        has_entitlement: *mut bool,
    ) -> i32 {
        if has_entitlement.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        // SAFETY: Non-null `has_entitlement` is the out-parameter provided by the caller.
        unsafe { *has_entitlement = false };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn store_start_purchase(
        mgr: *mut IDiscordStoreManager,
        _sku_id: DiscordSnowflake,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        let data = callback_data as usize;
        // SAFETY: `mgr` is the `StoreManagerObj` vtable pointer returned by `IDiscordCore`.
        if let Some(core) = unsafe { core_of_mgr(mgr.cast::<StoreManagerObj>(), |m| m.core) } {
            lock_sdk(&core.state, "discord.store").push_cb(move || {
                invoke_result(callback, data, DISCORD_RESULT_SERVICE_UNAVAILABLE);
            });
        }
    }
}

// ============================================================================
// IDiscordVoiceManager
// ============================================================================

pub fn voice_vtable() -> IDiscordVoiceManager {
    IDiscordVoiceManager {
        get_input_mode: voice_get_input_mode,
        set_input_mode: voice_set_input_mode,
        is_self_mute: voice_is_self_mute,
        set_self_mute: voice_set_self_mute,
        is_self_deaf: voice_is_self_deaf,
        set_self_deaf: voice_set_self_deaf,
        is_local_mute: voice_is_local_mute,
        set_local_mute: voice_set_local_mute,
        get_local_volume: voice_get_local_volume,
        set_local_volume: voice_set_local_volume,
    }
}

ffi_fn! {
    unsafe extern "C" fn voice_get_input_mode(
        mgr: *mut IDiscordVoiceManager,
        input_mode: *mut DiscordInputMode,
    ) -> i32 {
        if input_mode.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        // SAFETY: `mgr` is the `VoiceManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<VoiceManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        // SAFETY: Non-null `input_mode` is the out-parameter provided by the caller.
        unsafe { *input_mode = lock_sdk(&core.state, "discord.voice").voice_input_mode };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn voice_set_input_mode(
        mgr: *mut IDiscordVoiceManager,
        input_mode: DiscordInputMode,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        // SAFETY: `mgr` is the `VoiceManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<VoiceManagerObj>(), |m| m.core) }) else {
            return;
        };
        let data = callback_data as usize;
        let mut st = lock_sdk(&core.state, "discord.voice");
        st.voice_input_mode = input_mode;
        st.push_cb(move || invoke_result(callback, data, DISCORD_RESULT_OK));
    }
}

ffi_fn! {
    unsafe extern "C" fn voice_is_self_mute(
        mgr: *mut IDiscordVoiceManager,
        mute: *mut bool,
    ) -> i32 {
        if mute.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        // SAFETY: `mgr` is the `VoiceManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<VoiceManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        // SAFETY: Non-null `mute` is the out-parameter provided by the caller.
        unsafe { *mute = lock_sdk(&core.state, "discord.voice").voice_self_mute };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn voice_set_self_mute(
        mgr: *mut IDiscordVoiceManager,
        mute: bool,
    ) -> i32 {
        // SAFETY: `mgr` is the `VoiceManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<VoiceManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        lock_sdk(&core.state, "discord.voice").voice_self_mute = mute;
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn voice_is_self_deaf(
        mgr: *mut IDiscordVoiceManager,
        deaf: *mut bool,
    ) -> i32 {
        if deaf.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        // SAFETY: `mgr` is the `VoiceManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<VoiceManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        // SAFETY: Non-null `deaf` is the out-parameter provided by the caller.
        unsafe { *deaf = lock_sdk(&core.state, "discord.voice").voice_self_deaf };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn voice_set_self_deaf(
        mgr: *mut IDiscordVoiceManager,
        deaf: bool,
    ) -> i32 {
        // SAFETY: `mgr` is the `VoiceManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<VoiceManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        lock_sdk(&core.state, "discord.voice").voice_self_deaf = deaf;
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn voice_is_local_mute(
        mgr: *mut IDiscordVoiceManager,
        user_id: DiscordSnowflake,
        mute: *mut bool,
    ) -> i32 {
        if mute.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        // SAFETY: `mgr` is the `VoiceManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<VoiceManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let v = lock_sdk(&core.state, "discord.voice")
            .voice_local_mute
            .get(&user_id)
            .copied()
            .unwrap_or(false);
        // SAFETY: Non-null `mute` is the out-parameter provided by the caller.
        unsafe { *mute = v };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn voice_set_local_mute(
        mgr: *mut IDiscordVoiceManager,
        user_id: DiscordSnowflake,
        mute: bool,
    ) -> i32 {
        // SAFETY: `mgr` is the `VoiceManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<VoiceManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        lock_sdk(&core.state, "discord.voice").set_voice_local_mute(user_id, mute);
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn voice_get_local_volume(
        mgr: *mut IDiscordVoiceManager,
        user_id: DiscordSnowflake,
        volume: *mut u8,
    ) -> i32 {
        if volume.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        // SAFETY: `mgr` is the `VoiceManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<VoiceManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let v = lock_sdk(&core.state, "discord.voice")
            .voice_local_volume
            .get(&user_id)
            .copied()
            .unwrap_or(100);
        // SAFETY: Non-null `volume` is the out-parameter provided by the caller.
        unsafe { *volume = v };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn voice_set_local_volume(
        mgr: *mut IDiscordVoiceManager,
        user_id: DiscordSnowflake,
        volume: u8,
    ) -> i32 {
        // SAFETY: `mgr` is the `VoiceManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<VoiceManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        lock_sdk(&core.state, "discord.voice").set_voice_local_volume(user_id, volume.min(200));
        DISCORD_RESULT_OK
    }
}

// ============================================================================
// IDiscordAchievementManager
// ============================================================================

pub fn achievement_vtable() -> IDiscordAchievementManager {
    IDiscordAchievementManager {
        set_user_achievement: ach_set,
        fetch_user_achievements: ach_fetch,
        count_user_achievements: ach_count,
        get_user_achievement: ach_get,
        get_user_achievement_at: ach_get_at,
    }
}

ffi_fn! {
    unsafe extern "C" fn ach_set(
        mgr: *mut IDiscordAchievementManager,
        achievement_id: DiscordSnowflake,
        percent_complete: u8,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        // SAFETY: `mgr` is the `AchievementManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<super::super::state::AchievementManagerObj>(), |m| m.core) }) else {
            return;
        };
        let data = callback_data as usize;
        let pct = percent_complete.min(100);
        let mut st = lock_sdk(&core.state, "discord.ach");
        st.insert_achievement(achievement_id, (pct, String::new()));
        st.push_cb(move || invoke_result(callback, data, DISCORD_RESULT_OK));
    }
}

ffi_fn! {
    unsafe extern "C" fn ach_fetch(
        mgr: *mut IDiscordAchievementManager,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        // SAFETY: `mgr` is the `AchievementManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<super::super::state::AchievementManagerObj>(), |m| m.core) }) else {
            return;
        };
        let data = callback_data as usize;
        lock_sdk(&core.state, "discord.ach").push_cb(move || {
            invoke_result(callback, data, DISCORD_RESULT_OK);
        });
    }
}

ffi_fn! {
    unsafe extern "C" fn ach_count(mgr: *mut IDiscordAchievementManager, count: *mut i32) {
        if count.is_null() {
            return;
        }
        // SAFETY: `mgr` is the `AchievementManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<super::super::state::AchievementManagerObj>(), |m| m.core) }) else {
            // SAFETY: Non-null `count` is the out-parameter provided by the caller.
            unsafe { *count = 0 };
            return;
        };
        // SAFETY: Non-null `count` is the out-parameter provided by the caller.
        unsafe { *count = lock_sdk(&core.state, "discord.ach").achievements.len() as i32 };
    }
}

unsafe fn write_achievement_out(
    achievement_id: DiscordSnowflake,
    pct: u8,
    unlocked_at: &str,
    out: *mut DiscordUserAchievement,
) -> i32 {
    let mut a = DiscordUserAchievement {
        user_id: my_user_id(),
        achievement_id,
        percent_complete: pct,
        ..Default::default()
    };
    write_fixed_cstr(&mut a.unlocked_at, unlocked_at);
    // SAFETY: Caller verified `out` is non-null and valid for writes.
    unsafe { *out = a };
    DISCORD_RESULT_OK
}

ffi_fn! {
    unsafe extern "C" fn ach_get(
        mgr: *mut IDiscordAchievementManager,
        achievement_id: DiscordSnowflake,
        out: *mut DiscordUserAchievement,
    ) -> i32 {
        if out.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        // SAFETY: `mgr` is the `AchievementManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<super::super::state::AchievementManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let st = lock_sdk(&core.state, "discord.ach");
        let Some((pct, unlocked_at)) = st.achievements.get(&achievement_id) else {
            return DISCORD_RESULT_NOT_FOUND;
        };
        // SAFETY: `out` was verified non-null above.
        unsafe { write_achievement_out(achievement_id, *pct, unlocked_at, out) }
    }
}

ffi_fn! {
    unsafe extern "C" fn ach_get_at(
        mgr: *mut IDiscordAchievementManager,
        index: i32,
        out: *mut DiscordUserAchievement,
    ) -> i32 {
        if out.is_null() || index < 0 {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        // SAFETY: `mgr` is the `AchievementManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<super::super::state::AchievementManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let st = lock_sdk(&core.state, "discord.ach");
        let Some((aid, (pct, unlocked_at))) = st.achievements.iter().nth(index as usize) else {
            return DISCORD_RESULT_NOT_FOUND;
        };
        // SAFETY: `out` was verified non-null above.
        unsafe { write_achievement_out(*aid, *pct, unlocked_at, out) }
    }
}
