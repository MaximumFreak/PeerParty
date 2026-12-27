//! Core XLive, XNotify (`#651`), and XHV voice engine (`#5000..#5038`) exports.

use std::ffi::c_void;

use super::super::state::{self, E_INVALIDARG, ERROR_SUCCESS, HRESULT_INSUFFICIENT_BUFFER};
use super::{com_vtable, stub_ret, write_opt};

// --- Notify (#651) ----------------------------------------------------------------------

crate::sys::ffi::ffi_fn! {
    /// Pops the next queued notification matching `filter` for listener `handle`.
    ///
    /// # Safety
    /// - If `out_id` or `out_param` is non-null, it must be valid for a `u32` write.
    pub unsafe extern "system" fn xnotify_get_next(
        handle: usize,
        filter: u32,
        out_id: *mut u32,
        out_param: *mut u32,
    ) -> i32 {
        let Some((id, param)) = state::pop_notification(handle, filter) else {
            return 0;
        };
        // SAFETY: `write_opt` checks null and writes unaligned `u32` values to caller out-pointers.
        unsafe {
            write_opt(out_id, id);
            write_opt(out_param, param);
        }
        1
    }
}

// --- Core XLive & XHV (#5000..#5038) ----------------------------------------------------

crate::sys::ffi::ffi_fn! {
    /// Initializes the GFWL stand-in state.
    ///
    /// # Safety
    /// `_xii` is ignored; callers must follow the `XLiveInitialize` ABI.
    pub unsafe extern "system" fn xlive_initialize(_xii: *const c_void) -> i32 {
        state::mark_initialized();
        0
    }
}

crate::sys::ffi::ffi_fn! {
    /// Reports window input messages as unhandled by the GFWL overlay.
    ///
    /// # Safety
    /// If `p_input` is non-null, it must point to a writable 32-bit `XLIVE_INPUT_INFO` (at least 24 bytes).
    pub unsafe extern "system" fn xlive_input(p_input: *mut c_void) -> i32 {
        if p_input.is_null() {
            return 0x8000_4003u32 as i32; // E_POINTER
        }
        // XLIVE_INPUT_INFO (32-bit): +20 is BOOL fHandled.
        // SAFETY: Caller guarantees non-null `p_input` covers `fHandled` at offset +20.
        unsafe { p_input.cast::<u8>().add(20).cast::<i32>().write_unaligned(0) };
        0
    }
}

crate::sys::ffi::ffi_fn! {
    /// Pumps pending LAN events once per rendered frame.
    ///
    /// # Safety
    /// Safe to call from any thread matching the `XLiveRender` ABI.
    pub unsafe extern "system" fn xlive_render() -> i32 {
        state::poll_lan_events();
        0
    }
}

