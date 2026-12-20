//! GFWL (`xlive.dll`) ordinal and named entry points (`stdcall` / `extern "system"`).
//! Every function here must match the exact 32-bit `stdcall` parameter byte count of
//! the corresponding `xlive.dll` export so the callee cleans the stack identically.

use peerparty_core::sync::traced::Mutex;
use std::collections::HashSet;
use std::ffi::c_void;
use std::sync::LazyLock;

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Networking::WinSock::{
    __WSAFDIsSet, FD_SET, IPPROTO_TCP, IPPROTO_UDP, SOCK_STREAM, SOCKADDR, SOCKET, TIMEVAL, WSABUF,
    WSACleanup, WSACloseEvent, WSACreateEvent, WSADATA, WSAEVENT, WSAEventSelect, WSAGetLastError,
    WSAGetOverlappedResult, WSARecv, WSARecvFrom, WSAResetEvent, WSASend, WSASendTo, WSASetEvent,
    WSASetLastError, WSAStartup, WSAWaitForMultipleEvents, accept, bind, closesocket, connect,
    getpeername, getsockname, getsockopt, htonl, htons, inet_addr, ioctlsocket, listen, ntohl,
    ntohs, recv, recvfrom, select, send, sendto, setsockopt, shutdown, socket,
};
use windows_sys::Win32::Security::Cryptography::BCryptGenRandom;

use super::state::{
    self, E_INVALIDARG, ERROR_FILE_NOT_FOUND, ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_PARAMETER,
    ERROR_NO_MORE_FILES, ERROR_SUCCESS, HRESULT_INSUFFICIENT_BUFFER, XNET_CONNECT_STATUS_CONNECTED,
    XNOTIFY_SYS_UI, XONLINE_NAT_OPEN, XUSER_SIGNIN_STATE_SIGNED_IN_TO_LIVE,
};
use crate::log;

static LOGGED_MISSING: LazyLock<Mutex<HashSet<u16>>> =
    LazyLock::new(|| Mutex::new("gfwl.ordinals.logged_missing", Default::default()));
static LOGGED_MISSING_NAMES: LazyLock<Mutex<HashSet<String>>> =
    LazyLock::new(|| Mutex::new("gfwl.ordinals.logged_missing_names", Default::default()));

pub fn log_missing_ordinal(ord: u16) {
    if super::lock_sdk(&LOGGED_MISSING, "gfwl.ordinals.logged_missing").insert(ord) {
        log!("gfwl: gap: unimplemented ordinal #{ord}");
    }
}

pub fn log_missing_name(name: &str) {
    if super::lock_sdk(&LOGGED_MISSING_NAMES, "gfwl.ordinals.logged_missing_names")
        .insert(name.to_string())
    {
        log!("gfwl: gap: unimplemented export {name}");
    }
}

#[inline]
unsafe fn write_opt<T>(ptr: *mut T, val: T) {
    if !ptr.is_null() {
        unsafe { ptr.write_unaligned(val) };
    }
}

macro_rules! winsock_forward {
    ($( $name:ident($($arg:ident: $ty:ty),* $(,)?) $(-> $ret:ty)? => $target:ident; )*) => {
        $(
            crate::sys::ffi::ffi_fn! {
                pub unsafe extern "system" fn $name($($arg: $ty),*) $(-> $ret)? {
                    unsafe { $target($($arg),*) }
                }
            }
        )*
    };
    (guarded; $( $name:ident($($arg:ident: $ty:ty),* $(,)?) $(-> $ret:ty)? => $target:ident; )*) => {
        $(
            crate::sys::ffi::ffi_fn! {
                pub unsafe extern "system" fn $name($($arg: $ty),*) $(-> $ret)? {
                    let _g = crate::net::vlan::GameCallerGuard::enter();
                    unsafe { $target($($arg),*) }
                }
            }
        )*
    };
    (guarded_async; $( $name:ident($($arg:ident: $ty:ty),* $(,)?) => $target:ident; )*) => {
        $(
            crate::sys::ffi::ffi_fn! {
                pub unsafe extern "system" fn $name($($arg: $ty,)* ov: *mut c_void, comp: *const c_void) -> i32 {
                    let _g = crate::net::vlan::GameCallerGuard::enter();
                    unsafe { $target($($arg,)* ov.cast(), std::mem::transmute(comp)) }
                }
            }
        )*
    };
}

macro_rules! stub_ret {
    ($( $vis:vis $name:ident($($arg:ident: $ty:ty),* $(,)?) $(-> $ret:ty)? => $val:expr; )*) => {
        $(
            crate::sys::ffi::ffi_fn! {
                $vis unsafe extern "system" fn $name($($arg: $ty),*) $(-> $ret)? {
                    $val
                }
            }
        )*
    };
}

macro_rules! overlapped_stub {
    ($( $name:ident($($arg:ident: $ty:ty),* $(,)?) => $status:expr; )*) => {
        $(
            crate::sys::ffi::ffi_fn! {
                pub unsafe extern "system" fn $name($($arg: $ty,)* ov: *mut c_void) -> u32 {
                    unsafe { state::complete_overlapped(ov, $status, 0) }
                }
            }
        )*
    };
}

macro_rules! empty_enum {
    ($( $name:ident($($arg:ident: $ty:ty),* $(,)?) ; )*) => {
        $(
            crate::sys::ffi::ffi_fn! {
                pub unsafe extern "system" fn $name($($arg: $ty,)* cb_buf: *mut u32, out_h: *mut usize) -> u32 {
                    state::create_empty_enum(cb_buf, out_h)
                }
            }
        )*
    };
}

macro_rules! com_vtable {
    (struct $vtbl:ident, static $inst:ident, this = $this:ty {
        $( $slot:ident($($arg:ty),* $(,)?) -> $ret:ty => $func:ident, )*
    }) => {
        #[repr(C)]
        struct $vtbl {
            $( $slot: unsafe extern "system" fn($this $(, $arg)*) -> $ret, )*
        }

        static $inst: $vtbl = $vtbl {
            $( $slot: $func, )*
        };
    };
}

macro_rules! gfwl_table {
    ($( ($ord:literal, $name:literal, $func:ident) ),* $(,)?) => {
        #[cfg(test)]
        const ALL_EXPORTS: &[(u16, &str)] = &[
            $( ($ord, $name), )*
        ];

        pub fn resolve_ordinal(ord: u16) -> Option<usize> {
            let addr = match ord {
                $( $ord => $func as *const () as usize, )*
                _ => return None,
            };
            Some(addr)
        }

        pub fn resolve_name(name: &str) -> Option<usize> {
            let ord = match name {
                $( $name => $ord, )*
                _ => return None,
            };
            resolve_ordinal(ord)
        }
    };
}

// --- XSocket / XWSA (#1..#40) ------------------------------------------------------------

