//! UI, Users, Online, Storage, Content & Marketplace (`#5215..#5376`) exports.

use std::ffi::c_void;

use super::super::state::{
    self, ERROR_FILE_NOT_FOUND, ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_PARAMETER,
    ERROR_NO_MORE_FILES, ERROR_SUCCESS, XNOTIFY_SYS_UI, XUSER_SIGNIN_STATE_SIGNED_IN_TO_LIVE,
};
use super::{stub_ret, write_opt};

// --- UI, Users & Online (#5215..#5374) --------------------------------------------------

crate::sys::ffi::ffi_fn! {
    /// Emits synthetic guide UI open/close notifications.
    ///
    /// # Safety
    /// Safe to call with any arguments matching `XShowGuideUI`.
    pub unsafe extern "system" fn xshow_guide_ui(_user: u32) -> u32 {
        state::push_notification(XNOTIFY_SYS_UI, 1);
        state::push_notification(XNOTIFY_SYS_UI, 0);
        ERROR_SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    /// Copies `default_text` into `result_text` and completes `ov` immediately.
    ///
    /// # Safety
    /// - If `default_text` is non-null, it must point to a NUL-terminated UTF-16 string.
    /// - If `result_text` is non-null, it must be valid for writes of `cch_result` `u16` elements.
    /// - If `ov` is non-null, it must point to a valid writable 28-byte `XOVERLAPPED`.
    pub unsafe extern "system" fn xshow_keyboard_ui(
        _user: u32,
        _flags: u32,
        default_text: *const u16,
        _title: *const u16,
        _desc: *const u16,
        result_text: *mut u16,
        cch_result: u32,
        ov: *mut c_void,
    ) -> u32 {
        if !result_text.is_null() && cch_result > 0 {
            if !default_text.is_null() {
                let mut i = 0usize;
                let mut truncated = true;
                while i + 1 < cch_result as usize {
                    // SAFETY: Caller guarantees `default_text` is NUL-terminated and we stop on NUL.
                    let c = unsafe { default_text.add(i).read_unaligned() };
                    if c == 0 {
                        truncated = false;
                        break;
                    }
                    // SAFETY: `i + 1 < cch_result` keeps writes within `result_text`.
                    unsafe { result_text.add(i).write_unaligned(c) };
                    i += 1;
                }
                if truncated && i > 0 {
                    // SAFETY: `i > 0` guarantees `i - 1` lies within the previously written prefix.
                    let last = unsafe { result_text.add(i - 1).read_unaligned() };
                    if (0xD800..=0xDBFF).contains(&last) {
                        i -= 1;
                    }
                }
                // SAFETY: `i < cch_result` leaves room for the terminating NUL unit.
                unsafe { result_text.add(i).write_unaligned(0) };
            } else {
                // SAFETY: `result_text` is non-null and `cch_result > 0`.
                unsafe { result_text.write_unaligned(0) };
            }
        }
        // SAFETY: Caller guarantees `ov` is null or a valid writable 28-byte `XOVERLAPPED`.
        unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
    }
}

crate::sys::ffi::ffi_fn! {
    /// Marks the user signed in and emits synthetic UI notifications.
    ///
    /// # Safety
    /// Safe to call with any arguments matching `XShowSigninUI`.
    pub unsafe extern "system" fn xshow_signin_ui(_panes: u32, _flags: u32) -> u32 {
        state::mark_initialized();
        state::push_notification(XNOTIFY_SYS_UI, 1);
        state::push_notification(XNOTIFY_SYS_UI, 0);
        ERROR_SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    /// Writes the local synthetic XUID for user index 0.
    ///
    /// # Safety
    /// If `out_xuid` is non-null, it must be valid for a `u64` write.
    pub unsafe extern "system" fn xuser_get_xuid(user: u32, out_xuid: *mut u64) -> u32 {
        if user != 0 || out_xuid.is_null() {
            return ERROR_INVALID_PARAMETER;
        }
        // SAFETY: `out_xuid` was checked non-null and caller guarantees it is writable.
        unsafe { out_xuid.write_unaligned(state::local_xuid()) };
        ERROR_SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    /// Reports user 0 as signed in to Live.
    ///
    /// # Safety
    /// Safe to call with any arguments matching `XUserGetSigninState`.
    pub unsafe extern "system" fn xuser_get_signin_state(user: u32) -> u32 {
        if user == 0 { XUSER_SIGNIN_STATE_SIGNED_IN_TO_LIVE } else { 0 }
    }
}

crate::sys::ffi::ffi_fn! {
    /// Copies the local player display name into `buf`.
    ///
    /// # Safety
    /// If `buf` is non-null, it must be valid for writes of `cch` bytes.
    pub unsafe extern "system" fn xuser_get_name(user: u32, buf: *mut u8, cch: u32) -> u32 {
        if user != 0 || buf.is_null() || cch == 0 {
            return ERROR_INVALID_PARAMETER;
        }
        let name = state::local_name();
        // SAFETY: Caller guarantees non-null `buf` has `cch` writable bytes.
        unsafe { crate::sys::ffi::copy_cstr(buf, cch as usize, &name) };
        ERROR_SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    /// Reports queried users as friends and completes `ov`.
    ///
    /// # Safety
    /// - If `result` is non-null, it must be valid for an `i32` write.
    /// - If `ov` is non-null, it must point to a valid writable 28-byte `XOVERLAPPED`.
    pub unsafe extern "system" fn xuser_are_users_friends(
        _user: u32,
        _xuids: *const u64,
        _count: u32,
        result: *mut i32,
        ov: *mut c_void,
    ) -> u32 {
        // SAFETY: `write_opt` checks null and writes 1 to the caller's out-pointer.
        unsafe { write_opt(result, 1) };
        // SAFETY: Caller guarantees `ov` is null or a valid writable 28-byte `XOVERLAPPED`.
        unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
    }
}

crate::sys::ffi::ffi_fn! {
    /// Reports user 0 as holding the requested multiplayer privilege.
    ///
    /// # Safety
    /// If `result` is non-null, it must be valid for an `i32` write.
    pub unsafe extern "system" fn xuser_check_privilege(
        user: u32,
        _priv_type: u32,
        result: *mut i32,
    ) -> u32 {
        // SAFETY: `write_opt` checks null and writes the boolean result as `i32`.
        unsafe { write_opt(result, i32::from(user == 0)) };
        ERROR_SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    /// Immediately resolves a message box UI request with `focus`.
    ///
    /// # Safety
    /// - If `result` is non-null, it must be valid for a `u32` write.
    /// - If `ov` is non-null, it must point to a valid writable 28-byte `XOVERLAPPED`.
    pub unsafe extern "system" fn xshow_message_box_ui(
        _user: u32,
        _title: *const u16,
        _text: *const u16,
        _buttons: u32,
        _button_texts: *const *const u16,
        focus: u32,
        _flags: u32,
        result: *mut u32,
        ov: *mut c_void,
    ) -> u32 {
        // SAFETY: `write_opt` checks null and writes `focus` to the caller's out-pointer.
        unsafe { write_opt(result, focus) };
        // SAFETY: Caller guarantees `ov` is null or a valid writable 28-byte `XOVERLAPPED`.
        unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
    }
}

crate::sys::ffi::ffi_fn! {
    /// Fills a 40-byte `XUSER_SIGNIN_INFO` for user 0.
    ///
    /// # Safety
    /// If `info` is non-null, it must be valid for writes of at least 40 bytes.
    pub unsafe extern "system" fn xuser_get_signin_info(
        user: u32,
        _flags: u32,
        info: *mut u8,
    ) -> u32 {
        if user != 0 || info.is_null() {
            return ERROR_INVALID_PARAMETER;
        }
        // XUSER_SIGNIN_INFO (40 bytes):
        //   +0: xuid (8), +8: dwInfoFlags (4), +12: UserSigninState (4),
        //   +16: dwGuestNumber (4), +20: dwSponsorUserIndex (4), +24: szUserName[16]
        // SAFETY: Caller guarantees non-null `info` has 40 writable bytes.
        unsafe {
            std::ptr::write_bytes(info, 0, 40);
            info.cast::<u64>().write_unaligned(state::local_xuid());
            info.add(8).cast::<u32>().write_unaligned(1); // XUSER_INFO_FLAG_LIVE_ENABLED
            info.add(12)
                .cast::<u32>()
                .write_unaligned(XUSER_SIGNIN_STATE_SIGNED_IN_TO_LIVE);
            let name = state::local_name();
            crate::sys::ffi::copy_cstr(info.add(24), 16, &name);
        }
        ERROR_SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    /// Stores up to 4096 bytes for user property `prop_id`.
    ///
    /// # Safety
    /// If `val` is non-null, it must be valid for reads of at least `cb_val.min(4096)` bytes.
    pub unsafe extern "system" fn xuser_set_property(
        _user: u32,
        prop_id: u32,
        cb_val: u32,
        val: *const c_void,
    ) {
        // SAFETY: `bounded_bytes` checks null and bounds reads to at most 4096 bytes.
        if let Some(slice) = unsafe {
            crate::sys::ffi::bounded_bytes(val.cast::<u8>(), cb_val as usize, 4096)
        } && !slice.is_empty()
        {
            state::set_user_property(prop_id, slice);
        }
    }
}

crate::sys::ffi::ffi_fn! {
    /// Reads a stored user context into `ctx[1]`.
    ///
    /// # Safety
    /// - If `ctx` is non-null, it must be valid for read/write of 2 `u32` elements (8 bytes).
    /// - If `ov` is non-null, it must point to a valid writable 28-byte `XOVERLAPPED`.
    pub unsafe extern "system" fn xuser_get_context(_user: u32, ctx: *mut u32, ov: *mut c_void) -> u32 {
        if !ctx.is_null() {
            // SAFETY: Caller guarantees non-null `ctx` holds a readable `dwContextId` at +0.
            let id = unsafe { ctx.read_unaligned() };
            let val = state::get_user_context(id).unwrap_or(0);
            // SAFETY: Caller guarantees non-null `ctx` holds a writable `dwValue` at +4.
            unsafe { ctx.add(1).write_unaligned(val) };
        }
        // SAFETY: Caller guarantees `ov` is null or a valid writable 28-byte `XOVERLAPPED`.
        unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
    }
}

crate::sys::ffi::ffi_fn! {
    /// Reads a stored `XUSER_PROPERTY` into `prop`, using `{ cbData, ptr }` layout for UNICODE/BINARY.
    ///
    /// # Safety
    /// - If `cb_buf` is non-null, it must be valid for read/write of a `u32`.
    /// - If `prop` is non-null, it must be valid for writes of at least `*cb_buf` bytes.
    /// - If `ov` is non-null, it must point to a valid writable 28-byte `XOVERLAPPED`.
    pub unsafe extern "system" fn xuser_get_property(
        _user: u32,
        cb_buf: *mut u32,
        prop: *mut u8,
        ov: *mut c_void,
    ) -> u32 {
        const XUSER_PROPERTY_SIZE: usize = 24;
        const XUSER_DATA_TYPE_UNICODE: u8 = 4;
        const XUSER_DATA_TYPE_BINARY: u8 = 6;
        if cb_buf.is_null() {
            return ERROR_INVALID_PARAMETER;
        }
        // SAFETY: `cb_buf` was checked non-null and caller guarantees it is readable.
        let cap = unsafe { cb_buf.read_unaligned() } as usize;
        if prop.is_null() || cap < 4 {
            // SAFETY: `cb_buf` was checked non-null and caller guarantees it is writable.
            unsafe { cb_buf.write_unaligned(XUSER_PROPERTY_SIZE as u32) };
            return ERROR_INSUFFICIENT_BUFFER;
        }
        // SAFETY: `prop` is non-null and `cap >= 4`.
        let prop_id = unsafe { prop.cast::<u32>().read_unaligned() };
        // XUSER_PROPERTY (24B): +0 dwPropertyId, +8 XUSER_DATA.type, +16 value union.
        // UNICODE (4) and BINARY (6) always use the `{ cbData (+16), ptr (+20) }` union
        // arm even when the payload is <= 8 bytes; scalar types always store inline.
        let data_type: u8 = ((prop_id >> 28) & 0xF) as u8;
        let ptr_backed = matches!(data_type, XUSER_DATA_TYPE_UNICODE | XUSER_DATA_TYPE_BINARY);
        let data = state::get_user_property(prop_id).unwrap_or_default();
        let needed = if ptr_backed {
            XUSER_PROPERTY_SIZE + data.len()
        } else {
            XUSER_PROPERTY_SIZE
        };
        // SAFETY: `cb_buf` was checked non-null and caller guarantees it is writable.
        unsafe { cb_buf.write_unaligned(needed as u32) };
        if cap < needed {
            return ERROR_INSUFFICIENT_BUFFER;
        }
        // SAFETY: `cap >= needed` guarantees `prop` has `needed` writable bytes.
        unsafe {
            std::ptr::write_bytes(prop.add(4), 0, needed - 4);
            prop.add(8).write(data_type);
            if ptr_backed {
                prop.add(16).cast::<u32>().write_unaligned(data.len() as u32);
                if !data.is_empty() {
                    let payload_ptr = prop.add(XUSER_PROPERTY_SIZE);
                    prop.add(20)
                        .cast::<u32>()
                        .write_unaligned(payload_ptr as usize as u32);
                    std::ptr::copy_nonoverlapping(data.as_ptr(), payload_ptr, data.len());
                }
            } else if !data.is_empty() {
                std::ptr::copy_nonoverlapping(data.as_ptr(), prop.add(16), data.len().min(8));
            }
        }
        // SAFETY: Caller guarantees `ov` is null or a valid writable 28-byte `XOVERLAPPED`.
        unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
    }
}

crate::sys::ffi::ffi_fn! {
    /// Stores a user context and completes `ov`.
    ///
    /// # Safety
    /// If `ov` is non-null, it must point to a valid writable 28-byte `XOVERLAPPED`.
    pub unsafe extern "system" fn xuser_set_context_ex(_user: u32, ctx_id: u32, val: u32, ov: *mut c_void) -> u32 {
        state::set_user_context(ctx_id, val);
        // SAFETY: Caller guarantees `ov` is null or a valid writable 28-byte `XOVERLAPPED`.
        unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
    }
}

crate::sys::ffi::ffi_fn! {
    /// Stores a user property and completes `ov`.
    ///
    /// # Safety
    /// Same requirements as [`xuser_set_property`] plus valid `ov` if non-null.
    pub unsafe extern "system" fn xuser_set_property_ex(
        _user: u32,
        prop_id: u32,
        cb_val: u32,
        val: *const c_void,
        ov: *mut c_void,
    ) -> u32 {
        // SAFETY: Forwards caller's validated `val` / `cb_val` to `xuser_set_property`.
        unsafe { xuser_set_property(0, prop_id, cb_val, val) };
        // SAFETY: Caller guarantees `ov` is null or a valid writable 28-byte `XOVERLAPPED`.
        unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
    }
}

crate::sys::ffi::ffi_fn! {
    /// Writes an empty stats response header.
    ///
    /// # Safety
    /// - If `cb_res` is non-null, it must be valid for read/write of a `u32`.
    /// - If `res` is non-null and `*cb_res >= 4`, it must be valid for a `u32` write.
    /// - If `ov` is non-null, it must point to a valid writable 28-byte `XOVERLAPPED`.
    pub unsafe extern "system" fn xuser_read_stats(
        _title_id: u32,
        _c_xuids: u32,
        _xuids: *const u64,
        _c_specs: u32,
        _specs: *const c_void,
        cb_res: *mut u32,
        res: *mut u32,
        ov: *mut c_void,
    ) -> u32 {
        if !cb_res.is_null() {
            // SAFETY: `cb_res` was checked non-null and caller guarantees it is readable.
            let cap = unsafe { cb_res.read_unaligned() };
            // SAFETY: `cb_res` was checked non-null and caller guarantees it is writable.
            unsafe { cb_res.write_unaligned(4) };
            if !res.is_null() && cap >= 4 {
                // SAFETY: `res` is non-null and caller guarantees `cap >= 4` writable bytes.
                unsafe { res.write_unaligned(0) };
            }
        }
        // SAFETY: Caller guarantees `ov` is null or a valid writable 28-byte `XOVERLAPPED`.
        unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
    }
}

crate::sys::ffi::ffi_fn! {
    /// Writes a packed `STRING_VERIFY_RESPONSE` approving all `count` strings.
    ///
    /// # Safety
    /// - If `results` is non-null, it must be valid for writes of `cb_res` bytes.
    /// - If `ov` is non-null, it must point to a valid writable 28-byte `XOVERLAPPED`.
    pub unsafe extern "system" fn xstring_verify(
        _flags: u32,
        _locale: *const u8,
        count: u32,
        _strings: *const c_void,
        cb_res: u32,
        results: *mut u8,
        ov: *mut c_void,
    ) -> u32 {
        if count > u16::MAX as u32 {
            return ERROR_INVALID_PARAMETER;
        }
        // Packed 32-bit STRING_VERIFY_RESPONSE (6 bytes): +0 u16 wNumStrings, +2 u32 pStringResult.
        let Some(needed) = (count as usize).checked_mul(4).and_then(|n| n.checked_add(6)) else {
            return ERROR_INVALID_PARAMETER;
        };
        if results.is_null() || (cb_res as usize) < needed {
            return ERROR_INSUFFICIENT_BUFFER;
        }
        // SAFETY: `results` is non-null and `cb_res >= needed`.
        unsafe {
            std::ptr::write_bytes(results, 0, needed);
            results.cast::<u16>().write_unaligned(count as u16);
            results
                .add(2)
                .cast::<u32>()
                .write_unaligned(results.add(6) as usize as u32);
        }
        // SAFETY: Caller guarantees `ov` is null or a valid writable 28-byte `XOVERLAPPED`.
        unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
    }
}

crate::sys::ffi::ffi_fn! {
    /// Returns an empty storage enumeration result.
    ///
    /// # Safety
    /// - If `res` is non-null and `cb_res >= 12`, it must be valid for writes of 12 bytes.
    /// - If `ov` is non-null, it must point to a valid writable 28-byte `XOVERLAPPED`.
    pub unsafe extern "system" fn xstorage_enumerate(
        _user: u32,
        _path: *const u16,
        _start: u32,
        _max: u32,
        cb_res: u32,
        res: *mut c_void,
        ov: *mut c_void,
    ) -> u32 {
        if !res.is_null() && cb_res >= 12 {
            // SAFETY: `res` is non-null and `cb_res >= 12`.
            unsafe { std::ptr::write_bytes(res.cast::<u8>(), 0, 12) };
        }
        // SAFETY: Caller guarantees `ov` is null or a valid writable 28-byte `XOVERLAPPED`.
        unsafe { state::complete_overlapped(ov, ERROR_NO_MORE_FILES, 0) }
    }
}

unsafe fn write_empty_wstr(out_buf: *mut u16, out_len: *mut u32, rc: u32) -> u32 {
    if out_len.is_null() {
        return ERROR_INVALID_PARAMETER;
    }
    // SAFETY: `out_len` was checked non-null and caller guarantees it is readable.
    let cap = unsafe { out_len.read_unaligned() };
    if !out_buf.is_null() && cap > 0 {
        // SAFETY: `out_buf` is non-null and caller guarantees `cap > 0` writable `u16` elements.
        unsafe { out_buf.write_unaligned(0) };
    }
    // SAFETY: `out_len` was checked non-null and caller guarantees it is writable.
    unsafe { out_len.write_unaligned(1) };
    rc
}

stub_ret! {
    pub xstorage_build_server_path_by_xuid(_xuid: u64, _facility: u32, _reserved: *const c_void, _reserved_sz: u32, _item: *const u16, out_path: *mut u16, len: *mut u32) -> u32 => {
        // SAFETY: Caller supplies valid `out_path`/`len` out-buffers per `XStorageBuildServerPathByXuid`.
        unsafe { write_empty_wstr(out_path, len, ERROR_SUCCESS) }
    };
    pub xstorage_build_server_path(_user: u32, _facility: u32, _reserved: *const c_void, _reserved_sz: u32, _item: *const u16, out_path: *mut u16, len: *mut u32) -> u32 => {
        // SAFETY: Caller supplies valid `out_path`/`len` out-buffers per `XStorageBuildServerPath`.
        unsafe { write_empty_wstr(out_path, len, ERROR_SUCCESS) }
    };
    pub xlive_content_get_path(_user: u32, _data: *const c_void, path: *mut u16, cch: *mut u32) -> u32 => {
        // SAFETY: Caller supplies valid `path`/`cch` out-buffers per `XLiveContentGetPath`.
        unsafe { write_empty_wstr(path, cch, ERROR_FILE_NOT_FOUND) }
    };
    pub xlive_content_get_display_name(_user: u32, _data: *const c_void, name: *mut u16, cch: *mut u32) -> u32 => {
        // SAFETY: Caller supplies valid `name`/`cch` out-buffers per `XLiveContentGetDisplayName`.
        unsafe { write_empty_wstr(name, cch, ERROR_FILE_NOT_FOUND) }
    };
}

crate::sys::ffi::ffi_fn! {
    /// Initializes online state for the GFWL stand-in.
    ///
    /// # Safety
    /// Safe to call with any arguments matching `XOnlineStartup`.
    pub unsafe extern "system" fn xonline_startup() -> u32 {
        state::mark_initialized();
        ERROR_SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    /// Reports that the queried peer is not muted.
    ///
    /// # Safety
    /// If `on_mute` is non-null, it must be valid for an `i32` write.
    pub unsafe extern "system" fn xuser_mute_list_query(
        _user: u32,
        _xuid: u64,
        on_mute: *mut i32,
    ) -> u32 {
        // SAFETY: `write_opt` checks null and writes 0 to the caller's out-pointer.
        unsafe { write_opt(on_mute, 0) };
        ERROR_SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    /// Sends a LAN session invite to up to 32 recipient XUIDs.
    ///
    /// # Safety
    /// - If `recipients` is non-null, it must be valid for reads of `count.min(32)` `u64` elements.
    /// - If `ov` is non-null, it must point to a valid writable 28-byte `XOVERLAPPED`.
    pub unsafe extern "system" fn xinvite_send(
        _user: u32,
        count: u32,
        recipients: *const u64,
        _text: *const u16,
        ov: *mut c_void,
    ) -> u32 {
        // SAFETY: `read_unaligned_vec` checks null and bounds reads to at most 32 entries.
        let recipients = unsafe {
            crate::sys::ffi::read_unaligned_vec(recipients, count.min(32) as usize, 32)
        }
        .unwrap_or_default();
        let rc = state::invite_send(&recipients);
        // SAFETY: Caller guarantees `ov` is null or a valid writable 28-byte `XOVERLAPPED`.
        unsafe { state::complete_overlapped(ov, rc, 0) }
    }
}

crate::sys::ffi::ffi_fn! {
    /// Creates a presence enumerator for up to 100 peer XUIDs.
    ///
    /// # Safety
    /// If `peers` is non-null, it must be valid for reads of `c_peers.min(100)` `u64` elements.
    pub unsafe extern "system" fn xpresence_create_enum(
        _user: u32,
        c_peers: u32,
        peers: *const u64,
        _start: u32,
        _count: u32,
        cb_buf: *mut u32,
        out_h: *mut usize,
    ) -> u32 {
        // SAFETY: `read_unaligned_vec` checks null and bounds reads to at most 100 entries.
        let peers = unsafe {
            crate::sys::ffi::read_unaligned_vec(peers, c_peers.min(100) as usize, 100)
        }
        .unwrap_or_default();
        state::create_presence_enum(&peers, cb_buf, out_h)
    }
}

crate::sys::ffi::ffi_fn! {
    /// Reports zero bytes of extra session details and completes `ov`.
    ///
    /// # Safety
    /// - If `cb_buf` is non-null, it must be valid for a `u32` write.
    /// - If `ov` is non-null, it must point to a valid writable 28-byte `XOVERLAPPED`.
    pub unsafe extern "system" fn xsession_get_details(
        _session: usize,
        cb_buf: *mut u32,
        _details: *mut c_void,
        ov: *mut c_void,
    ) -> u32 {
        // SAFETY: `write_opt` checks null and writes 0 to the caller's out-pointer.
        unsafe { write_opt(cb_buf, 0) };
        // SAFETY: Caller guarantees `ov` is null or a valid writable 28-byte `XOVERLAPPED`.
        unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
    }
}

crate::sys::ffi::ffi_fn! {
    /// Zero-initializes a profile settings read result buffer.
    ///
    /// # Safety
    /// - If `cb_res` is non-null, it must be valid for read/write of a `u32`.
    /// - If `res` is non-null and `*cb_res >= needed`, it must be valid for writes of `needed` bytes.
    /// - If `ov` is non-null, it must point to a valid writable 28-byte `XOVERLAPPED`.
    pub unsafe extern "system" fn xuser_read_profile_settings(
        _title_id: u32,
        _user: u32,
        num_ids: u32,
        _ids: *const u32,
        cb_res: *mut u32,
        res: *mut u32,
        ov: *mut c_void,
    ) -> u32 {
        if cb_res.is_null() {
            return ERROR_INVALID_PARAMETER;
        }
        let Some(needed) = num_ids.checked_mul(24).and_then(|n| n.checked_add(8)) else {
            return ERROR_INVALID_PARAMETER;
        };
        // SAFETY: `cb_res` was checked non-null and caller guarantees it is readable.
        let cap = unsafe { cb_res.read_unaligned() };
        // SAFETY: `cb_res` was checked non-null and caller guarantees it is writable.
        unsafe { cb_res.write_unaligned(needed) };
        if res.is_null() || cap < needed {
            return ERROR_INSUFFICIENT_BUFFER;
        }
        // SAFETY: `res` is non-null and `cap >= needed`.
        unsafe { std::ptr::write_bytes(res.cast::<u8>(), 0, needed as usize) };
        // SAFETY: Caller guarantees `ov` is null or a valid writable 28-byte `XOVERLAPPED`.
        unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
    }
}

crate::sys::ffi::ffi_fn! {
    /// Forwards `XUserReadProfileSettingsByXuid` to [`xuser_read_profile_settings`].
    ///
    /// # Safety
    /// Same requirements as [`xuser_read_profile_settings`].
    pub unsafe extern "system" fn xuser_read_profile_settings_by_xuid(
        title_id: u32,
        user: u32,
        _c_xuids: u32,
        _xuids: *const u64,
        num_ids: u32,
        ids: *const u32,
        cb_res: *mut u32,
        res: *mut u32,
        ov: *mut c_void,
    ) -> u32 {
        // SAFETY: Forwards caller's validated arguments to `xuser_read_profile_settings`.
        unsafe { xuser_read_profile_settings(title_id, user, num_ids, ids, cb_res, res, ov) }
    }
}

// --- Content & Marketplace (#5350..#5376): strictly empty/offline ----------------------

crate::sys::ffi::ffi_fn! {
    /// Fails closed with `ERROR_FILE_NOT_FOUND` (no local entitlement unlocking).
    ///
    /// # Safety
    /// - If `out_h` is non-null, it must be valid for a `usize` write.
    /// - If `ov` is non-null, it must point to a valid writable 28-byte `XOVERLAPPED`.
    pub unsafe extern "system" fn xlive_content_create_access_handle(
        _title_id: u32,
        _info: *const c_void,
        _lic_ver: u32,
        _buf: *mut c_void,
        _offset: u32,
        out_h: *mut usize,
        ov: *mut c_void,
    ) -> u32 {
        // SAFETY: `write_opt` checks null and writes `INVALID_HANDLE_VALUE`.
        unsafe { write_opt(out_h, state::INVALID_HANDLE_VALUE) };
        // SAFETY: Caller guarantees `ov` is null or a valid writable 28-byte `XOVERLAPPED`.
        unsafe { state::complete_overlapped(ov, ERROR_FILE_NOT_FOUND, 0) }
    }
}

crate::sys::ffi::ffi_fn! {
    /// Reports zero download progress and `ERROR_FILE_NOT_FOUND`.
    ///
    /// # Safety
    /// If `result` is non-null, it must be valid for a `u32` write.
    pub unsafe extern "system" fn xmarketplace_get_download_status(
        _user: u32,
        _offer_id: u64,
        result: *mut u32,
    ) -> u32 {
        // SAFETY: `write_opt` checks null and writes 0 to the caller's out-pointer.
        unsafe { write_opt(result, 0) };
        ERROR_FILE_NOT_FOUND
    }
}
