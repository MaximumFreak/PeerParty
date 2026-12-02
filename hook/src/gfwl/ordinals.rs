//! GFWL (`xlive.dll`) ordinal and named entry points (`stdcall` / `extern "system"`).
//! Every function here must match the exact 32-bit `stdcall` parameter byte count of
//! the corresponding `xlive.dll` export so the callee cleans the stack identically.

use std::ffi::c_void;
use std::sync::LazyLock;
use std::sync::Mutex;
use std::collections::HashSet;

use windows_sys::Win32::Networking::WinSock::{
    bind, closesocket, ioctlsocket, socket, WSACleanup, WSAGetLastError,
    WSAGetOverlappedResult, WSARecvFrom, WSASendTo, WSAStartup, SOCKADDR, SOCKET,
    WSABUF, WSADATA,
};
use windows_sys::Win32::Security::Cryptography::BCryptGenRandom;

use super::state::{
    self, ERROR_FILE_NOT_FOUND, ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_PARAMETER,
    ERROR_NO_MORE_FILES, ERROR_SUCCESS, E_INVALIDARG, HRESULT_INSUFFICIENT_BUFFER,
    XNET_CONNECT_STATUS_CONNECTED, XNOTIFY_SYS_UI, XONLINE_NAT_OPEN,
    XUSER_SIGNIN_STATE_SIGNED_IN_TO_LIVE,
};
use crate::log;

static LOGGED_MISSING: LazyLock<Mutex<HashSet<u16>>> = LazyLock::new(Mutex::default);

pub fn log_missing_ordinal(ord: u16) {
    if crate::sys::lock(&LOGGED_MISSING).insert(ord) {
        log!("gfwl: gap: unimplemented ordinal #{ord}");
    }
}

// --- XSocket / XWSA (#1..#27) ------------------------------------------------------------

pub unsafe extern "system" fn xwsa_startup(ver: u16, data: *mut WSADATA) -> i32 {
    unsafe { WSAStartup(ver, data) }
}

pub unsafe extern "system" fn xwsa_cleanup() -> i32 {
    unsafe { WSACleanup() }
}

pub unsafe extern "system" fn xsocket_create(af: i32, ty: i32, proto: i32) -> SOCKET {
    unsafe { socket(af, ty, proto) }
}

pub unsafe extern "system" fn xsocket_close(s: SOCKET) -> i32 {
    unsafe { closesocket(s) }
}

pub unsafe extern "system" fn xsocket_ioctl(s: SOCKET, cmd: i32, argp: *mut u32) -> i32 {
    unsafe { ioctlsocket(s, cmd, argp) }
}

pub unsafe extern "system" fn xsocket_bind(s: SOCKET, name: *const SOCKADDR, namelen: i32) -> i32 {
    unsafe { bind(s, name, namelen) }
}

pub unsafe extern "system" fn xwsa_get_overlapped_result(
    s: SOCKET,
    ov: *mut c_void,
    transferred: *mut u32,
    wait: i32,
    flags: *mut u32,
) -> i32 {
    unsafe { WSAGetOverlappedResult(s, ov.cast(), transferred, wait, flags) }
}

pub unsafe extern "system" fn xwsa_recv_from(
    s: SOCKET,
    bufs: *mut WSABUF,
    count: u32,
    recvd: *mut u32,
    flags: *mut u32,
    from: *mut SOCKADDR,
    fromlen: *mut i32,
    ov: *mut c_void,
    comp: *const c_void,
) -> i32 {
    unsafe {
        WSARecvFrom(
            s,
            bufs,
            count,
            recvd,
            flags,
            from,
            fromlen,
            ov.cast(),
            std::mem::transmute(comp),
        )
    }
}

pub unsafe extern "system" fn xwsa_send_to(
    s: SOCKET,
    bufs: *mut WSABUF,
    count: u32,
    sent: *mut u32,
    flags: u32,
    to: *const SOCKADDR,
    tolen: i32,
    ov: *mut c_void,
    comp: *const c_void,
) -> i32 {
    unsafe {
        WSASendTo(
            s,
            bufs,
            count,
            sent,
            flags,
            to,
            tolen,
            ov.cast(),
            std::mem::transmute(comp),
        )
    }
}

pub unsafe extern "system" fn xsocket_wsa_get_last_error() -> i32 {
    unsafe { WSAGetLastError() }
}

// --- XNet (#51..#73) --------------------------------------------------------------------

pub unsafe extern "system" fn xnet_startup(_params: *const c_void) -> i32 {
    0
}

