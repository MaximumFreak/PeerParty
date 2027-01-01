//! GFWL (`xlive.dll`) ordinal and named entry points (`stdcall` / `extern "system"`).
//! Every function here must match the exact 32-bit `stdcall` parameter byte count of
//! the corresponding `xlive.dll` export so the callee cleans the stack identically.

mod online;
mod xlive;

pub use online::{
    xinvite_send, xlive_content_create_access_handle, xlive_content_get_display_name,
    xlive_content_get_path, xmarketplace_get_download_status, xonline_startup,
    xpresence_create_enum, xsession_get_details, xshow_guide_ui, xshow_keyboard_ui,
    xshow_message_box_ui, xshow_signin_ui, xstorage_build_server_path,
    xstorage_build_server_path_by_xuid, xstorage_enumerate, xstring_verify,
    xuser_are_users_friends, xuser_check_privilege, xuser_get_context, xuser_get_name,
    xuser_get_property, xuser_get_signin_info, xuser_get_signin_state, xuser_get_xuid,
    xuser_mute_list_query, xuser_read_profile_settings, xuser_read_profile_settings_by_xuid,
    xuser_read_stats, xuser_set_context_ex, xuser_set_property, xuser_set_property_ex,
};
#[cfg(test)]
use xlive::{XhvEngine, XhvEngineVtbl};
pub use xlive::{
    xhv_create_engine, xlive_create_protected_data_ctx, xlive_initialize, xlive_initialize_ex,
    xlive_input, xlive_pbuffer_set_dword, xlive_protect_data, xlive_render, xlive_signin,
    xlive_unprotect_data, xnotify_get_next,
};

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
    self, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, XNET_CONNECT_STATUS_CONNECTED, XONLINE_NAT_OPEN,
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

const MAX_LOGGED_MISSING_NAMES: usize = 512;

pub fn log_missing_name(name: &str) {
    let mut logged = super::lock_sdk(&LOGGED_MISSING_NAMES, "gfwl.ordinals.logged_missing_names");
    if logged.len() < MAX_LOGGED_MISSING_NAMES && !logged.contains(name) {
        logged.insert(name.to_string());
        log!("gfwl: gap: unimplemented export {name}");
    }
}

#[inline]
unsafe fn write_opt<T>(ptr: *mut T, val: T) {
    if !ptr.is_null() {
        // SAFETY: Caller guarantees non-null `ptr` is valid for an unaligned write of `T`.
        unsafe { ptr.write_unaligned(val) };
    }
}

macro_rules! winsock_forward {
    ($( $name:ident($($arg:ident: $ty:ty),* $(,)?) $(-> $ret:ty)? => $target:ident; )*) => {
        $(
            crate::sys::ffi::ffi_fn! {
                /// Forwards to WinSock2 while preserving the exact `xlive.dll` export signature.
                ///
                /// # Safety
                /// Caller must uphold the corresponding WinSock2 function's pointer and handle contract.
                pub unsafe extern "system" fn $name($($arg: $ty),*) $(-> $ret)? {
                    // SAFETY: Forwards the caller's unchanged arguments to the WinSock2 target function.
                    unsafe { $target($($arg),*) }
                }
            }
        )*
    };
    (guarded; $( $name:ident($($arg:ident: $ty:ty),* $(,)?) $(-> $ret:ty)? => $target:ident; )*) => {
        $(
            crate::sys::ffi::ffi_fn! {
                /// Forwards to WinSock2 under `GameCallerGuard`.
                ///
                /// # Safety
                /// Caller must uphold the corresponding WinSock2 function's pointer and handle contract.
                pub unsafe extern "system" fn $name($($arg: $ty),*) $(-> $ret)? {
                    let _g = crate::net::vlan::GameCallerGuard::enter();
                    // SAFETY: Forwards the caller's unchanged arguments to the WinSock2 target function.
                    unsafe { $target($($arg),*) }
                }
            }
        )*
    };
    (guarded_async; $( $name:ident($($arg:ident: $ty:ty),* $(,)?) => $target:ident; )*) => {
        $(
            crate::sys::ffi::ffi_fn! {
                /// Forwards async overlapped WinSock2 calls under `GameCallerGuard`.
                ///
                /// # Safety
                /// Caller must uphold the corresponding WinSock2 function's pointer, buffer, and completion routine contract.
                pub unsafe extern "system" fn $name($($arg: $ty,)* ov: *mut c_void, comp: *const c_void) -> i32 {
                    let _g = crate::net::vlan::GameCallerGuard::enter();
                    // SAFETY: Forwards caller arguments and casts the WinSock2 completion callback ABI verbatim.
                    unsafe {
                        $target(
                            $($arg,)*
                            ov.cast(),
                            std::mem::transmute::<
                                *const c_void,
                                Option<
                                    unsafe extern "system" fn(
                                        u32,
                                        u32,
                                        *mut windows_sys::Win32::System::IO::OVERLAPPED,
                                        u32,
                                    ),
                                >,
                            >(comp),
                        )
                    }
                }
            }
        )*
    };
}

