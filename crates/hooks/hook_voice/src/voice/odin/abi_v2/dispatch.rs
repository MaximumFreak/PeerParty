//! Shared ODIN v2 runtime state, deferred-free lifecycle, and out-of-lock callback dispatch.

use std::ffi::{CString, c_void};
use std::sync::LazyLock;

use peerparty_core::sync::traced::{Mutex, MutexGuard};
use peerparty_hook_rt::util::json;

use super::super::x64::to_cstring;
use super::types::{OdinCipher, OdinRoom, OdinSocket, PendingV2Call, V2State, readable_ptr};

pub(super) static STATE: LazyLock<Mutex<V2State>> =
    LazyLock::new(|| Mutex::new("voice.odin.v2.state", V2State::default()));

/// Serializes out-of-lock callback dispatch against `odin_room_free` / `odin_shutdown`
/// so freed `OdinRoom` / `OdinSocket` / `OdinCipher` pointers are never dereferenced
/// concurrently. Never acquired while holding `STATE`.
///
/// Acquired via `crate::sys::lock` (not `lock_sdk`) so holding `DISPATCH_LOCK` across
/// an untrusted host callback or `odin_room_send_datagram` does not trip `lock_order`'s
/// same-rank `SdkState` reentrancy check when nesting with `STATE`.
pub(super) static DISPATCH_LOCK: LazyLock<Mutex<()>> =
    LazyLock::new(|| Mutex::new("voice.odin.v2.dispatch", ()));