pub unsafe extern "system" fn xnet_cleanup() -> i32 {
    0
}

pub unsafe extern "system" fn xnet_random(pb: *mut u8, cb: u32) -> i32 {
    if pb.is_null() || cb == 0 {
        return 0;
    }
    const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;
    let status = unsafe { BCryptGenRandom(std::ptr::null_mut(), pb, cb, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    if status == 0 { 0 } else { -1 }
}

pub unsafe extern "system" fn xnet_register_key(_xnkid: *const c_void, _xnkey: *const c_void) -> i32 {
    0
}

pub unsafe extern "system" fn xnet_unregister_key(_xnkid: *const c_void) -> i32 {
    0
}

pub unsafe extern "system" fn xnet_xnaddr_to_inaddr(
    pxna: *const u8,
    _pxnkid: *const c_void,
    pina: *mut u32,
) -> i32 {
    if !pxna.is_null() && !pina.is_null() {
        unsafe { pina.write_unaligned(pxna.cast::<u32>().read_unaligned()) };
    }
    0
}

pub unsafe extern "system" fn xnet_inaddr_to_xnaddr(
    _ina: u32,
    pxna: *mut u8,
    pxnkid: *mut u8,
) -> i32 {
    if !pxna.is_null() {
        state::fill_title_xnaddr(pxna);
    }
    if !pxnkid.is_null() {
        unsafe { std::ptr::write_bytes(pxnkid, 0, 8) };
    }
    0
}

pub unsafe extern "system" fn xnet_unregister_inaddr(_ina: u32) -> i32 {
    0
}

pub unsafe extern "system" fn xnet_xnaddr_to_machine_id(pxna: *const u8, out_id: *mut u64) -> i32 {
    if !out_id.is_null() {
        let mut id = state::local_xuid();
        if !pxna.is_null() {
            unsafe {
                let lo = pxna.add(10).cast::<u32>().read_unaligned() as u64;
                let hi = pxna.add(14).cast::<u16>().read_unaligned() as u64;
                if lo != 0 || hi != 0 {
                    id = lo | (hi << 32);
                }
            }
        }
        unsafe { out_id.write_unaligned(id) };
    }
    0
}

pub unsafe extern "system" fn xnet_connect(_ina: u32) -> i32 {
    0
}

pub unsafe extern "system" fn xnet_get_connect_status(_ina: u32) -> u32 {
    XNET_CONNECT_STATUS_CONNECTED
}

pub unsafe extern "system" fn xnet_qos_listen(
    _pxnkid: *const c_void,
    _pb: *const u8,
    _cb: u32,
    _bits_per_sec: u32,
    _flags: u32,
) -> i32 {
    0
}

pub unsafe extern "system" fn xnet_get_title_xnaddr(paddr: *mut u8) -> u32 {
    state::fill_title_xnaddr(paddr)
}

// --- Notify & Overlapped (#651, #652, #1082, #1083) -------------------------------------

pub unsafe extern "system" fn xnotify_get_next(
    handle: usize,
    filter: u32,
    out_id: *mut u32,
    out_param: *mut u32,
) -> i32 {
    let Some((id, param)) = state::pop_notification(handle, filter) else {
        return 0;
    };
    if !out_id.is_null() {
        unsafe { out_id.write_unaligned(id) };
    }
    if !out_param.is_null() {
        unsafe { out_param.write_unaligned(param) };
    }
    1
}

pub unsafe extern "system" fn xnotify_position_ui(_pos: u32) {}

pub unsafe extern "system" fn xget_overlapped_extended_error(ov: *mut c_void) -> u32 {
    unsafe { state::overlapped_extended_error(ov) }
}

pub unsafe extern "system" fn xget_overlapped_result(
    ov: *mut c_void,
    result: *mut u32,
    _wait: i32,
) -> u32 {
    unsafe { state::overlapped_result(ov, result) }
}

// --- Core XLive (#5000..#5038) -----------------------------------------------------------

pub unsafe extern "system" fn xlive_initialize(_xii: *const c_void) -> i32 {
    state::mark_initialized();
    0
}

pub unsafe extern "system" fn xlive_input(_p_input: *mut c_void) -> i32 {
    0
}

pub unsafe extern "system" fn xlive_render() -> i32 {
    0
}

pub unsafe extern "system" fn xlive_uninitialize() -> i32 {
    0
}

pub unsafe extern "system" fn xlive_on_create_device(_d3d: *mut c_void, _pp: *mut c_void) -> i32 {
    0
}

pub unsafe extern "system" fn xlive_on_reset_device(_pp: *mut c_void) -> i32 {
    0
}

pub unsafe extern "system" fn xhv_create_engine(
    _params: *const c_void,
    _thread: *mut usize,
    engine: *mut *mut c_void,
) -> i32 {
    if !engine.is_null() {
        unsafe { engine.write_unaligned(std::ptr::null_mut()) };
    }
    // E_NOTIMPL: voice handled by PeerParty's own voice layer.
    0x8000_4001u32 as i32
}

pub unsafe extern "system" fn xlive_pbuffer_alloc(size: u32, out_buf: *mut *mut u8) -> u32 {
    unsafe { state::pbuffer_alloc(size, out_buf) }
}

pub unsafe extern "system" fn xlive_pbuffer_free(buf: *mut u8) -> u32 {
    state::pbuffer_free(buf)
}

pub unsafe extern "system" fn xlive_pbuffer_get_bytes(
    buf: *mut u8,
    offset: u32,
    dst: *mut u8,
    size: u32,
) -> u32 {
    unsafe { state::pbuffer_get_bytes(buf, offset, dst, size) }
}

pub unsafe extern "system" fn xlive_pre_translate_message(_msg: *const c_void) -> i32 {
    0
}

pub unsafe extern "system" fn xlive_protect_data(
    in_buf: *const u8,
    in_size: u32,
    out_buf: *mut u8,
    out_size: *mut u32,
    _ctx: *mut c_void,
) -> i32 {
    if out_size.is_null() {
        return E_INVALIDARG as i32;
    }
    let cap = unsafe { out_size.read_unaligned() };
    unsafe { out_size.write_unaligned(in_size) };
    if out_buf.is_null() || cap < in_size {
        return HRESULT_INSUFFICIENT_BUFFER as i32;
    }
    if !in_buf.is_null() && in_size > 0 {
        unsafe { std::ptr::copy(in_buf, out_buf, in_size as usize) };
    }
    0
}

pub unsafe extern "system" fn xlive_unprotect_data(
    in_buf: *const u8,
    in_size: u32,
    out_buf: *mut u8,
    out_size: *mut u32,
    _ctx: *mut c_void,
) -> i32 {
    unsafe { xlive_protect_data(in_buf, in_size, out_buf, out_size, std::ptr::null_mut()) }
}

pub unsafe extern "system" fn xlive_create_protected_data_ctx(
    _info: *const c_void,
    out_handle: *mut usize,
) -> i32 {
    if !out_handle.is_null() {
        unsafe { out_handle.write_unaligned(0x4746_9001) };
    }
    0
}

pub unsafe extern "system" fn xlive_query_protected_data_info(
    _handle: usize,
    _info: *mut c_void,
) -> i32 {
    0
}

pub unsafe extern "system" fn xlive_close_protected_data_ctx(_handle: usize) -> i32 {
    0
}

pub unsafe extern "system" fn xlive_initialize_ex(_xii: *const c_void, _ver: u32) -> i32 {
    state::mark_initialized();
    0
}

// --- UI & Handles (#5208..#5275, #5365) -------------------------------------------------

pub unsafe extern "system" fn xshow_game_invite_ui(
    _user: u32,
    _recipients: *const u64,
    _count: u32,
    _text: *const u16,
) -> u32 {
    ERROR_SUCCESS
}

pub unsafe extern "system" fn xshow_guide_ui(_user: u32) -> u32 {
    state::push_notification(XNOTIFY_SYS_UI, 1);
    state::push_notification(XNOTIFY_SYS_UI, 0);
    ERROR_SUCCESS
}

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
            while i + 1 < cch_result as usize {
                let c = unsafe { default_text.add(i).read_unaligned() };
                unsafe { result_text.add(i).write_unaligned(c) };
                if c == 0 {
                    break;
                }
                i += 1;
            }
            unsafe { result_text.add((cch_result as usize - 1).min(i)).write_unaligned(0) };
        } else {
            unsafe { result_text.write_unaligned(0) };
        }
    }
    unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
}

