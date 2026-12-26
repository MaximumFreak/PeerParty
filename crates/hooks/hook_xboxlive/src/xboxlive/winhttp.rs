//! The same trace as curl/ (XCurl) for games whose libHttpClient runs on WinHTTP directly
//! (games that ship no XCurl.dll), also only with `PEERPARTY_HTTP_TRACE=1` (or
//! `PEERPARTY_XBL_TRACE=1`).
//! `WinHttpConnect` names the host and `WinHttpOpenRequest` the verb and path; each
//! `*.xboxlive.com` request is logged with its request body (`WinHttpSendRequest`'s
//! optional data, then any `WinHttpWriteData`, up to 4 KB) and may name the player
//! making it. Responses aren't logged (WinHTTP hands them over asynchronously). When
//! XCurl.dll is traced (it runs on WinHTTP too), curl/ logs instead.
//!
//! Nothing a request does is changed.

use peerparty_core::sync::traced::Mutex;
use std::collections::{HashMap, VecDeque};

use crate::sys::detour::DetourSlot;
use crate::sys::win::LastErrorGuard;

use crate::log;
use crate::sys::pe::Export;

type Connect = unsafe extern "system" fn(usize, *const u16, u16, u32) -> usize;
type OpenRequest = unsafe extern "system" fn(
    usize,
    *const u16,
    *const u16,
    *const u16,
    *const u16,
    usize,
    u32,
) -> usize;
type SendRequest =
    unsafe extern "system" fn(usize, *const u16, u32, *const u8, u32, u32, usize) -> i32;
type WriteData = unsafe extern "system" fn(usize, *const u8, u32, *mut u32) -> i32;

static CONNECT: DetourSlot<Connect> = DetourSlot::new();
static OPEN: DetourSlot<OpenRequest> = DetourSlot::new();
static SEND: DetourSlot<SendRequest> = DetourSlot::new();
static WRITE: DetourSlot<WriteData> = DetourSlot::new();

const BODY_MAX: usize = 4096;
/// Handles remembered at most; WinHTTP's are never reused while open, and old ones are
/// simply forgotten.
const KEEP: usize = 4096;

#[derive(Default)]
struct Handles {
    /// Connection -> host, for Xbox Live hosts only.
    hosts: HashMap<usize, String>,
    /// FIFO insertion order for `hosts` eviction at `KEEP`.
    hosts_order: VecDeque<usize>,
    /// Request -> "VERB https://host/path".
    requests: HashMap<usize, String>,
    /// FIFO insertion order for `requests` eviction at `KEEP`.
    requests_order: VecDeque<usize>,
}

/// Per-instance WinHTTP connection/request trace handle registry.
pub(crate) struct WinHttpState {
    handles: Mutex<Handles>,
}

impl WinHttpState {
    pub(crate) fn new() -> Self {
        Self {
            handles: Mutex::new("xboxlive.winhttp.h", Handles::default()),
        }
    }

    pub(crate) fn note_host(&self, conn: usize, host: Option<String>) {
        let mut s = super::lock_sdk(&self.handles, "xboxlive.winhttp.h");
        if let Some(host) = host {
            if s.hosts.contains_key(&conn) {
                s.hosts_order.retain(|&k| k != conn);
            } else {
                while s.hosts.len() >= KEEP {
                    let Some(oldest) = s.hosts_order.pop_front() else {
                        break;
                    };
                    s.hosts.remove(&oldest);
                }
            }
            s.hosts.insert(conn, host);
            s.hosts_order.push_back(conn);
        } else if s.hosts.remove(&conn).is_some() {
            s.hosts_order.retain(|&k| k != conn);
        }
    }

    #[cfg(test)]
    pub(crate) fn host_for(&self, conn: usize) -> Option<String> {
        super::lock_sdk(&self.handles, "xboxlive.winhttp.h")
            .hosts
            .get(&conn)
            .cloned()
    }

    fn host_or_clear_request(&self, conn: usize, req: usize) -> Option<String> {
        let mut s = super::lock_sdk(&self.handles, "xboxlive.winhttp.h");
        match s.hosts.get(&conn).cloned() {
            Some(host) => Some(host),
            None => {
                if s.requests.remove(&req).is_some() {
                    s.requests_order.retain(|&k| k != req);
                }
                None
            }
        }
    }

