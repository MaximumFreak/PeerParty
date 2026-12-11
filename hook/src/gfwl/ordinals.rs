//! GFWL (`xlive.dll`) ordinal and named entry points (`stdcall` / `extern "system"`).
//! Every function here must match the exact 32-bit `stdcall` parameter byte count of
//! the corresponding `xlive.dll` export so the callee cleans the stack identically.

use std::ffi::c_void;
use std::sync::LazyLock;
use peerparty_core::sync::traced::Mutex;
use std::collections::HashSet;

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Networking::WinSock::{
    accept, bind, closesocket, connect, getpeername, getsockname, getsockopt, htonl, htons,
    inet_addr, ioctlsocket, listen, ntohl, ntohs, recv, recvfrom, select, send, sendto,
    setsockopt, shutdown, socket, WSACleanup, WSACloseEvent, WSACreateEvent, WSAEventSelect,
    WSAGetLastError, WSAGetOverlappedResult, WSARecv, WSARecvFrom, WSAResetEvent, WSASend,
    WSASendTo, WSASetEvent, WSASetLastError, WSAStartup, WSAWaitForMultipleEvents,
    __WSAFDIsSet, FD_SET, SOCKADDR, SOCKET, TIMEVAL, WSABUF, WSADATA, WSAEVENT,
};
use windows_sys::Win32::Security::Cryptography::BCryptGenRandom;

use super::state::{
    self, ERROR_FILE_NOT_FOUND, ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_PARAMETER,
    ERROR_NO_MORE_FILES, ERROR_SUCCESS, E_INVALIDARG, HRESULT_INSUFFICIENT_BUFFER,
    XNET_CONNECT_STATUS_CONNECTED, XNOTIFY_SYS_UI, XONLINE_NAT_OPEN,
    XUSER_SIGNIN_STATE_SIGNED_IN_TO_LIVE,
};
use crate::log;

static LOGGED_MISSING: LazyLock<Mutex<HashSet<u16>>> = LazyLock::new(|| Mutex::new("gfwl.ordinals.logged_missing", Default::default()));
static LOGGED_MISSING_NAMES: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new("gfwl.ordinals.logged_missing_names", Default::default()));

pub fn log_missing_ordinal(ord: u16) {
    if crate::sys::lock(&LOGGED_MISSING).insert(ord) {
        log!("gfwl: gap: unimplemented ordinal #{ord}");
    }
}

pub fn log_missing_name(name: &str) {
    if crate::sys::lock(&LOGGED_MISSING_NAMES).insert(name.to_string()) {
        log!("gfwl: gap: unimplemented export {name}");
    }
}

