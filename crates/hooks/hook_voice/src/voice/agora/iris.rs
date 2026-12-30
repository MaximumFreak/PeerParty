//! Agora RTC Iris C ABI exports (`AgoraRtcWrapper.dll`, 64-bit).

#![expect(non_snake_case, reason = "mirrors Agora Iris C ABI export names")]

use std::ffi::{c_char, c_int, c_void};
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::voice::{self, Frame};

use super::api::{handle_call, handle_snapshot_api};
use super::state::{IrisEventCallback, STATE, dispatch_event};
use super::x64::{active, real};

const IRIS_RESULT_BUF_CAP: usize = 65_536;
const IRIS_VIDEO_ERR_NO_CACHE: c_int = 2;

static NEXT_HANDLE: AtomicUsize = AtomicUsize::new(0x4147_0001);

fn next_handle() -> *mut c_void {
    NEXT_HANDLE.fetch_add(1, Ordering::Relaxed) as *mut c_void
}

/// C struct matching `IrisRtcCApiParam` in Agora's Iris C API.
#[repr(C)]
pub struct IrisRtcCApiParam {
    pub event: *const c_char,
    pub data: *const c_char,
    pub data_size: u32,
    pub result: *mut c_char,
    pub buffer: *mut *mut c_void,
    pub length: *mut u32,
    pub buffer_count: u32,
}

/// C struct matching `IrisRtcCEventHandlerNative`.
#[repr(C)]
pub struct IrisRtcCEventHandlerNative {
    pub on_event: Option<IrisEventCallback>,
}

/// C struct matching `IrisAudioFrame`.
#[repr(C)]
pub struct IrisAudioFrame {
    pub frame_type: c_int,
    pub samples_per_channel: c_int,
    pub bytes_per_sample: c_int,
    pub channels: c_int,
    pub samples_per_sec: c_int,
    pub buffer: *mut c_void,
    pub render_time_ms: i64,
    pub avsync_type: c_int,
    pub presentation_ms: i64,
    pub audio_track_number: c_int,
    pub rtp_timestamp: u32,
}

/// C struct matching `IrisSpatialAudioZone`.
#[repr(C)]
pub struct IrisSpatialAudioZone {
    pub zone_set_id: c_int,
    pub position: [f32; 3],
    pub forward: [f32; 3],
    pub right: [f32; 3],
    pub up: [f32; 3],
    pub forward_length: f32,
    pub right_length: f32,
    pub up_length: f32,
    pub audio_attenuation: f32,
}

pub(super) fn write_result_buf(dst: *mut c_char, text: &str) {
    if dst.is_null() {
        return;
    }
    let bytes = text.as_bytes();
    let mut n = bytes.len().min(IRIS_RESULT_BUF_CAP - 1);
    while n > 0 && !text.is_char_boundary(n) {
        n -= 1;
    }
    if !crate::sys::win::writable(dst as usize, n + 1) {
        return;
    }
    // SAFETY: `dst` was verified non-null and writable for `n + 1` bytes (payload + NUL).
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst as *mut u8, n);
        *(dst as *mut u8).add(n) = 0;
    }
}

pub(super) fn register_engine(st: &mut super::state::AgoraState, handle: usize) {
    st.active_engines.insert(handle);
}

pub(super) fn destroy_engine(
    st: &mut super::state::AgoraState,
    engine_ptr: usize,
) -> Option<Vec<String>> {
    if !st.active_engines.remove(&engine_ptr) {
        return None;
    }
    if st.active_engines.is_empty() {
        return Some(st.reset());
    }
    None
}

