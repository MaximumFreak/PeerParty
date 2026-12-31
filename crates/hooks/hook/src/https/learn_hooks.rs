//! Layer 1 pre-DNS HTTP API detours (`WinHTTP` and `WinINet`) for self-hosted BaaS auto-discovery.

use std::collections::{HashMap, VecDeque};
use std::sync::LazyLock;

use peerparty_core::sync::traced::Mutex;

use super::{STATE, inspect_host_and_target};
use crate::sys::detour::DetourSlot;
use crate::sys::pe::Export;
use crate::sys::read;
use crate::sys::win::LastErrorGuard;

const MAX_HANDLES: usize = 4096;

pub(super) type HandleHosts = (HashMap<usize, String>, VecDeque<usize>);

type WinHttpConnectFn = unsafe extern "system" fn(usize, *const u16, u16, u32) -> usize;
type WinHttpOpenRequestFn = unsafe extern "system" fn(
    usize,
    *const u16,
    *const u16,
    *const u16,
    *const u16,
    usize,
    u32,
) -> usize;

type InternetConnectAFn = unsafe extern "system" fn(
    usize,
    *const i8,
    u16,
    *const i8,
    *const i8,
    u32,
    u32,
    usize,
) -> usize;
type InternetConnectWFn = unsafe extern "system" fn(
    usize,
    *const u16,
    u16,
    *const u16,
    *const u16,
    u32,
    u32,
    usize,
) -> usize;
type HttpOpenRequestAFn = unsafe extern "system" fn(
    usize,
    *const i8,
    *const i8,
    *const i8,
    *const i8,
    *const *const i8,
    u32,
    usize,
) -> usize;
type HttpOpenRequestWFn = unsafe extern "system" fn(
    usize,
    *const u16,
    *const u16,
    *const u16,
    *const u16,
    *const *const u16,
    u32,
    usize,
) -> usize;

static WINHTTP_CONNECT: DetourSlot<WinHttpConnectFn> = DetourSlot::new();
static WINHTTP_OPEN: DetourSlot<WinHttpOpenRequestFn> = DetourSlot::new();
static WININET_CONNECT_A: DetourSlot<InternetConnectAFn> = DetourSlot::new();
static WININET_CONNECT_W: DetourSlot<InternetConnectWFn> = DetourSlot::new();
static WININET_OPEN_A: DetourSlot<HttpOpenRequestAFn> = DetourSlot::new();
static WININET_OPEN_W: DetourSlot<HttpOpenRequestWFn> = DetourSlot::new();

fn record_handle_host(map: &LazyLock<Mutex<HandleHosts>>, handle: usize, host: String) {
    if handle == 0 || host.is_empty() {
        return;
    }
    let mut m = crate::sys::lock(map);
    let (hosts, order) = &mut *m;
    crate::util::baas::bounded_fifo_insert(hosts, order, handle, host, MAX_HANDLES, true);
}