pub unsafe extern "system" fn xclose_handle(h: usize) -> i32 {
    state::close_handle(h)
}

pub unsafe extern "system" fn xshow_gamer_card_ui(_user: u32, _xuid: u64) -> u32 {
    ERROR_SUCCESS
}

pub unsafe extern "system" fn xcancel_overlapped(_ov: *mut c_void) -> u32 {
    ERROR_SUCCESS
}

pub unsafe extern "system" fn xenumerate(
    h: usize,
    buf: *mut u8,
    cb_buf: u32,
    count_out: *mut u32,
    ov: *mut c_void,
) -> u32 {
    unsafe { state::enumerate(h, buf, cb_buf, count_out, ov) }
}

pub unsafe extern "system" fn xshow_signin_ui(_panes: u32, _flags: u32) -> u32 {
    state::mark_initialized();
    state::push_notification(XNOTIFY_SYS_UI, 1);
    state::push_notification(XNOTIFY_SYS_UI, 0);
    ERROR_SUCCESS
}

pub unsafe extern "system" fn xuser_get_xuid(user: u32, out_xuid: *mut u64) -> u32 {
    if user != 0 || out_xuid.is_null() {
        return ERROR_INVALID_PARAMETER;
    }
    unsafe { out_xuid.write_unaligned(state::local_xuid()) };
    ERROR_SUCCESS
}

