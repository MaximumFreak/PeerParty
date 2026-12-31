//! Native Normcore client plugin hooks (`MatcherCreate` + `Client*` C ABI).
//!
//! 1. `MatcherCreate(const char *url)`: rewrites `wss://` to `ws://` strictly for hosts
//!    redirected to PeerParty's local loopback Matcher server, bypassing BoringSSL's
//!    hardcoded root CA bundle without weakening TLS for external hosts.
//! 2. `Client*`: backs Normcore's native room client (`ClientCreate`, `ClientStartConnection`,
//!    `ClientConnect`, `ClientGetStateEvent`, `ClientSendPersistenceMessage`,
//!    `ClientReceiveIncomingPersistenceMessage*`, `ClientSendRPCMessage`,
//!    `ClientReceiveIncomingRPCMessage*`, etc.) directly with PeerParty's LAN transport
//!    (`normcore::client`), eliminating the dependency on Normcore's cloud WebRTC room servers.

use std::ffi::{CString, c_char, c_void};

const MAX_CLIENT_MSG_LEN: usize = 2 * 1024 * 1024;

#[cfg(windows)]
use windows_sys::Win32::System::Com::CoTaskMemAlloc;

use crate::config::HookConfig;
use crate::sys::detour::DetourSlot;
use crate::sys::pe::Export;

use super::client;

#[repr(C)]
pub struct ClientStateEventBridged {
    pub event_code: i32,
    pub message: *mut c_char,
    pub internals: *mut c_char,
}

#[repr(C)]
pub struct PersistenceMessageEvent {
    pub client_id: i32,
    pub message_length: usize,
    pub reliable: u8,
}

#[repr(C)]
pub struct RpcMessageEvent {
    pub client_id: i32,
    pub message_length: usize,
    pub reliable: u8,
}

#[repr(C)]
pub struct ConnectionStatisticsBridged {
    pub stats_ready: u32,
    pub connection_ping: f32,
    pub connection_sent_packets: i64,
    pub connection_received_packets: i64,
    pub channel_sent_bytes: i64,
    pub channel_sent_messages: i64,
    pub channel_send_rate: f32,
    pub channel_received_bytes: i64,
    pub channel_received_messages: i64,
    pub channel_receive_rate: f32,
    pub channel_receive_jitter: f32,
}

type MatcherCreateFn = unsafe extern "C" fn(*const c_char) -> *mut c_void;
type ClientBoolNoArgFn = unsafe extern "C" fn() -> u8;
type ClientCreateFn = unsafe extern "C" fn() -> *mut c_void;
type ClientVoidFn = unsafe extern "C" fn(*mut c_void);
type ClientStartConnFn = unsafe extern "C" fn(*mut c_void) -> *mut c_char;
type ClientConnectFn = unsafe extern "C" fn(*mut c_void, *const c_char);
type ClientSetBoolFn = unsafe extern "C" fn(*mut c_void, u8);
type ClientSetBoolRetFn = unsafe extern "C" fn(*mut c_void, u8) -> u8;
type ClientGetStateEventFn = unsafe extern "C" fn(*mut c_void, *mut ClientStateEventBridged) -> u8;
type ClientGetClientIdFn = unsafe extern "C" fn(*mut c_void) -> i32;
type ClientGetRoomTimeFn = unsafe extern "C" fn(*mut c_void) -> f64;
type ClientGetPingFn = unsafe extern "C" fn(*mut c_void) -> f32;
type ClientGetStatsFn = unsafe extern "C" fn(*mut c_void, *mut ConnectionStatisticsBridged, i32);
type ClientSendMsgFn = unsafe extern "C" fn(*mut c_void, *const u8, i32, u8) -> u8;
type ClientRecvPersistenceFn =
    unsafe extern "C" fn(*mut c_void, *mut PersistenceMessageEvent) -> u8;