// --- XSocket / XWSA (#1..#27) ------------------------------------------------------------

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xwsa_startup(ver: u16, data: *mut WSADATA) -> i32 {
        unsafe { WSAStartup(ver, data) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xwsa_cleanup() -> i32 {
        unsafe { WSACleanup() }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xsocket_create(af: i32, ty: i32, proto: i32) -> SOCKET {
        let _g = crate::net::vlan::GameCallerGuard::enter();
        unsafe { socket(af, ty, proto) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xsocket_close(s: SOCKET) -> i32 {
        let _g = crate::net::vlan::GameCallerGuard::enter();
        unsafe { closesocket(s) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xsocket_ioctl(s: SOCKET, cmd: i32, argp: *mut u32) -> i32 {
        let _g = crate::net::vlan::GameCallerGuard::enter();
        unsafe { ioctlsocket(s, cmd, argp) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xsocket_bind(s: SOCKET, name: *const SOCKADDR, namelen: i32) -> i32 {
        let _g = crate::net::vlan::GameCallerGuard::enter();
        unsafe { bind(s, name, namelen) }
    }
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

crate::sys::ffi::ffi_fn! {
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
        let _g = crate::net::vlan::GameCallerGuard::enter();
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
}

crate::sys::ffi::ffi_fn! {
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
        let _g = crate::net::vlan::GameCallerGuard::enter();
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
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xsocket_wsa_get_last_error() -> i32 {
        unsafe { WSAGetLastError() }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xsocket_shutdown(s: SOCKET, how: i32) -> i32 {
        let _g = crate::net::vlan::GameCallerGuard::enter();
        unsafe { shutdown(s, how) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xsocket_set_sock_opt(s: SOCKET, level: i32, optname: i32, optval: *const u8, optlen: i32) -> i32 {
        let _g = crate::net::vlan::GameCallerGuard::enter();
        unsafe { setsockopt(s, level, optname, optval, optlen) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xsocket_get_sock_opt(s: SOCKET, level: i32, optname: i32, optval: *mut u8, optlen: *mut i32) -> i32 {
        let _g = crate::net::vlan::GameCallerGuard::enter();
        unsafe { getsockopt(s, level, optname, optval, optlen) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xsocket_get_sock_name(s: SOCKET, name: *mut SOCKADDR, namelen: *mut i32) -> i32 {
        let _g = crate::net::vlan::GameCallerGuard::enter();
        unsafe { getsockname(s, name, namelen) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xsocket_get_peer_name(s: SOCKET, name: *mut SOCKADDR, namelen: *mut i32) -> i32 {
        let _g = crate::net::vlan::GameCallerGuard::enter();
        unsafe { getpeername(s, name, namelen) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xsocket_connect(s: SOCKET, name: *const SOCKADDR, namelen: i32) -> i32 {
        let _g = crate::net::vlan::GameCallerGuard::enter();
        unsafe { connect(s, name, namelen) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xsocket_listen(s: SOCKET, backlog: i32) -> i32 {
        let _g = crate::net::vlan::GameCallerGuard::enter();
        unsafe { listen(s, backlog) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xsocket_accept(s: SOCKET, addr: *mut SOCKADDR, addrlen: *mut i32) -> SOCKET {
        let _g = crate::net::vlan::GameCallerGuard::enter();
        unsafe { accept(s, addr, addrlen) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xsocket_select(nfds: i32, readfds: *mut FD_SET, writefds: *mut FD_SET, exceptfds: *mut FD_SET, timeout: *const TIMEVAL) -> i32 {
        let _g = crate::net::vlan::GameCallerGuard::enter();
        unsafe { select(nfds, readfds, writefds, exceptfds, timeout) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xwsa_cancel_overlapped_io(_s: SOCKET) -> i32 {
        0
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xsocket_recv(s: SOCKET, buf: *mut u8, len: i32, flags: i32) -> i32 {
        let _g = crate::net::vlan::GameCallerGuard::enter();
        unsafe { recv(s, buf, len, flags) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xwsa_recv(s: SOCKET, bufs: *mut WSABUF, count: u32, recvd: *mut u32, flags: *mut u32, ov: *mut c_void, comp: *const c_void) -> i32 {
        let _g = crate::net::vlan::GameCallerGuard::enter();
        unsafe { WSARecv(s, bufs, count, recvd, flags, ov.cast(), std::mem::transmute(comp)) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xsocket_recv_from(s: SOCKET, buf: *mut u8, len: i32, flags: i32, from: *mut SOCKADDR, fromlen: *mut i32) -> i32 {
        let _g = crate::net::vlan::GameCallerGuard::enter();
        unsafe { recvfrom(s, buf, len, flags, from, fromlen) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xsocket_send(s: SOCKET, buf: *const u8, len: i32, flags: i32) -> i32 {
        let _g = crate::net::vlan::GameCallerGuard::enter();
        unsafe { send(s, buf, len, flags) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xwsa_send(s: SOCKET, bufs: *mut WSABUF, count: u32, sent: *mut u32, flags: u32, ov: *mut c_void, comp: *const c_void) -> i32 {
        let _g = crate::net::vlan::GameCallerGuard::enter();
        unsafe { WSASend(s, bufs, count, sent, flags, ov.cast(), std::mem::transmute(comp)) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xsocket_send_to(s: SOCKET, buf: *const u8, len: i32, flags: i32, to: *const SOCKADDR, tolen: i32) -> i32 {
        let _g = crate::net::vlan::GameCallerGuard::enter();
        unsafe { sendto(s, buf, len, flags, to, tolen) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xsocket_inet_addr(cp: *const u8) -> u32 {
        unsafe { inet_addr(cp) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xwsa_set_last_error(err: i32) {
        unsafe { WSASetLastError(err) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xwsa_create_event() -> WSAEVENT {
        unsafe { WSACreateEvent() }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xwsa_close_event(event: WSAEVENT) -> i32 {
        unsafe { WSACloseEvent(event) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xwsa_set_event(event: WSAEVENT) -> i32 {
        unsafe { WSASetEvent(event) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xwsa_reset_event(event: WSAEVENT) -> i32 {
        unsafe { WSAResetEvent(event) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xwsa_wait_for_multiple_events(count: u32, events: *const HANDLE, wait_all: i32, timeout: u32, alertable: i32) -> u32 {
        unsafe { WSAWaitForMultipleEvents(count, events, wait_all, timeout, alertable) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xwsa_fd_is_set(s: SOCKET, set: *mut FD_SET) -> i32 {
        unsafe { __WSAFDIsSet(s, set) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xwsa_event_select(s: SOCKET, event: WSAEVENT, net_events: i32) -> i32 {
        unsafe { WSAEventSelect(s, event, net_events) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xsocket_htonl(v: u32) -> u32 {
        unsafe { htonl(v) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xsocket_ntohs(v: u16) -> u16 {
        unsafe { ntohs(v) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xsocket_ntohl(v: u32) -> u32 {
        unsafe { ntohl(v) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xsocket_htons(v: u16) -> u16 {
        unsafe { htons(v) }
    }
}

// --- XNet (#51..#73) --------------------------------------------------------------------

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xnet_startup(_params: *const c_void) -> i32 {
        0
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xnet_cleanup() -> i32 {
        0
    }
}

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
    pub unsafe extern "system" fn xnet_register_key(_xnkid: *const c_void, _xnkey: *const c_void) -> i32 {
        0
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xnet_unregister_key(_xnkid: *const c_void) -> i32 {
        0
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xnet_xnaddr_to_inaddr(
        pxna: *const u8,
        pxnkid: *const c_void,
        pina: *mut u32,
    ) -> i32 {
        unsafe { state::register_xnaddr(pxna, pxnkid.cast(), pina) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xnet_inaddr_to_xnaddr(
        ina: u32,
        pxna: *mut u8,
        pxnkid: *mut u8,
    ) -> i32 {
        unsafe { state::lookup_xnaddr(ina, pxna, pxnkid) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xnet_unregister_inaddr(ina: u32) -> i32 {
        state::unregister_inaddr(ina)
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
    pub unsafe extern "system" fn xnet_connect(_ina: u32) -> i32 {
        0
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xnet_get_connect_status(_ina: u32) -> u32 {
        XNET_CONNECT_STATUS_CONNECTED
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xnet_qos_listen(
        _pxnkid: *const c_void,
        _pb: *const u8,
        _cb: u32,
        _bits_per_sec: u32,
        _flags: u32,
    ) -> i32 {
        0
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xnet_create_key(pxnkid: *mut u8, pxnkey: *mut u8) -> i32 {
        unsafe { state::create_key(pxnkid, pxnkey) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xnet_server_to_inaddr(ina: u32, _service_id: u32, pina: *mut u32) -> i32 {
        if !pina.is_null() {
            unsafe { pina.write_unaligned(ina) };
        }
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
        if !out_dns.is_null() {
            unsafe { out_dns.write_unaligned(std::ptr::null_mut()) };
        }
        state::WSAEINVAL
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xnet_dns_release(_dns: *mut c_void) -> i32 {
        0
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
    pub unsafe extern "system" fn xnet_qos_service_lookup(_flags: u32, event: HANDLE, out_qos: *mut *mut c_void) -> i32 {
        unsafe { state::qos_lookup(1, event, out_qos) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xnet_qos_release(qos: *mut c_void) -> i32 {
        state::qos_release(qos)
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xnet_get_title_xnaddr(paddr: *mut u8) -> u32 {
        state::fill_title_xnaddr(paddr)
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xnet_get_ethernet_link_status() -> u32 {
        0x0001 | 0x0002 | 0x0004 // active + 100mbps + full duplex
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

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xnet_set_system_link_port(port_be: u16) -> i32 {
        state::set_system_link_port(u16::from_be(port_be))
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xlive_get_local_online_port() -> u16 {
        state::get_system_link_port()
    }
}

// --- Notify & Overlapped (#651, #652, #1082, #1083) -------------------------------------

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
        if !out_id.is_null() {
            unsafe { out_id.write_unaligned(id) };
        }
        if !out_param.is_null() {
            unsafe { out_param.write_unaligned(param) };
        }
        1
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xnotify_position_ui(_pos: u32) {}
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xget_overlapped_extended_error(ov: *mut c_void) -> u32 {
        unsafe { state::overlapped_extended_error(ov) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xget_overlapped_result(
        ov: *mut c_void,
        result: *mut u32,
        _wait: i32,
    ) -> u32 {
        unsafe { state::overlapped_result(ov, result) }
    }
}

// --- Core XLive (#5000..#5038) -----------------------------------------------------------

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xlive_initialize(_xii: *const c_void) -> i32 {
        state::mark_initialized();
        0
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xlive_input(_p_input: *mut c_void) -> i32 {
        0
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xlive_render() -> i32 {
        state::poll_lan_events();
        0
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xlive_uninitialize() -> i32 {
        0
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xlive_on_create_device(_d3d: *mut c_void, _pp: *mut c_void) -> i32 {
        0
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xlive_on_reset_device(_pp: *mut c_void) -> i32 {
        0
    }
}

#[repr(C)]
struct XhvEngineVtbl {
    add_ref: unsafe extern "system" fn(*mut XhvEngine) -> i32,
    release: unsafe extern "system" fn(*mut XhvEngine) -> i32,
    lock: unsafe extern "system" fn(*mut XhvEngine, u32) -> i32,
    start_local_processing_modes: unsafe extern "system" fn(*mut XhvEngine, u32, *const c_void, u32) -> i32,
    stop_local_processing_modes: unsafe extern "system" fn(*mut XhvEngine, u32, *const c_void, u32) -> i32,
    start_remote_processing_modes: unsafe extern "system" fn(*mut XhvEngine, u64, *const c_void, u32) -> i32,
    stop_remote_processing_modes: unsafe extern "system" fn(*mut XhvEngine, u64, *const c_void, u32) -> i32,
    set_max_decode_packets: unsafe extern "system" fn(*mut XhvEngine, u32) -> i32,
    register_local_talker: unsafe extern "system" fn(*mut XhvEngine, u32) -> i32,
    unregister_local_talker: unsafe extern "system" fn(*mut XhvEngine, u32) -> i32,
    register_remote_talker: unsafe extern "system" fn(*mut XhvEngine, u64, *mut c_void, *mut c_void, *mut c_void) -> i32,
    unregister_remote_talker: unsafe extern "system" fn(*mut XhvEngine, u64) -> i32,
    get_remote_talkers: unsafe extern "system" fn(*mut XhvEngine, *mut u32, *mut u64) -> i32,
    is_local_talking: unsafe extern "system" fn(*mut XhvEngine, u32) -> i32,
    is_remote_talking: unsafe extern "system" fn(*mut XhvEngine, u64) -> i32,
    is_headset_present: unsafe extern "system" fn(*mut XhvEngine, u32) -> i32,
    get_data_ready_flags: unsafe extern "system" fn(*mut XhvEngine) -> u32,
    get_local_chat_data: unsafe extern "system" fn(*mut XhvEngine, u32, *mut u8, *mut u32, *mut u32) -> i32,
    set_playback_priority: unsafe extern "system" fn(*mut XhvEngine, u64, u32, u32) -> i32,
    submit_incoming_chat_data: unsafe extern "system" fn(*mut XhvEngine, u64, *const u8, *mut u32) -> i32,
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

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn xhv_ok_u32(_this: *mut XhvEngine, _a: u32) -> i32 {
        0
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn xhv_ok_local_modes(_this: *mut XhvEngine, _u: u32, _m: *const c_void, _n: u32) -> i32 {
        0
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn xhv_ok_remote_modes(_this: *mut XhvEngine, _x: u64, _m: *const c_void, _n: u32) -> i32 {
        0
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn xhv_ok_reg_remote(
        _this: *mut XhvEngine,
        _x: u64,
        _r1: *mut c_void,
        _r2: *mut c_void,
        _r3: *mut c_void,
    ) -> i32 {
        0
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn xhv_ok_u64(_this: *mut XhvEngine, _x: u64) -> i32 {
        0
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn xhv_get_remote_talkers(_this: *mut XhvEngine, count: *mut u32, _xuids: *mut u64) -> i32 {
        if !count.is_null() {
            unsafe { count.write_unaligned(0) };
        }
        0
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn xhv_false_u32(_this: *mut XhvEngine, _a: u32) -> i32 {
        0
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn xhv_false_u64(_this: *mut XhvEngine, _x: u64) -> i32 {
        0
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn xhv_get_data_ready_flags(_this: *mut XhvEngine) -> u32 {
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
        if !size.is_null() {
            unsafe { size.write_unaligned(0) };
        }
        if !packets.is_null() {
            unsafe { packets.write_unaligned(0) };
        }
        0
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn xhv_set_playback_priority(_this: *mut XhvEngine, _x: u64, _u: u32, _p: u32) -> i32 {
        0
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn xhv_submit_incoming_chat_data(
        _this: *mut XhvEngine,
        _x: u64,
        _data: *const u8,
        _size: *mut u32,
    ) -> i32 {
        0
    }
}

static XHV_VTBL: XhvEngineVtbl = XhvEngineVtbl {
    add_ref: xhv_add_ref,
    release: xhv_release,
    lock: xhv_ok_u32,
    start_local_processing_modes: xhv_ok_local_modes,
    stop_local_processing_modes: xhv_ok_local_modes,
    start_remote_processing_modes: xhv_ok_remote_modes,
    stop_remote_processing_modes: xhv_ok_remote_modes,
    set_max_decode_packets: xhv_ok_u32,
    register_local_talker: xhv_ok_u32,
    unregister_local_talker: xhv_ok_u32,
    register_remote_talker: xhv_ok_reg_remote,
    unregister_remote_talker: xhv_ok_u64,
    get_remote_talkers: xhv_get_remote_talkers,
    is_local_talking: xhv_false_u32,
    is_remote_talking: xhv_false_u64,
    is_headset_present: xhv_false_u32,
    get_data_ready_flags: xhv_get_data_ready_flags,
    get_local_chat_data: xhv_get_local_chat_data,
    set_playback_priority: xhv_set_playback_priority,
    submit_incoming_chat_data: xhv_submit_incoming_chat_data,
};

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xhv_create_engine(
        _params: *const c_void,
        thread: *mut usize,
        engine: *mut *mut c_void,
    ) -> i32 {
        if engine.is_null() {
            return 0x8007_0057u32 as i32; // E_INVALIDARG
        }
        if !thread.is_null() {
            unsafe { thread.write_unaligned(0) };
        }
        let obj = Box::into_raw(Box::new(XhvEngine {
            vtbl: &XHV_VTBL,
            refs: std::sync::atomic::AtomicI32::new(1),
        }));
        unsafe { engine.write_unaligned(obj.cast()) };
        0
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xlive_pbuffer_alloc(size: u32, out_buf: *mut *mut u8) -> u32 {
        unsafe { state::pbuffer_alloc(size, out_buf) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xlive_pbuffer_free(buf: *mut u8) -> u32 {
        state::pbuffer_free(buf)
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xlive_pbuffer_get_bytes(
        buf: *mut u8,
        offset: u32,
        dst: *mut u8,
        size: u32,
    ) -> u32 {
        unsafe { state::pbuffer_get_bytes(buf, offset, dst, size) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xlive_pbuffer_set_bytes(
        buf: *mut u8,
        offset: u32,
        src: *const u8,
        size: u32,
    ) -> u32 {
        unsafe { state::pbuffer_set_bytes(buf, offset, src, size) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xlive_pbuffer_get_byte(buf: *mut u8, offset: u32, out: *mut u8) -> u32 {
        unsafe { state::pbuffer_get_bytes(buf, offset, out, 1) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xlive_pbuffer_set_byte(buf: *mut u8, offset: u32, val: u8) -> u32 {
        unsafe { state::pbuffer_set_bytes(buf, offset, &val, 1) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xlive_pbuffer_get_dword(buf: *mut u8, offset: u32, out: *mut u32) -> u32 {
        unsafe { state::pbuffer_get_bytes(buf, offset, out.cast(), 4) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xlive_pbuffer_set_dword(buf: *mut u8, offset: u32, val: u32) -> u32 {
        let bytes = val.to_le_bytes();
        unsafe { state::pbuffer_set_bytes(buf, offset, bytes.as_ptr(), 4) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xlive_on_destroy_device() -> i32 {
        0
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xlive_verify_arcade_license(_info: *mut c_void, _offset: u32) -> i32 {
        // Store checks stay with the store: never grant licences locally.
        0x8007_0005u32 as i32 // E_ACCESSDENIED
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
    pub unsafe extern "system" fn xlive_signout(ov: *mut c_void) -> i32 {
        unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) as i32 }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xlive_pre_translate_message(_msg: *const c_void) -> i32 {
        0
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
        _ctx: *mut c_void,
    ) -> i32 {
        unsafe { xlive_protect_data(in_buf, in_size, out_buf, out_size, std::ptr::null_mut()) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xlive_create_protected_data_ctx(
        _info: *const c_void,
        out_handle: *mut usize,
    ) -> i32 {
        if !out_handle.is_null() {
            unsafe { out_handle.write_unaligned(0x4746_9001) };
        }
        0
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xlive_query_protected_data_info(
        _handle: usize,
        _info: *mut c_void,
    ) -> i32 {
        0
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xlive_close_protected_data_ctx(_handle: usize) -> i32 {
        0
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xlive_initialize_ex(_xii: *const c_void, _ver: u32) -> i32 {
        state::mark_initialized();
        0
    }
}

// --- UI & Handles (#5208..#5275, #5365) -------------------------------------------------

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xshow_game_invite_ui(
        _user: u32,
        _recipients: *const u64,
        _count: u32,
        _text: *const u16,
    ) -> u32 {
        ERROR_SUCCESS
    }
}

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
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xclose_handle(h: usize) -> i32 {
        state::close_handle(h)
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xshow_gamer_card_ui(_user: u32, _xuid: u64) -> u32 {
        ERROR_SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xcancel_overlapped(_ov: *mut c_void) -> u32 {
        ERROR_SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xenumerate(
        h: usize,
        buf: *mut u8,
        cb_buf: u32,
        count_out: *mut u32,
        ov: *mut c_void,
    ) -> u32 {
        unsafe { state::enumerate(h, buf, cb_buf, count_out, ov) }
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
        if user == 0 {
            XUSER_SIGNIN_STATE_SIGNED_IN_TO_LIVE
        } else {
            0
        }
    }
}

crate::sys::ffi::ffi_fn! {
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
}

crate::sys::ffi::ffi_fn! {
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
}

crate::sys::ffi::ffi_fn! {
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
        if !result.is_null() {
            unsafe { result.write_unaligned(focus) };
        }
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
            let bytes = name.as_bytes();
            let n = bytes.len().min(15);
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), info.add(24), n);
        }
        ERROR_SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xnotify_create_listener(areas: u64) -> usize {
        state::create_listener(areas)
    }
}

crate::sys::ffi::ffi_fn! {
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
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xshow_friends_ui(_user: u32) -> u32 {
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
        if !val.is_null() && cb_val > 0 && cb_val <= 4096 {
            let slice = unsafe { std::slice::from_raw_parts(val.cast::<u8>(), cb_val as usize) };
            state::set_user_property(prop_id, slice);
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xuser_set_context(_user: u32, ctx_id: u32, val: u32) {
        state::set_user_context(ctx_id, val);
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
        if cb_buf.is_null() {
            return ERROR_INVALID_PARAMETER;
        }
        let cap = unsafe { cb_buf.read_unaligned() } as usize;
        if prop.is_null() || cap < 4 {
            unsafe { cb_buf.write_unaligned(XUSER_PROPERTY_SIZE as u32) };
            return ERROR_INSUFFICIENT_BUFFER;
        }
        let prop_id = unsafe { prop.cast::<u32>().read_unaligned() };
        let data = state::get_user_property(prop_id).unwrap_or_default();
        let inline = data.len() <= 8;
        let needed = if inline { XUSER_PROPERTY_SIZE } else { XUSER_PROPERTY_SIZE + data.len() };
        unsafe { cb_buf.write_unaligned(needed as u32) };
        if cap < needed {
            return ERROR_INSUFFICIENT_BUFFER;
        }
        unsafe {
            std::ptr::write_bytes(prop.add(4), 0, needed - 4);
            // XUSER_PROPERTY (24B): +0 dwPropertyId, +8 XUSER_DATA.type, +16 value union.
            let data_type: u8 = ((prop_id >> 28) & 0xF) as u8;
            prop.add(8).write(data_type);
            if inline {
                if !data.is_empty() {
                    std::ptr::copy_nonoverlapping(data.as_ptr(), prop.add(16), data.len());
                }
            } else {
                prop.add(16).cast::<u32>().write_unaligned(data.len() as u32);
                let payload_ptr = prop.add(XUSER_PROPERTY_SIZE);
                prop.add(20).cast::<u32>().write_unaligned(payload_ptr as usize as u32);
                std::ptr::copy_nonoverlapping(data.as_ptr(), payload_ptr, data.len());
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
    pub unsafe extern "system" fn xuser_write_achievements(
        _count: u32,
        _ach: *const c_void,
        ov: *mut c_void,
    ) -> u32 {
        unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
    }
}

crate::sys::ffi::ffi_fn! {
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
}

// --- Online / Friends / Presence / Sessions (#5300..#5345) ------------------------------

crate::sys::ffi::ffi_fn! {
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
        let Some(needed) = (count as usize).checked_mul(4).and_then(|n| n.checked_add(8)) else {
            return ERROR_INVALID_PARAMETER;
        };
        if !results.is_null() && (cb_res as usize) >= needed {
            unsafe { std::ptr::write_bytes(results, 0, needed) };
        }
        unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xstorage_upload_from_memory(
        _user: u32,
        _path: *const u16,
        _size: u32,
        _buf: *const u8,
        ov: *mut c_void,
    ) -> u32 {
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

crate::sys::ffi::ffi_fn! {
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
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xonline_startup() -> u32 {
        state::mark_initialized();
        ERROR_SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xonline_cleanup() -> u32 {
        ERROR_SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xfriends_create_enum(
        _user: u32,
        _start: u32,
        _count: u32,
        cb_buf: *mut u32,
        out_h: *mut usize,
    ) -> u32 {
        state::create_friends_enum(cb_buf, out_h)
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xpresence_initialize(_max_peers: u32) -> u32 {
        ERROR_SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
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
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xinvite_get_accepted_info(_user: u32, info: *mut c_void) -> u32 {
        unsafe { state::invite_get_accepted_info(info.cast()) }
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
        let slice = if !recipients.is_null() && count > 0 {
            unsafe { std::slice::from_raw_parts(recipients, count.min(32) as usize) }
        } else {
            &[]
        };
        let rc = state::invite_send(slice);
        unsafe { state::complete_overlapped(ov, rc, 0) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xpresence_subscribe(_user: u32, _count: u32, _xuids: *const u64) -> u32 {
        ERROR_SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xpresence_unsubscribe(_user: u32, _count: u32, _xuids: *const u64) -> u32 {
        ERROR_SUCCESS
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
        let slice = if !peers.is_null() && c_peers > 0 {
            unsafe { std::slice::from_raw_parts(peers, c_peers.min(100) as usize) }
        } else {
            &[]
        };
        state::create_presence_enum(slice, cb_buf, out_h)
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xsession_write_stats(
        _session: usize,
        _xuid: u64,
        _views: u32,
        _pviews: *const c_void,
        ov: *mut c_void,
    ) -> u32 {
        unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xsession_start(_session: usize, _flags: u32, ov: *mut c_void) -> u32 {
        unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
    }
}

crate::sys::ffi::ffi_fn! {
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
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xsession_search_by_id(
        session_id: u64,
        _user: u32,
        cb_buf: *mut u32,
        results: *mut c_void,
        ov: *mut c_void,
    ) -> u32 {
        unsafe { state::session_search_filtered(Some(session_id), 1, cb_buf, results, ov) }
    }
}

crate::sys::ffi::ffi_fn! {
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
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xsession_modify(
        _session: usize,
        _flags: u32,
        _max_pub: u32,
        _max_priv: u32,
        ov: *mut c_void,
    ) -> u32 {
        unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xonline_get_nat_type() -> u32 {
        XONLINE_NAT_OPEN
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xsession_leave_local(
        _session: usize,
        _count: u32,
        _users: *const u32,
        ov: *mut c_void,
    ) -> u32 {
        unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xsession_join_remote(
        _session: usize,
        _count: u32,
        _xuids: *const u64,
        _privs: *const i32,
        ov: *mut c_void,
    ) -> u32 {
        unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xsession_join_local(
        _session: usize,
        _count: u32,
        _users: *const u32,
        _privs: *const i32,
        ov: *mut c_void,
    ) -> u32 {
        unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
    }
}

crate::sys::ffi::ffi_fn! {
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
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xsession_flush_stats(_session: usize, ov: *mut c_void) -> u32 {
        unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xsession_delete(_session: usize, ov: *mut c_void) -> u32 {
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
    pub unsafe extern "system" fn xsession_end(_session: usize, ov: *mut c_void) -> u32 {
        unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xsession_leave_remote(
        _session: usize,
        _count: u32,
        _xuids: *const u64,
        ov: *mut c_void,
    ) -> u32 {
        unsafe { state::complete_overlapped(ov, ERROR_SUCCESS, 0) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xuser_write_profile_settings(
        _user: u32,
        _count: u32,
        _settings: *const c_void,
        ov: *mut c_void,
    ) -> u32 {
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

crate::sys::ffi::ffi_fn! {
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
}

crate::sys::ffi::ffi_fn! {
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
        if !out_h.is_null() {
            unsafe { out_h.write_unaligned(state::INVALID_HANDLE_VALUE) };
        }
        unsafe { state::complete_overlapped(ov, ERROR_FILE_NOT_FOUND, 0) }
    }
}

crate::sys::ffi::ffi_fn! {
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
}

crate::sys::ffi::ffi_fn! {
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
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xlive_content_create_enum(
        _count: u32,
        _data: *mut c_void,
        cb_buf: *mut u32,
        out_h: *mut usize,
    ) -> u32 {
        state::create_empty_enum(cb_buf, out_h)
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "system" fn xshow_marketplace_ui(
        _user: u32,
        _entry_point: u32,
        _offer_id: u64,
        _categories: u32,
    ) -> u32 {
        ERROR_SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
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
}

crate::sys::ffi::ffi_fn! {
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
}

crate::sys::ffi::ffi_fn! {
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
}

// --- Lookup tables ----------------------------------------------------------------------

pub fn resolve_ordinal(ord: u16) -> Option<usize> {
    let addr = match ord {
        1 => xwsa_startup as *const () as usize,
        2 => xwsa_cleanup as *const () as usize,
        3 => xsocket_create as *const () as usize,
        4 => xsocket_close as *const () as usize,
        5 => xsocket_shutdown as *const () as usize,
        6 => xsocket_ioctl as *const () as usize,
        7 => xsocket_set_sock_opt as *const () as usize,
        8 => xsocket_get_sock_opt as *const () as usize,
        9 => xsocket_get_sock_name as *const () as usize,
        10 => xsocket_get_peer_name as *const () as usize,
        11 => xsocket_bind as *const () as usize,
        12 => xsocket_connect as *const () as usize,
        13 => xsocket_listen as *const () as usize,
        14 => xsocket_accept as *const () as usize,
        15 => xsocket_select as *const () as usize,
        16 => xwsa_get_overlapped_result as *const () as usize,
        17 => xwsa_cancel_overlapped_io as *const () as usize,
        18 => xsocket_recv as *const () as usize,
        19 => xwsa_recv as *const () as usize,
        20 => xsocket_recv_from as *const () as usize,
        21 => xwsa_recv_from as *const () as usize,
        22 => xsocket_send as *const () as usize,
        23 => xwsa_send as *const () as usize,
        24 => xsocket_send_to as *const () as usize,
        25 => xwsa_send_to as *const () as usize,
        26 => xsocket_inet_addr as *const () as usize,
        27 => xsocket_wsa_get_last_error as *const () as usize,
        28 => xwsa_set_last_error as *const () as usize,
        29 => xwsa_create_event as *const () as usize,
        30 => xwsa_close_event as *const () as usize,
        31 => xwsa_set_event as *const () as usize,
        32 => xwsa_reset_event as *const () as usize,
        33 => xwsa_wait_for_multiple_events as *const () as usize,
        34 => xwsa_fd_is_set as *const () as usize,
        35 => xwsa_event_select as *const () as usize,
        37 => xsocket_htonl as *const () as usize,
        38 => xsocket_ntohs as *const () as usize,
        39 => xsocket_ntohl as *const () as usize,
        40 => xsocket_htons as *const () as usize,
        51 => xnet_startup as *const () as usize,
        52 => xnet_cleanup as *const () as usize,
        53 => xnet_random as *const () as usize,
        54 => xnet_create_key as *const () as usize,
        55 => xnet_register_key as *const () as usize,
        56 => xnet_unregister_key as *const () as usize,
        57 => xnet_xnaddr_to_inaddr as *const () as usize,
        58 => xnet_server_to_inaddr as *const () as usize,
        60 => xnet_inaddr_to_xnaddr as *const () as usize,
        62 => xnet_inaddr_to_string as *const () as usize,
        63 => xnet_unregister_inaddr as *const () as usize,
        64 => xnet_xnaddr_to_machine_id as *const () as usize,
        65 => xnet_connect as *const () as usize,
        66 => xnet_get_connect_status as *const () as usize,
        67 => xnet_dns_lookup as *const () as usize,
        68 => xnet_dns_release as *const () as usize,
        69 => xnet_qos_listen as *const () as usize,
        70 => xnet_qos_lookup as *const () as usize,
        71 => xnet_qos_service_lookup as *const () as usize,
        72 => xnet_qos_release as *const () as usize,
        73 => xnet_get_title_xnaddr as *const () as usize,
        75 => xnet_get_ethernet_link_status as *const () as usize,
        83 => xnet_get_system_link_port as *const () as usize,
        84 => xnet_set_system_link_port as *const () as usize,
        651 => xnotify_get_next as *const () as usize,
        652 => xnotify_position_ui as *const () as usize,
        1082 => xget_overlapped_extended_error as *const () as usize,
        1083 => xget_overlapped_result as *const () as usize,
        5000 => xlive_initialize as *const () as usize,
        5001 => xlive_input as *const () as usize,
        5002 => xlive_render as *const () as usize,
        5003 => xlive_uninitialize as *const () as usize,
        5005 => xlive_on_create_device as *const () as usize,
        5006 => xlive_on_destroy_device as *const () as usize,
        5007 => xlive_on_reset_device as *const () as usize,
        5008 => xhv_create_engine as *const () as usize,
        5016 => xlive_pbuffer_alloc as *const () as usize,
        5017 => xlive_pbuffer_free as *const () as usize,
        5018 => xlive_pbuffer_get_byte as *const () as usize,
        5019 => xlive_pbuffer_set_byte as *const () as usize,
        5020 => xlive_pbuffer_get_dword as *const () as usize,
        5021 => xlive_pbuffer_set_dword as *const () as usize,
        5030 => xlive_pre_translate_message as *const () as usize,
        5032 => xlive_verify_arcade_license as *const () as usize,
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
        5258 => xlive_signout as *const () as usize,
        5259 => xlive_signin as *const () as usize,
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
        5288 => xuser_get_property as *const () as usize,
        5289 => xuser_get_context as *const () as usize,
        5292 => xuser_set_context_ex as *const () as usize,
        5293 => xuser_set_property_ex as *const () as usize,
        5294 => xlive_pbuffer_get_bytes as *const () as usize,
        5295 => xlive_pbuffer_set_bytes as *const () as usize,
        5296 => xlive_get_local_online_port as *const () as usize,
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
        5316 => xinvite_send as *const () as usize,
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
        5338 => xpresence_subscribe as *const () as usize,
        5339 => xuser_read_profile_settings_by_xuid as *const () as usize,
        5340 => xpresence_create_enum as *const () as usize,
        5341 => xpresence_unsubscribe as *const () as usize,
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

pub fn resolve_name(name: &str) -> Option<usize> {
    let ord = match name {
        "XWSAStartup" => 1,
        "XWSACleanup" => 2,
        "XSocketCreate" => 3,
        "XSocketClose" => 4,
        "XSocketShutdown" => 5,
        "XSocketIOCTLSocket" => 6,
        "XSocketSetSockOpt" => 7,
        "XSocketGetSockOpt" => 8,
        "XSocketGetSockName" => 9,
        "XSocketGetPeerName" => 10,
        "XSocketBind" => 11,
        "XSocketConnect" => 12,
        "XSocketListen" => 13,
        "XSocketAccept" => 14,
        "XSocketSelect" => 15,
        "XWSAGetOverlappedResult" => 16,
        "XWSACancelOverlappedIO" => 17,
        "XSocketRecv" => 18,
        "XWSARecv" => 19,
        "XSocketRecvFrom" => 20,
        "XWSARecvFrom" => 21,
        "XSocketSend" => 22,
        "XWSASend" => 23,
        "XSocketSendTo" => 24,
        "XWSASendTo" => 25,
        "XSocketInet_Addr" => 26,
        "XSocketWSAGetLastError" => 27,
        "XWSASetLastError" => 28,
        "XWSACreateEvent" => 29,
        "XWSACloseEvent" => 30,
        "XWSASetEvent" => 31,
        "XWSAResetEvent" => 32,
        "XWSAWaitForMultipleEvents" => 33,
        "XWSAFDIsSet" => 34,
        "XWSAEventSelect" => 35,
        "XSocketHTONL" => 37,
        "XSocketNTOHS" => 38,
        "XSocketNTOHL" => 39,
        "XSocketHTONS" => 40,
        "XNetStartup" => 51,
        "XNetCleanup" => 52,
        "XNetRandom" => 53,
        "XNetCreateKey" => 54,
        "XNetRegisterKey" => 55,
        "XNetUnregisterKey" => 56,
        "XNetXnAddrToInAddr" => 57,
        "XNetServerToInAddr" => 58,
        "XNetInAddrToXnAddr" => 60,
        "XNetInAddrToString" => 62,
        "XNetUnregisterInAddr" => 63,
        "XNetXnAddrToMachineId" => 64,
        "XNetConnect" => 65,
        "XNetGetConnectStatus" => 66,
        "XNetDnsLookup" => 67,
        "XNetDnsRelease" => 68,
        "XNetQosListen" => 69,
        "XNetQosLookup" => 70,
        "XNetQosServiceLookup" => 71,
        "XNetQosRelease" => 72,
        "XNetGetTitleXnAddr" => 73,
        "XNetGetEthernetLinkStatus" => 75,
        "XNetGetSystemLinkPort" => 83,
        "XNetSetSystemLinkPort" => 84,
        "XNotifyGetNext" => 651,
        "XNotifyPositionUI" => 652,
        "XGetOverlappedExtendedError" => 1082,
        "XGetOverlappedResult" => 1083,
        "XLiveInitialize" => 5000,
        "XLiveInput" => 5001,
        "XLiveRender" => 5002,
        "XLiveUninitialize" => 5003,
        "XLiveOnCreateDevice" => 5005,
        "XLiveOnDestroyDevice" => 5006,
        "XLiveOnResetDevice" => 5007,
        "XHVCreateEngine" => 5008,
        "XLivePBufferAllocate" => 5016,
        "XLivePBufferFree" => 5017,
        "XLivePBufferGetByte" => 5018,
        "XLivePBufferSetByte" => 5019,
        "XLivePBufferGetDWORD" => 5020,
        "XLivePBufferSetDWORD" => 5021,
        "XLivePreTranslateMessage" => 5030,
        "XLiveVerifyArcadeLicense" => 5032,
        "XLiveProtectData" => 5034,
        "XLiveUnprotectData" => 5035,
        "XLiveCreateProtectedDataContext" => 5036,
        "XLiveQueryProtectedDataInformation" => 5037,
        "XLiveCloseProtectedDataContext" => 5038,
        "XShowGameInviteUI" => 5208,
        "XShowGuideUI" => 5215,
        "XShowKeyboardUI" => 5216,
        "XCloseHandle" => 5251,
        "XShowGamerCardUI" => 5252,
        "XCancelOverlapped" => 5254,
        "XEnumerate" => 5256,
        "XLiveSignout" => 5258,
        "XLiveSignin" => 5259,
        "XShowSigninUI" => 5260,
        "XUserGetXUID" => 5261,
        "XUserGetSigninState" => 5262,
        "XUserGetName" => 5263,
        "XUserAreUsersFriends" => 5264,
        "XUserCheckPrivilege" => 5265,
        "XShowMessageBoxUI" => 5266,
        "XUserGetSigninInfo" => 5267,
        "XNotifyCreateListener" => 5270,
        "XUserReadGamerPictureByKey" => 5273,
        "XShowFriendsUI" => 5275,
        "XUserSetProperty" => 5276,
        "XUserSetContext" => 5277,
        "XUserWriteAchievements" => 5278,
        "XUserCreateAchievementEnumerator" => 5280,
        "XUserReadStats" => 5281,
        "XUserReadGamerPicture" => 5282,
        "XUserGetProperty" => 5288,
        "XUserGetContext" => 5289,
        "XUserSetContextEx" => 5292,
        "XUserSetPropertyEx" => 5293,
        "XLivePBufferGetByteArray" => 5294,
        "XLivePBufferSetByteArray" => 5295,
        "XLiveGetLocalOnlinePort" => 5296,
        "XLiveInitializeEx" => 5297,
        "XSessionCreate" => 5300,
        "XStringVerify" => 5303,
        "XStorageUploadFromMemory" => 5305,
        "XStorageEnumerate" => 5306,
        "XStorageBuildServerPathByXuid" => 5309,
        "XOnlineStartup" => 5310,
        "XOnlineCleanup" => 5311,
        "XFriendsCreateEnumerator" => 5312,
        "XPresenceInitialize" => 5313,
        "XUserMuteListQuery" => 5314,
        "XInviteGetAcceptedInfo" => 5315,
        "XInviteSend" => 5316,
        "XSessionWriteStats" => 5317,
        "XSessionStart" => 5318,
        "XSessionSearchEx" => 5319,
        "XSessionSearchByID" => 5320,
        "XSessionSearch" => 5321,
        "XSessionModify" => 5322,
        "XOnlineGetNatType" => 5324,
        "XSessionLeaveLocal" => 5325,
        "XSessionJoinRemote" => 5326,
        "XSessionJoinLocal" => 5327,
        "XSessionGetDetails" => 5328,
        "XSessionFlushStats" => 5329,
        "XSessionDelete" => 5330,
        "XUserReadProfileSettings" => 5331,
        "XSessionEnd" => 5332,
        "XSessionLeaveRemote" => 5336,
        "XUserWriteProfileSettings" => 5337,
        "XPresenceSubscribe" => 5338,
        "XUserReadProfileSettingsByXuid" => 5339,
        "XPresenceCreateEnumerator" => 5340,
        "XPresenceUnsubscribe" => 5341,
        "XStorageBuildServerPath" => 5344,
        "XStorageDownloadToMemory" => 5345,
        "XLiveContentCreateAccessHandle" => 5350,
        "XLiveContentGetPath" => 5355,
        "XLiveContentGetDisplayName" => 5356,
        "XLiveContentCreateEnumerator" => 5360,
        "XShowMarketplaceUI" => 5365,
        "XMarketplaceCreateOfferEnumerator" => 5372,
        "XMarketplaceGetDownloadStatus" => 5374,
        "XMarketplaceCreateOfferEnumeratorByOffering" => 5376,
        _ => return None,
    };
    resolve_ordinal(ord)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xhv_engine_vtable_and_refcount() {
        assert_eq!(std::mem::size_of::<XhvEngineVtbl>(), 20 * std::mem::size_of::<usize>());
        assert_eq!(unsafe { xhv_create_engine(std::ptr::null(), std::ptr::null_mut(), std::ptr::null_mut()) }, 0x8007_0057u32 as i32);

        let mut thread = 0xDEADusize;
        let mut raw: *mut c_void = std::ptr::null_mut();
        assert_eq!(unsafe { xhv_create_engine(std::ptr::null(), &mut thread, &mut raw) }, 0);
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
            assert_eq!((vtbl.get_remote_talkers)(eng, &mut count, std::ptr::null_mut()), 0);
            assert_eq!(count, 0);
            let (mut sz, mut pkts) = (16u32, 3u32);
            assert_eq!((vtbl.get_local_chat_data)(eng, 0, std::ptr::null_mut(), &mut sz, &mut pkts), 0);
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
}