pub unsafe extern "system" fn xuser_get_signin_state(user: u32) -> u32 {
    if user == 0 {
        XUSER_SIGNIN_STATE_SIGNED_IN_TO_LIVE
    } else {
        0
    }
}

pub unsafe extern "system" fn xuser_get_name(user: u32, buf: *mut u8, cch: u32) -> u32 {
    if user != 0 || buf.is_null() || cch == 0 {
        return ERROR_INVALID_PARAMETER;
    }
    let name = state::local_name();
    let bytes = name.as_bytes();
    let n = bytes.len().min(cch as usize - 1);
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), buf, n);
        buf.add(n).write(0);
    }
    ERROR_SUCCESS
}

pub unsafe extern "system" fn xuser_are_users_friends(
    _user: u32,
    _xuids: *const u64,
    _count: u32,
    result: *mut i32,
    ov: *mut c_void,
) -> u32 {
    if !result.is_null() {
        unsafe { result.write_unaligned(1) };
    }
    unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
}

pub unsafe extern "system" fn xuser_check_privilege(
    user: u32,
    _priv_type: u32,
    result: *mut i32,
) -> u32 {
    if !result.is_null() {
        unsafe { result.write_unaligned(if user == 0 { 1 } else { 0 }) };
    }
    ERROR_SUCCESS
}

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
    if !result.is_null() {
        unsafe { result.write_unaligned(focus) };
    }
    unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
}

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
    unsafe {
        std::ptr::write_bytes(info, 0, 40);
        info.cast::<u64>().write_unaligned(state::local_xuid());
        info.add(8).cast::<u32>().write_unaligned(1); // XUSER_INFO_FLAG_LIVE_ENABLED
        info.add(12)
            .cast::<u32>()
            .write_unaligned(XUSER_SIGNIN_STATE_SIGNED_IN_TO_LIVE);
        let name = state::local_name();
        let bytes = name.as_bytes();
        let n = bytes.len().min(15);
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), info.add(24), n);
    }
    ERROR_SUCCESS
}

pub unsafe extern "system" fn xnotify_create_listener(areas: u64) -> usize {
    state::create_listener(areas)
}

pub unsafe extern "system" fn xuser_read_gamer_picture_by_key(
    _key: *const c_void,
    _small: i32,
    _buf: *mut u8,
    _pitch: u32,
    _height: u32,
    ov: *mut c_void,
) -> u32 {
    unsafe { state::complete_overlapped(ov, ERROR_FILE_NOT_FOUND, 0) }
}

pub unsafe extern "system" fn xshow_friends_ui(_user: u32) -> u32 {
    ERROR_SUCCESS
}

pub unsafe extern "system" fn xuser_set_property(
    _user: u32,
    _prop_id: u32,
    _cb_val: u32,
    _val: *const c_void,
) {}

pub unsafe extern "system" fn xuser_set_context(_user: u32, _ctx_id: u32, _val: u32) {}

pub unsafe extern "system" fn xuser_write_achievements(
    _count: u32,
    _ach: *const c_void,
    ov: *mut c_void,
) -> u32 {
    unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
}

pub unsafe extern "system" fn xuser_create_achievement_enum(
    _title_id: u32,
    _user: u32,
    _xuid: u64,
    _flags: u32,
    _start: u32,
    _count: u32,
    cb_buf: *mut u32,
    out_h: *mut usize,
) -> u32 {
    state::create_empty_enum(cb_buf, out_h)
}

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
        let cap = unsafe { cb_res.read_unaligned() };
        unsafe { cb_res.write_unaligned(4) };
        if !res.is_null() && cap >= 4 {
            unsafe { res.write_unaligned(0) };
        }
    }
    unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
}