macro_rules! stub_ret {
    ($( $vis:vis $name:ident($($arg:ident: $ty:ty),* $(,)?) $(-> $ret:ty)? => $val:expr; )*) => {
        $(
            crate::sys::ffi::ffi_fn! {
                /// GFWL (`xlive.dll`) export stub or thin state forwarder.
                ///
                /// # Safety
                /// Caller must uphold the corresponding `xlive.dll` export's pointer, handle, and buffer contract.
                $vis unsafe extern "system" fn $name($($arg: $ty),*) $(-> $ret)? {
                    $val
                }
            }
        )*
    };
}

pub(crate) use stub_ret;

macro_rules! overlapped_stub {
    ($( $name:ident($($arg:ident: $ty:ty),* $(,)?) => $status:expr; )*) => {
        $(
            crate::sys::ffi::ffi_fn! {
                /// Completes the optional `XOVERLAPPED` with a fixed status code.
                ///
                /// # Safety
                /// If `ov` is non-null, it must point to a valid writable 28-byte `XOVERLAPPED`.
                pub unsafe extern "system" fn $name($($arg: $ty,)* ov: *mut c_void) -> u32 {
                    // SAFETY: Caller guarantees `ov` is null or a valid writable 28-byte `XOVERLAPPED`.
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
                /// Creates an empty enumerator handle.
                ///
                /// # Safety
                /// Caller must supply valid optional `cb_buf` / `out_h` out-pointers.
                pub unsafe extern "system" fn $name($($arg: $ty,)* cb_buf: *mut u32, out_h: *mut usize) -> u32 {
                    state::create_empty_enum(cb_buf, out_h)
                }
            }
        )*
    };
}

macro_rules! com_vtable {
    ($vvis:vis struct $vtbl:ident, static $inst:ident, this = $this:ty {
        $( $fvis:vis $slot:ident($($arg:ty),* $(,)?) -> $ret:ty => $func:ident, )*
    }) => {
        #[repr(C)]
        $vvis struct $vtbl {
            $( $fvis $slot: unsafe extern "system" fn($this $(, $arg)*) -> $ret, )*
        }

        static $inst: $vtbl = $vtbl {
            $( $slot: $func, )*
        };
    };
}

pub(crate) use com_vtable;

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
    /// Creates a WinSock2 socket, mapping `IPPROTO_VDP` (254) to UDP and defaults to TCP.
    ///
    /// # Safety
    /// Caller must follow the `XSocketCreate` / WinSock2 `socket` contract.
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
        // SAFETY: Forwards the translated parameters to WinSock2 `socket`.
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
    /// Forwards `XWSAGetOverlappedResult` to WinSock2 under `GameCallerGuard`.
    ///
    /// # Safety
    /// Caller must uphold the `WSAGetOverlappedResult` pointer and handle contract.
    pub unsafe extern "system" fn xwsa_get_overlapped_result(
        s: SOCKET,
        ov: *mut c_void,
        transferred: *mut u32,
        wait: i32,
        flags: *mut u32,
    ) -> i32 {
        let _g = crate::net::vlan::GameCallerGuard::enter();
        // SAFETY: Forwards the caller's unchanged arguments to `WSAGetOverlappedResult`.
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

    pub xlive_signout(ov: *mut c_void) -> i32 => {
        // SAFETY: Caller guarantees `ov` is null or a valid writable 28-byte `XOVERLAPPED`.
        unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) as i32 }
    };
    pub xsession_delete(session: usize, ov: *mut c_void) -> u32 => {
        // SAFETY: Caller guarantees `ov` is null or a valid writable 28-byte `XOVERLAPPED`.
        unsafe { state::session_delete(session, ov) }
    };

    // Thin state forwarders
    pub xnet_xnaddr_to_inaddr(pxna: *const u8, pxnkid: *const c_void, pina: *mut u32) -> i32 => {
        // SAFETY: Caller supplies valid `XNADDR`, optional `XNKID`, and `IN_ADDR` pointers.
        unsafe { state::register_xnaddr(pxna, pxnkid.cast(), pina) }
    };
    pub xnet_inaddr_to_xnaddr(ina: u32, pxna: *mut u8, pxnkid: *mut u8) -> i32 => {
        // SAFETY: Caller supplies valid optional `XNADDR` and `XNKID` out-pointers.
        unsafe { state::lookup_xnaddr(ina, pxna, pxnkid) }
    };
    pub xnet_unregister_inaddr(ina: u32) -> i32 => state::unregister_inaddr(ina);
    pub xnet_create_key(pxnkid: *mut u8, pxnkey: *mut u8) -> i32 => {
        // SAFETY: Caller supplies valid optional 8-byte `XNKID` and 16-byte `XNKEY` buffers.
        unsafe { state::create_key(pxnkid, pxnkey) }
    };
    pub xnet_qos_service_lookup(_flags: u32, event: HANDLE, out_qos: *mut *mut c_void) -> i32 => {
        // SAFETY: Caller supplies valid optional `event` handle and `out_qos` out-pointer.
        unsafe { state::qos_lookup(1, event, out_qos) }
    };
    pub xnet_qos_release(qos: *mut c_void) -> i32 => state::qos_release(qos);
    pub xnet_get_title_xnaddr(paddr: *mut u8) -> u32 => state::fill_title_xnaddr(paddr);
    pub xnet_set_system_link_port(port_be: u16) -> i32 => state::set_system_link_port(u16::from_be(port_be));
    pub xlive_get_local_online_port() -> u16 => state::get_system_link_port();
    pub xget_overlapped_extended_error(ov: *mut c_void) -> u32 => {
        // SAFETY: Caller guarantees `ov` is null or a valid readable 28-byte `XOVERLAPPED`.
        unsafe { state::overlapped_extended_error(ov) }
    };
    pub xget_overlapped_result(ov: *mut c_void, result: *mut u32, _wait: i32) -> u32 => {
        // SAFETY: Caller guarantees valid `ov` and optional `result` out-pointer.
        unsafe { state::overlapped_result(ov, result) }
    };
    pub xlive_pbuffer_alloc(size: u32, out_buf: *mut *mut u8) -> u32 => {
        // SAFETY: Caller guarantees valid `out_buf` out-pointer.
        unsafe { state::pbuffer_alloc(size, out_buf) }
    };
    pub xlive_pbuffer_free(buf: *mut u8) -> u32 => state::pbuffer_free(buf);
    pub xlive_pbuffer_get_bytes(buf: *mut u8, offset: u32, dst: *mut u8, size: u32) -> u32 => {
        // SAFETY: Caller guarantees `dst` is valid for writes of `size` bytes when non-null.
        unsafe { state::pbuffer_get_bytes(buf, offset, dst, size) }
    };
    pub xlive_pbuffer_set_bytes(buf: *mut u8, offset: u32, src: *const u8, size: u32) -> u32 => {
        // SAFETY: Caller guarantees `src` is valid for reads of `size` bytes when non-null.
        unsafe { state::pbuffer_set_bytes(buf, offset, src, size) }
    };
    pub xlive_pbuffer_get_byte(buf: *mut u8, offset: u32, out: *mut u8) -> u32 => {
        // SAFETY: Caller guarantees `out` is valid for a 1-byte write when non-null.
        unsafe { state::pbuffer_get_bytes(buf, offset, out, 1) }
    };
    pub xlive_pbuffer_set_byte(buf: *mut u8, offset: u32, val: u8) -> u32 => {
        // SAFETY: `&val` is a valid 1-byte stack local.
        unsafe { state::pbuffer_set_bytes(buf, offset, &val, 1) }
    };
    pub xlive_pbuffer_get_dword(buf: *mut u8, offset: u32, out: *mut u32) -> u32 => {
        // SAFETY: Caller guarantees `out` is valid for a 4-byte write when non-null.
        unsafe { state::pbuffer_get_bytes(buf, offset, out.cast(), 4) }
    };
    pub xclose_handle(h: usize) -> i32 => state::close_handle(h);
    pub xenumerate(h: usize, buf: *mut u8, cb_buf: u32, count_out: *mut u32, ov: *mut c_void) -> u32 => {
        // SAFETY: Caller guarantees valid `buf`/`count_out`/`ov` pointers per `XEnumerate`.
        unsafe { state::enumerate(h, buf, cb_buf, count_out, ov) }
    };
    pub xnotify_create_listener(areas: u64) -> usize => state::create_listener(areas);
    pub xuser_set_context(_user: u32, ctx_id: u32, val: u32) => state::set_user_context(ctx_id, val);
    pub xfriends_create_enum(_user: u32, _start: u32, _count: u32, cb_buf: *mut u32, out_h: *mut usize) -> u32 => state::create_friends_enum(cb_buf, out_h);
    pub xinvite_get_accepted_info(_user: u32, info: *mut c_void) -> u32 => {
        // SAFETY: Caller guarantees `info` is null or a writable 84-byte `XINVITE_INFO`.
        unsafe { state::invite_get_accepted_info(info.cast()) }
    };
    pub xsession_create(flags: u32, _user: u32, max_public: u32, max_private: u32, nonce: *mut u64, info: *mut c_void, ov: *mut c_void, out_h: *mut usize) -> u32 => {
        // SAFETY: Caller guarantees valid `nonce`, `info`, `ov`, and `out_h` pointers per `XSessionCreate`.
        unsafe { state::session_create(flags, max_public, max_private, nonce, info, ov, out_h) }
    };
    pub xsession_search_ex(_proc: u32, _user: u32, max_res: u32, _num_users: u32, _num_props: u16, _num_ctxs: u16, _props: *const c_void, _ctxs: *const c_void, cb_buf: *mut u32, results: *mut c_void, ov: *mut c_void) -> u32 => {
        // SAFETY: Caller guarantees valid `cb_buf`, `results`, and `ov` pointers per `XSessionSearchEx`.
        unsafe { state::session_search(max_res, cb_buf, results, ov) }
    };
    pub xsession_search_by_id(session_id: u64, _user: u32, cb_buf: *mut u32, results: *mut c_void, ov: *mut c_void) -> u32 => {
        // SAFETY: Caller guarantees valid `cb_buf`, `results`, and `ov` pointers per `XSessionSearchByID`.
        unsafe { state::session_search_filtered(Some(session_id), 1, cb_buf, results, ov) }
    };
    pub xsession_search(_proc: u32, _user: u32, max_res: u32, _num_props: u16, _num_ctxs: u16, _props: *const c_void, _ctxs: *const c_void, cb_buf: *mut u32, results: *mut c_void, ov: *mut c_void) -> u32 => {
        // SAFETY: Caller guarantees valid `cb_buf`, `results`, and `ov` pointers per `XSessionSearch`.
        unsafe { state::session_search(max_res, cb_buf, results, ov) }
    };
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
    /// Fills `pb[..cb]` using the OS CSPRNG.
    ///
    /// # Safety
    /// If `pb` is non-null, it must be valid for writes of `cb` bytes.
    pub unsafe extern "system" fn xnet_random(pb: *mut u8, cb: u32) -> i32 {
        if pb.is_null() || cb == 0 {
            return 0;
        }
        const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;
        // SAFETY: Caller guarantees non-null `pb` has `cb` writable bytes.
        let status = unsafe { BCryptGenRandom(std::ptr::null_mut(), pb, cb, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
        if status == 0 { 0 } else { -1 }
    }
}

crate::sys::ffi::ffi_fn! {
    /// Derives a 64-bit machine ID from `XNADDR.abEnet` (or the local XUID fallback).
    ///
    /// # Safety
    /// - If `out_id` is non-null, it must be valid for a `u64` write.
    /// - If `pxna` is non-null, it must be valid for reads of at least 16 bytes.
    pub unsafe extern "system" fn xnet_xnaddr_to_machine_id(pxna: *const u8, out_id: *mut u64) -> i32 {
        if !out_id.is_null() {
            let mut id = state::local_xuid();
            if !pxna.is_null() {
                // SAFETY: Caller guarantees non-null `pxna` is a 36-byte `XNADDR` (`abEnet` at +10..+16).
                unsafe {
                    let lo = pxna.add(10).cast::<u32>().read_unaligned() as u64;
                    let hi = pxna.add(14).cast::<u16>().read_unaligned() as u64;
                    if lo != 0 || hi != 0 {
                        id = lo | (hi << 32);
                    }
                }
            }
            // SAFETY: `out_id` was checked non-null and caller guarantees it is writable.
            unsafe { out_id.write_unaligned(id) };
        }
        0
    }
}

crate::sys::ffi::ffi_fn! {
    /// Identity mapping for `XNetServerToInAddr`.
    ///
    /// # Safety
    /// If `pina` is non-null, it must be valid for a `u32` write.
    pub unsafe extern "system" fn xnet_server_to_inaddr(ina: u32, _service_id: u32, pina: *mut u32) -> i32 {
        // SAFETY: `write_opt` checks null and writes `ina` to `pina`.
        unsafe { write_opt(pina, ina) };
        0
    }
}

crate::sys::ffi::ffi_fn! {
    /// Formats `ina` as dotted-quad ASCII into `buf`.
    ///
    /// # Safety
    /// If `buf` is non-null and `cch > 0`, it must be valid for writes of `cch` bytes.
    pub unsafe extern "system" fn xnet_inaddr_to_string(ina: u32, buf: *mut u8, cch: i32) {
        if buf.is_null() || cch <= 0 {
            return;
        }
        let oct = ina.to_ne_bytes();
        let mut tmp = [0u8; 16];
        let mut cur = std::io::Cursor::new(&mut tmp[..]);
        let _ = std::io::Write::write_fmt(&mut cur, format_args!("{}.{}.{}.{}", oct[0], oct[1], oct[2], oct[3]));
        let written = cur.position() as usize;
        let bytes = tmp.get(..written).unwrap_or(&tmp);
        let n = bytes.len().min((cch as usize).saturating_sub(1));
        // SAFETY: `n < cch`, so writing `n` bytes and a trailing NUL stays within `buf`.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), buf, n);
            buf.add(n).write(0);
        }
    }
}

