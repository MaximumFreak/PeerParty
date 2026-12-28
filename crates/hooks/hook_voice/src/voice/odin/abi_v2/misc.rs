//! Socket, token generator, and debug exports for ODIN Voice 2.x.

use std::ffi::c_char;

use peerparty_hook_rt::util::json;

use crate::net;
use crate::voice;

use super::super::state::{
    MAX_MSG_LEN, access_key_id, access_key_public, encode_v2_socket_data, encode_v2_socket_reset,
    generate_access_key, sign_local_jwt,
};
use super::super::x64::{active, real};
use super::types::{
    OdinError, OdinLoggingHook, OdinRoom, OdinSocket, OdinSocketInfo, OdinSocketKind,
    OdinTokenGenerator, SocketState, err, writable_ptr,
};
use super::{STATE, read_cstr, write_u32_c_string};

// ---- Socket (4 exports) ----

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_socket_create(
        room: *mut OdinRoom,
        kind: OdinSocketKind,
        remote_peer_id: u32,
        label: i32,
        priority: i32,
        out_socket: *mut *mut OdinSocket,
    ) -> OdinError {
        if !active() {
            fwd!(odin_socket_create, unsafe extern "C" fn(*mut OdinRoom, OdinSocketKind, u32, i32, i32, *mut *mut OdinSocket) -> OdinError, room, kind, remote_peer_id, label, priority, out_socket);
            return OdinError::InitializationFailed;
        }
        if room.is_null() || !writable_ptr(out_socket) {
            return err(OdinError::ArgumentNull, "room or out_socket is null or unwritable");
        }
        // SAFETY: `room` was checked non-null and points to a valid `OdinRoom` handle.
        let rid = unsafe { (*room).id };
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        let Some(room_ptr) = s.rooms.get(&rid).and_then(|r| (!r.closed).then_some(r.ptr)) else {
            return err(OdinError::Closed, "room is invalid or closed");
        };
        if !s.can_add_outbound_socket() {
            return err(OdinError::ArgumentOutOfBounds, "outbound socket limit reached");
        }
        let sid = s.alloc_id();
        let raw_sock = Box::into_raw(Box::new(OdinSocket { id: sid }));
        s.sockets.insert(
            sid,
            SocketState {
                ptr: raw_sock as usize,
                room_id: rid,
                room_ptr,
                kind,
                is_inbound: false,
                remote_peer_id,
                label,
                priority,
                send_closed: false,
            },
        );
        // SAFETY: `out_socket` was verified non-null and writable for `*mut OdinSocket`.
        unsafe { out_socket.write_unaligned(raw_sock) };
        OdinError::Success
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_socket_info(socket: *mut OdinSocket, out_socket_info: *mut OdinSocketInfo) -> OdinError {
        if !active() {
            fwd!(odin_socket_info, unsafe extern "C" fn(*mut OdinSocket, *mut OdinSocketInfo) -> OdinError, socket, out_socket_info);
            return OdinError::InitializationFailed;
        }
        if socket.is_null() || !writable_ptr(out_socket_info) {
            return err(OdinError::ArgumentNull, "socket or out_socket_info is null or unwritable");
        }
        // SAFETY: `socket` was checked non-null and points to a valid `OdinSocket` handle.
        let sid = unsafe { (*socket).id };
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        let Some(sk) = s.sockets.get(&sid) else {
            return err(OdinError::ArgumentInvalidHandle, "invalid socket handle");
        };
        // SAFETY: `out_socket_info` was verified non-null and writable for `OdinSocketInfo`.
        unsafe {
            out_socket_info.write_unaligned(OdinSocketInfo {
                room: sk.room_ptr as *mut OdinRoom,
                kind: sk.kind,
                is_inbound: sk.is_inbound,
                remote_peer_id: sk.remote_peer_id,
                label: sk.label,
                priority: sk.priority,
                unsent_bytes: 0,
            });
        }
        OdinError::Success
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_socket_send(
        socket: *mut OdinSocket,
        message: *const u8,
        message_length: u32,
    ) -> OdinError {
        if !active() {
            fwd!(odin_socket_send, unsafe extern "C" fn(*mut OdinSocket, *const u8, u32) -> OdinError, socket, message, message_length);
            return OdinError::InitializationFailed;
        }
        if socket.is_null() || (message_length > 0 && message.is_null()) {
            return err(OdinError::ArgumentNull, "socket or message is null");
        }
        let len = message_length as usize;
        if len > MAX_MSG_LEN {
            return err(OdinError::ArgumentTooLarge, "socket message too large");
        }
        let payload = if len == 0 {
            &[]
        } else {
            if !crate::sys::read::readable(message as usize, len) {
                return err(OdinError::ArgumentNull, "message buffer is not readable");
            }
            // SAFETY: `message` is non-null and readable for `len` bytes.
            unsafe { std::slice::from_raw_parts(message, len) }
        };
        // SAFETY: `socket` was checked non-null and points to a valid `OdinSocket` handle.
        let sid = unsafe { (*socket).id };
        let plan = {
            let s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
            let Some(sk) = s.sockets.get(&sid) else {
                return err(OdinError::ArgumentInvalidHandle, "invalid socket handle");
            };
            if sk.send_closed {
                return err(OdinError::Closed, "socket send side is closed");
            }
            let Some(r) = s.rooms.get(&sk.room_id) else {
                return err(OdinError::Closed, "room is closed");
            };
            if r.closed {
                return err(OdinError::Closed, "room is closed");
            }
            let target = r
                .peers
                .values()
                .find(|rp| rp.odin_id == sk.remote_peer_id)
                .map(|rp| rp.lan_peer);
            let kind_byte = match sk.kind {
                OdinSocketKind::Reliable => 0,
                OdinSocketKind::Unreliable => 1,
            };
            (
                r.voice_room.clone(),
                target,
                encode_v2_socket_data(kind_byte, sk.label, sk.priority, payload),
            )
        };
        if let (Some(lan), Some(peer)) = (net::lan(), plan.1) {
            voice::send_data_to(lan, &plan.0, &[peer], &plan.2);
        }
        OdinError::Success
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_socket_reset(socket: *mut OdinSocket) -> OdinError {
        if !active() {
            fwd!(odin_socket_reset, unsafe extern "C" fn(*mut OdinSocket) -> OdinError, socket);
            return OdinError::InitializationFailed;
        }
        if socket.is_null() {
            return err(OdinError::ArgumentNull, "socket is null");
        }
        // SAFETY: `socket` was checked non-null and points to a valid `OdinSocket` handle.
        let sid = unsafe { (*socket).id };
        let plan = {
            let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
            let Some(sk) = s.sockets.get_mut(&sid) else {
                return err(OdinError::ArgumentInvalidHandle, "invalid socket handle");
            };
            sk.send_closed = true;
            let rid = sk.room_id;
            let remote_id = sk.remote_peer_id;
            let label = sk.label;
            s.rooms.get(&rid).filter(|r| !r.closed).and_then(|r| {
                let target = r
                    .peers
                    .values()
                    .find(|rp| rp.odin_id == remote_id)
                    .map(|rp| rp.lan_peer)?;
                Some((r.voice_room.clone(), target, encode_v2_socket_reset(label)))
            })
        };
        if let (Some(lan), Some((vr, target, pkt))) = (net::lan(), plan) {
            voice::send_data_to(lan, &vr, &[target], &pkt);
        }
        OdinError::Success
    }
}

// ---- Token Generator (6 exports) ----

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_token_generator_create(
        access_key: *const c_char,
        out_token_generator: *mut *mut OdinTokenGenerator,
    ) -> OdinError {
        if !active() {
            fwd!(odin_token_generator_create, unsafe extern "C" fn(*const c_char, *mut *mut OdinTokenGenerator) -> OdinError, access_key, out_token_generator);
            return OdinError::InitializationFailed;
        }
        if !writable_ptr(out_token_generator) {
            return err(OdinError::ArgumentNull, "out_token_generator is null or unwritable");
        }
        // SAFETY: `access_key` is a host-provided C string or null; `read_cstr` checks null and bounds.
        let key = unsafe { read_cstr(access_key) }
            .filter(|s| !s.is_empty())
            .unwrap_or_else(generate_access_key);
        let raw = Box::into_raw(Box::new(OdinTokenGenerator { access_key: key }));
        // SAFETY: `out_token_generator` was verified non-null and writable for `*mut OdinTokenGenerator`.
        unsafe { out_token_generator.write_unaligned(raw) };
        OdinError::Success
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_token_generator_free(token_generator: *mut OdinTokenGenerator) {
        if !active() {
            fwd!(odin_token_generator_free, unsafe extern "C" fn(*mut OdinTokenGenerator), token_generator);
            return;
        }
        if !token_generator.is_null() {
            // SAFETY: `token_generator` was allocated by `Box::into_raw` in `odin_token_generator_create`.
            drop(unsafe { Box::from_raw(token_generator) });
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_token_generator_get_access_key(
        token_generator: *mut OdinTokenGenerator,
        out_access_key: *mut c_char,
        out_access_key_length: *mut u32,
    ) -> OdinError {
        if !active() {
            fwd!(odin_token_generator_get_access_key, unsafe extern "C" fn(*mut OdinTokenGenerator, *mut c_char, *mut u32) -> OdinError, token_generator, out_access_key, out_access_key_length);
            return OdinError::InitializationFailed;
        }
        if token_generator.is_null() {
            return err(OdinError::ArgumentNull, "token_generator is null");
        }
        // SAFETY: `token_generator` was checked non-null and points to a live `OdinTokenGenerator`.
        let key = unsafe { &(*token_generator).access_key };
        write_u32_c_string(key, out_access_key, out_access_key_length)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_token_generator_get_key_id(
        token_generator: *mut OdinTokenGenerator,
        out_key_id: *mut c_char,
        out_key_id_length: *mut u32,
    ) -> OdinError {
        if !active() {
            fwd!(odin_token_generator_get_key_id, unsafe extern "C" fn(*mut OdinTokenGenerator, *mut c_char, *mut u32) -> OdinError, token_generator, out_key_id, out_key_id_length);
            return OdinError::InitializationFailed;
        }
        if token_generator.is_null() {
            return err(OdinError::ArgumentNull, "token_generator is null");
        }
        // SAFETY: `token_generator` was checked non-null and points to a live `OdinTokenGenerator`.
        let kid = access_key_id(unsafe { &(*token_generator).access_key });
        write_u32_c_string(&kid, out_key_id, out_key_id_length)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_token_generator_get_public_key(
        token_generator: *mut OdinTokenGenerator,
        out_public_key: *mut c_char,
        out_public_key_length: *mut u32,
    ) -> OdinError {
        if !active() {
            fwd!(odin_token_generator_get_public_key, unsafe extern "C" fn(*mut OdinTokenGenerator, *mut c_char, *mut u32) -> OdinError, token_generator, out_public_key, out_public_key_length);
            return OdinError::InitializationFailed;
        }
        if token_generator.is_null() {
            return err(OdinError::ArgumentNull, "token_generator is null");
        }
        // SAFETY: `token_generator` was checked non-null and points to a live `OdinTokenGenerator`.
        let pk = access_key_public(unsafe { &(*token_generator).access_key });
        write_u32_c_string(&pk, out_public_key, out_public_key_length)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_token_generator_sign(
        token_generator: *mut OdinTokenGenerator,
        body: *const c_char,
        out_token: *mut c_char,
        out_token_length: *mut u32,
    ) -> OdinError {
        if !active() {
            fwd!(odin_token_generator_sign, unsafe extern "C" fn(*mut OdinTokenGenerator, *const c_char, *mut c_char, *mut u32) -> OdinError, token_generator, body, out_token, out_token_length);
            return OdinError::InitializationFailed;
        }
        if token_generator.is_null() || body.is_null() {
            return err(OdinError::ArgumentNull, "token_generator or body is null");
        }
        // SAFETY: `body` was checked non-null and `read_cstr` validates UTF-8 within `MAX_USER_DATA`.
        let Some(body_str) = (unsafe { read_cstr(body) }) else {
            return err(OdinError::ArgumentInvalidString, "body is not valid UTF-8");
        };
        if json::Json::parse(&body_str).is_none() {
            return err(OdinError::ArgumentInvalidJson, "body is not valid JSON");
        }
        // SAFETY: `token_generator` was checked non-null and points to a live `OdinTokenGenerator`.
        let jwt = sign_local_jwt(unsafe { &(*token_generator).access_key }, &body_str);
        write_u32_c_string(&jwt, out_token, out_token_length)
    }
}

// ---- Debug (2 exports) ----

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_debug_dump_state(
        out_json: *mut c_char,
        out_json_length: *mut u32,
    ) -> OdinError {
        if !active() {
            fwd!(odin_debug_dump_state, unsafe extern "C" fn(*mut c_char, *mut u32) -> OdinError, out_json, out_json_length);
            return OdinError::InitializationFailed;
        }
        let snapshot = {
            let s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
            let rooms: Vec<json::Json> = s
                .rooms
                .values()
                .map(|r| {
                    let peers: Vec<json::Json> = r
                        .peers
                        .values()
                        .map(|p| {
                            json::Json::obj(vec![
                                ("peer_id", json::Json::u64(u64::from(p.odin_id))),
                                ("user_id", json::Json::str(p.user_id.clone())),
                            ])
                        })
                        .collect();
                    json::Json::obj(vec![
                        ("room_name", json::Json::str(r.room_name.clone())),
                        ("connection_id", json::Json::u64(u64::from(r.connection_id))),
                        ("own_peer_id", json::Json::u64(u64::from(r.own_peer_id))),
                        ("closed", json::Json::Bool(r.closed)),
                        ("peers", json::Json::Arr(peers)),
                    ])
                })
                .collect();
            json::Json::obj(vec![
                ("initialized", json::Json::Bool(s.initialized)),
                ("rooms", json::Json::Arr(rooms)),
                ("encoders", json::Json::u64(s.encoders.len() as u64)),
                ("decoders", json::Json::u64(s.decoders.len() as u64)),
                ("sockets", json::Json::u64(s.sockets.len() as u64)),
                ("logging_hook_installed", json::Json::Bool(s.log_hook.is_some())),
            ])
            .to_string()
        };
        write_u32_c_string(&snapshot, out_json, out_json_length)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_debug_set_logging_hook(
        verbosity: u32,
        callback: Option<OdinLoggingHook>,
    ) -> OdinError {
        if !active() {
            fwd!(odin_debug_set_logging_hook, unsafe extern "C" fn(u32, Option<OdinLoggingHook>) -> OdinError, verbosity, callback);
            return OdinError::InitializationFailed;
        }
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        s.log_hook = callback.map(|cb| (verbosity, cb));
        OdinError::Success
    }
}