pub unsafe extern "system" fn xuser_read_gamer_picture(
    _user: u32,
    _small: i32,
    _buf: *mut u8,
    _pitch: u32,
    _height: u32,
    ov: *mut c_void,
) -> u32 {
    unsafe { state::complete_overlapped(ov, ERROR_FILE_NOT_FOUND, 0) }
}

// --- Online / Friends / Presence / Sessions (#5300..#5345) ------------------------------

pub unsafe extern "system" fn xsession_create(
    flags: u32,
    _user: u32,
    max_public: u32,
    max_private: u32,
    nonce: *mut u64,
    info: *mut c_void,
    ov: *mut c_void,
    out_h: *mut usize,
) -> u32 {
    unsafe { state::session_create(flags, max_public, max_private, nonce, info, ov, out_h) }
}

pub unsafe extern "system" fn xstring_verify(
    _flags: u32,
    _locale: *const u8,
    count: u32,
    _strings: *const c_void,
    cb_res: u32,
    results: *mut u8,
    ov: *mut c_void,
) -> u32 {
    let Some(needed) = (count as usize).checked_mul(4).and_then(|n| n.checked_add(8)) else {
        return ERROR_INVALID_PARAMETER;
    };
    if !results.is_null() && (cb_res as usize) >= needed {
        unsafe { std::ptr::write_bytes(results, 0, needed) };
    }
    unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
}

pub unsafe extern "system" fn xstorage_upload_from_memory(
    _user: u32,
    _path: *const u16,
    _size: u32,
    _buf: *const u8,
    ov: *mut c_void,
) -> u32 {
    unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
}

pub unsafe extern "system" fn xstorage_enumerate(
    _user: u32,
    _path: *const u16,
    _start: u32,
    _max: u32,
    cb_res: *mut u32,
    _res: *mut c_void,
    ov: *mut c_void,
) -> u32 {
    if !cb_res.is_null() {
        unsafe { cb_res.write_unaligned(0) };
    }
    unsafe { state::complete_overlapped(ov, ERROR_NO_MORE_FILES, 0) }
}

pub unsafe extern "system" fn xstorage_build_server_path_by_xuid(
    _xuid: u64,
    _facility: u32,
    _reserved: *const c_void,
    _reserved_sz: u32,
    _item: *const u16,
    out_path: *mut u16,
    len: *mut u32,
) -> u32 {
    if !out_path.is_null() {
        unsafe { out_path.write_unaligned(0) };
    }
    if !len.is_null() {
        unsafe { len.write_unaligned(1) };
    }
    ERROR_SUCCESS
}

pub unsafe extern "system" fn xonline_startup() -> u32 {
    state::mark_initialized();
    ERROR_SUCCESS
}

pub unsafe extern "system" fn xonline_cleanup() -> u32 {
    ERROR_SUCCESS
}

pub unsafe extern "system" fn xfriends_create_enum(
    _user: u32,
    _start: u32,
    _count: u32,
    cb_buf: *mut u32,
    out_h: *mut usize,
) -> u32 {
    state::create_friends_enum(cb_buf, out_h)
}

pub unsafe extern "system" fn xpresence_initialize(_max_peers: u32) -> u32 {
    ERROR_SUCCESS
}

pub unsafe extern "system" fn xuser_mute_list_query(
    _user: u32,
    _xuid: u64,
    on_mute: *mut i32,
) -> u32 {
    if !on_mute.is_null() {
        unsafe { on_mute.write_unaligned(0) };
    }
    ERROR_SUCCESS
}

pub unsafe extern "system" fn xinvite_get_accepted_info(_user: u32, _info: *mut c_void) -> u32 {
    ERROR_FILE_NOT_FOUND
}

pub unsafe extern "system" fn xsession_write_stats(
    _session: usize,
    _xuid: u64,
    _views: u32,
    _pviews: *const c_void,
    ov: *mut c_void,
) -> u32 {
    unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
}

pub unsafe extern "system" fn xsession_start(_session: usize, _flags: u32, ov: *mut c_void) -> u32 {
    unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
}

pub unsafe extern "system" fn xsession_search_ex(
    _proc: u32,
    _user: u32,
    max_res: u32,
    _num_users: u32,
    _num_props: u16,
    _num_ctxs: u16,
    _props: *const c_void,
    _ctxs: *const c_void,
    cb_buf: *mut u32,
    results: *mut c_void,
    ov: *mut c_void,
) -> u32 {
    unsafe { state::session_search(max_res, cb_buf, results, ov) }
}