fn lookup_handle_host(map: &LazyLock<Mutex<HandleHosts>>, handle: usize) -> Option<String> {
    if handle == 0 {
        return None;
    }
    crate::sys::lock(map).0.get(&handle).cloned()
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_winhttp_connect(
        session: usize,
        server: *const u16,
        port: u16,
        reserved: u32,
    ) -> usize {
        // SAFETY: `orig` is the real `WinHttpConnect` detour target; forwards caller arguments verbatim.
        let h = WINHTTP_CONNECT.call_or(0, |orig| unsafe {
            orig.call(session, server, port, reserved)
        });
        if h != 0 && !server.is_null() {
            let _err = LastErrorGuard::new();
            if let Some(host) = read::wstr(server as usize) {
                record_handle_host(&STATE.winhttp_hosts, h, host);
            }
        }
        h
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_winhttp_open(
        connection: usize,
        verb: *const u16,
        object: *const u16,
        version: *const u16,
        referrer: *const u16,
        accept: usize,
        flags: u32,
    ) -> usize {
        if connection != 0 && !object.is_null() {
            let _err = LastErrorGuard::new();
            if let Some(host) = lookup_handle_host(&STATE.winhttp_hosts, connection)
                && let Some(path) = read::wstr(object as usize)
            {
                inspect_host_and_target(&host, &path, "winhttp");
            }
        }
        // SAFETY: `orig` is the real `WinHttpOpenRequest` detour target; forwards caller arguments verbatim.
        WINHTTP_OPEN.call_or(0, |orig| unsafe {
            orig.call(connection, verb, object, version, referrer, accept, flags)
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_wininet_connect_a(
        internet: usize,
        server: *const i8,
        port: u16,
        user: *const i8,
        pass: *const i8,
        service: u32,
        flags: u32,
        context: usize,
    ) -> usize {
        // SAFETY: `orig` is the real `InternetConnectA` detour target; forwards caller arguments verbatim.
        let h = WININET_CONNECT_A.call_or(0, |orig| unsafe {
            orig.call(internet, server, port, user, pass, service, flags, context)
        });
        if h != 0 && !server.is_null() {
            let _err = LastErrorGuard::new();
            if let Some(host) = read::cstr(server as usize) {
                record_handle_host(&STATE.wininet_hosts, h, host);
            }
        }
        h
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_wininet_connect_w(
        internet: usize,
        server: *const u16,
        port: u16,
        user: *const u16,
        pass: *const u16,
        service: u32,
        flags: u32,
        context: usize,
    ) -> usize {
        // SAFETY: `orig` is the real `InternetConnectW` detour target; forwards caller arguments verbatim.
        let h = WININET_CONNECT_W.call_or(0, |orig| unsafe {
            orig.call(internet, server, port, user, pass, service, flags, context)
        });
        if h != 0 && !server.is_null() {
            let _err = LastErrorGuard::new();
            if let Some(host) = read::wstr(server as usize) {
                record_handle_host(&STATE.wininet_hosts, h, host);
            }
        }
        h
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_wininet_open_a(
        connect: usize,
        verb: *const i8,
        object: *const i8,
        version: *const i8,
        referrer: *const i8,
        accept: *const *const i8,
        flags: u32,
        context: usize,
    ) -> usize {
        if connect != 0 && !object.is_null() {
            let _err = LastErrorGuard::new();
            if let Some(host) = lookup_handle_host(&STATE.wininet_hosts, connect)
                && let Some(path) = read::cstr(object as usize)
            {
                inspect_host_and_target(&host, &path, "wininet");
            }
        }
        // SAFETY: `orig` is the real `HttpOpenRequestA` detour target; forwards caller arguments verbatim.
        WININET_OPEN_A.call_or(0, |orig| unsafe {
            orig.call(connect, verb, object, version, referrer, accept, flags, context)
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_wininet_open_w(
        connect: usize,
        verb: *const u16,
        object: *const u16,
        version: *const u16,
        referrer: *const u16,
        accept: *const *const u16,
        flags: u32,
        context: usize,
    ) -> usize {
        if connect != 0 && !object.is_null() {
            let _err = LastErrorGuard::new();
            if let Some(host) = lookup_handle_host(&STATE.wininet_hosts, connect)
                && let Some(path) = read::wstr(object as usize)
            {
                inspect_host_and_target(&host, &path, "wininet");
            }
        }
        // SAFETY: `orig` is the real `HttpOpenRequestW` detour target; forwards caller arguments verbatim.
        WININET_OPEN_W.call_or(0, |orig| unsafe {
            orig.call(connect, verb, object, version, referrer, accept, flags, context)
        })
    }
}

fn attach_export<T>(
    slot: &DetourSlot<T>,
    detour: T,
    exports: &[Export],
    name: &'static str,
) -> usize
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    if slot.is_armed() {
        return 0;
    }
    let Some(e) = exports.iter().find(|e| e.name == name) else {
        return 0;
    };
    // SAFETY: `e.addr` is the resolved WinHTTP export `name` matching signature `T`.
    usize::from(unsafe { slot.arm_at(e.addr as usize, detour, "https-learn", name) })
}

/// Hooks `WinHttpConnect` + `WinHttpOpenRequest` in `winhttp.dll` for pre-DNS host learning.
pub fn attach_winhttp(exports: &[Export]) -> usize {
    let mut n = 0;
    n += attach_export(
        &WINHTTP_CONNECT,
        detour_winhttp_connect,
        exports,
        "WinHttpConnect",
    );
    n += attach_export(
        &WINHTTP_OPEN,
        detour_winhttp_open,
        exports,
        "WinHttpOpenRequest",
    );
    n
}

/// Hooks `InternetConnectA/W` + `HttpOpenRequestA/W` in `wininet.dll` for pre-DNS host learning.
pub fn attach_wininet(exports: &[Export]) -> usize {
    let mut n = 0;
    n += attach_export(
        &WININET_CONNECT_A,
        detour_wininet_connect_a,
        exports,
        "InternetConnectA",
    );
    n += attach_export(
        &WININET_CONNECT_W,
        detour_wininet_connect_w,
        exports,
        "InternetConnectW",
    );
    n += attach_export(
        &WININET_OPEN_A,
        detour_wininet_open_a,
        exports,
        "HttpOpenRequestA",
    );
    n += attach_export(
        &WININET_OPEN_W,
        detour_wininet_open_w,
        exports,
        "HttpOpenRequestW",
    );
    n
}