    fn remove_request(&self, req: usize) {
        let mut s = super::lock_sdk(&self.handles, "xboxlive.winhttp.h");
        if s.requests.remove(&req).is_some() {
            s.requests_order.retain(|&k| k != req);
        }
    }

    fn note_request(&self, req: usize, call: String) {
        let mut s = super::lock_sdk(&self.handles, "xboxlive.winhttp.h");
        if s.requests.contains_key(&req) {
            s.requests_order.retain(|&k| k != req);
        } else {
            while s.requests.len() >= KEEP {
                let Some(oldest) = s.requests_order.pop_front() else {
                    break;
                };
                s.requests.remove(&oldest);
            }
        }
        s.requests.insert(req, call);
        s.requests_order.push_back(req);
    }

    fn request_call(&self, req: usize) -> Option<String> {
        super::lock_sdk(&self.handles, "xboxlive.winhttp.h")
            .requests
            .get(&req)
            .cloned()
    }
}

fn wstr(p: *const u16) -> String {
    if p.is_null() {
        String::new()
    } else {
        crate::sys::read::wstr(p as usize).unwrap_or_default()
    }
}

/// winhttp.dll loaded (watch.rs). The number of functions hooked.
pub fn attach(exports: &[Export]) -> usize {
    let find = |name: &str| exports.iter().find(|e| e.name == name).map(|e| e.addr);
    let mut n = 0;
    if let Some(a) = find("WinHttpConnect") {
        n += usize::from(arm(
            &CONNECT,
            // SAFETY: Export address from `winhttp.dll` matches the `Connect` ABI signature.
            unsafe { std::mem::transmute::<*const (), Connect>(a) },
            connect as Connect,
            "WinHttpConnect",
        ));
    }
    if let Some(a) = find("WinHttpOpenRequest") {
        n += usize::from(arm(
            &OPEN,
            // SAFETY: Export address from `winhttp.dll` matches the `OpenRequest` ABI signature.
            unsafe { std::mem::transmute::<*const (), OpenRequest>(a) },
            open as OpenRequest,
            "WinHttpOpenRequest",
        ));
    }
    if crate::curl::trace() {
        if let Some(a) = find("WinHttpSendRequest") {
            n += usize::from(arm(
                &SEND,
                // SAFETY: Export address from `winhttp.dll` matches the `SendRequest` ABI signature.
                unsafe { std::mem::transmute::<*const (), SendRequest>(a) },
                send as SendRequest,
                "WinHttpSendRequest",
            ));
        }
        if let Some(a) = find("WinHttpWriteData") {
            n += usize::from(arm(
                &WRITE,
                // SAFETY: Export address from `winhttp.dll` matches the `WriteData` ABI signature.
                unsafe { std::mem::transmute::<*const (), WriteData>(a) },
                write as WriteData,
                "WinHttpWriteData",
            ));
        }
    }
    n
}