pub unsafe extern "system" fn xsession_search_by_id(
    _session_id: u64,
    _user: u32,
    cb_buf: *mut u32,
    results: *mut c_void,
    ov: *mut c_void,
) -> u32 {
    unsafe { state::session_search(1, cb_buf, results, ov) }
}

pub unsafe extern "system" fn xsession_search(
    _proc: u32,
    _user: u32,
    max_res: u32,
    _num_props: u16,
    _num_ctxs: u16,
    _props: *const c_void,
    _ctxs: *const c_void,
    cb_buf: *mut u32,
    results: *mut c_void,
    ov: *mut c_void,
) -> u32 {
    unsafe { state::session_search(max_res, cb_buf, results, ov) }
}

pub unsafe extern "system" fn xsession_modify(
    _session: usize,
    _flags: u32,
    _max_pub: u32,
    _max_priv: u32,
    ov: *mut c_void,
) -> u32 {
    unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
}

pub unsafe extern "system" fn xonline_get_nat_type() -> u32 {
    XONLINE_NAT_OPEN
}

pub unsafe extern "system" fn xsession_leave_local(
    _session: usize,
    _count: u32,
    _users: *const u32,
    ov: *mut c_void,
) -> u32 {
    unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
}

pub unsafe extern "system" fn xsession_join_remote(
    _session: usize,
    _count: u32,
    _xuids: *const u64,
    _privs: *const i32,
    ov: *mut c_void,
) -> u32 {
    unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
}

pub unsafe extern "system" fn xsession_join_local(
    _session: usize,
    _count: u32,
    _users: *const u32,
    _privs: *const i32,
    ov: *mut c_void,
) -> u32 {
    unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
}

pub unsafe extern "system" fn xsession_get_details(
    _session: usize,
    cb_buf: *mut u32,
    _details: *mut c_void,
    ov: *mut c_void,
) -> u32 {
    if !cb_buf.is_null() {
        unsafe { cb_buf.write_unaligned(0) };
    }
    unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
}

pub unsafe extern "system" fn xsession_flush_stats(_session: usize, ov: *mut c_void) -> u32 {
    unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
}

pub unsafe extern "system" fn xsession_delete(_session: usize, ov: *mut c_void) -> u32 {
    unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
}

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
    let cap = unsafe { cb_res.read_unaligned() };
    unsafe { cb_res.write_unaligned(needed) };
    if res.is_null() || cap < needed {
        return ERROR_INSUFFICIENT_BUFFER;
    }
    unsafe { std::ptr::write_bytes(res.cast::<u8>(), 0, needed as usize) };
    unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
}

pub unsafe extern "system" fn xsession_end(_session: usize, ov: *mut c_void) -> u32 {
    unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
}

pub unsafe extern "system" fn xsession_leave_remote(
    _session: usize,
    _count: u32,
    _xuids: *const u64,
    ov: *mut c_void,
) -> u32 {
    unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
}

pub unsafe extern "system" fn xuser_write_profile_settings(
    _user: u32,
    _count: u32,
    _settings: *const c_void,
    ov: *mut c_void,
) -> u32 {
    unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
}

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
    unsafe { xuser_read_profile_settings(title_id, user, num_ids, ids, cb_res, res, ov) }
}

pub unsafe extern "system" fn xstorage_build_server_path(
    _user: u32,
    _facility: u32,
    _reserved: *const c_void,
    _reserved_sz: u32,
    _item: *const u16,
    out_path: *mut u16,
    len: *mut u32,
) -> u32 {
    if !out_path.is_null() {
        unsafe { out_path.write_unaligned(0) };
    }
    if !len.is_null() {
        unsafe { len.write_unaligned(1) };
    }
    ERROR_SUCCESS
}

pub unsafe extern "system" fn xstorage_download_to_memory(
    _user: u32,
    _path: *const u16,
    _size: u32,
    _buf: *mut u8,
    _cb_res: u32,
    _res: *mut c_void,
    ov: *mut c_void,
) -> u32 {
    unsafe { state::complete_overlapped(ov, ERROR_FILE_NOT_FOUND, 0) }
}

// --- Content & Marketplace (#5350..#5376): strictly empty/offline ----------------------