type ClientRecvRpcFn = unsafe extern "C" fn(*mut c_void, *mut RpcMessageEvent) -> u8;
type ClientRecvDataFn = unsafe extern "C" fn(*mut c_void, *mut u8, i32) -> u8;
type ClientRecvOutPtrFn = unsafe extern "C" fn(*mut c_void, *mut c_void) -> u8;

static MATCHER_CREATE: DetourSlot<MatcherCreateFn> = DetourSlot::new();
static CLIENT_SETUP_STACK: DetourSlot<ClientBoolNoArgFn> = DetourSlot::new();
static CLIENT_TEARDOWN_STACK: DetourSlot<ClientBoolNoArgFn> = DetourSlot::new();
static CLIENT_CREATE: DetourSlot<ClientCreateFn> = DetourSlot::new();
static CLIENT_DELETE: DetourSlot<ClientVoidFn> = DetourSlot::new();
static CLIENT_START_CONN: DetourSlot<ClientStartConnFn> = DetourSlot::new();
static CLIENT_CONNECT: DetourSlot<ClientConnectFn> = DetourSlot::new();
static CLIENT_DISCONNECT: DetourSlot<ClientVoidFn> = DetourSlot::new();
static CLIENT_SET_AUTO_DISC: DetourSlot<ClientSetBoolFn> = DetourSlot::new();
static CLIENT_BUMP_AUTO_DISC: DetourSlot<ClientVoidFn> = DetourSlot::new();
static CLIENT_GET_STATE: DetourSlot<ClientGetStateEventFn> = DetourSlot::new();
static CLIENT_GET_ID: DetourSlot<ClientGetClientIdFn> = DetourSlot::new();
static CLIENT_GET_TIME: DetourSlot<ClientGetRoomTimeFn> = DetourSlot::new();
static CLIENT_GET_PING: DetourSlot<ClientGetPingFn> = DetourSlot::new();
static CLIENT_GET_STATS: DetourSlot<ClientGetStatsFn> = DetourSlot::new();
static CLIENT_SEND_PERSIST: DetourSlot<ClientSendMsgFn> = DetourSlot::new();
static CLIENT_RECV_PERSIST: DetourSlot<ClientRecvPersistenceFn> = DetourSlot::new();
static CLIENT_RECV_PERSIST_DATA: DetourSlot<ClientRecvDataFn> = DetourSlot::new();
static CLIENT_SEND_RPC: DetourSlot<ClientSendMsgFn> = DetourSlot::new();
static CLIENT_RECV_RPC: DetourSlot<ClientRecvRpcFn> = DetourSlot::new();
static CLIENT_RECV_RPC_DATA: DetourSlot<ClientRecvDataFn> = DetourSlot::new();
static CLIENT_RECV_AUDIO: DetourSlot<ClientRecvOutPtrFn> = DetourSlot::new();
static CLIENT_SET_PROFILING: DetourSlot<ClientSetBoolRetFn> = DetourSlot::new();
static CLIENT_GET_PROFILING: DetourSlot<ClientRecvOutPtrFn> = DetourSlot::new();

/// Allocates a NUL-terminated UTF-8/ASCII string via `CoTaskMemAlloc` to match
/// `RealtimeClient.dll`'s `[MarshalAs(UnmanagedType.LPStr)]` P/Invoke contract.
#[cfg(windows)]
fn alloc_com_str(s: &str) -> *mut c_char {
    let bytes = s.as_bytes();
    let len = bytes.len();
    // SAFETY: `CoTaskMemAlloc` takes a byte count and returns a newly allocated block or null.
    let ptr = unsafe { CoTaskMemAlloc(len + 1) } as *mut u8;
    if ptr.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: `ptr` is non-null and uniquely allocated for `len + 1` bytes; `bytes` does not overlap.
    unsafe {
        if len > 0 {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, len);
        }
        *ptr.add(len) = 0;
    }
    ptr as *mut c_char
}

#[cfg(not(windows))]
fn alloc_com_str(_s: &str) -> *mut c_char {
    std::ptr::null_mut()
}