#[repr(C)]
pub(super) struct XhvEngine {
    pub(super) vtbl: *const XhvEngineVtbl,
    refs: std::sync::atomic::AtomicI32,
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn xhv_add_ref(this: *mut XhvEngine) -> i32 {
        if this.is_null() {
            return 0;
        }
        // SAFETY: Caller guarantees non-null `this` points to a live `XhvEngine` allocation.
        unsafe { (*this).refs.fetch_add(1, std::sync::atomic::Ordering::AcqRel).saturating_add(1) }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn xhv_release(this: *mut XhvEngine) -> i32 {
        if this.is_null() {
            return 0;
        }
        // SAFETY: Caller guarantees non-null `this` points to a live `XhvEngine` allocation.
        let prev = unsafe { (*this).refs.fetch_sub(1, std::sync::atomic::Ordering::AcqRel) };
        if prev == 1 {
            // SAFETY: Last reference was released; `this` originated from `Box::into_raw` in `xhv_create_engine`.
            unsafe { drop(Box::from_raw(this)) };
            0
        } else {
            prev.saturating_sub(1)
        }
    }
}

stub_ret! {
    xhv_ok_u32(_this: *mut XhvEngine, _a: u32) -> i32 => 0;
    xhv_ok_local_modes(_this: *mut XhvEngine, _u: u32, _m: *const c_void, _n: u32) -> i32 => 0;
    xhv_ok_remote_modes(_this: *mut XhvEngine, _x: u64, _m: *const c_void, _n: u32) -> i32 => 0;
    xhv_ok_reg_remote(_this: *mut XhvEngine, _x: u64, _r1: *mut c_void, _r2: *mut c_void, _r3: *mut c_void) -> i32 => 0;
    xhv_ok_u64(_this: *mut XhvEngine, _x: u64) -> i32 => 0;
    xhv_false_u32(_this: *mut XhvEngine, _a: u32) -> i32 => 0;
    xhv_false_u64(_this: *mut XhvEngine, _x: u64) -> i32 => 0;
    xhv_get_data_ready_flags(_this: *mut XhvEngine) -> u32 => 0;
    xhv_set_playback_priority(_this: *mut XhvEngine, _x: u64, _u: u32, _p: u32) -> i32 => 0;
    xhv_submit_incoming_chat_data(_this: *mut XhvEngine, _x: u64, _data: *const u8, _size: *mut u32) -> i32 => 0;
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn xhv_get_remote_talkers(_this: *mut XhvEngine, count: *mut u32, _xuids: *mut u64) -> i32 {
        // SAFETY: `write_opt` checks null and writes 0 to the caller's out-pointer.
        unsafe { write_opt(count, 0) };
        0
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn xhv_get_local_chat_data(
        _this: *mut XhvEngine,
        _user: u32,
        _data: *mut u8,
        size: *mut u32,
        packets: *mut u32,
    ) -> i32 {
        // SAFETY: `write_opt` checks null and writes 0 to the caller's out-pointers.
        unsafe {
            write_opt(size, 0);
            write_opt(packets, 0);
        }
        0
    }
}

com_vtable! {
    pub(super) struct XhvEngineVtbl, static XHV_VTBL, this = *mut XhvEngine {
        pub(super) add_ref() -> i32 => xhv_add_ref,
        pub(super) release() -> i32 => xhv_release,
        lock(u32) -> i32 => xhv_ok_u32,
        start_local_processing_modes(u32, *const c_void, u32) -> i32 => xhv_ok_local_modes,
        stop_local_processing_modes(u32, *const c_void, u32) -> i32 => xhv_ok_local_modes,
        start_remote_processing_modes(u64, *const c_void, u32) -> i32 => xhv_ok_remote_modes,
        stop_remote_processing_modes(u64, *const c_void, u32) -> i32 => xhv_ok_remote_modes,
        set_max_decode_packets(u32) -> i32 => xhv_ok_u32,
        pub(super) register_local_talker(u32) -> i32 => xhv_ok_u32,
        unregister_local_talker(u32) -> i32 => xhv_ok_u32,
        register_remote_talker(u64, *mut c_void, *mut c_void, *mut c_void) -> i32 => xhv_ok_reg_remote,
        unregister_remote_talker(u64) -> i32 => xhv_ok_u64,
        pub(super) get_remote_talkers(*mut u32, *mut u64) -> i32 => xhv_get_remote_talkers,
        pub(super) is_local_talking(u32) -> i32 => xhv_false_u32,
        is_remote_talking(u64) -> i32 => xhv_false_u64,
        pub(super) is_headset_present(u32) -> i32 => xhv_false_u32,
        pub(super) get_data_ready_flags() -> u32 => xhv_get_data_ready_flags,
        pub(super) get_local_chat_data(u32, *mut u8, *mut u32, *mut u32) -> i32 => xhv_get_local_chat_data,
        set_playback_priority(u64, u32, u32) -> i32 => xhv_set_playback_priority,
        submit_incoming_chat_data(u64, *const u8, *mut u32) -> i32 => xhv_submit_incoming_chat_data,
    }
}

crate::sys::ffi::ffi_fn! {
    /// Allocates a stub `IXHVEngine` COM object.
    ///
    /// # Safety
    /// - If `thread` is non-null, it must be valid for a `usize` write.
    /// - If `engine` is non-null, it must be valid for a `*mut c_void` write.
    pub unsafe extern "system" fn xhv_create_engine(
        _params: *const c_void,
        thread: *mut usize,
        engine: *mut *mut c_void,
    ) -> i32 {
        if engine.is_null() {
            return 0x8007_0057u32 as i32; // E_INVALIDARG
        }
        // SAFETY: `write_opt` checks null and writes 0 to the caller's optional thread out-pointer.
        unsafe { write_opt(thread, 0) };
        let obj = Box::into_raw(Box::new(XhvEngine {
            vtbl: &XHV_VTBL,
            refs: std::sync::atomic::AtomicI32::new(1),
        }));
        // SAFETY: `engine` was checked non-null and caller guarantees it is writable.
        unsafe { engine.write_unaligned(obj.cast()) };
        0
    }
}

crate::sys::ffi::ffi_fn! {
    /// Writes a little-endian `u32` into protected buffer `buf` at `offset`.
    ///
    /// # Safety
    /// Caller must follow the `XLivePBufferSetDWORD` contract.
    pub unsafe extern "system" fn xlive_pbuffer_set_dword(buf: *mut u8, offset: u32, val: u32) -> u32 {
        let bytes = val.to_le_bytes();
        // SAFETY: `bytes` is a valid 4-byte stack array.
        unsafe { state::pbuffer_set_bytes(buf, offset, bytes.as_ptr(), 4) }
    }
}

crate::sys::ffi::ffi_fn! {
    /// Marks the local profile signed in and completes `ov` with `ERROR_SUCCESS`.
    ///
    /// # Safety
    /// If `ov` is non-null, it must point to a valid writable 28-byte `XOVERLAPPED`.
    pub unsafe extern "system" fn xlive_signin(
        _username: *const u16,
        _password: *const u16,
        _flags: u32,
        ov: *mut c_void,
    ) -> i32 {
        state::mark_initialized();
        // SAFETY: Caller guarantees `ov` is null or a valid writable 28-byte `XOVERLAPPED`.
        unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) as i32 }
    }
}