fn arm<T>(slot: &DetourSlot<T>, target: T, detour: T, label: &str) -> bool
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    slot.arm(target, detour, "xboxlive", label)
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn connect(session: usize, server: *const u16, port: u16, reserved: u32) -> usize {
        // SAFETY: Forwarding arguments verbatim to the original `WinHttpConnect`.
        let h = CONNECT.call_or(0, |orig| unsafe { orig.call(session, server, port, reserved) });
        if h != 0 {
            let _err = LastErrorGuard::new();
            let host = wstr(server).trim_end_matches('.').to_ascii_lowercase();
            let is_xbl = host.ends_with(".xboxlive.com");
            let is_service = crate::curl::trace() && crate::net::is_service_host(&host);
            super::state()
                .winhttp
                .note_host(h, (is_xbl || is_service).then_some(host));
        }
        h
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn open(
        connection: usize,
        verb: *const u16,
        object: *const u16,
        version: *const u16,
        referrer: *const u16,
        accept: usize,
        flags: u32,
    ) -> usize {
        // SAFETY: Forwarding arguments verbatim to the original `WinHttpOpenRequest`.
        let h = OPEN.call_or(0, |orig| unsafe {
            orig.call(connection, verb, object, version, referrer, accept, flags)
        });
        if h == 0 {
            return 0;
        }
        let _err = LastErrorGuard::new();
        let Some(host) = super::state().winhttp.host_or_clear_request(connection, h) else {
            return h;
        };
        let verb = Some(wstr(verb)).filter(|v| !v.is_empty()).unwrap_or_else(|| "GET".into()).to_ascii_uppercase();
        let path = Some(wstr(object)).filter(|p| !p.is_empty()).unwrap_or_else(|| "/".into());
        let is_xbl = host.ends_with(".xboxlive.com");
        if is_xbl && let Some(x) = super::own_xuid_for(&verb, &host, &path) {
            super::learn(x);
        }
        if is_xbl && crate::curl::xcurl_traced() {
            super::state().winhttp.remove_request(h);
            return h;
        }
        if crate::curl::trace() {
            super::state()
                .winhttp
                .note_request(h, format!("{verb} https://{host}{path}"));
        } else {
            let shape = super::shape(&path);
            crate::log::throttled_key(("xbl-winhttp", &verb, &host, &shape), 2, |n| {
                log!("xbl-winhttp {verb} https://{host}{shape} n={n}");
            });
        }
        h
    }
}

fn trace_body(request: usize, data: *const u8, len: u32, what: &str) {
    let Some(call) = super::state().winhttp.request_call(request) else {
        return;
    };
    let len = (len as usize).min(BODY_MAX);
    let body = if data.is_null() || len == 0 || !crate::sys::read::readable(data as usize, len) {
        String::new()
    } else {
        // SAFETY: `data` is non-null and verified readable for `len` bytes (`<= BODY_MAX`).
        unsafe { crate::sys::ffi::bounded_bytes(data, len, BODY_MAX) }
            .map(|b| String::from_utf8_lossy(b).replace(['\r', '\n'], " "))
            .unwrap_or_default()
    };
    log!("xbl-trace {call} {what} {body}");
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn send(
        request: usize,
        headers: *const u16,
        headers_len: u32,
        optional: *const u8,
        optional_len: u32,
        total: u32,
        context: usize,
    ) -> i32 {
        {
            let _err = LastErrorGuard::new();
            trace_body(request, optional, optional_len, "sent");
        }
        // SAFETY: Forwarding arguments verbatim to the original `WinHttpSendRequest`.
        SEND.call_or(0, |orig| unsafe {
            orig.call(request, headers, headers_len, optional, optional_len, total, context)
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn write(request: usize, data: *const u8, len: u32, written: *mut u32) -> i32 {
        {
            let _err = LastErrorGuard::new();
            trace_body(request, data, len, "sent more");
        }
        // SAFETY: Forwarding arguments verbatim to the original `WinHttpWriteData`.
        WRITE.call_or(0, |orig| unsafe {
            orig.call(request, data, len, written)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn note_host_evicts_oldest_fifo_instead_of_clearing() {
        let state = WinHttpState::new();
        for i in 0..KEEP {
            state.note_host(i + 1, Some(format!("h{i}.xboxlive.com")));
        }
        assert_eq!(state.host_for(1).as_deref(), Some("h0.xboxlive.com"));
        // Inserting one more evicts only handle 1, keeping handle 2..=KEEP.
        state.note_host(KEEP + 1, Some("new.xboxlive.com".into()));
        assert_eq!(state.host_for(1), None);
        assert_eq!(state.host_for(2).as_deref(), Some("h1.xboxlive.com"));
        assert_eq!(
            state.host_for(KEEP + 1).as_deref(),
            Some("new.xboxlive.com")
        );
    }

    #[test]
    fn note_host_refresh_moves_handle_to_back() {
        let state = WinHttpState::new();
        for i in 0..KEEP {
            state.note_host(i + 1, Some(format!("h{i}.xboxlive.com")));
        }
        state.note_host(1, Some("refreshed.xboxlive.com".into()));
        state.note_host(KEEP + 1, Some("new.xboxlive.com".into()));
        assert_eq!(state.host_for(1).as_deref(), Some("refreshed.xboxlive.com"));
        assert_eq!(state.host_for(2), None);
    }
}