pub unsafe extern "system" fn xlive_content_create_access_handle(
    _title_id: u32,
    _info: *const c_void,
    _lic_ver: u32,
    _buf: *mut c_void,
    _offset: u32,
    out_h: *mut usize,
    ov: *mut c_void,
) -> u32 {
    if !out_h.is_null() {
        unsafe { out_h.write_unaligned(state::INVALID_HANDLE_VALUE) };
    }
    unsafe { state::complete_overlapped(ov, ERROR_FILE_NOT_FOUND, 0) }
}

pub unsafe extern "system" fn xlive_content_get_path(
    _user: u32,
    _data: *const c_void,
    path: *mut u16,
    cch: *mut u32,
) -> u32 {
    if !path.is_null() {
        unsafe { path.write_unaligned(0) };
    }
    if !cch.is_null() {
        unsafe { cch.write_unaligned(1) };
    }
    ERROR_FILE_NOT_FOUND
}

pub unsafe extern "system" fn xlive_content_get_display_name(
    _user: u32,
    _data: *const c_void,
    name: *mut u16,
    cch: *mut u32,
) -> u32 {
    if !name.is_null() {
        unsafe { name.write_unaligned(0) };
    }
    if !cch.is_null() {
        unsafe { cch.write_unaligned(1) };
    }
    ERROR_FILE_NOT_FOUND
}

pub unsafe extern "system" fn xlive_content_create_enum(
    _count: u32,
    _data: *mut c_void,
    cb_buf: *mut u32,
    out_h: *mut usize,
) -> u32 {
    state::create_empty_enum(cb_buf, out_h)
}

pub unsafe extern "system" fn xshow_marketplace_ui(
    _user: u32,
    _entry_point: u32,
    _offer_id: u64,
    _categories: u32,
) -> u32 {
    ERROR_SUCCESS
}

pub unsafe extern "system" fn xmarketplace_create_offer_enum(
    _user: u32,
    _offer_type: u32,
    _categories: u32,
    _count: u32,
    cb_buf: *mut u32,
    out_h: *mut usize,
) -> u32 {
    state::create_empty_enum(cb_buf, out_h)
}

pub unsafe extern "system" fn xmarketplace_get_download_status(
    _user: u32,
    _offer_id: u64,
    result: *mut u32,
) -> u32 {
    if !result.is_null() {
        unsafe { result.write_unaligned(0) };
    }
    ERROR_FILE_NOT_FOUND
}

pub unsafe extern "system" fn xmarketplace_create_offer_enum_by_offering(
    _user: u32,
    _c_offers: u32,
    _offers: *const u64,
    _count: u32,
    cb_buf: *mut u32,
    out_h: *mut usize,
) -> u32 {
    state::create_empty_enum(cb_buf, out_h)
}

// --- Lookup tables ----------------------------------------------------------------------