crate::sys::ffi::ffi_fn! {
    /// Pass-through replacement for `XLiveProtectData` (size probe or copy).
    ///
    /// # Safety
    /// - If `out_size` is non-null, it must be valid for read/write of a `u32`.
    /// - If `in_buf` and `out_buf` are non-null with `*out_size >= in_size`, they must be valid for `in_size` bytes.
    pub unsafe extern "system" fn xlive_protect_data(
        in_buf: *const u8,
        in_size: u32,
        out_buf: *mut u8,
        out_size: *mut u32,
        _ctx: *mut c_void,
    ) -> i32 {
        if out_size.is_null() || (in_buf.is_null() && in_size > 0) {
            return E_INVALIDARG as i32;
        }
        // SAFETY: `out_size` was checked non-null and caller guarantees it is readable.
        let cap = unsafe { out_size.read_unaligned() };
        // SAFETY: `out_size` was checked non-null and caller guarantees it is writable.
        unsafe { out_size.write_unaligned(in_size) };
        if out_buf.is_null() || cap < in_size {
            return HRESULT_INSUFFICIENT_BUFFER as i32;
        }
        if !in_buf.is_null() && in_size > 0 {
            // SAFETY: Caller guarantees `in_buf` and `out_buf` cover `in_size` bytes; `ptr::copy` allows overlap.
            unsafe { std::ptr::copy(in_buf, out_buf, in_size as usize) };
        }
        0
    }
}

crate::sys::ffi::ffi_fn! {
    /// Pass-through replacement for `XLiveUnprotectData`.
    ///
    /// # Safety
    /// Same buffer requirements as [`xlive_protect_data`]; if `out_ctx` is non-null, it must be writable for a `usize`.
    pub unsafe extern "system" fn xlive_unprotect_data(
        in_buf: *const u8,
        in_size: u32,
        out_buf: *mut u8,
        out_size: *mut u32,
        out_ctx: *mut usize,
    ) -> i32 {
        // SAFETY: Forwards the caller's unchanged buffer arguments to `xlive_protect_data`.
        let hr = unsafe {
            xlive_protect_data(in_buf, in_size, out_buf, out_size, std::ptr::null_mut())
        };
        // SAFETY: `write_opt` checks null and writes the synthetic context handle.
        unsafe { write_opt(out_ctx, if hr == 0 { 0x4746_9001 } else { 0 }) };
        hr
    }
}

crate::sys::ffi::ffi_fn! {
    /// Returns a synthetic handle for `XLiveCreateProtectedDataContext`.
    ///
    /// # Safety
    /// If `out_handle` is non-null, it must be valid for a `usize` write.
    pub unsafe extern "system" fn xlive_create_protected_data_ctx(
        _info: *const c_void,
        out_handle: *mut usize,
    ) -> i32 {
        // SAFETY: `write_opt` checks null and writes the synthetic handle value.
        unsafe { write_opt(out_handle, 0x4746_9001) };
        0
    }
}

crate::sys::ffi::ffi_fn! {
    /// Extended `XLiveInitializeEx` entry point.
    ///
    /// # Safety
    /// `_xii` is ignored; callers must follow the `XLiveInitializeEx` ABI.
    pub unsafe extern "system" fn xlive_initialize_ex(_xii: *const c_void, _ver: u32) -> i32 {
        state::mark_initialized();
        0
    }
}