crate::sys::ffi::ffi_fn! {
    /// Fails DNS lookup fast with `WSAEINVAL`.
    ///
    /// # Safety
    /// If `out_dns` is non-null, it must be valid for a `*mut c_void` write.
    pub unsafe extern "system" fn xnet_dns_lookup(_host: *const u8, _event: HANDLE, out_dns: *mut *mut c_void) -> i32 {
        // SAFETY: `write_opt` checks null and writes a null pointer.
        unsafe { write_opt(out_dns, std::ptr::null_mut()) };
        state::WSAEINVAL
    }
}

crate::sys::ffi::ffi_fn! {
    /// Allocates immediate low-latency QoS entries for `cxna + cina` targets.
    ///
    /// # Safety
    /// - If `event` is non-null, it must be a valid Win32 event handle.
    /// - If `out_qos` is non-null, it must be valid for a `*mut c_void` write.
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
        // SAFETY: Forwards caller's validated `event` and `out_qos` to `state::qos_lookup`.
        unsafe { state::qos_lookup(cxna.saturating_add(cina), event, out_qos) }
    }
}

crate::sys::ffi::ffi_fn! {
    /// Returns the System Link port in network byte order (big-endian).
    ///
    /// # Safety
    /// If `out_port` is non-null, it must be valid for a `u16` write.
    pub unsafe extern "system" fn xnet_get_system_link_port(out_port: *mut u16) -> i32 {
        if out_port.is_null() {
            return state::WSAEINVAL;
        }
        // XNet System Link port is in network byte order (big-endian).
        // SAFETY: `out_port` was checked non-null and caller guarantees it is writable.
        unsafe { out_port.write_unaligned(state::get_system_link_port().to_be()) };
        0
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
mod tests;