macro_rules! fwd_iris {
    ($name:ident, $ty:ty, ($($arg:expr),*)) => {{
        let f = real(stringify!($name));
        if f != 0 {
            // SAFETY: Forwarding to the real DLL export when PeerParty's layer is off.
            let real_fn: $ty = unsafe { std::mem::transmute(f) };
            // SAFETY: Forwarding unchanged arguments to the real DLL export.
            unsafe { real_fn($($arg),*) };
        }
        return;
    }};
    ($name:ident, $ty:ty, ($($arg:expr),*) -> $fallback:expr) => {{
        let f = real(stringify!($name));
        if f != 0 {
            // SAFETY: Forwarding to the real DLL export when PeerParty's layer is off.
            let real_fn: $ty = unsafe { std::mem::transmute(f) };
            // SAFETY: Forwarding unchanged arguments to the real DLL export.
            return unsafe { real_fn($($arg),*) };
        }
        return $fallback;
    }};
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn CreateIrisApiEngine(engine: *mut c_void) -> *mut c_void {
        if !active() {
            fwd_iris!(CreateIrisApiEngine, unsafe extern "C" fn(*mut c_void) -> *mut c_void, (engine) -> std::ptr::null_mut());
        }
        let handle = next_handle();
        let mut st = crate::sys::lock(&STATE);
        register_engine(&mut st, handle as usize);
        handle
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn DestroyIrisApiEngine(engine_ptr: *mut c_void) {
        if !active() {
            fwd_iris!(DestroyIrisApiEngine, unsafe extern "C" fn(*mut c_void), (engine_ptr));
        }
        let rooms_to_leave = {
            let mut st = crate::sys::lock(&STATE);
            destroy_engine(&mut st, engine_ptr as usize)
        };
        if let Some(rooms) = rooms_to_leave {
            if let Some(lan) = crate::net::lan() {
                for room in rooms {
                    voice::leave(lan, &room);
                }
            }
            super::state::stop_pump();
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn createIrisRtcEngine(engine: *mut c_void) -> *mut c_void {
        // SAFETY: Delegates directly to our own `CreateIrisApiEngine` export.
        unsafe { CreateIrisApiEngine(engine) }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn destroyIrisRtcEngine(engine_ptr: *mut c_void) {
        // SAFETY: Delegates directly to our own `DestroyIrisApiEngine` export.
        unsafe { DestroyIrisApiEngine(engine_ptr) }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn CreateIrisEventHandler(handler_marshal: *mut c_void) -> *mut c_void {
        if !active() {
            fwd_iris!(CreateIrisEventHandler, unsafe extern "C" fn(*mut c_void) -> *mut c_void, (handler_marshal) -> std::ptr::null_mut());
        }
        let handle = next_handle();
        if !handler_marshal.is_null()
            && (handler_marshal as *const IrisRtcCEventHandlerNative).is_aligned()
            && crate::sys::read::readable(
                handler_marshal as usize,
                std::mem::size_of::<IrisRtcCEventHandlerNative>(),
            )
        {
            // SAFETY: Caller passes an aligned, readable pointer to `IrisRtcCEventHandlerNative`.
            let native = unsafe { &*(handler_marshal as *const IrisRtcCEventHandlerNative) };
            if let Some(cb) = native.on_event {
                let mut st = crate::sys::lock(&STATE);
                st.event_handler_handles.insert(handle as usize, cb);
            }
        }
        handle
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn DestroyIrisEventHandler(handle: *mut c_void) {
        if !active() {
            fwd_iris!(DestroyIrisEventHandler, unsafe extern "C" fn(*mut c_void), (handle));
        }
        destroy_event_handler(handle as usize);
    }
}

pub(super) fn destroy_event_handler(handle: usize) {
    let mut st = crate::sys::lock(&STATE);
    st.event_handler_handles.remove(&handle);
    st.active_event_handlers.remove(&handle);
    if super::state::in_callback() {
        return;
    }
    while st.in_flight_dispatches > 0 {
        st = st.wait_timeout(
            &super::state::DISPATCH_CV,
            std::time::Duration::from_secs(1),
        );
    }
}

pub(super) fn call_iris_api_inner(
    engine_ptr: *mut c_void,
    api_param: *mut IrisRtcCApiParam,
) -> c_int {
    if api_param.is_null()
        || !crate::sys::read::readable(api_param as usize, std::mem::size_of::<IrisRtcCApiParam>())
    {
        return -2; // ERR_INVALID_ARGUMENT
    }
    // SAFETY: Checked non-null and readable for `size_of::<IrisRtcCApiParam>()` bytes;
    // `read_unaligned` avoids UB if the caller did not align the struct.
    let param = unsafe { api_param.read_unaligned() };
    let event_owned = if param.event.is_null() {
        None
    } else {
        crate::sys::read::utf8(param.event as usize, 1024)
    };
    let event_str = event_owned.as_deref().unwrap_or("");
    let data_owned = if param.data.is_null() {
        None
    } else {
        crate::sys::read::utf8(param.data as usize, IRIS_RESULT_BUF_CAP)
    };
    let data_str = data_owned.as_deref().unwrap_or("");
    let count = (param.buffer_count as usize).min(16);
    let buffers_len = count.checked_mul(std::mem::size_of::<*mut c_void>());
    let buffers: &[*mut c_void] = if count > 0
        && !param.buffer.is_null()
        && param.buffer.is_aligned()
        && buffers_len.is_some_and(|n| crate::sys::read::readable(param.buffer as usize, n))
    {
        // SAFETY: Caller supplies `count` aligned, readable pointers in `param.buffer`.
        unsafe { std::slice::from_raw_parts(param.buffer, count) }
    } else {
        &[]
    };
    let lengths_len = count.checked_mul(std::mem::size_of::<u32>());
    let lengths: &[u32] = if count > 0
        && !param.length.is_null()
        && param.length.is_aligned()
        && lengths_len.is_some_and(|n| crate::sys::read::readable(param.length as usize, n))
    {
        // SAFETY: Caller supplies `count` aligned, readable `u32` lengths in `param.length`.
        unsafe { std::slice::from_raw_parts(param.length, count) }
    } else {
        &[]
    };

    if let Some((ret, result_json)) = handle_snapshot_api(event_str) {
        write_result_buf(param.result, &result_json);
        return ret;
    }

    let (ret, result_json, callbacks, pending, ops, _dispatch_guard) = {
        let mut st = crate::sys::lock(&STATE);
        let (ret, res, evs, ops) = handle_call(
            &mut st,
            engine_ptr as usize,
            event_str,
            data_str,
            buffers,
            lengths,
        );
        let callbacks = st.active_callbacks();
        let guard = super::state::begin_dispatch(&mut st, &callbacks, &evs);
        (ret, res, callbacks, evs, ops, guard)
    };

    ops.flush();
    write_result_buf(param.result, &result_json);
    for ev in pending {
        dispatch_event(&callbacks, ev);
    }
    ret
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn CallIrisApi(
        engine_ptr: *mut c_void,
        api_param: *mut IrisRtcCApiParam,
    ) -> c_int {
        if !active() {
            let f = real("CallIrisApi");
            if f != 0 {
                // SAFETY: Forwarding to the real DLL export when PeerParty's layer is off.
                let real_fn: unsafe extern "C" fn(*mut c_void, *mut IrisRtcCApiParam) -> c_int =
                    unsafe { std::mem::transmute(f) };
                // SAFETY: Forwarding unchanged `engine_ptr` and `api_param` to the real DLL export.
                return unsafe { real_fn(engine_ptr, api_param) };
            }
            return -1;
        }
        call_iris_api_inner(engine_ptr, api_param)
    }
}

// --- Video rendering cache stubs (clean no-ops for voice-only LAN mode) ---

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn CreateIrisRtcRendering(_iris_engine: *mut c_void) -> *mut c_void {
        next_handle()
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn FreeIrisRtcRendering(_handle: *mut c_void) {}
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn AddVideoFrameCacheKey(_handle: *mut c_void, _config: *mut c_void) {}
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn RemoveVideoFrameCacheKey(_handle: *mut c_void, _config: *mut c_void) {}
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn EmptyIrisRtcVideoFrameConfig(_config: *mut c_void) {}
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn GetVideoFrameCache(
        _manager: *mut c_void,
        _config: *mut c_void,
        _frame: *mut c_void,
        is_new_frame: *mut bool,
    ) -> c_int {
        if !is_new_frame.is_null()
            && crate::sys::win::writable(is_new_frame as usize, std::mem::size_of::<bool>())
        {
            // SAFETY: Checked non-null and writable for `size_of::<bool>()` bytes.
            unsafe { *is_new_frame = false };
        }
        IRIS_VIDEO_ERR_NO_CACHE
    }
}

// --- High-performance ILocalSpatialAudioEngine C exports ---

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn ILocalSpatialAudioEngine_SetMaxAudioRecvCount(
        _engine: *mut c_void,
        max_count: c_int,
    ) -> c_int {
        crate::sys::lock(&STATE).spatial.max_recv_count = max_count;
        0
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn ILocalSpatialAudioEngine_SetAudioRecvRange(
        _engine: *mut c_void,
        range: f32,
    ) -> c_int {
        let mut st = crate::sys::lock(&STATE);
        st.spatial.recv_range = range;
        st.sync_all_rooms();
        0
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn ILocalSpatialAudioEngine_SetDistanceUnit(
        _engine: *mut c_void,
        unit: f32,
    ) -> c_int {
        let mut st = crate::sys::lock(&STATE);
        st.spatial.distance_unit = unit;
        st.sync_all_rooms();
        0
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn ILocalSpatialAudioEngine_UpdateSelfPosition(
        _engine: *mut c_void,
        pos_x: f32,
        pos_y: f32,
        pos_z: f32,
        _fwd_x: f32,
        _fwd_y: f32,
        _fwd_z: f32,
        right_x: f32,
        right_y: f32,
        right_z: f32,
        _up_x: f32,
        _up_y: f32,
        _up_z: f32,
    ) -> c_int {
        let mut st = crate::sys::lock(&STATE);
        st.spatial.self_pose.pos = [pos_x, pos_y, pos_z];
        st.spatial.self_pose.right = [right_x, right_y, right_z];
        st.sync_all_rooms();
        0
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn ILocalSpatialAudioEngine_UpdateSelfPositionEx(
        engine: *mut c_void,
        pos_x: f32,
        pos_y: f32,
        pos_z: f32,
        fwd_x: f32,
        fwd_y: f32,
        fwd_z: f32,
        right_x: f32,
        right_y: f32,
        right_z: f32,
        up_x: f32,
        up_y: f32,
        up_z: f32,
        _channel_id: *const c_char,
        _local_uid: u32,
    ) -> c_int {
        // SAFETY: Delegates directly to our own `ILocalSpatialAudioEngine_UpdateSelfPosition` export.
        unsafe {
            ILocalSpatialAudioEngine_UpdateSelfPosition(
                engine, pos_x, pos_y, pos_z, fwd_x, fwd_y, fwd_z, right_x, right_y, right_z, up_x,
                up_y, up_z,
            )
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn ILocalSpatialAudioEngine_UpdatePlayerPositionInfo(
        _engine: *mut c_void,
        _player_id: c_int,
        _pos_x: f32,
        _pos_y: f32,
        _pos_z: f32,
        _fwd_x: f32,
        _fwd_y: f32,
        _fwd_z: f32,
    ) -> c_int {
        0
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn ILocalSpatialAudioEngine_MuteLocalAudioStream(
        _engine: *mut c_void,
        mute: bool,
    ) -> c_int {
        let mut st = crate::sys::lock(&STATE);
        st.spatial.local_muted = mute;
        st.sync_all_rooms();
        0
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn ILocalSpatialAudioEngine_MuteAllRemoteAudioStreams(
        _engine: *mut c_void,
        mute: bool,
    ) -> c_int {
        let mut st = crate::sys::lock(&STATE);
        st.spatial.all_remote_muted = mute;
        st.sync_all_rooms();
        0
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn ILocalSpatialAudioEngine_MuteRemoteAudioStream(
        _engine: *mut c_void,
        uid: u32,
        mute: bool,
    ) -> c_int {
        let mut st = crate::sys::lock(&STATE);
        st.spatial.set_remote_muted(uid, mute);
        st.sync_all_rooms();
        0
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn ILocalSpatialAudioEngine_UpdateRemotePosition(
        _engine: *mut c_void,
        uid: u32,
        pos_x: f32,
        pos_y: f32,
        pos_z: f32,
        _fwd_x: f32,
        _fwd_y: f32,
        _fwd_z: f32,
    ) -> c_int {
        let mut st = crate::sys::lock(&STATE);
        st.spatial.set_remote_pos(uid, [pos_x, pos_y, pos_z]);
        st.sync_all_rooms();
        0
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn ILocalSpatialAudioEngine_UpdateRemotePositionEx(
        engine: *mut c_void,
        uid: u32,
        pos_x: f32,
        pos_y: f32,
        pos_z: f32,
        fwd_x: f32,
        fwd_y: f32,
        fwd_z: f32,
        _channel_id: *const c_char,
        _local_uid: u32,
    ) -> c_int {
        // SAFETY: Delegates directly to our own `ILocalSpatialAudioEngine_UpdateRemotePosition` export.
        unsafe {
            ILocalSpatialAudioEngine_UpdateRemotePosition(
                engine, uid, pos_x, pos_y, pos_z, fwd_x, fwd_y, fwd_z,
            )
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn ILocalSpatialAudioEngine_RemoveRemotePosition(
        _engine: *mut c_void,
        uid: u32,
    ) -> c_int {
        let mut st = crate::sys::lock(&STATE);
        st.spatial.remote_pos.remove(&uid);
        st.sync_all_rooms();
        0
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn ILocalSpatialAudioEngine_RemoveRemotePositionEx(
        engine: *mut c_void,
        uid: u32,
        _channel_id: *const c_char,
        _local_uid: u32,
    ) -> c_int {
        // SAFETY: Delegates directly to our own `ILocalSpatialAudioEngine_RemoveRemotePosition` export.
        unsafe { ILocalSpatialAudioEngine_RemoveRemotePosition(engine, uid) }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn ILocalSpatialAudioEngine_ClearRemotePositions(_engine: *mut c_void) -> c_int {
        let mut st = crate::sys::lock(&STATE);
        st.spatial.remote_pos.clear();
        st.sync_all_rooms();
        0
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn ILocalSpatialAudioEngine_ClearRemotePositionsEx(
        engine: *mut c_void,
        _channel_id: *const c_char,
        _local_uid: u32,
    ) -> c_int {
        // SAFETY: Delegates directly to our own `ILocalSpatialAudioEngine_ClearRemotePositions` export.
        unsafe { ILocalSpatialAudioEngine_ClearRemotePositions(engine) }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn ILocalSpatialAudioEngine_SetRemoteAudioAttenuation(
        _engine: *mut c_void,
        uid: u32,
        attenuation: f64,
        _force_set: bool,
    ) -> c_int {
        let mut st = crate::sys::lock(&STATE);
        st.spatial.set_remote_attenuation(uid, attenuation as f32);
        st.sync_all_rooms();
        0
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn ILocalSpatialAudioEngine_SetZones(
        _engine: *mut c_void,
        _zones: *const IrisSpatialAudioZone,
        _zone_count: u32,
    ) -> c_int {
        0
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn ILocalSpatialAudioEngine_SetPlayerAttenuation(
        _engine: *mut c_void,
        _player_id: c_int,
        _attenuation: f64,
        _force_set: bool,
    ) -> c_int {
        0
    }
}

// --- IMediaEngine C exports (custom PCM push/pull) ---

pub(super) fn push_audio_frame_inner(frame: *mut IrisAudioFrame) -> c_int {
    if frame.is_null()
        || !crate::sys::read::readable(frame as usize, std::mem::size_of::<IrisAudioFrame>())
    {
        return -2;
    }
    // SAFETY: Checked non-null and readable for `size_of::<IrisAudioFrame>()` bytes.
    let f = unsafe { frame.read_unaligned() };
    if f.buffer.is_null()
        || f.samples_per_channel <= 0
        || f.channels <= 0
        || f.samples_per_sec <= 0
        || f.bytes_per_sample != 2
    {
        return 0;
    }
    let Some(sample_count) = (f.samples_per_channel as usize)
        .checked_mul(f.channels as usize)
        .map(|n| n.min(96_000))
    else {
        return -2;
    };
    let Some(byte_len) = sample_count.checked_mul(std::mem::size_of::<i16>()) else {
        return -2;
    };
    if !crate::sys::read::readable(f.buffer as usize, byte_len) {
        return -2;
    }
    let Some(lan) = crate::net::lan() else {
        return 0;
    };
    enum Rooms {
        None,
        One(String),
        Many(Vec<String>),
    }
    let rooms = {
        let st = crate::sys::lock(&STATE);
        match st.channels.len() {
            0 => Rooms::None,
            1 => st
                .channels
                .values()
                .next()
                .map_or(Rooms::None, |c| Rooms::One(c.room_name.clone())),
            _ => Rooms::Many(st.channels.values().map(|c| c.room_name.clone()).collect()),
        }
    };
    if matches!(rooms, Rooms::None) {
        return 0;
    }
    let mut samples = vec![0i16; sample_count];
    // SAFETY: `f.buffer` was verified readable for `byte_len` bytes; copying as
    // raw bytes avoids UB if `f.buffer` is not 2-byte aligned.
    unsafe {
        std::ptr::copy_nonoverlapping(
            f.buffer as *const u8,
            samples.as_mut_ptr() as *mut u8,
            byte_len,
        );
    }
    let voice_frame = Frame {
        rate: f.samples_per_sec as u32,
        channels: f.channels as u32,
        samples,
    };
    match rooms {
        Rooms::None => {}
        Rooms::One(room) => {
            voice::send_audio(lan, &room, &voice_frame);
        }
        Rooms::Many(rooms) => {
            for room in rooms {
                voice::send_audio(lan, &room, &voice_frame);
            }
        }
    }
    0
}

pub(super) fn drain_pull_ring(
    ring: &mut std::collections::VecDeque<i16>,
    out: &mut [i16],
) -> usize {
    let avail = ring.len().min(out.len());
    if avail > 0 {
        let (s1, s2) = ring.as_slices();
        let n1 = s1.len().min(avail);
        if let (Some(dst1), Some(src1)) = (out.get_mut(..n1), s1.get(..n1)) {
            dst1.copy_from_slice(src1);
        }
        let n2 = avail - n1;
        if n2 > 0
            && let (Some(dst2), Some(src2)) = (out.get_mut(n1..avail), s2.get(..n2))
        {
            dst2.copy_from_slice(src2);
        }
        ring.drain(..avail);
    }
    if let Some(rest) = out.get_mut(avail..) {
        rest.fill(0);
    }
    avail
}

pub(super) fn pull_audio_frame_inner(frame: *mut IrisAudioFrame) -> c_int {
    if frame.is_null()
        || !crate::sys::read::readable(frame as usize, std::mem::size_of::<IrisAudioFrame>())
    {
        return -2;
    }
    // SAFETY: Checked non-null and readable for `size_of::<IrisAudioFrame>()` bytes.
    let f = unsafe { frame.read_unaligned() };
    if f.buffer.is_null()
        || f.samples_per_channel <= 0
        || f.channels <= 0
        || f.bytes_per_sample != 2
    {
        return 0;
    }
    let Some(sample_count) = (f.samples_per_channel as usize)
        .checked_mul(f.channels as usize)
        .map(|n| n.min(96_000))
    else {
        return -2;
    };
    let Some(byte_len) = sample_count.checked_mul(std::mem::size_of::<i16>()) else {
        return -2;
    };
    if !crate::sys::win::writable(f.buffer as usize, byte_len) {
        return -2;
    }
    let mut st = crate::sys::lock(&STATE);
    let super::state::AgoraState {
        pull_ring,
        pull_scratch,
        ..
    } = &mut *st;
    if pull_scratch.len() < sample_count {
        pull_scratch.resize(sample_count, 0);
    }
    if let Some(scratch) = pull_scratch.get_mut(..sample_count) {
        drain_pull_ring(pull_ring, scratch);
    }
    // SAFETY: `f.buffer` was verified writable for `byte_len` bytes; copying as
    // raw bytes avoids UB if `f.buffer` is not 2-byte aligned.
    unsafe {
        std::ptr::copy_nonoverlapping(
            pull_scratch.as_ptr() as *const u8,
            f.buffer as *mut u8,
            byte_len,
        );
    }
    0
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn IMediaEngine_PushAudioFrame(
        _engine: *mut c_void,
        frame: *mut IrisAudioFrame,
        _track_id: u32,
    ) -> c_int {
        push_audio_frame_inner(frame)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn IMediaEngine_PullAudioFrame(
        _engine: *mut c_void,
        frame: *mut IrisAudioFrame,
    ) -> c_int {
        pull_audio_frame_inner(frame)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn IMediaEngine_PushVideoFrame(
        _engine: *mut c_void,
        _frame: *mut c_void,
        _track_id: u32,
    ) -> c_int {
        0
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn IMediaEngine_PushEncodedVideoImage(
        _engine: *mut c_void,
        _buf: *mut c_void,
        _len: u64,
        _info: *mut c_void,
        _track_id: u32,
    ) -> c_int {
        0
    }
}

// --- Iris logger / JSON config stubs ---

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn InitIrisLogger(_path: *const c_char, _max_size: usize, _level: c_int) {}
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn WriteIrisLog(_level: c_int, _msg: *const c_char) {}
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn WriteIrisLogInternal(_level: c_int, _msg: *const c_char) {}
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn enableUseJsonArray(_enable: bool) {}
}

pub fn resolve(name: &str) -> Option<usize> {
    match name {
        "CreateIrisApiEngine" => Some(CreateIrisApiEngine as *const () as usize),
        "DestroyIrisApiEngine" => Some(DestroyIrisApiEngine as *const () as usize),
        "createIrisRtcEngine" => Some(createIrisRtcEngine as *const () as usize),
        "destroyIrisRtcEngine" => Some(destroyIrisRtcEngine as *const () as usize),
        "CreateIrisEventHandler" => Some(CreateIrisEventHandler as *const () as usize),
        "DestroyIrisEventHandler" => Some(DestroyIrisEventHandler as *const () as usize),
        "CallIrisApi" => Some(CallIrisApi as *const () as usize),
        "CreateIrisRtcRendering" => Some(CreateIrisRtcRendering as *const () as usize),
        "FreeIrisRtcRendering" => Some(FreeIrisRtcRendering as *const () as usize),
        "AddVideoFrameCacheKey" => Some(AddVideoFrameCacheKey as *const () as usize),
        "RemoveVideoFrameCacheKey" => Some(RemoveVideoFrameCacheKey as *const () as usize),
        "EmptyIrisRtcVideoFrameConfig" => Some(EmptyIrisRtcVideoFrameConfig as *const () as usize),
        "GetVideoFrameCache" => Some(GetVideoFrameCache as *const () as usize),
        "ILocalSpatialAudioEngine_SetMaxAudioRecvCount" => {
            Some(ILocalSpatialAudioEngine_SetMaxAudioRecvCount as *const () as usize)
        }
        "ILocalSpatialAudioEngine_SetAudioRecvRange" => {
            Some(ILocalSpatialAudioEngine_SetAudioRecvRange as *const () as usize)
        }
        "ILocalSpatialAudioEngine_SetDistanceUnit" => {
            Some(ILocalSpatialAudioEngine_SetDistanceUnit as *const () as usize)
        }
        "ILocalSpatialAudioEngine_UpdateSelfPosition" => {
            Some(ILocalSpatialAudioEngine_UpdateSelfPosition as *const () as usize)
        }
        "ILocalSpatialAudioEngine_UpdateSelfPositionEx" => {
            Some(ILocalSpatialAudioEngine_UpdateSelfPositionEx as *const () as usize)
        }
        "ILocalSpatialAudioEngine_UpdatePlayerPositionInfo" => {
            Some(ILocalSpatialAudioEngine_UpdatePlayerPositionInfo as *const () as usize)
        }
        "ILocalSpatialAudioEngine_MuteLocalAudioStream" => {
            Some(ILocalSpatialAudioEngine_MuteLocalAudioStream as *const () as usize)
        }
        "ILocalSpatialAudioEngine_MuteAllRemoteAudioStreams" => {
            Some(ILocalSpatialAudioEngine_MuteAllRemoteAudioStreams as *const () as usize)
        }
        "ILocalSpatialAudioEngine_MuteRemoteAudioStream" => {
            Some(ILocalSpatialAudioEngine_MuteRemoteAudioStream as *const () as usize)
        }
        "ILocalSpatialAudioEngine_UpdateRemotePosition" => {
            Some(ILocalSpatialAudioEngine_UpdateRemotePosition as *const () as usize)
        }
        "ILocalSpatialAudioEngine_UpdateRemotePositionEx" => {
            Some(ILocalSpatialAudioEngine_UpdateRemotePositionEx as *const () as usize)
        }
        "ILocalSpatialAudioEngine_RemoveRemotePosition" => {
            Some(ILocalSpatialAudioEngine_RemoveRemotePosition as *const () as usize)
        }
        "ILocalSpatialAudioEngine_RemoveRemotePositionEx" => {
            Some(ILocalSpatialAudioEngine_RemoveRemotePositionEx as *const () as usize)
        }
        "ILocalSpatialAudioEngine_ClearRemotePositions" => {
            Some(ILocalSpatialAudioEngine_ClearRemotePositions as *const () as usize)
        }
        "ILocalSpatialAudioEngine_ClearRemotePositionsEx" => {
            Some(ILocalSpatialAudioEngine_ClearRemotePositionsEx as *const () as usize)
        }
        "ILocalSpatialAudioEngine_SetRemoteAudioAttenuation" => {
            Some(ILocalSpatialAudioEngine_SetRemoteAudioAttenuation as *const () as usize)
        }
        "ILocalSpatialAudioEngine_SetZones" => {
            Some(ILocalSpatialAudioEngine_SetZones as *const () as usize)
        }
        "ILocalSpatialAudioEngine_SetPlayerAttenuation" => {
            Some(ILocalSpatialAudioEngine_SetPlayerAttenuation as *const () as usize)
        }
        "IMediaEngine_PushAudioFrame" => Some(IMediaEngine_PushAudioFrame as *const () as usize),
        "IMediaEngine_PullAudioFrame" => Some(IMediaEngine_PullAudioFrame as *const () as usize),
        "IMediaEngine_PushVideoFrame" => Some(IMediaEngine_PushVideoFrame as *const () as usize),
        "IMediaEngine_PushEncodedVideoImage" => {
            Some(IMediaEngine_PushEncodedVideoImage as *const () as usize)
        }
        "InitIrisLogger" => Some(InitIrisLogger as *const () as usize),
        "WriteIrisLog" => Some(WriteIrisLog as *const () as usize),
        "WriteIrisLogInternal" => Some(WriteIrisLogInternal as *const () as usize),
        "enableUseJsonArray" => Some(enableUseJsonArray as *const () as usize),
        _ => None,
    }
}