thread_local! {
    pub(super) static IN_DISPATCH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// RAII guard holding `DISPATCH_LOCK` (on the outermost frame), restoring `IN_DISPATCH`
/// on exit (including unwinds), and draining `V2State::deferred_frees` after releasing
/// `DISPATCH_LOCK` so host `cipher.free` callbacks cannot self-deadlock.
pub(super) struct InDispatchGuard {
    prev: bool,
    lock: Option<MutexGuard<'static, ()>>,
}

impl InDispatchGuard {
    pub(super) fn enter() -> Self {
        let prev = IN_DISPATCH.get();
        let lock = (!prev).then(|| crate::sys::lock(&DISPATCH_LOCK));
        IN_DISPATCH.set(true);
        Self { prev, lock }
    }
}

impl Drop for InDispatchGuard {
    fn drop(&mut self) {
        IN_DISPATCH.set(self.prev);
        if !self.prev {
            let to_free = {
                let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
                std::mem::take(&mut s.deferred_frees)
            };
            drop(self.lock.take());
            for item in to_free {
                free_v2_resources(item.cipher_ptr, item.sockets, item.room_ptr);
            }
        }
    }
}

fn call_is_live(call: &PendingV2Call) -> bool {
    let s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
    match call {
        PendingV2Call::Rpc {
            room_ptr,
            cb,
            user_data,
            ..
        } => s.rooms.values().any(|r| {
            r.ptr == *room_ptr
                && r.callbacks
                    .on_rpc
                    .is_some_and(|cur| std::ptr::fn_addr_eq(cur, *cb))
                && r.callbacks.user_data == *user_data
        }),
        PendingV2Call::Datagram {
            room_ptr,
            cb,
            user_data,
            cipher_ptr,
            ..
        } => s.rooms.values().any(|r| {
            r.ptr == *room_ptr
                && r.cipher_ptr == *cipher_ptr
                && r.callbacks
                    .on_datagram
                    .is_some_and(|cur| std::ptr::fn_addr_eq(cur, *cb))
                && r.callbacks.user_data == *user_data
        }),
        PendingV2Call::Socket {
            socket_ptr,
            cb,
            user_data,
            ..
        } => s.sockets.values().any(|sk| {
            sk.ptr == *socket_ptr
                && s.rooms.get(&sk.room_id).is_some_and(|r| {
                    r.ptr == sk.room_ptr
                        && r.callbacks
                            .on_socket
                            .is_some_and(|cur| std::ptr::fn_addr_eq(cur, *cb))
                        && r.callbacks.user_data == *user_data
                })
        }),
    }
}

pub(super) fn free_v2_resources(cipher_ptr: usize, sockets: Vec<usize>, room_ptr: usize) {
    if cipher_ptr != 0 {
        let cp = cipher_ptr as *mut OdinCipher;
        if readable_ptr(cp)
            // SAFETY: `readable_ptr` verifies `cp` is readable for `OdinCipher`; `DISPATCH_LOCK` guards teardown.
            && let Some(free_fn) = unsafe { cp.read_unaligned().free }
        {
            // SAFETY: `free_fn` is the host-provided cipher destructor matching `OdinCipher::free`.
            unsafe { free_fn(cp) };
        }
    }
    for sp in sockets {
        if sp != 0 {
            // SAFETY: Each `sp` was allocated via `Box::into_raw(Box::new(OdinSocket { .. }))` and removed from `STATE`.
            drop(unsafe { Box::from_raw(sp as *mut OdinSocket) });
        }
    }
    if room_ptr != 0 {
        // SAFETY: `room_ptr` was allocated via `Box::into_raw(Box::new(OdinRoom { .. }))` and removed from `STATE`.
        drop(unsafe { Box::from_raw(room_ptr as *mut OdinRoom) });
    }
}

pub(super) fn dispatch_calls(calls: Vec<PendingV2Call>) {
    if calls.is_empty() {
        return;
    }
    let _in_dispatch = InDispatchGuard::enter();

    for call in calls {
        if !call_is_live(&call) {
            continue;
        }
        match call {
            PendingV2Call::Rpc {
                room_ptr,
                cb,
                user_data,
                json,
            } => {
                // SAFETY: `DISPATCH_LOCK` keeps `room_ptr` alive for the duration of this host callback.
                unsafe {
                    cb(
                        room_ptr as *mut OdinRoom,
                        json.as_ptr(),
                        user_data as *mut c_void,
                    );
                };
            }
            PendingV2Call::Datagram {
                room_ptr,
                cb,
                user_data,
                props,
                mut bytes,
                cipher_ptr,
            } => {
                if cipher_ptr != 0 {
                    let cipher = cipher_ptr as *mut OdinCipher;
                    if readable_ptr(cipher)
                        // SAFETY: `readable_ptr` verifies `cipher` is readable; `DISPATCH_LOCK` keeps it alive.
                        && let Some(decrypt) = unsafe { cipher.read_unaligned().decrypt_datagram }
                    {
                        let mut plain = vec![0u8; bytes.len().max(1)];
                        // SAFETY: `cipher`, `bytes`, and `plain` are valid for the stated lengths.
                        let n = unsafe {
                            decrypt(
                                cipher,
                                props.peer_id,
                                bytes.as_ptr(),
                                bytes.len() as u32,
                                plain.as_mut_ptr(),
                                plain.len() as u32,
                            )
                        };
                        if n < 0 || (n as usize) > plain.len() {
                            continue;
                        }
                        plain.truncate(n as usize);
                        bytes = plain;
                    }
                }
                // SAFETY: `DISPATCH_LOCK` keeps `room_ptr` alive; `props` and `bytes` live through the call.
                unsafe {
                    cb(
                        room_ptr as *mut OdinRoom,
                        &props,
                        bytes.as_ptr(),
                        bytes.len() as u32,
                        user_data as *mut c_void,
                    );
                };
            }
            PendingV2Call::Socket {
                socket_ptr,
                cb,
                user_data,
                bytes,
            } => {
                // SAFETY: `DISPATCH_LOCK` keeps `socket_ptr` alive; `bytes` lives through the call.
                unsafe {
                    cb(
                        socket_ptr as *mut OdinSocket,
                        bytes.as_ptr(),
                        bytes.len() as u32,
                        user_data as *mut c_void,
                    );
                };
            }
        }
    }
}

pub(super) fn rpc_notification(method: &str, params: json::Json) -> CString {
    let s = json::Json::obj(vec![
        ("jsonrpc", json::Json::str("2.0")),
        ("method", json::Json::str(method)),
        ("params", params),
    ])
    .to_string();
    to_cstring(&s)
}