winsock_forward! {
    xwsa_startup(ver: u16, data: *mut WSADATA) -> i32 => WSAStartup;
    xwsa_cleanup() -> i32 => WSACleanup;
    xsocket_wsa_get_last_error() -> i32 => WSAGetLastError;
    xsocket_inet_addr(cp: *const u8) -> u32 => inet_addr;
    xwsa_set_last_error(err: i32) => WSASetLastError;
    xwsa_create_event() -> WSAEVENT => WSACreateEvent;
    xwsa_close_event(event: WSAEVENT) -> i32 => WSACloseEvent;
    xwsa_set_event(event: WSAEVENT) -> i32 => WSASetEvent;
    xwsa_reset_event(event: WSAEVENT) -> i32 => WSAResetEvent;
    xwsa_wait_for_multiple_events(count: u32, events: *const HANDLE, wait_all: i32, timeout: u32, alertable: i32) -> u32 => WSAWaitForMultipleEvents;
    xwsa_fd_is_set(s: SOCKET, set: *mut FD_SET) -> i32 => __WSAFDIsSet;
    xwsa_event_select(s: SOCKET, event: WSAEVENT, net_events: i32) -> i32 => WSAEventSelect;
    xsocket_htonl(v: u32) -> u32 => htonl;
    xsocket_ntohs(v: u16) -> u16 => ntohs;
    xsocket_ntohl(v: u32) -> u32 => ntohl;
    xsocket_htons(v: u16) -> u16 => htons;
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xsocket_create(af: i32, ty: i32, proto: i32) -> SOCKET {
        const IPPROTO_VDP: i32 = 254;
        let (ty, proto) = if ty == 0 && proto == 0 {
            (SOCK_STREAM, IPPROTO_TCP)
        } else if proto == IPPROTO_VDP {
            (ty, IPPROTO_UDP)
        } else {
            (ty, proto)
        };
        let _g = crate::net::vlan::GameCallerGuard::enter();
        unsafe { socket(af, ty, proto) }
    }
}

winsock_forward! {
    guarded;
    xsocket_close(s: SOCKET) -> i32 => closesocket;
    xsocket_ioctl(s: SOCKET, cmd: i32, argp: *mut u32) -> i32 => ioctlsocket;
    xsocket_bind(s: SOCKET, name: *const SOCKADDR, namelen: i32) -> i32 => bind;
    xsocket_shutdown(s: SOCKET, how: i32) -> i32 => shutdown;
    xsocket_set_sock_opt(s: SOCKET, level: i32, optname: i32, optval: *const u8, optlen: i32) -> i32 => setsockopt;
    xsocket_get_sock_opt(s: SOCKET, level: i32, optname: i32, optval: *mut u8, optlen: *mut i32) -> i32 => getsockopt;
    xsocket_get_sock_name(s: SOCKET, name: *mut SOCKADDR, namelen: *mut i32) -> i32 => getsockname;
    xsocket_get_peer_name(s: SOCKET, name: *mut SOCKADDR, namelen: *mut i32) -> i32 => getpeername;
    xsocket_connect(s: SOCKET, name: *const SOCKADDR, namelen: i32) -> i32 => connect;
    xsocket_listen(s: SOCKET, backlog: i32) -> i32 => listen;
    xsocket_accept(s: SOCKET, addr: *mut SOCKADDR, addrlen: *mut i32) -> SOCKET => accept;
    xsocket_select(nfds: i32, readfds: *mut FD_SET, writefds: *mut FD_SET, exceptfds: *mut FD_SET, timeout: *const TIMEVAL) -> i32 => select;
    xsocket_recv(s: SOCKET, buf: *mut u8, len: i32, flags: i32) -> i32 => recv;
    xsocket_recv_from(s: SOCKET, buf: *mut u8, len: i32, flags: i32, from: *mut SOCKADDR, fromlen: *mut i32) -> i32 => recvfrom;
    xsocket_send(s: SOCKET, buf: *const u8, len: i32, flags: i32) -> i32 => send;
    xsocket_send_to(s: SOCKET, buf: *const u8, len: i32, flags: i32, to: *const SOCKADDR, tolen: i32) -> i32 => sendto;
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xwsa_get_overlapped_result(
        s: SOCKET,
        ov: *mut c_void,
        transferred: *mut u32,
        wait: i32,
        flags: *mut u32,
    ) -> i32 {
        let _g = crate::net::vlan::GameCallerGuard::enter();
        unsafe { WSAGetOverlappedResult(s, ov.cast(), transferred, wait, flags) }
    }
}

winsock_forward! {
    guarded_async;
    xwsa_recv(s: SOCKET, bufs: *mut WSABUF, count: u32, recvd: *mut u32, flags: *mut u32) => WSARecv;
    xwsa_recv_from(s: SOCKET, bufs: *mut WSABUF, count: u32, recvd: *mut u32, flags: *mut u32, from: *mut SOCKADDR, fromlen: *mut i32) => WSARecvFrom;
    xwsa_send(s: SOCKET, bufs: *mut WSABUF, count: u32, sent: *mut u32, flags: u32) => WSASend;
    xwsa_send_to(s: SOCKET, bufs: *mut WSABUF, count: u32, sent: *mut u32, flags: u32, to: *const SOCKADDR, tolen: i32) => WSASendTo;
}

// --- Fixed-return & overlapped-completion stubs -----------------------------------------