/// Rewrites `wss://<host>...` to `ws://<host>...` when `<host>` is a Normcore Matcher
/// host handled by PeerParty's local stand-in. Strips an explicit `:443` port so plain
/// `ws://` connects to PeerParty's cleartext port-80 listener rather than the TLS-only
/// port-443 listener. Returns `None` for already-cleartext URLs or any host outside
/// Normcore's configured host set.
pub(crate) fn rewrite_matcher_url(url: &str) -> Option<String> {
    let trimmed = url.trim();
    if !trimmed
        .as_bytes()
        .get(..6)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"wss://"))
    {
        return None;
    }
    let rest = &trimmed[6..];
    let (authority, tail) = match rest.find(['/', '?', '#']) {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    let (userinfo_prefix, host_port) = match authority.rsplit_once('@') {
        Some((user, hp)) => (&authority[..user.len() + 1], hp),
        None => ("", authority),
    };
    if !super::config::is_host(host_port) {
        return None;
    }
    let rewritten_host_port = host_port.strip_suffix(":443").unwrap_or(host_port);
    Some(format!("ws://{userinfo_prefix}{rewritten_host_port}{tail}"))
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn detour_matcher_create(url: *const c_char) -> *mut c_void {
        let c_new = if !url.is_null() {
            crate::sys::read::utf8(url as usize, 4096)
                .and_then(|s| rewrite_matcher_url(&s).map(|r| (s, r)))
                .and_then(|(orig_url, new_url)| {
                    CString::new(new_url.as_str()).ok().inspect(|_| {
                        crate::log!("normcore: MatcherCreate {orig_url} -> {new_url}");
                    })
                })
        } else {
            None
        };
        let target = c_new.as_ref().map_or(url, |c| c.as_ptr());
        // SAFETY: `target` is either the caller's pointer or our live `CString` for this call.
        MATCHER_CREATE.call_or(std::ptr::null_mut(), |orig| unsafe { orig.call(target) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn detour_client_setup_stack() -> u8 {
        1
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn detour_client_teardown_stack() -> u8 {
        1
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn detour_client_create() -> *mut c_void {
        client::create() as *mut c_void
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn detour_client_delete(handle: *mut c_void) {
        let h = handle as usize;
        if client::is_managed_handle(h) {
            client::delete(h);
        } else {
            // SAFETY: Forwards unmanaged handle directly to the original `ClientDelete` export.
            CLIENT_DELETE.call_or((), |orig| unsafe { orig.call(handle) });
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn detour_client_start_conn(handle: *mut c_void) -> *mut c_char {
        let h = handle as usize;
        if client::is_managed_handle(h) {
            alloc_com_str(client::start_connection(h))
        } else {
            // SAFETY: Forwards unmanaged handle directly to the original `ClientStartConnection` export.
            CLIENT_START_CONN.call_or(std::ptr::null_mut(), |orig| unsafe { orig.call(handle) })
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn detour_client_connect(handle: *mut c_void, server_answer: *const c_char) {
        let h = handle as usize;
        if client::is_managed_handle(h) {
            if let Some(ans) = crate::sys::read::utf8(server_answer as usize, 65_536) {
                client::connect(h, &ans);
            }
        } else {
            // SAFETY: Forwards unmanaged handle and answer string directly to the original `ClientConnect` export.
            CLIENT_CONNECT.call_or((), |orig| unsafe { orig.call(handle, server_answer) });
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn detour_client_disconnect(handle: *mut c_void) {
        let h = handle as usize;
        if client::is_managed_handle(h) {
            client::disconnect(h);
        } else {
            // SAFETY: Forwards unmanaged handle directly to the original `ClientDisconnect` export.
            CLIENT_DISCONNECT.call_or((), |orig| unsafe { orig.call(handle) });
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn detour_client_set_auto_disc(handle: *mut c_void, enabled: u8) {
        let h = handle as usize;
        if !client::is_managed_handle(h) {
            // SAFETY: Forwards unmanaged handle directly to the original `ClientSetAutoDisconnectEnabled` export.
            CLIENT_SET_AUTO_DISC.call_or((), |orig| unsafe { orig.call(handle, enabled) });
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn detour_client_bump_auto_disc(handle: *mut c_void) {
        let h = handle as usize;
        if !client::is_managed_handle(h) {
            // SAFETY: Forwards unmanaged handle directly to the original `ClientBumpAutoDisconnectTime` export.
            CLIENT_BUMP_AUTO_DISC.call_or((), |orig| unsafe { orig.call(handle) });
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn detour_client_get_state(
        handle: *mut c_void,
        out_event: *mut ClientStateEventBridged,
    ) -> u8 {
        let h = handle as usize;
        if client::is_managed_handle(h) {
            if out_event.is_null()
                || !crate::sys::win::writable(
                    out_event as usize,
                    std::mem::size_of::<ClientStateEventBridged>(),
                )
            {
                return 0;
            }
            if let Some(ev) = client::poll_state_event(h) {
                // SAFETY: `out_event` was verified writable for `size_of::<ClientStateEventBridged>()` bytes.
                unsafe {
                    std::ptr::write_unaligned(
                        out_event,
                        ClientStateEventBridged {
                            event_code: ev.code,
                            message: alloc_com_str(&ev.message),
                            internals: alloc_com_str(&ev.internals),
                        },
                    );
                }
                1
            } else {
                0
            }
        } else {
            // SAFETY: Forwards unmanaged handle and output pointer to the original `ClientGetStateEvent` export.
            CLIENT_GET_STATE.call_or(0, |orig| unsafe { orig.call(handle, out_event) })
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn detour_client_get_id(handle: *mut c_void) -> i32 {
        let h = handle as usize;
        if client::is_managed_handle(h) {
            client::client_id(h)
        } else {
            // SAFETY: Forwards unmanaged handle directly to the original `ClientGetClientID` export.
            CLIENT_GET_ID.call_or(-1, |orig| unsafe { orig.call(handle) })
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn detour_client_get_time(handle: *mut c_void) -> f64 {
        let h = handle as usize;
        if client::is_managed_handle(h) {
            client::room_time(h)
        } else {
            // SAFETY: Forwards unmanaged handle directly to the original `ClientGetRoomTime` export.
            CLIENT_GET_TIME.call_or(0.0, |orig| unsafe { orig.call(handle) })
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn detour_client_get_ping(handle: *mut c_void) -> f32 {
        let h = handle as usize;
        if client::is_managed_handle(h) {
            client::ping(h)
        } else {
            // SAFETY: Forwards unmanaged handle directly to the original `ClientGetPing` export.
            CLIENT_GET_PING.call_or(0.0, |orig| unsafe { orig.call(handle) })
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn detour_client_get_stats(
        handle: *mut c_void,
        out_stats: *mut ConnectionStatisticsBridged,
        channels: i32,
    ) {
        let h = handle as usize;
        if client::is_managed_handle(h) {
            if !out_stats.is_null()
                && crate::sys::win::writable(
                    out_stats as usize,
                    std::mem::size_of::<ConnectionStatisticsBridged>(),
                )
            {
                let (s, ping_ms) = client::stats_and_ping(h);
                // SAFETY: `out_stats` was verified writable for `size_of::<ConnectionStatisticsBridged>()` bytes.
                unsafe {
                    std::ptr::write_unaligned(
                        out_stats,
                        ConnectionStatisticsBridged {
                            stats_ready: 1,
                            connection_ping: ping_ms,
                            connection_sent_packets: s.sent_packets,
                            connection_received_packets: s.received_packets,
                            channel_sent_bytes: s.sent_bytes,
                            channel_sent_messages: s.sent_messages,
                            channel_send_rate: 0.0,
                            channel_received_bytes: s.received_bytes,
                            channel_received_messages: s.received_messages,
                            channel_receive_rate: 0.0,
                            channel_receive_jitter: 0.0,
                        },
                    );
                }
            }
        } else {
            // SAFETY: Forwards unmanaged handle and output pointer to the original `ClientGetConnectionStatistics` export.
            CLIENT_GET_STATS.call_or((), |orig| unsafe { orig.call(handle, out_stats, channels) });
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn detour_client_send_persist(
        handle: *mut c_void,
        data: *const u8,
        data_len: i32,
        reliable: u8,
    ) -> u8 {
        let h = handle as usize;
        if client::is_managed_handle(h) {
            let Ok(len) = usize::try_from(data_len) else {
                return 0;
            };
            if len > MAX_CLIENT_MSG_LEN
                || (len > 0 && !crate::sys::win::readable(data as usize, len))
            {
                return 0;
            }
            // SAFETY: `len` is bounded by `MAX_CLIENT_MSG_LEN` and non-empty ranges were checked readable.
            let Some(slice) =
                (unsafe { crate::sys::ffi::bounded_bytes(data, len, MAX_CLIENT_MSG_LEN) })
            else {
                return 0;
            };
            u8::from(client::send_persistence(h, slice, reliable != 0))
        } else {
            // SAFETY: Forwards unmanaged handle and buffer arguments to the original `ClientSendPersistenceMessage` export.
            CLIENT_SEND_PERSIST.call_or(0, |orig| unsafe {
                orig.call(handle, data, data_len, reliable)
            })
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn detour_client_recv_persist(
        handle: *mut c_void,
        out_evt: *mut PersistenceMessageEvent,
    ) -> u8 {
        let h = handle as usize;
        if client::is_managed_handle(h) {
            if out_evt.is_null()
                || !crate::sys::win::writable(
                    out_evt as usize,
                    std::mem::size_of::<PersistenceMessageEvent>(),
                )
            {
                return 0;
            }
            if let Some((cid, len, reliable)) = client::poll_persistence(h) {
                // SAFETY: `out_evt` was verified writable for `size_of::<PersistenceMessageEvent>()` bytes.
                unsafe {
                    std::ptr::write_unaligned(
                        out_evt,
                        PersistenceMessageEvent {
                            client_id: cid,
                            message_length: len,
                            reliable: u8::from(reliable),
                        },
                    );
                }
                1
            } else {
                0
            }
        } else {
            // SAFETY: Forwards unmanaged handle and output pointer to the original `ClientReceiveIncomingPersistenceMessage` export.
            CLIENT_RECV_PERSIST.call_or(0, |orig| unsafe { orig.call(handle, out_evt) })
        }
    }
}

unsafe fn recv_client_data(
    handle: *mut c_void,
    data: *mut u8,
    data_len: i32,
    take: fn(usize, usize, bool) -> Option<Vec<u8>>,
) -> u8 {
    let h = handle as usize;
    if data_len < 0 {
        return 0;
    }
    let cap = (data_len as usize).min(MAX_CLIENT_MSG_LEN);
    if data.is_null() || (cap > 0 && !crate::sys::win::writable(data as usize, cap)) {
        return 0;
    }
    let Some(msg) = take(h, cap, true) else {
        return 0;
    };
    if !msg.is_empty() {
        // SAFETY: `data` was verified writable for `cap` bytes and `take` ensures `msg.len() <= cap`.
        unsafe {
            std::ptr::copy_nonoverlapping(msg.as_ptr(), data, msg.len());
        }
    }
    if cap > msg.len() {
        // SAFETY: `data` was verified writable for `cap > msg.len()` bytes, so trailing bytes are in bounds.
        unsafe {
            std::ptr::write_bytes(data.add(msg.len()), 0, cap - msg.len());
        }
    }
    1
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn detour_client_recv_persist_data(
        handle: *mut c_void,
        data: *mut u8,
        data_len: i32,
    ) -> u8 {
        if client::is_managed_handle(handle as usize) {
            // SAFETY: Caller supplies `data` and `data_len` per the `ClientReceiveIncomingPersistenceMessageData` ABI.
            unsafe {
                recv_client_data(handle, data, data_len, client::take_persistence_data_if_fits)
            }
        } else {
            // SAFETY: Forwards unmanaged handle and buffer arguments to the original `ClientReceiveIncomingPersistenceMessageData` export.
            CLIENT_RECV_PERSIST_DATA.call_or(0, |orig| unsafe { orig.call(handle, data, data_len) })
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn detour_client_send_rpc(
        handle: *mut c_void,
        data: *const u8,
        data_len: i32,
        reliable: u8,
    ) -> u8 {
        let h = handle as usize;
        if client::is_managed_handle(h) {
            let Ok(len) = usize::try_from(data_len) else {
                return 0;
            };
            if len > MAX_CLIENT_MSG_LEN
                || (len > 0 && !crate::sys::win::readable(data as usize, len))
            {
                return 0;
            }
            // SAFETY: `len` is bounded by `MAX_CLIENT_MSG_LEN` and non-empty ranges were checked readable.
            let Some(slice) =
                (unsafe { crate::sys::ffi::bounded_bytes(data, len, MAX_CLIENT_MSG_LEN) })
            else {
                return 0;
            };
            u8::from(client::send_rpc(h, slice, reliable != 0))
        } else {
            // SAFETY: Forwards unmanaged handle and buffer arguments to the original `ClientSendRPCMessage` export.
            CLIENT_SEND_RPC.call_or(0, |orig| unsafe { orig.call(handle, data, data_len, reliable) })
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn detour_client_recv_rpc(
        handle: *mut c_void,
        out_evt: *mut RpcMessageEvent,
    ) -> u8 {
        let h = handle as usize;
        if client::is_managed_handle(h) {
            if out_evt.is_null()
                || !crate::sys::win::writable(
                    out_evt as usize,
                    std::mem::size_of::<RpcMessageEvent>(),
                )
            {
                return 0;
            }
            if let Some((cid, len, reliable)) = client::poll_rpc(h) {
                // SAFETY: `out_evt` was verified writable for `size_of::<RpcMessageEvent>()` bytes.
                unsafe {
                    std::ptr::write_unaligned(
                        out_evt,
                        RpcMessageEvent {
                            client_id: cid,
                            message_length: len,
                            reliable: u8::from(reliable),
                        },
                    );
                }
                1
            } else {
                0
            }
        } else {
            // SAFETY: Forwards unmanaged handle and output pointer to the original `ClientReceiveIncomingRPCMessage` export.
            CLIENT_RECV_RPC.call_or(0, |orig| unsafe { orig.call(handle, out_evt) })
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn detour_client_recv_rpc_data(
        handle: *mut c_void,
        data: *mut u8,
        data_len: i32,
    ) -> u8 {
        if client::is_managed_handle(handle as usize) {
            // SAFETY: Caller supplies `data` and `data_len` per the `ClientReceiveIncomingRPCMessageData` ABI.
            unsafe { recv_client_data(handle, data, data_len, client::take_rpc_data_if_fits) }
        } else {
            // SAFETY: Forwards unmanaged handle and buffer arguments to the original `ClientReceiveIncomingRPCMessageData` export.
            CLIENT_RECV_RPC_DATA.call_or(0, |orig| unsafe { orig.call(handle, data, data_len) })
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn detour_client_recv_audio(handle: *mut c_void, out_evt: *mut c_void) -> u8 {
        let h = handle as usize;
        if client::is_managed_handle(h) {
            0
        } else {
            // SAFETY: Forwards unmanaged handle and output pointer to the original `ClientReceiveIncomingAudioStreamEvent` export.
            CLIENT_RECV_AUDIO.call_or(0, |orig| unsafe { orig.call(handle, out_evt) })
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn detour_client_set_profiling(handle: *mut c_void, enabled: u8) -> u8 {
        let h = handle as usize;
        if client::is_managed_handle(h) {
            1
        } else {
            // SAFETY: Forwards unmanaged handle directly to the original `ClientSetProfilingEnabled` export.
            CLIENT_SET_PROFILING.call_or(0, |orig| unsafe { orig.call(handle, enabled) })
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn detour_client_get_profiling(handle: *mut c_void, out_sample: *mut c_void) -> u8 {
        let h = handle as usize;
        if client::is_managed_handle(h) {
            0
        } else {
            // SAFETY: Forwards unmanaged handle and output pointer to the original `ClientTryGetProfilingSample` export.
            CLIENT_GET_PROFILING.call_or(0, |orig| unsafe { orig.call(handle, out_sample) })
        }
    }
}

fn arm_export<F: Copy + 'static + retour::Function + Send + Sync>(
    exports: &[Export],
    name: &str,
    slot: &'static DetourSlot<F>,
    detour: F,
) -> usize {
    if slot.is_armed() {
        return 0;
    }
    let Some(e) = exports.iter().find(|e| e.name == name) else {
        return 0;
    };
    // SAFETY: `e.addr` is the resolved Normcore export `name` matching signature `F`.
    usize::from(unsafe { slot.arm_at(e.addr as usize, detour, "normcore", name) })
}

/// Hooks `MatcherCreate` and `Client*` entry points in a loaded Normcore native plugin DLL.
pub fn attach_native(dll_name: &str, exports: &[Export]) -> usize {
    if !crate::net::enabled()
        || crate::net::skip("normcore")
        || crate::config::modes::official("normcore")
        || HookConfig::global().sdk.normcore == Some(false)
    {
        return 0;
    }
    let mut n = 0;
    macro_rules! arm {
        ($name:expr, $slot:expr, $detour:expr, $ty:ty) => {
            n += arm_export(exports, $name, $slot, $detour as $ty);
        };
    }
    arm!(
        "MatcherCreate",
        &MATCHER_CREATE,
        detour_matcher_create,
        MatcherCreateFn
    );
    arm!(
        "ClientSetUpNetworkStack",
        &CLIENT_SETUP_STACK,
        detour_client_setup_stack,
        ClientBoolNoArgFn
    );
    arm!(
        "ClientTearDownNetworkStack",
        &CLIENT_TEARDOWN_STACK,
        detour_client_teardown_stack,
        ClientBoolNoArgFn
    );
    arm!(
        "ClientCreate",
        &CLIENT_CREATE,
        detour_client_create,
        ClientCreateFn
    );
    arm!(
        "ClientDelete",
        &CLIENT_DELETE,
        detour_client_delete,
        ClientVoidFn
    );
    arm!(
        "ClientStartConnection",
        &CLIENT_START_CONN,
        detour_client_start_conn,
        ClientStartConnFn
    );
    arm!(
        "ClientConnect",
        &CLIENT_CONNECT,
        detour_client_connect,
        ClientConnectFn
    );
    arm!(
        "ClientDisconnect",
        &CLIENT_DISCONNECT,
        detour_client_disconnect,
        ClientVoidFn
    );
    arm!(
        "ClientSetAutoDisconnectEnabled",
        &CLIENT_SET_AUTO_DISC,
        detour_client_set_auto_disc,
        ClientSetBoolFn
    );
    arm!(
        "ClientBumpAutoDisconnectTime",
        &CLIENT_BUMP_AUTO_DISC,
        detour_client_bump_auto_disc,
        ClientVoidFn
    );
    arm!(
        "ClientGetStateEvent",
        &CLIENT_GET_STATE,
        detour_client_get_state,
        ClientGetStateEventFn
    );
    arm!(
        "ClientGetClientID",
        &CLIENT_GET_ID,
        detour_client_get_id,
        ClientGetClientIdFn
    );
    arm!(
        "ClientGetRoomTime",
        &CLIENT_GET_TIME,
        detour_client_get_time,
        ClientGetRoomTimeFn
    );
    arm!(
        "ClientGetPing",
        &CLIENT_GET_PING,
        detour_client_get_ping,
        ClientGetPingFn
    );
    arm!(
        "ClientGetConnectionStatistics",
        &CLIENT_GET_STATS,
        detour_client_get_stats,
        ClientGetStatsFn
    );
    arm!(
        "ClientSendPersistenceMessage",
        &CLIENT_SEND_PERSIST,
        detour_client_send_persist,
        ClientSendMsgFn
    );
    arm!(
        "ClientReceiveIncomingPersistenceMessage",
        &CLIENT_RECV_PERSIST,
        detour_client_recv_persist,
        ClientRecvPersistenceFn
    );
    arm!(
        "ClientReceiveIncomingPersistenceMessageData",
        &CLIENT_RECV_PERSIST_DATA,
        detour_client_recv_persist_data,
        ClientRecvDataFn
    );
    arm!(
        "ClientSendRPCMessage",
        &CLIENT_SEND_RPC,
        detour_client_send_rpc,
        ClientSendMsgFn
    );
    arm!(
        "ClientReceiveIncomingRPCMessage",
        &CLIENT_RECV_RPC,
        detour_client_recv_rpc,
        ClientRecvRpcFn
    );
    arm!(
        "ClientReceiveIncomingRPCMessageData",
        &CLIENT_RECV_RPC_DATA,
        detour_client_recv_rpc_data,
        ClientRecvDataFn
    );
    arm!(
        "ClientReceiveIncomingAudioStreamEvent",
        &CLIENT_RECV_AUDIO,
        detour_client_recv_audio,
        ClientRecvOutPtrFn
    );
    arm!(
        "ClientSetProfilingEnabled",
        &CLIENT_SET_PROFILING,
        detour_client_set_profiling,
        ClientSetBoolRetFn
    );
    arm!(
        "ClientTryGetProfilingSample",
        &CLIENT_GET_PROFILING,
        detour_client_get_profiling,
        ClientRecvOutPtrFn
    );
    if n > 0 {
        crate::log!("normcore: hooked {n} native exports in {dll_name}");
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_normcore_wss_to_ws() {
        assert_eq!(
            rewrite_matcher_url("wss://normcore-matcher.normcore.io:3000").as_deref(),
            Some("ws://normcore-matcher.normcore.io:3000")
        );
        assert_eq!(
            rewrite_matcher_url("WSS://normcore-matcher.normcore.io:3000/v1").as_deref(),
            Some("ws://normcore-matcher.normcore.io:3000/v1")
        );
        assert_eq!(
            rewrite_matcher_url("wss://normcore-matcher.normcore.io:443").as_deref(),
            Some("ws://normcore-matcher.normcore.io")
        );
        assert_eq!(
            rewrite_matcher_url("wss://normcore-matcher.normcore.io:443/v1?a=1").as_deref(),
            Some("ws://normcore-matcher.normcore.io/v1?a=1")
        );
    }

    #[test]
    fn leaves_ws_and_other_hosts_unchanged() {
        assert_eq!(
            rewrite_matcher_url("ws://normcore-matcher.normcore.io:3000"),
            None
        );
        assert_eq!(rewrite_matcher_url("wss://example.com:3000"), None);
        assert_eq!(rewrite_matcher_url("https://normcore.io"), None);
        // Multi-byte UTF-8 crossing byte index 6 must not panic.
        assert_eq!(rewrite_matcher_url("éé🔥://normcore.io"), None);
    }

    #[test]
    fn ffi_struct_layouts_match_managed_pinvoke() {
        use std::mem::offset_of;
        assert_eq!(offset_of!(ClientStateEventBridged, event_code), 0);
        assert_eq!(offset_of!(PersistenceMessageEvent, client_id), 0);
        assert_eq!(offset_of!(RpcMessageEvent, client_id), 0);
        assert_eq!(offset_of!(ConnectionStatisticsBridged, stats_ready), 0);
        assert_eq!(offset_of!(ConnectionStatisticsBridged, connection_ping), 4);
        assert_eq!(
            offset_of!(ConnectionStatisticsBridged, connection_sent_packets),
            8
        );
        assert_eq!(
            offset_of!(ConnectionStatisticsBridged, channel_received_bytes),
            48
        );
    }
}