pub fn resolve_ordinal(ord: u16) -> Option<usize> {
    let addr = match ord {
        1 => xwsa_startup as *const () as usize,
        2 => xwsa_cleanup as *const () as usize,
        3 => xsocket_create as *const () as usize,
        4 => xsocket_close as *const () as usize,
        6 => xsocket_ioctl as *const () as usize,
        11 => xsocket_bind as *const () as usize,
        16 => xwsa_get_overlapped_result as *const () as usize,
        21 => xwsa_recv_from as *const () as usize,
        25 => xwsa_send_to as *const () as usize,
        27 => xsocket_wsa_get_last_error as *const () as usize,
        51 => xnet_startup as *const () as usize,
        52 => xnet_cleanup as *const () as usize,
        53 => xnet_random as *const () as usize,
        55 => xnet_register_key as *const () as usize,
        56 => xnet_unregister_key as *const () as usize,
        57 => xnet_xnaddr_to_inaddr as *const () as usize,
        60 => xnet_inaddr_to_xnaddr as *const () as usize,
        63 => xnet_unregister_inaddr as *const () as usize,
        64 => xnet_xnaddr_to_machine_id as *const () as usize,
        65 => xnet_connect as *const () as usize,
        66 => xnet_get_connect_status as *const () as usize,
        69 => xnet_qos_listen as *const () as usize,
        73 => xnet_get_title_xnaddr as *const () as usize,
        651 => xnotify_get_next as *const () as usize,
        652 => xnotify_position_ui as *const () as usize,
        1082 => xget_overlapped_extended_error as *const () as usize,
        1083 => xget_overlapped_result as *const () as usize,
        5000 => xlive_initialize as *const () as usize,
        5001 => xlive_input as *const () as usize,
        5002 => xlive_render as *const () as usize,
        5003 => xlive_uninitialize as *const () as usize,
        5005 => xlive_on_create_device as *const () as usize,
        5007 => xlive_on_reset_device as *const () as usize,
        5008 => xhv_create_engine as *const () as usize,
        5016 => xlive_pbuffer_alloc as *const () as usize,
        5017 => xlive_pbuffer_free as *const () as usize,
        5030 => xlive_pre_translate_message as *const () as usize,
        5034 => xlive_protect_data as *const () as usize,
        5035 => xlive_unprotect_data as *const () as usize,
        5036 => xlive_create_protected_data_ctx as *const () as usize,
        5037 => xlive_query_protected_data_info as *const () as usize,
        5038 => xlive_close_protected_data_ctx as *const () as usize,
        5208 => xshow_game_invite_ui as *const () as usize,
        5215 => xshow_guide_ui as *const () as usize,
        5216 => xshow_keyboard_ui as *const () as usize,
        5251 => xclose_handle as *const () as usize,
        5252 => xshow_gamer_card_ui as *const () as usize,
        5254 => xcancel_overlapped as *const () as usize,
        5256 => xenumerate as *const () as usize,
        5260 => xshow_signin_ui as *const () as usize,
        5261 => xuser_get_xuid as *const () as usize,
        5262 => xuser_get_signin_state as *const () as usize,
        5263 => xuser_get_name as *const () as usize,
        5264 => xuser_are_users_friends as *const () as usize,
        5265 => xuser_check_privilege as *const () as usize,
        5266 => xshow_message_box_ui as *const () as usize,
        5267 => xuser_get_signin_info as *const () as usize,
        5270 => xnotify_create_listener as *const () as usize,
        5273 => xuser_read_gamer_picture_by_key as *const () as usize,
        5275 => xshow_friends_ui as *const () as usize,
        5276 => xuser_set_property as *const () as usize,
        5277 => xuser_set_context as *const () as usize,
        5278 => xuser_write_achievements as *const () as usize,
        5280 => xuser_create_achievement_enum as *const () as usize,
        5281 => xuser_read_stats as *const () as usize,
        5282 => xuser_read_gamer_picture as *const () as usize,
        5294 => xlive_pbuffer_get_bytes as *const () as usize,
        5297 => xlive_initialize_ex as *const () as usize,
        5300 => xsession_create as *const () as usize,
        5303 => xstring_verify as *const () as usize,
        5305 => xstorage_upload_from_memory as *const () as usize,
        5306 => xstorage_enumerate as *const () as usize,
        5309 => xstorage_build_server_path_by_xuid as *const () as usize,
        5310 => xonline_startup as *const () as usize,
        5311 => xonline_cleanup as *const () as usize,
        5312 => xfriends_create_enum as *const () as usize,
        5313 => xpresence_initialize as *const () as usize,
        5314 => xuser_mute_list_query as *const () as usize,
        5315 => xinvite_get_accepted_info as *const () as usize,
        5317 => xsession_write_stats as *const () as usize,
        5318 => xsession_start as *const () as usize,
        5319 => xsession_search_ex as *const () as usize,
        5320 => xsession_search_by_id as *const () as usize,
        5321 => xsession_search as *const () as usize,
        5322 => xsession_modify as *const () as usize,
        5324 => xonline_get_nat_type as *const () as usize,
        5325 => xsession_leave_local as *const () as usize,
        5326 => xsession_join_remote as *const () as usize,
        5327 => xsession_join_local as *const () as usize,
        5328 => xsession_get_details as *const () as usize,
        5329 => xsession_flush_stats as *const () as usize,
        5330 => xsession_delete as *const () as usize,
        5331 => xuser_read_profile_settings as *const () as usize,
        5332 => xsession_end as *const () as usize,
        5336 => xsession_leave_remote as *const () as usize,
        5337 => xuser_write_profile_settings as *const () as usize,
        5339 => xuser_read_profile_settings_by_xuid as *const () as usize,
        5344 => xstorage_build_server_path as *const () as usize,
        5345 => xstorage_download_to_memory as *const () as usize,
        5350 => xlive_content_create_access_handle as *const () as usize,
        5355 => xlive_content_get_path as *const () as usize,
        5356 => xlive_content_get_display_name as *const () as usize,
        5360 => xlive_content_create_enum as *const () as usize,
        5365 => xshow_marketplace_ui as *const () as usize,
        5372 => xmarketplace_create_offer_enum as *const () as usize,
        5374 => xmarketplace_get_download_status as *const () as usize,
        5376 => xmarketplace_create_offer_enum_by_offering as *const () as usize,
        _ => return None,
    };
    Some(addr)
}