stub_ret! {
    pub xwsa_cancel_overlapped_io(_s: SOCKET) -> i32 => 0;
    pub xnet_startup(_params: *const c_void) -> i32 => 0;
    pub xnet_cleanup() -> i32 => 0;
    pub xnet_register_key(_xnkid: *const c_void, _xnkey: *const c_void) -> i32 => 0;
    pub xnet_unregister_key(_xnkid: *const c_void) -> i32 => 0;
    pub xnet_connect(_ina: u32) -> i32 => 0;
    pub xnet_get_connect_status(_ina: u32) -> u32 => XNET_CONNECT_STATUS_CONNECTED;
    pub xnet_qos_listen(_pxnkid: *const c_void, _pb: *const u8, _cb: u32, _bits_per_sec: u32, _flags: u32) -> i32 => 0;
    pub xnet_dns_release(_dns: *mut c_void) -> i32 => 0;
    pub xnet_get_ethernet_link_status() -> u32 => 0x0001 | 0x0002 | 0x0008; // active + 100mbps + full duplex
    pub xnotify_position_ui(_pos: u32) => ();
    pub xlive_uninitialize() -> i32 => 0;
    pub xlive_on_create_device(_d3d: *mut c_void, _pp: *mut c_void) -> i32 => 0;
    pub xlive_on_reset_device(_pp: *mut c_void) -> i32 => 0;
    pub xlive_on_destroy_device() -> i32 => 0;
    // Store checks stay with the store: never grant licences locally.
    pub xlive_verify_arcade_license(_info: *mut c_void, _offset: u32) -> i32 => 0x8007_0005u32 as i32; // E_ACCESSDENIED
    pub xlive_pre_translate_message(_msg: *const c_void) -> i32 => 0;
    pub xlive_query_protected_data_info(_handle: usize, _info: *mut c_void) -> i32 => 0;
    pub xlive_close_protected_data_ctx(_handle: usize) -> i32 => 0;
    pub xshow_game_invite_ui(_user: u32, _recipients: *const u64, _count: u32, _text: *const u16) -> u32 => ERROR_SUCCESS;
    pub xshow_gamer_card_ui(_user: u32, _xuid: u64) -> u32 => ERROR_SUCCESS;
    pub xcancel_overlapped(_ov: *mut c_void) -> u32 => ERROR_SUCCESS;
    pub xshow_friends_ui(_user: u32) -> u32 => ERROR_SUCCESS;
    pub xonline_cleanup() -> u32 => ERROR_SUCCESS;
    pub xpresence_initialize(_max_peers: u32) -> u32 => ERROR_SUCCESS;
    pub xpresence_subscribe(_user: u32, _count: u32, _xuids: *const u64) -> u32 => ERROR_SUCCESS;
    pub xpresence_unsubscribe(_user: u32, _count: u32, _xuids: *const u64) -> u32 => ERROR_SUCCESS;
    pub xonline_get_nat_type() -> u32 => XONLINE_NAT_OPEN;
    pub xshow_marketplace_ui(_user: u32, _entry_point: u32, _offer_id: u64, _categories: u32) -> u32 => ERROR_SUCCESS;

    pub xlive_signout(ov: *mut c_void) -> i32 => unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) as i32 };
    pub xsession_delete(session: usize, ov: *mut c_void) -> u32 => unsafe { state::session_delete(session, ov) };

    // Thin state forwarders
    pub xnet_xnaddr_to_inaddr(pxna: *const u8, pxnkid: *const c_void, pina: *mut u32) -> i32 => unsafe { state::register_xnaddr(pxna, pxnkid.cast(), pina) };
    pub xnet_inaddr_to_xnaddr(ina: u32, pxna: *mut u8, pxnkid: *mut u8) -> i32 => unsafe { state::lookup_xnaddr(ina, pxna, pxnkid) };
    pub xnet_unregister_inaddr(ina: u32) -> i32 => state::unregister_inaddr(ina);
    pub xnet_create_key(pxnkid: *mut u8, pxnkey: *mut u8) -> i32 => unsafe { state::create_key(pxnkid, pxnkey) };
    pub xnet_qos_service_lookup(_flags: u32, event: HANDLE, out_qos: *mut *mut c_void) -> i32 => unsafe { state::qos_lookup(1, event, out_qos) };
    pub xnet_qos_release(qos: *mut c_void) -> i32 => state::qos_release(qos);
    pub xnet_get_title_xnaddr(paddr: *mut u8) -> u32 => state::fill_title_xnaddr(paddr);
    pub xnet_set_system_link_port(port_be: u16) -> i32 => state::set_system_link_port(u16::from_be(port_be));
    pub xlive_get_local_online_port() -> u16 => state::get_system_link_port();
    pub xget_overlapped_extended_error(ov: *mut c_void) -> u32 => unsafe { state::overlapped_extended_error(ov) };
    pub xget_overlapped_result(ov: *mut c_void, result: *mut u32, _wait: i32) -> u32 => unsafe { state::overlapped_result(ov, result) };
    pub xlive_pbuffer_alloc(size: u32, out_buf: *mut *mut u8) -> u32 => unsafe { state::pbuffer_alloc(size, out_buf) };
    pub xlive_pbuffer_free(buf: *mut u8) -> u32 => state::pbuffer_free(buf);
    pub xlive_pbuffer_get_bytes(buf: *mut u8, offset: u32, dst: *mut u8, size: u32) -> u32 => unsafe { state::pbuffer_get_bytes(buf, offset, dst, size) };
    pub xlive_pbuffer_set_bytes(buf: *mut u8, offset: u32, src: *const u8, size: u32) -> u32 => unsafe { state::pbuffer_set_bytes(buf, offset, src, size) };
    pub xlive_pbuffer_get_byte(buf: *mut u8, offset: u32, out: *mut u8) -> u32 => unsafe { state::pbuffer_get_bytes(buf, offset, out, 1) };
    pub xlive_pbuffer_set_byte(buf: *mut u8, offset: u32, val: u8) -> u32 => unsafe { state::pbuffer_set_bytes(buf, offset, &val, 1) };
    pub xlive_pbuffer_get_dword(buf: *mut u8, offset: u32, out: *mut u32) -> u32 => unsafe { state::pbuffer_get_bytes(buf, offset, out.cast(), 4) };
    pub xclose_handle(h: usize) -> i32 => state::close_handle(h);
    pub xenumerate(h: usize, buf: *mut u8, cb_buf: u32, count_out: *mut u32, ov: *mut c_void) -> u32 => unsafe { state::enumerate(h, buf, cb_buf, count_out, ov) };
    pub xnotify_create_listener(areas: u64) -> usize => state::create_listener(areas);
    pub xuser_set_context(_user: u32, ctx_id: u32, val: u32) => state::set_user_context(ctx_id, val);
    pub xfriends_create_enum(_user: u32, _start: u32, _count: u32, cb_buf: *mut u32, out_h: *mut usize) -> u32 => state::create_friends_enum(cb_buf, out_h);
    pub xinvite_get_accepted_info(_user: u32, info: *mut c_void) -> u32 => unsafe { state::invite_get_accepted_info(info.cast()) };
    pub xsession_create(flags: u32, _user: u32, max_public: u32, max_private: u32, nonce: *mut u64, info: *mut c_void, ov: *mut c_void, out_h: *mut usize) -> u32 => unsafe { state::session_create(flags, max_public, max_private, nonce, info, ov, out_h) };
    pub xsession_search_ex(_proc: u32, _user: u32, max_res: u32, _num_users: u32, _num_props: u16, _num_ctxs: u16, _props: *const c_void, _ctxs: *const c_void, cb_buf: *mut u32, results: *mut c_void, ov: *mut c_void) -> u32 => unsafe { state::session_search(max_res, cb_buf, results, ov) };
    pub xsession_search_by_id(session_id: u64, _user: u32, cb_buf: *mut u32, results: *mut c_void, ov: *mut c_void) -> u32 => unsafe { state::session_search_filtered(Some(session_id), 1, cb_buf, results, ov) };
    pub xsession_search(_proc: u32, _user: u32, max_res: u32, _num_props: u16, _num_ctxs: u16, _props: *const c_void, _ctxs: *const c_void, cb_buf: *mut u32, results: *mut c_void, ov: *mut c_void) -> u32 => unsafe { state::session_search(max_res, cb_buf, results, ov) };
}

overlapped_stub! {
    xuser_read_gamer_picture_by_key(_key: *const c_void, _small: i32, _buf: *mut u8, _pitch: u32, _height: u32) => ERROR_FILE_NOT_FOUND;
    xuser_write_achievements(_count: u32, _ach: *const c_void) => ERROR_SUCCESS;
    xuser_read_gamer_picture(_user: u32, _small: i32, _buf: *mut u8, _pitch: u32, _height: u32) => ERROR_FILE_NOT_FOUND;
    xstorage_upload_from_memory(_user: u32, _path: *const u16, _size: u32, _buf: *const u8) => ERROR_SUCCESS;
    xsession_write_stats(_session: usize, _xuid: u64, _views: u32, _pviews: *const c_void) => ERROR_SUCCESS;
    xsession_start(_session: usize, _flags: u32) => ERROR_SUCCESS;
    xsession_modify(_session: usize, _flags: u32, _max_pub: u32, _max_priv: u32) => ERROR_SUCCESS;
    xsession_leave_local(_session: usize, _count: u32, _users: *const u32) => ERROR_SUCCESS;
    xsession_join_remote(_session: usize, _count: u32, _xuids: *const u64, _privs: *const i32) => ERROR_SUCCESS;
    xsession_join_local(_session: usize, _count: u32, _users: *const u32, _privs: *const i32) => ERROR_SUCCESS;
    xsession_flush_stats(_session: usize) => ERROR_SUCCESS;
    xsession_end(_session: usize) => ERROR_SUCCESS;
    xsession_leave_remote(_session: usize, _count: u32, _xuids: *const u64) => ERROR_SUCCESS;
    xuser_write_profile_settings(_user: u32, _count: u32, _settings: *const c_void) => ERROR_SUCCESS;
    xstorage_download_to_memory(_user: u32, _path: *const u16, _size: u32, _buf: *mut u8, _cb_res: u32, _res: *mut c_void) => ERROR_FILE_NOT_FOUND;
}

empty_enum! {
    xuser_create_achievement_enum(_title_id: u32, _user: u32, _xuid: u64, _flags: u32, _start: u32, _count: u32);
    xlive_content_create_enum(_count: u32, _data: *mut c_void);
    xmarketplace_create_offer_enum(_user: u32, _offer_type: u32, _categories: u32, _count: u32);
    xmarketplace_create_offer_enum_by_offering(_user: u32, _c_offers: u32, _offers: *const u64, _count: u32);
}

// --- XNet (#51..#84) --------------------------------------------------------------------

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xnet_random(pb: *mut u8, cb: u32) -> i32 {
        if pb.is_null() || cb == 0 {
            return 0;
        }
        const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;
        let status = unsafe { BCryptGenRandom(std::ptr::null_mut(), pb, cb, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
        if status == 0 { 0 } else { -1 }
    }
}

crate::sys::ffi::ffi_fn! {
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
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xnet_server_to_inaddr(ina: u32, _service_id: u32, pina: *mut u32) -> i32 {
        unsafe { write_opt(pina, ina) };
        0
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xnet_inaddr_to_string(ina: u32, buf: *mut u8, cch: i32) {
        if buf.is_null() || cch <= 0 {
            return;
        }
        let oct = ina.to_ne_bytes();
        let s = format!("{}.{}.{}.{}", oct[0], oct[1], oct[2], oct[3]);
        let bytes = s.as_bytes();
        let n = bytes.len().min((cch as usize).saturating_sub(1));
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), buf, n);
            buf.add(n).write(0);
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xnet_dns_lookup(_host: *const u8, _event: HANDLE, out_dns: *mut *mut c_void) -> i32 {
        unsafe { write_opt(out_dns, std::ptr::null_mut()) };
        state::WSAEINVAL
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xnet_qos_lookup(
        cxna: u32,
        _apxna: *const *const u8,
        _apxnkid: *const *const u8,
        _apxnkey: *const *const u8,
        cina: u32,
        _aina: *const u32,
        _adw_service_id: *const u32,
        _c_probes: u32,
        _bits_per_sec: u32,
        _flags: u32,
        event: HANDLE,
        out_qos: *mut *mut c_void,
    ) -> i32 {
        unsafe { state::qos_lookup(cxna.saturating_add(cina), event, out_qos) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xnet_get_system_link_port(out_port: *mut u16) -> i32 {
        if out_port.is_null() {
            return state::WSAEINVAL;
        }
        // XNet System Link port is in network byte order (big-endian).
        unsafe { out_port.write_unaligned(state::get_system_link_port().to_be()) };
        0
    }
}

// --- Notify (#651) ----------------------------------------------------------------------

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xnotify_get_next(
        handle: usize,
        filter: u32,
        out_id: *mut u32,
        out_param: *mut u32,
    ) -> i32 {
        let Some((id, param)) = state::pop_notification(handle, filter) else {
            return 0;
        };
        unsafe {
            write_opt(out_id, id);
            write_opt(out_param, param);
        }
        1
    }
}

// --- Core XLive & XHV (#5000..#5038) ----------------------------------------------------

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xlive_initialize(_xii: *const c_void) -> i32 {
        state::mark_initialized();
        0
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xlive_input(p_input: *mut c_void) -> i32 {
        if p_input.is_null() {
            return 0x8000_4003u32 as i32; // E_POINTER
        }
        // XLIVE_INPUT_INFO (32-bit): +20 is BOOL fHandled.
        unsafe { p_input.cast::<u8>().add(20).cast::<i32>().write_unaligned(0) };
        0
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xlive_render() -> i32 {
        state::poll_lan_events();
        0
    }
}

#[repr(C)]
struct XhvEngine {
    vtbl: *const XhvEngineVtbl,
    refs: std::sync::atomic::AtomicI32,
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn xhv_add_ref(this: *mut XhvEngine) -> i32 {
        if this.is_null() {
            return 0;
        }
        unsafe { (*this).refs.fetch_add(1, std::sync::atomic::Ordering::AcqRel).saturating_add(1) }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn xhv_release(this: *mut XhvEngine) -> i32 {
        if this.is_null() {
            return 0;
        }
        let prev = unsafe { (*this).refs.fetch_sub(1, std::sync::atomic::Ordering::AcqRel) };
        if prev == 1 {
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
        unsafe {
            write_opt(size, 0);
            write_opt(packets, 0);
        }
        0
    }
}

com_vtable! {
    struct XhvEngineVtbl, static XHV_VTBL, this = *mut XhvEngine {
        add_ref() -> i32 => xhv_add_ref,
        release() -> i32 => xhv_release,
        lock(u32) -> i32 => xhv_ok_u32,
        start_local_processing_modes(u32, *const c_void, u32) -> i32 => xhv_ok_local_modes,
        stop_local_processing_modes(u32, *const c_void, u32) -> i32 => xhv_ok_local_modes,
        start_remote_processing_modes(u64, *const c_void, u32) -> i32 => xhv_ok_remote_modes,
        stop_remote_processing_modes(u64, *const c_void, u32) -> i32 => xhv_ok_remote_modes,
        set_max_decode_packets(u32) -> i32 => xhv_ok_u32,
        register_local_talker(u32) -> i32 => xhv_ok_u32,
        unregister_local_talker(u32) -> i32 => xhv_ok_u32,
        register_remote_talker(u64, *mut c_void, *mut c_void, *mut c_void) -> i32 => xhv_ok_reg_remote,
        unregister_remote_talker(u64) -> i32 => xhv_ok_u64,
        get_remote_talkers(*mut u32, *mut u64) -> i32 => xhv_get_remote_talkers,
        is_local_talking(u32) -> i32 => xhv_false_u32,
        is_remote_talking(u64) -> i32 => xhv_false_u64,
        is_headset_present(u32) -> i32 => xhv_false_u32,
        get_data_ready_flags() -> u32 => xhv_get_data_ready_flags,
        get_local_chat_data(u32, *mut u8, *mut u32, *mut u32) -> i32 => xhv_get_local_chat_data,
        set_playback_priority(u64, u32, u32) -> i32 => xhv_set_playback_priority,
        submit_incoming_chat_data(u64, *const u8, *mut u32) -> i32 => xhv_submit_incoming_chat_data,
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xhv_create_engine(
        _params: *const c_void,
        thread: *mut usize,
        engine: *mut *mut c_void,
    ) -> i32 {
        if engine.is_null() {
            return 0x8007_0057u32 as i32; // E_INVALIDARG
        }
        unsafe { write_opt(thread, 0) };
        let obj = Box::into_raw(Box::new(XhvEngine {
            vtbl: &XHV_VTBL,
            refs: std::sync::atomic::AtomicI32::new(1),
        }));
        unsafe { engine.write_unaligned(obj.cast()) };
        0
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xlive_pbuffer_set_dword(buf: *mut u8, offset: u32, val: u32) -> u32 {
        let bytes = val.to_le_bytes();
        unsafe { state::pbuffer_set_bytes(buf, offset, bytes.as_ptr(), 4) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xlive_signin(
        _username: *const u16,
        _password: *const u16,
        _flags: u32,
        ov: *mut c_void,
    ) -> i32 {
        state::mark_initialized();
        unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) as i32 }
    }
}

crate::sys::ffi::ffi_fn! {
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
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xlive_unprotect_data(
        in_buf: *const u8,
        in_size: u32,
        out_buf: *mut u8,
        out_size: *mut u32,
        out_ctx: *mut usize,
    ) -> i32 {
        let hr = unsafe {
            xlive_protect_data(in_buf, in_size, out_buf, out_size, std::ptr::null_mut())
        };
        unsafe { write_opt(out_ctx, if hr == 0 { 0x4746_9001 } else { 0 }) };
        hr
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xlive_create_protected_data_ctx(
        _info: *const c_void,
        out_handle: *mut usize,
    ) -> i32 {
        unsafe { write_opt(out_handle, 0x4746_9001) };
        0
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xlive_initialize_ex(_xii: *const c_void, _ver: u32) -> i32 {
        state::mark_initialized();
        0
    }
}

// --- UI, Users & Online (#5215..#5374) --------------------------------------------------

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xshow_guide_ui(_user: u32) -> u32 {
        state::push_notification(XNOTIFY_SYS_UI, 1);
        state::push_notification(XNOTIFY_SYS_UI, 0);
        ERROR_SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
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
                    let c = unsafe { default_text.add(i).read_unaligned() };
                    if c == 0 {
                        truncated = false;
                        break;
                    }
                    unsafe { result_text.add(i).write_unaligned(c) };
                    i += 1;
                }
                if truncated && i > 0 {
                    let last = unsafe { result_text.add(i - 1).read_unaligned() };
                    if (0xD800..=0xDBFF).contains(&last) {
                        i -= 1;
                    }
                }
                unsafe { result_text.add(i).write_unaligned(0) };
            } else {
                unsafe { result_text.write_unaligned(0) };
            }
        }
        unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xshow_signin_ui(_panes: u32, _flags: u32) -> u32 {
        state::mark_initialized();
        state::push_notification(XNOTIFY_SYS_UI, 1);
        state::push_notification(XNOTIFY_SYS_UI, 0);
        ERROR_SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xuser_get_xuid(user: u32, out_xuid: *mut u64) -> u32 {
        if user != 0 || out_xuid.is_null() {
            return ERROR_INVALID_PARAMETER;
        }
        unsafe { out_xuid.write_unaligned(state::local_xuid()) };
        ERROR_SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xuser_get_signin_state(user: u32) -> u32 {
        if user == 0 { XUSER_SIGNIN_STATE_SIGNED_IN_TO_LIVE } else { 0 }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xuser_get_name(user: u32, buf: *mut u8, cch: u32) -> u32 {
        if user != 0 || buf.is_null() || cch == 0 {
            return ERROR_INVALID_PARAMETER;
        }
        let name = state::local_name();
        unsafe { crate::sys::ffi::copy_cstr(buf, cch as usize, &name) };
        ERROR_SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xuser_are_users_friends(
        _user: u32,
        _xuids: *const u64,
        _count: u32,
        result: *mut i32,
        ov: *mut c_void,
    ) -> u32 {
        unsafe { write_opt(result, 1) };
        unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xuser_check_privilege(
        user: u32,
        _priv_type: u32,
        result: *mut i32,
    ) -> u32 {
        unsafe { write_opt(result, i32::from(user == 0)) };
        ERROR_SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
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
        unsafe { write_opt(result, focus) };
        unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
    }
}

crate::sys::ffi::ffi_fn! {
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
            crate::sys::ffi::copy_cstr(info.add(24), 16, &name);
        }
        ERROR_SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xuser_set_property(
        _user: u32,
        prop_id: u32,
        cb_val: u32,
        val: *const c_void,
    ) {
        if let Some(slice) = unsafe {
            crate::sys::ffi::bounded_bytes(val.cast::<u8>(), cb_val as usize, 4096)
        } && !slice.is_empty()
        {
            state::set_user_property(prop_id, slice);
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xuser_get_context(_user: u32, ctx: *mut u32, ov: *mut c_void) -> u32 {
        if !ctx.is_null() {
            let id = unsafe { ctx.read_unaligned() };
            let val = state::get_user_context(id).unwrap_or(0);
            unsafe { ctx.add(1).write_unaligned(val) };
        }
        unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
    }
}

crate::sys::ffi::ffi_fn! {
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
        let cap = unsafe { cb_buf.read_unaligned() } as usize;
        if prop.is_null() || cap < 4 {
            unsafe { cb_buf.write_unaligned(XUSER_PROPERTY_SIZE as u32) };
            return ERROR_INSUFFICIENT_BUFFER;
        }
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
        unsafe { cb_buf.write_unaligned(needed as u32) };
        if cap < needed {
            return ERROR_INSUFFICIENT_BUFFER;
        }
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
        unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xuser_set_context_ex(_user: u32, ctx_id: u32, val: u32, ov: *mut c_void) -> u32 {
        state::set_user_context(ctx_id, val);
        unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xuser_set_property_ex(
        _user: u32,
        prop_id: u32,
        cb_val: u32,
        val: *const c_void,
        ov: *mut c_void,
    ) -> u32 {
        unsafe { xuser_set_property(0, prop_id, cb_val, val) };
        unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
    }
}

crate::sys::ffi::ffi_fn! {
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
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xstring_verify(
        _flags: u32,
        _locale: *const u8,
        count: u32,
        _strings: *const c_void,
        cb_res: u32,
        results: *mut u8,
        ov: *mut c_void,
    ) -> u32 {
        // Packed 32-bit STRING_VERIFY_RESPONSE (6 bytes): +0 u16 wNumStrings, +2 u32 pStringResult.
        let Some(needed) = (count as usize).checked_mul(4).and_then(|n| n.checked_add(6)) else {
            return ERROR_INVALID_PARAMETER;
        };
        if results.is_null() || (cb_res as usize) < needed {
            return ERROR_INSUFFICIENT_BUFFER;
        }
        unsafe {
            std::ptr::write_bytes(results, 0, needed);
            results
                .cast::<u16>()
                .write_unaligned(count.min(u16::MAX as u32) as u16);
            results
                .add(2)
                .cast::<u32>()
                .write_unaligned(results.add(6) as usize as u32);
        }
        unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
    }
}

crate::sys::ffi::ffi_fn! {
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
            unsafe { std::ptr::write_bytes(res.cast::<u8>(), 0, 12) };
        }
        unsafe { state::complete_overlapped(ov, ERROR_NO_MORE_FILES, 0) }
    }
}

unsafe fn write_empty_wstr(out_buf: *mut u16, out_len: *mut u32, rc: u32) -> u32 {
    if out_len.is_null() {
        return ERROR_INVALID_PARAMETER;
    }
    let cap = unsafe { out_len.read_unaligned() };
    if !out_buf.is_null() && cap > 0 {
        unsafe { out_buf.write_unaligned(0) };
    }
    unsafe { out_len.write_unaligned(1) };
    rc
}

stub_ret! {
    pub xstorage_build_server_path_by_xuid(_xuid: u64, _facility: u32, _reserved: *const c_void, _reserved_sz: u32, _item: *const u16, out_path: *mut u16, len: *mut u32) -> u32 => unsafe { write_empty_wstr(out_path, len, ERROR_SUCCESS) };
    pub xstorage_build_server_path(_user: u32, _facility: u32, _reserved: *const c_void, _reserved_sz: u32, _item: *const u16, out_path: *mut u16, len: *mut u32) -> u32 => unsafe { write_empty_wstr(out_path, len, ERROR_SUCCESS) };
    pub xlive_content_get_path(_user: u32, _data: *const c_void, path: *mut u16, cch: *mut u32) -> u32 => unsafe { write_empty_wstr(path, cch, ERROR_FILE_NOT_FOUND) };
    pub xlive_content_get_display_name(_user: u32, _data: *const c_void, name: *mut u16, cch: *mut u32) -> u32 => unsafe { write_empty_wstr(name, cch, ERROR_FILE_NOT_FOUND) };
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xonline_startup() -> u32 {
        state::mark_initialized();
        ERROR_SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xuser_mute_list_query(
        _user: u32,
        _xuid: u64,
        on_mute: *mut i32,
    ) -> u32 {
        unsafe { write_opt(on_mute, 0) };
        ERROR_SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xinvite_send(
        _user: u32,
        count: u32,
        recipients: *const u64,
        _text: *const u16,
        ov: *mut c_void,
    ) -> u32 {
        let recipients = unsafe {
            crate::sys::ffi::read_unaligned_vec(recipients, count.min(32) as usize, 32)
        }
        .unwrap_or_default();
        let rc = state::invite_send(&recipients);
        unsafe { state::complete_overlapped(ov, rc, 0) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xpresence_create_enum(
        _user: u32,
        c_peers: u32,
        peers: *const u64,
        _start: u32,
        _count: u32,
        cb_buf: *mut u32,
        out_h: *mut usize,
    ) -> u32 {
        let peers = unsafe {
            crate::sys::ffi::read_unaligned_vec(peers, c_peers.min(100) as usize, 100)
        }
        .unwrap_or_default();
        state::create_presence_enum(&peers, cb_buf, out_h)
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xsession_get_details(
        _session: usize,
        cb_buf: *mut u32,
        _details: *mut c_void,
        ov: *mut c_void,
    ) -> u32 {
        unsafe { write_opt(cb_buf, 0) };
        unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
    }
}

crate::sys::ffi::ffi_fn! {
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
}

crate::sys::ffi::ffi_fn! {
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
}

// --- Content & Marketplace (#5350..#5376): strictly empty/offline ----------------------

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xlive_content_create_access_handle(
        _title_id: u32,
        _info: *const c_void,
        _lic_ver: u32,
        _buf: *mut c_void,
        _offset: u32,
        out_h: *mut usize,
        ov: *mut c_void,
    ) -> u32 {
        unsafe { write_opt(out_h, state::INVALID_HANDLE_VALUE) };
        unsafe { state::complete_overlapped(ov, ERROR_FILE_NOT_FOUND, 0) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xmarketplace_get_download_status(
        _user: u32,
        _offer_id: u64,
        result: *mut u32,
    ) -> u32 {
        unsafe { write_opt(result, 0) };
        ERROR_FILE_NOT_FOUND
    }
}

// --- Lookup tables ----------------------------------------------------------------------

gfwl_table! {
    (1, "XWSAStartup", xwsa_startup),
    (2, "XWSACleanup", xwsa_cleanup),
    (3, "XSocketCreate", xsocket_create),
    (4, "XSocketClose", xsocket_close),
    (5, "XSocketShutdown", xsocket_shutdown),
    (6, "XSocketIOCTLSocket", xsocket_ioctl),
    (7, "XSocketSetSockOpt", xsocket_set_sock_opt),
    (8, "XSocketGetSockOpt", xsocket_get_sock_opt),
    (9, "XSocketGetSockName", xsocket_get_sock_name),
    (10, "XSocketGetPeerName", xsocket_get_peer_name),
    (11, "XSocketBind", xsocket_bind),
    (12, "XSocketConnect", xsocket_connect),
    (13, "XSocketListen", xsocket_listen),
    (14, "XSocketAccept", xsocket_accept),
    (15, "XSocketSelect", xsocket_select),
    (16, "XWSAGetOverlappedResult", xwsa_get_overlapped_result),
    (17, "XWSACancelOverlappedIO", xwsa_cancel_overlapped_io),
    (18, "XSocketRecv", xsocket_recv),
    (19, "XWSARecv", xwsa_recv),
    (20, "XSocketRecvFrom", xsocket_recv_from),
    (21, "XWSARecvFrom", xwsa_recv_from),
    (22, "XSocketSend", xsocket_send),
    (23, "XWSASend", xwsa_send),
    (24, "XSocketSendTo", xsocket_send_to),
    (25, "XWSASendTo", xwsa_send_to),
    (26, "XSocketInet_Addr", xsocket_inet_addr),
    (27, "XSocketWSAGetLastError", xsocket_wsa_get_last_error),
    (28, "XWSASetLastError", xwsa_set_last_error),
    (29, "XWSACreateEvent", xwsa_create_event),
    (30, "XWSACloseEvent", xwsa_close_event),
    (31, "XWSASetEvent", xwsa_set_event),
    (32, "XWSAResetEvent", xwsa_reset_event),
    (33, "XWSAWaitForMultipleEvents", xwsa_wait_for_multiple_events),
    (34, "XWSAFDIsSet", xwsa_fd_is_set),
    (35, "XWSAEventSelect", xwsa_event_select),
    (37, "XSocketHTONL", xsocket_htonl),
    (38, "XSocketNTOHS", xsocket_ntohs),
    (39, "XSocketNTOHL", xsocket_ntohl),
    (40, "XSocketHTONS", xsocket_htons),
    (51, "XNetStartup", xnet_startup),
    (52, "XNetCleanup", xnet_cleanup),
    (53, "XNetRandom", xnet_random),
    (54, "XNetCreateKey", xnet_create_key),
    (55, "XNetRegisterKey", xnet_register_key),
    (56, "XNetUnregisterKey", xnet_unregister_key),
    (57, "XNetXnAddrToInAddr", xnet_xnaddr_to_inaddr),
    (58, "XNetServerToInAddr", xnet_server_to_inaddr),
    (60, "XNetInAddrToXnAddr", xnet_inaddr_to_xnaddr),
    (62, "XNetInAddrToString", xnet_inaddr_to_string),
    (63, "XNetUnregisterInAddr", xnet_unregister_inaddr),
    (64, "XNetXnAddrToMachineId", xnet_xnaddr_to_machine_id),
    (65, "XNetConnect", xnet_connect),
    (66, "XNetGetConnectStatus", xnet_get_connect_status),
    (67, "XNetDnsLookup", xnet_dns_lookup),
    (68, "XNetDnsRelease", xnet_dns_release),
    (69, "XNetQosListen", xnet_qos_listen),
    (70, "XNetQosLookup", xnet_qos_lookup),
    (71, "XNetQosServiceLookup", xnet_qos_service_lookup),
    (72, "XNetQosRelease", xnet_qos_release),
    (73, "XNetGetTitleXnAddr", xnet_get_title_xnaddr),
    (75, "XNetGetEthernetLinkStatus", xnet_get_ethernet_link_status),
    (83, "XNetGetSystemLinkPort", xnet_get_system_link_port),
    (84, "XNetSetSystemLinkPort", xnet_set_system_link_port),
    (651, "XNotifyGetNext", xnotify_get_next),
    (652, "XNotifyPositionUI", xnotify_position_ui),
    (1082, "XGetOverlappedExtendedError", xget_overlapped_extended_error),
    (1083, "XGetOverlappedResult", xget_overlapped_result),
    (5000, "XLiveInitialize", xlive_initialize),
    (5001, "XLiveInput", xlive_input),
    (5002, "XLiveRender", xlive_render),
    (5003, "XLiveUninitialize", xlive_uninitialize),
    (5005, "XLiveOnCreateDevice", xlive_on_create_device),
    (5006, "XLiveOnDestroyDevice", xlive_on_destroy_device),
    (5007, "XLiveOnResetDevice", xlive_on_reset_device),
    (5008, "XHVCreateEngine", xhv_create_engine),
    (5016, "XLivePBufferAllocate", xlive_pbuffer_alloc),
    (5017, "XLivePBufferFree", xlive_pbuffer_free),
    (5018, "XLivePBufferGetByte", xlive_pbuffer_get_byte),
    (5019, "XLivePBufferSetByte", xlive_pbuffer_set_byte),
    (5020, "XLivePBufferGetDWORD", xlive_pbuffer_get_dword),
    (5021, "XLivePBufferSetDWORD", xlive_pbuffer_set_dword),
    (5030, "XLivePreTranslateMessage", xlive_pre_translate_message),
    (5032, "XLiveVerifyArcadeLicense", xlive_verify_arcade_license),
    (5034, "XLiveProtectData", xlive_protect_data),
    (5035, "XLiveUnprotectData", xlive_unprotect_data),
    (5036, "XLiveCreateProtectedDataContext", xlive_create_protected_data_ctx),
    (5037, "XLiveQueryProtectedDataInformation", xlive_query_protected_data_info),
    (5038, "XLiveCloseProtectedDataContext", xlive_close_protected_data_ctx),
    (5208, "XShowGameInviteUI", xshow_game_invite_ui),
    (5215, "XShowGuideUI", xshow_guide_ui),
    (5216, "XShowKeyboardUI", xshow_keyboard_ui),
    (5251, "XCloseHandle", xclose_handle),
    (5252, "XShowGamerCardUI", xshow_gamer_card_ui),
    (5254, "XCancelOverlapped", xcancel_overlapped),
    (5256, "XEnumerate", xenumerate),
    (5258, "XLiveSignout", xlive_signout),
    (5259, "XLiveSignin", xlive_signin),
    (5260, "XShowSigninUI", xshow_signin_ui),
    (5261, "XUserGetXUID", xuser_get_xuid),
    (5262, "XUserGetSigninState", xuser_get_signin_state),
    (5263, "XUserGetName", xuser_get_name),
    (5264, "XUserAreUsersFriends", xuser_are_users_friends),
    (5265, "XUserCheckPrivilege", xuser_check_privilege),
    (5266, "XShowMessageBoxUI", xshow_message_box_ui),
    (5267, "XUserGetSigninInfo", xuser_get_signin_info),
    (5270, "XNotifyCreateListener", xnotify_create_listener),
    (5273, "XUserReadGamerPictureByKey", xuser_read_gamer_picture_by_key),
    (5275, "XShowFriendsUI", xshow_friends_ui),
    (5276, "XUserSetProperty", xuser_set_property),
    (5277, "XUserSetContext", xuser_set_context),
    (5278, "XUserWriteAchievements", xuser_write_achievements),
    (5280, "XUserCreateAchievementEnumerator", xuser_create_achievement_enum),
    (5281, "XUserReadStats", xuser_read_stats),
    (5282, "XUserReadGamerPicture", xuser_read_gamer_picture),
    (5288, "XUserGetProperty", xuser_get_property),
    (5289, "XUserGetContext", xuser_get_context),
    (5292, "XUserSetContextEx", xuser_set_context_ex),
    (5293, "XUserSetPropertyEx", xuser_set_property_ex),
    (5294, "XLivePBufferGetByteArray", xlive_pbuffer_get_bytes),
    (5295, "XLivePBufferSetByteArray", xlive_pbuffer_set_bytes),
    (5296, "XLiveGetLocalOnlinePort", xlive_get_local_online_port),
    (5297, "XLiveInitializeEx", xlive_initialize_ex),
    (5300, "XSessionCreate", xsession_create),
    (5303, "XStringVerify", xstring_verify),
    (5305, "XStorageUploadFromMemory", xstorage_upload_from_memory),
    (5306, "XStorageEnumerate", xstorage_enumerate),
    (5309, "XStorageBuildServerPathByXuid", xstorage_build_server_path_by_xuid),
    (5310, "XOnlineStartup", xonline_startup),
    (5311, "XOnlineCleanup", xonline_cleanup),
    (5312, "XFriendsCreateEnumerator", xfriends_create_enum),
    (5313, "XPresenceInitialize", xpresence_initialize),
    (5314, "XUserMuteListQuery", xuser_mute_list_query),
    (5315, "XInviteGetAcceptedInfo", xinvite_get_accepted_info),
    (5316, "XInviteSend", xinvite_send),
    (5317, "XSessionWriteStats", xsession_write_stats),
    (5318, "XSessionStart", xsession_start),
    (5319, "XSessionSearchEx", xsession_search_ex),
    (5320, "XSessionSearchByID", xsession_search_by_id),
    (5321, "XSessionSearch", xsession_search),
    (5322, "XSessionModify", xsession_modify),
    (5324, "XOnlineGetNatType", xonline_get_nat_type),
    (5325, "XSessionLeaveLocal", xsession_leave_local),
    (5326, "XSessionJoinRemote", xsession_join_remote),
    (5327, "XSessionJoinLocal", xsession_join_local),
    (5328, "XSessionGetDetails", xsession_get_details),
    (5329, "XSessionFlushStats", xsession_flush_stats),
    (5330, "XSessionDelete", xsession_delete),
    (5331, "XUserReadProfileSettings", xuser_read_profile_settings),
    (5332, "XSessionEnd", xsession_end),
    (5336, "XSessionLeaveRemote", xsession_leave_remote),
    (5337, "XUserWriteProfileSettings", xuser_write_profile_settings),
    (5338, "XPresenceSubscribe", xpresence_subscribe),
    (5339, "XUserReadProfileSettingsByXuid", xuser_read_profile_settings_by_xuid),
    (5340, "XPresenceCreateEnumerator", xpresence_create_enum),
    (5341, "XPresenceUnsubscribe", xpresence_unsubscribe),
    (5344, "XStorageBuildServerPath", xstorage_build_server_path),
    (5345, "XStorageDownloadToMemory", xstorage_download_to_memory),
    (5350, "XLiveContentCreateAccessHandle", xlive_content_create_access_handle),
    (5355, "XLiveContentGetPath", xlive_content_get_path),
    (5356, "XLiveContentGetDisplayName", xlive_content_get_display_name),
    (5360, "XLiveContentCreateEnumerator", xlive_content_create_enum),
    (5365, "XShowMarketplaceUI", xshow_marketplace_ui),
    (5372, "XMarketplaceCreateOfferEnumerator", xmarketplace_create_offer_enum),
    (5374, "XMarketplaceGetDownloadStatus", xmarketplace_get_download_status),
    (5376, "XMarketplaceCreateOfferEnumeratorByOffering", xmarketplace_create_offer_enum_by_offering),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xhv_engine_vtable_and_refcount() {
        assert_eq!(
            std::mem::size_of::<XhvEngineVtbl>(),
            20 * std::mem::size_of::<usize>()
        );
        assert_eq!(
            unsafe {
                xhv_create_engine(std::ptr::null(), std::ptr::null_mut(), std::ptr::null_mut())
            },
            0x8007_0057u32 as i32
        );

        let mut thread = 0xDEADusize;
        let mut raw: *mut c_void = std::ptr::null_mut();
        assert_eq!(
            unsafe { xhv_create_engine(std::ptr::null(), &mut thread, &mut raw) },
            0
        );
        assert_eq!(thread, 0);
        assert!(!raw.is_null());

        let eng = raw.cast::<XhvEngine>();
        unsafe {
            let vtbl = &*(*eng).vtbl;
            assert_eq!((vtbl.add_ref)(eng), 2);
            assert_eq!((vtbl.register_local_talker)(eng, 0), 0);
            assert_eq!((vtbl.is_local_talking)(eng, 0), 0);
            assert_eq!((vtbl.is_headset_present)(eng, 0), 0);
            assert_eq!((vtbl.get_data_ready_flags)(eng), 0);
            let mut count = 7u32;
            assert_eq!(
                (vtbl.get_remote_talkers)(eng, &mut count, std::ptr::null_mut()),
                0
            );
            assert_eq!(count, 0);
            let (mut sz, mut pkts) = (16u32, 3u32);
            assert_eq!(
                (vtbl.get_local_chat_data)(eng, 0, std::ptr::null_mut(), &mut sz, &mut pkts),
                0
            );
            assert_eq!((sz, pkts), (0, 0));
            assert_eq!((vtbl.release)(eng), 1);
            assert_eq!((vtbl.release)(eng), 0);
        }
    }

    #[test]
    fn xstorage_enumerate_takes_cb_results_by_value() {
        let mut buf = [0xAAu8; 16];
        let rc = unsafe {
            xstorage_enumerate(
                0,
                std::ptr::null(),
                0,
                10,
                buf.len() as u32,
                buf.as_mut_ptr().cast(),
                std::ptr::null_mut(),
            )
        };
        assert_eq!(rc, ERROR_NO_MORE_FILES);
        assert_eq!(&buf[..12], &[0u8; 12]);
        assert_eq!(&buf[12..], &[0xAAu8; 4]);
    }

    #[test]
    fn ethernet_link_input_unprotect_and_string_verify_abi() {
        // ACTIVE | 100MBPS | FULL_DUPLEX (not 10MBPS).
        assert_eq!(
            unsafe { xnet_get_ethernet_link_status() },
            0x0001 | 0x0002 | 0x0008
        );

        // XLiveInput rejects null with E_POINTER and clears fHandled (+20).
        assert_eq!(
            unsafe { xlive_input(std::ptr::null_mut()) },
            0x8000_4003u32 as i32
        );
        let mut input = [0x1122_3344u32; 7];
        assert_eq!(unsafe { xlive_input(input.as_mut_ptr().cast()) }, 0);
        assert_eq!(input[4], 0x1122_3344);
        assert_eq!(input[5], 0);
        assert_eq!(input[6], 0x1122_3344);

        // XLiveUnprotectData writes context handle on success, 0 on insufficient buffer.
        let src = *b"abcd";
        let mut dst = [0u8; 4];
        let mut out_len = 0u32;
        let mut ctx = 0xDEADusize;
        assert_eq!(
            unsafe {
                xlive_unprotect_data(
                    src.as_ptr(),
                    src.len() as u32,
                    dst.as_mut_ptr(),
                    &mut out_len,
                    &mut ctx,
                )
            },
            HRESULT_INSUFFICIENT_BUFFER as i32
        );
        assert_eq!(ctx, 0);
        assert_eq!(out_len, 4);
        assert_eq!(
            unsafe {
                xlive_unprotect_data(
                    src.as_ptr(),
                    src.len() as u32,
                    dst.as_mut_ptr(),
                    &mut out_len,
                    &mut ctx,
                )
            },
            0
        );
        assert_eq!(ctx, 0x4746_9001);
        assert_eq!(&dst, b"abcd");

        // XStringVerify uses packed 6-byte STRING_VERIFY_RESPONSE + count * 4 HRESULTs.
        let mut small = [0u8; 10];
        assert_eq!(
            unsafe {
                xstring_verify(
                    0,
                    std::ptr::null(),
                    2,
                    std::ptr::null(),
                    small.len() as u32,
                    small.as_mut_ptr(),
                    std::ptr::null_mut(),
                )
            },
            ERROR_INSUFFICIENT_BUFFER
        );
        let mut buf = [0xCCu8; 18];
        assert_eq!(
            unsafe {
                xstring_verify(
                    0,
                    std::ptr::null(),
                    2,
                    std::ptr::null(),
                    14,
                    buf.as_mut_ptr(),
                    std::ptr::null_mut(),
                )
            },
            ERROR_SUCCESS
        );
        assert_eq!(u16::from_le_bytes([buf[0], buf[1]]), 2);
        let ptr_field = u32::from_le_bytes([buf[2], buf[3], buf[4], buf[5]]);
        assert_eq!(ptr_field, (unsafe { buf.as_ptr().add(6) }) as usize as u32);
        assert_eq!(&buf[6..14], &[0u8; 8]);
        assert_eq!(&buf[14..18], &[0xCC; 4]);
    }

    #[test]
    fn xuser_get_property_uses_pointer_layout_for_short_unicode_and_binary() {
        // Short (<= 8 bytes) UNICODE property must use { cbData, pwszData } layout, not inline.
        let unicode_id: u32 = 0x4000_7701;
        let utf16_hi: [u8; 6] = [b'H', 0, b'i', 0, 0, 0];
        unsafe {
            xuser_set_property(
                0,
                unicode_id,
                utf16_hi.len() as u32,
                utf16_hi.as_ptr().cast(),
            )
        };

        let mut buf = [0u8; 32];
        buf[..4].copy_from_slice(&unicode_id.to_le_bytes());
        let mut cb = 24u32;
        assert_eq!(
            unsafe { xuser_get_property(0, &mut cb, buf.as_mut_ptr(), std::ptr::null_mut()) },
            ERROR_INSUFFICIENT_BUFFER
        );
        assert_eq!(cb, 30);

        cb = buf.len() as u32;
        assert_eq!(
            unsafe { xuser_get_property(0, &mut cb, buf.as_mut_ptr(), std::ptr::null_mut()) },
            ERROR_SUCCESS
        );
        assert_eq!(cb, 30);
        assert_eq!(buf[8], 4);
        assert_eq!(u32::from_le_bytes(buf[16..20].try_into().unwrap()), 6);
        assert_eq!(
            u32::from_le_bytes(buf[20..24].try_into().unwrap()),
            (unsafe { buf.as_ptr().add(24) }) as usize as u32
        );
        assert_eq!(&buf[24..30], &utf16_hi);

        // Short (<= 8 bytes) BINARY property also uses { cbData, pbData }.
        let bin_id: u32 = 0x6000_7702;
        let blob: [u8; 4] = [0xDE, 0xAD, 0xBE, 0xEF];
        unsafe { xuser_set_property(0, bin_id, blob.len() as u32, blob.as_ptr().cast()) };
        let mut bbuf = [0u8; 32];
        bbuf[..4].copy_from_slice(&bin_id.to_le_bytes());
        let mut bcb = bbuf.len() as u32;
        assert_eq!(
            unsafe { xuser_get_property(0, &mut bcb, bbuf.as_mut_ptr(), std::ptr::null_mut()) },
            ERROR_SUCCESS
        );
        assert_eq!(bcb, 28);
        assert_eq!(bbuf[8], 6);
        assert_eq!(u32::from_le_bytes(bbuf[16..20].try_into().unwrap()), 4);
        assert_eq!(
            u32::from_le_bytes(bbuf[20..24].try_into().unwrap()),
            (unsafe { bbuf.as_ptr().add(24) }) as usize as u32
        );
        assert_eq!(&bbuf[24..28], &blob);

        // Unset/empty UNICODE property reports cbData=0, pwszData=0, needed=24.
        let empty_id: u32 = 0x4000_7703;
        let mut ebuf = [0xFFu8; 24];
        ebuf[..4].copy_from_slice(&empty_id.to_le_bytes());
        let mut ecb = ebuf.len() as u32;
        assert_eq!(
            unsafe { xuser_get_property(0, &mut ecb, ebuf.as_mut_ptr(), std::ptr::null_mut()) },
            ERROR_SUCCESS
        );
        assert_eq!(ecb, 24);
        assert_eq!(ebuf[8], 4);
        assert_eq!(u32::from_le_bytes(ebuf[16..20].try_into().unwrap()), 0);
        assert_eq!(u32::from_le_bytes(ebuf[20..24].try_into().unwrap()), 0);

        // Scalar INT32 property remains inline at +16.
        let int_id: u32 = 0x1000_7704;
        let val = 42i32.to_le_bytes();
        unsafe { xuser_set_property(0, int_id, val.len() as u32, val.as_ptr().cast()) };
        let mut ibuf = [0u8; 24];
        ibuf[..4].copy_from_slice(&int_id.to_le_bytes());
        let mut icb = ibuf.len() as u32;
        assert_eq!(
            unsafe { xuser_get_property(0, &mut icb, ibuf.as_mut_ptr(), std::ptr::null_mut()) },
            ERROR_SUCCESS
        );
        assert_eq!(icb, 24);
        assert_eq!(ibuf[8], 1);
        assert_eq!(i32::from_le_bytes(ibuf[16..20].try_into().unwrap()), 42);
    }

    #[test]
    fn gfwl_export_table_unique_and_consistent() {
        let mut seen_ords = HashSet::new();
        let mut seen_names = HashSet::new();
        for &(ord, name) in ALL_EXPORTS {
            assert!(seen_ords.insert(ord), "duplicate GFWL ordinal #{ord}");
            assert!(seen_names.insert(name), "duplicate GFWL export name {name}");
            let by_ord = resolve_ordinal(ord).expect("ordinal should resolve");
            let by_name = resolve_name(name).expect("name should resolve");
            assert_ne!(by_ord, 0);
            assert_eq!(by_ord, by_name, "mismatch for #{ord} ({name})");
        }
    }
}
