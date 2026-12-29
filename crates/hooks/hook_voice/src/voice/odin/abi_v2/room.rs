//! Runtime lifecycle, error, and room exports for ODIN Voice 2.x.

use std::collections::HashMap;
use std::ffi::c_char;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use peerparty_core::PeerId;
use peerparty_hook_rt::util::json;

use crate::log;
use crate::net::{self, Front};
use crate::voice;

use super::super::state::{
    MAX_DATAGRAM_LEN, MAX_MSG_LEN, MAX_USER_DATA, encode_hello, encode_position, encode_tagged,
    encode_v2_datagram, parse_auth, parse_user_data_json, peer_id_u32, voice_room_name, wire,
};
use super::super::x64::{active, real};
use super::types::{
    DeferredFree, LAST_ERROR, OdinCipher, OdinConnectionStats, OdinDecoder, OdinEncoder, OdinError,
    OdinPipeline, OdinRoom, OdinRoomEvents, PendingV2Call, RoomCallbacks, RoomV2, clear_last_error,
    err, readable_ptr, unpack_v2_audio_datagram, writable_ptr,
};
use super::{
    DISPATCH_LOCK, IN_DISPATCH, STATE, dispatch_calls, free_v2_resources, read_cstr,
    rpc_notification, start_pump_thread, to_cstring, write_u32_c_string,
};

// ---- Runtime & Errors (4 exports) ----

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_initialize(version: *const c_char) -> OdinError {
        if !active() {
            fwd!(odin_initialize, unsafe extern "C" fn(*const c_char) -> OdinError, version);
            return OdinError::InitializationFailed;
        }
        // SAFETY: `version` is a host-provided C string or null; `read_cstr` checks null and bounds.
        let Some(_ver) = (unsafe { read_cstr(version) }) else {
            return err(OdinError::ArgumentNull, "version is null");
        };
        clear_last_error();
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        if !s.initialized {
            s.initialized = true;
            net::subscribe(Front::Odin);
            let stop = Arc::new(AtomicBool::new(false));
            s.pump_stop = Some(stop.clone());
            s.pump_thread = start_pump_thread(stop);
            log!("odin(v2): runtime initialized");
        }
        OdinError::Success
    }
}

pub(super) fn shutdown_inner() {
    let rooms_to_leave: Vec<String>;
    let rooms_to_free: Vec<usize>;
    let ciphers_to_free: Vec<usize>;
    let sockets_to_free: Vec<usize>;
    let decoders_to_free: Vec<(usize, usize)>;
    let encoders_to_free: Vec<(usize, usize)>;
    let deferred_to_free: Vec<DeferredFree>;
    let pump_thread: Option<std::thread::JoinHandle<()>>;
    let defer = IN_DISPATCH.get();
    {
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        if !s.initialized {
            return;
        }
        s.initialized = false;
        if let Some(stop) = s.pump_stop.take() {
            stop.store(true, Ordering::Relaxed);
        }
        pump_thread = s.pump_thread.take();
        rooms_to_leave = s
            .rooms
            .values()
            .filter(|r| !r.closed)
            .map(|r| r.voice_room.clone())
            .collect();
        let collected_rooms: Vec<usize> = s.rooms.values().map(|r| r.ptr).collect();
        let collected_ciphers: Vec<usize> = s
            .rooms
            .values()
            .filter_map(|r| (r.cipher_ptr != 0).then_some(r.cipher_ptr))
            .collect();
        let collected_sockets: Vec<usize> = s.sockets.values().map(|sk| sk.ptr).collect();
        decoders_to_free = s
            .decoders
            .values()
            .map(|d| (d.ptr, d.pipeline_ptr))
            .collect();
        encoders_to_free = s
            .encoders
            .values()
            .map(|e| (e.ptr, e.pipeline_ptr))
            .collect();
        if defer {
            for c in collected_ciphers {
                s.deferred_frees.push(DeferredFree {
                    cipher_ptr: c,
                    sockets: Vec::new(),
                    room_ptr: 0,
                });
            }
            if !collected_sockets.is_empty() {
                s.deferred_frees.push(DeferredFree {
                    cipher_ptr: 0,
                    sockets: collected_sockets,
                    room_ptr: 0,
                });
            }
            for rp in collected_rooms {
                s.deferred_frees.push(DeferredFree {
                    cipher_ptr: 0,
                    sockets: Vec::new(),
                    room_ptr: rp,
                });
            }
            rooms_to_free = Vec::new();
            ciphers_to_free = Vec::new();
            sockets_to_free = Vec::new();
            deferred_to_free = Vec::new();
        } else {
            rooms_to_free = collected_rooms;
            ciphers_to_free = collected_ciphers;
            sockets_to_free = collected_sockets;
            deferred_to_free = std::mem::take(&mut s.deferred_frees);
        }
        s.rooms.clear();
        s.sockets.clear();
        s.inbound_sockets.clear();
        s.decoders.clear();
        s.encoders.clear();
        s.pipelines.clear();
    }
    if let Some(handle) = pump_thread
        && handle.thread().id() != std::thread::current().id()
        && !IN_DISPATCH.get()
    {
        let _ = handle.join();
    }
    if !defer && !IN_DISPATCH.get() {
        let _drain = crate::sys::lock(&DISPATCH_LOCK);
    }
    if let Some(lan) = net::lan() {
        for vr in rooms_to_leave {
            voice::leave(lan, &vr);
        }
    }
    for c in ciphers_to_free {
        free_v2_resources(c, Vec::new(), 0);
    }
    free_v2_resources(0, sockets_to_free, 0);
    for rp in rooms_to_free {
        free_v2_resources(0, Vec::new(), rp);
    }
    for (ptr, pipe_ptr) in decoders_to_free {
        // SAFETY: Both pointers were allocated via `Box::into_raw` and removed from `STATE` under `DISPATCH_LOCK`.
        unsafe {
            if pipe_ptr != 0 {
                drop(Box::from_raw(pipe_ptr as *mut OdinPipeline));
            }
            if ptr != 0 {
                drop(Box::from_raw(ptr as *mut OdinDecoder));
            }
        }
    }
    for (ptr, pipe_ptr) in encoders_to_free {
        // SAFETY: Both pointers were allocated via `Box::into_raw` and removed from `STATE` under `DISPATCH_LOCK`.
        unsafe {
            if pipe_ptr != 0 {
                drop(Box::from_raw(pipe_ptr as *mut OdinPipeline));
            }
            if ptr != 0 {
                drop(Box::from_raw(ptr as *mut OdinEncoder));
            }
        }
    }
    for item in deferred_to_free {
        free_v2_resources(item.cipher_ptr, item.sockets, item.room_ptr);
    }
    log!("odin(v2): runtime shut down");
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_shutdown() {
        if !active() {
            fwd!(odin_shutdown, unsafe extern "C" fn(), );
            return;
        }
        shutdown_inner();
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_error_get_last_error() -> *const c_char {
        if !active() {
            fwd!(odin_error_get_last_error, unsafe extern "C" fn() -> *const c_char, );
            return c"".as_ptr();
        }
        LAST_ERROR.with(|cell| cell.borrow().as_ptr())
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_error_reset_last_error() {
        if !active() {
            fwd!(odin_error_reset_last_error, unsafe extern "C" fn(), );
            return;
        }
        clear_last_error();
    }
}

// ---- Room (10 exports) ----

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_room_create(
        gateway: *const c_char,
        authentication: *const c_char,
        events: *mut OdinRoomEvents,
        cipher: *mut OdinCipher,
        out_room: *mut *mut OdinRoom,
    ) -> OdinError {
        if !active() {
            fwd!(
                odin_room_create,
                unsafe extern "C" fn(*const c_char, *const c_char, *mut OdinRoomEvents, *mut OdinCipher, *mut *mut OdinRoom) -> OdinError,
                gateway,
                authentication,
                events,
                cipher,
                out_room
            );
            return OdinError::InitializationFailed;
        }
        if !writable_ptr(out_room) || authentication.is_null() {
            return err(OdinError::ArgumentNull, "authentication or out_room is null or unwritable");
        }
        // SAFETY: `gateway` is a host-provided C string or null; `read_cstr` checks null and bounds.
        let _gw = unsafe { read_cstr(gateway) };
        // SAFETY: `authentication` was verified non-null above; `read_cstr` bounds the read.
        let Some(auth_str) = (unsafe { read_cstr(authentication) }) else {
            return err(OdinError::ArgumentInvalidString, "invalid authentication UTF-8");
        };
        let lan = net::lan();
        let fallback_user =
            lan.map_or_else(|| "player".to_string(), |l| format!("peer-{}", peer_id_u32(l.me())));
        let parsed = parse_auth(&auth_str, &fallback_user);
        let vr = voice_room_name(&parsed.room_id);
        let own_peer_id = lan.map_or(1, |l| peer_id_u32(l.me()));

        let callbacks = if events.is_null() {
            RoomCallbacks {
                on_datagram: None,
                on_rpc: None,
                on_socket: None,
                user_data: 0,
            }
        } else if !readable_ptr(events) {
            return err(OdinError::ArgumentNull, "events is unreadable");
        } else {
            // SAFETY: `events` was verified non-null and readable for `size_of::<OdinRoomEvents>()` bytes.
            let e = unsafe { events.read_unaligned() };
            RoomCallbacks {
                on_datagram: e.on_datagram,
                on_rpc: e.on_rpc,
                on_socket: e.on_socket,
                user_data: e.user_data as usize,
            }
        };

        let cipher_init = if cipher.is_null() {
            None
        } else if !readable_ptr(cipher) {
            return err(OdinError::ArgumentInvalidCipher, "cipher is unreadable");
        } else {
            // SAFETY: `cipher` was verified non-null and readable for `size_of::<OdinCipher>()`.
            unsafe { cipher.read_unaligned().init }
        };

        let (id, conn_id, raw_room) = {
            let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
            if !s.initialized {
                return err(OdinError::UnexpectedState, "ODIN runtime not initialized");
            }
            if !s.can_add_room() {
                return err(OdinError::ArgumentOutOfBounds, "room limit reached");
            }
            let id = s.alloc_id();
            let conn_id = s.next_conn_id;
            s.next_conn_id = s.next_conn_id.wrapping_add(1).max(1);
            let raw_room = Box::into_raw(Box::new(OdinRoom { id }));
            (id, conn_id, raw_room)
        };

        if let Some(init_fn) = cipher_init {
            // SAFETY: `cipher` and `raw_room` are valid live pointers.
            let rc = unsafe { init_fn(cipher, raw_room) };
            if rc < 0 {
                // SAFETY: `raw_room` was allocated via `Box::into_raw` above and never inserted into `STATE`.
                drop(unsafe { Box::from_raw(raw_room) });
                return err(OdinError::ArgumentInvalidCipher, "cipher init failed");
            }
        }

        let ptr = raw_room as usize;
        let ud = parsed.initial_user_data.unwrap_or_default();
        let pos = parsed.initial_position.unwrap_or([0.0, 0.0, 0.0]);
        let hello_msg = encode_hello(own_peer_id, &parsed.user_id, &ud, parsed.initial_position);
        let initial_calls = {
            let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
            if !s.initialized || !s.can_add_room() {
                drop(s);
                // SAFETY: `raw_room` was allocated via `Box::into_raw` above and never inserted into `STATE`.
                // Leave `cipher` owned by the caller, matching every other `odin_room_create` error path.
                drop(unsafe { Box::from_raw(raw_room) });
                return err(OdinError::UnexpectedState, "ODIN runtime state changed during room create");
            }
            s.rooms.insert(
                id,
                RoomV2 {
                    ptr,
                    closed: false,
                    room_name: parsed.room_id.clone(),
                    voice_room: vr.clone(),
                    connection_id: conn_id,
                    own_peer_id,
                    own_user_id: parsed.user_id.clone(),
                    own_user_data: ud,
                    room_user_data: Vec::new(),
                    own_pos: pos,
                    callbacks,
                    cipher_ptr: cipher as usize,
                    peers: HashMap::new(),
                    stats: OdinConnectionStats {
                        rtt: 1.0,
                        packet_loss: 0.0,
                        ..OdinConnectionStats::default()
                    },
                    ssrc_id: conn_id,
                },
            );
            let mut evs = Vec::new();
            if let Some(on_rpc) = callbacks.on_rpc {
                evs.push(PendingV2Call::Rpc {
                    room_ptr: ptr,
                    cb: on_rpc,
                    user_data: callbacks.user_data,
                    json: rpc_notification(
                        "RoomConnectionStateChanged",
                        json::Json::obj(vec![
                            ("state", json::Json::str("connected")),
                            ("reason", json::Json::str("client_requested")),
                        ]),
                    ),
                });
                evs.push(PendingV2Call::Rpc {
                    room_ptr: ptr,
                    cb: on_rpc,
                    user_data: callbacks.user_data,
                    json: rpc_notification(
                        "RoomJoined",
                        json::Json::obj(vec![
                            ("room_id", json::Json::str(parsed.room_id.clone())),
                            ("own_peer_id", json::Json::u64(u64::from(own_peer_id))),
                            ("own_user_id", json::Json::str(parsed.user_id.clone())),
                            ("room_user_data", json::Json::str("")),
                            ("peers", json::Json::Arr(Vec::new())),
                        ]),
                    ),
                });
            }
            evs
        };

        // SAFETY: `out_room` was verified non-null and writable for `*mut OdinRoom`.
        unsafe { out_room.write_unaligned(raw_room) };
        if let Some(lan) = net::lan() {
            voice::join(lan, &vr, false, false);
            voice::send_data(lan, &vr, &hello_msg);
        }
        log!("odin(v2): created/joined room '{}' as '{}'", parsed.room_id, parsed.user_id);
        dispatch_calls(initial_calls);
        OdinError::Success
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_room_close(room: *mut OdinRoom) {
        if !active() {
            fwd!(odin_room_close, unsafe extern "C" fn(*mut OdinRoom), room);
            return;
        }
        if room.is_null() {
            return;
        }
        // SAFETY: `room` was verified non-null above and created by `odin_room_create`.
        let id = unsafe { (*room).id };
        let (vr, calls) = {
            let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
            let Some(r) = s.rooms.get_mut(&id) else {
                return;
            };
            if r.closed {
                return;
            }
            r.closed = true;
            let mut evs = Vec::new();
            if let Some(on_rpc) = r.callbacks.on_rpc {
                evs.push(PendingV2Call::Rpc {
                    room_ptr: r.ptr,
                    cb: on_rpc,
                    user_data: r.callbacks.user_data,
                    json: rpc_notification(
                        "RoomConnectionStateChanged",
                        json::Json::obj(vec![
                            ("state", json::Json::str("disconnected")),
                            ("reason", json::Json::str("client_requested")),
                        ]),
                    ),
                });
            }
            let vr = r.voice_room.clone();
            // Keep socket handles alive until `odin_room_free` so the host cannot hit UAF on
            // handles received before close; `r.closed` stops further inbound socket creation.
            for sk in s.sockets.values_mut() {
                if sk.room_id == id {
                    sk.send_closed = true;
                }
            }
            (vr, evs)
        };
        if let Some(lan) = net::lan() {
            voice::leave(lan, &vr);
        }
        dispatch_calls(calls);
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_room_get_name(
        room: *mut OdinRoom,
        out_value: *mut c_char,
        out_value_length: *mut u32,
    ) -> OdinError {
        if !active() {
            fwd!(odin_room_get_name, unsafe extern "C" fn(*mut OdinRoom, *mut c_char, *mut u32) -> OdinError, room, out_value, out_value_length);
            return OdinError::InitializationFailed;
        }
        if room.is_null() {
            return err(OdinError::ArgumentNull, "room is null");
        }
        // SAFETY: `room` was verified non-null above and created by `odin_room_create`.
        let id = unsafe { (*room).id };
        let name = {
            let s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
            let Some(r) = s.rooms.get(&id) else {
                return err(OdinError::ArgumentInvalidHandle, "invalid room handle");
            };
            r.room_name.clone()
        };
        write_u32_c_string(&name, out_value, out_value_length)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_room_get_connection_id(room: *mut OdinRoom) -> u32 {
        if !active() {
            fwd!(odin_room_get_connection_id, unsafe extern "C" fn(*mut OdinRoom) -> u32, room);
            return 0;
        }
        if room.is_null() {
            return 0;
        }
        // SAFETY: `room` was verified non-null above and created by `odin_room_create`.
        let id = unsafe { (*room).id };
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        s.rooms.get(&id).filter(|r| !r.closed).map_or(0, |r| r.connection_id)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_room_get_connection_stats(
        room: *mut OdinRoom,
        out_stats: *mut OdinConnectionStats,
    ) -> OdinError {
        if !active() {
            fwd!(odin_room_get_connection_stats, unsafe extern "C" fn(*mut OdinRoom, *mut OdinConnectionStats) -> OdinError, room, out_stats);
            return OdinError::InitializationFailed;
        }
        if room.is_null() || !writable_ptr(out_stats) {
            return err(OdinError::ArgumentNull, "room or out_stats is null or unwritable");
        }
        // SAFETY: `room` was verified non-null above and created by `odin_room_create`.
        let id = unsafe { (*room).id };
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        let Some(r) = s.rooms.get(&id) else {
            return err(OdinError::ArgumentInvalidHandle, "invalid room handle");
        };
        // SAFETY: `out_stats` was verified non-null and writable for `OdinConnectionStats`.
        unsafe { out_stats.write_unaligned(r.stats) };
        OdinError::Success
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_room_resend_user_data(room: *mut OdinRoom) -> OdinError {
        if !active() {
            fwd!(odin_room_resend_user_data, unsafe extern "C" fn(*mut OdinRoom) -> OdinError, room);
            return OdinError::InitializationFailed;
        }
        if room.is_null() {
            return err(OdinError::ArgumentNull, "room is null");
        }
        // SAFETY: `room` was verified non-null above and created by `odin_room_create`.
        let id = unsafe { (*room).id };
        let to_send = {
            let s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
            let Some(r) = s.rooms.get(&id) else {
                return err(OdinError::ArgumentInvalidHandle, "invalid room handle");
            };
            if r.closed {
                return err(OdinError::Closed, "room is closed");
            }
            (
                r.voice_room.clone(),
                encode_tagged(wire::PEER_USER_DATA, &r.own_user_data, MAX_USER_DATA),
            )
        };
        if let Some(lan) = net::lan() {
            voice::send_data(lan, &to_send.0, &to_send.1);
        }
        OdinError::Success
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_room_send_rpc(room: *mut OdinRoom, json_ptr: *const c_char) -> OdinError {
        if !active() {
            fwd!(odin_room_send_rpc, unsafe extern "C" fn(*mut OdinRoom, *const c_char) -> OdinError, room, json_ptr);
            return OdinError::InitializationFailed;
        }
        if room.is_null() || json_ptr.is_null() {
            return err(OdinError::ArgumentNull, "room or json is null");
        }
        // SAFETY: `json_ptr` was verified non-null above; `read_cstr` bounds the read.
        let Some(raw) = (unsafe { read_cstr(json_ptr) }) else {
            return err(OdinError::ArgumentInvalidString, "invalid UTF-8 in RPC json");
        };
        let Some(val) = json::Json::parse(&raw) else {
            return err(OdinError::ArgumentInvalidJson, "invalid RPC JSON");
        };

        // SAFETY: `room` was verified non-null above and created by `odin_room_create`.
        let id = unsafe { (*room).id };
        let method = val.get("method").as_str().unwrap_or("");
        let params = val.get("params");
        let rpc_id = val.get("id").clone();

        let mut lan_broadcast: Option<(String, Option<Vec<PeerId>>, Vec<u8>)> = None;
        let mut reply_calls: Vec<PendingV2Call> = Vec::new();

        {
            let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
            let Some(r) = s.rooms.get_mut(&id) else {
                return err(OdinError::ArgumentInvalidHandle, "invalid room handle");
            };
            if r.closed {
                return err(OdinError::Closed, "room is closed");
            }
            match method {
                "UpdatePeer" | "UpdatePeerUserData" => {
                    if let Some(ud) = parse_user_data_json(params.get("user_data")) {
                        let pkt = encode_tagged(wire::PEER_USER_DATA, &ud, MAX_USER_DATA);
                        r.own_user_data = ud;
                        lan_broadcast = Some((r.voice_room.clone(), None, pkt));
                    }
                }
                "UpdateRoomUserData" => {
                    if let Some(ud) = parse_user_data_json(params.get("user_data")) {
                        let pkt = encode_tagged(wire::ROOM_USER_DATA, &ud, MAX_USER_DATA);
                        r.room_user_data = ud;
                        lan_broadcast = Some((r.voice_room.clone(), None, pkt));
                    }
                }
                "UpdatePosition" => {
                    let x = params.get("x").as_f64().unwrap_or(0.0) as f32;
                    let y = params.get("y").as_f64().unwrap_or(0.0) as f32;
                    let z = params.get("z").as_f64().unwrap_or(0.0) as f32;
                    if x.is_finite() && y.is_finite() && z.is_finite() {
                        r.own_pos = [x, y, z];
                        lan_broadcast = Some((r.voice_room.clone(), None, encode_position([x, y, z])));
                    }
                }
                "SendMessage" => {
                    let payload = parse_user_data_json(params.get("message"))
                        .or_else(|| parse_user_data_json(params.get("data")))
                        .unwrap_or_default();
                    let targets = params.get("target_peer_ids").as_arr();
                    let peer_filter = if targets.is_empty() {
                        None
                    } else {
                        let ids: Vec<u32> = targets
                            .iter()
                            .filter_map(|v| v.as_u64().map(|n| n as u32))
                            .collect();
                        Some(
                            r.peers
                                .values()
                                .filter(|rp| ids.contains(&rp.odin_id))
                                .map(|rp| rp.lan_peer)
                                .collect::<Vec<_>>(),
                        )
                    };
                    lan_broadcast = Some((
                        r.voice_room.clone(),
                        peer_filter,
                        encode_tagged(wire::MESSAGE, &payload, MAX_MSG_LEN),
                    ));
                }
                _ => {
                    if !method.is_empty() {
                        lan_broadcast = Some((
                            r.voice_room.clone(),
                            None,
                            encode_tagged(wire::V2_RPC, raw.as_bytes(), MAX_MSG_LEN),
                        ));
                    }
                }
            }
            if !matches!(rpc_id, json::Json::Null)
                && let Some(on_rpc) = r.callbacks.on_rpc
            {
                let resp = json::Json::obj(vec![
                    ("jsonrpc", json::Json::str("2.0")),
                    ("id", rpc_id),
                    ("result", json::Json::obj(Vec::new())),
                ])
                .to_string();
                reply_calls.push(PendingV2Call::Rpc {
                    room_ptr: r.ptr,
                    cb: on_rpc,
                    user_data: r.callbacks.user_data,
                    json: to_cstring(&resp),
                });
            }
        }

        if let (Some(lan), Some((vr, filter, pkt))) = (net::lan(), lan_broadcast) {
            match filter {
                Some(peers) if !peers.is_empty() => {
                    voice::send_data_to(lan, &vr, &peers, &pkt);
                }
                Some(_) => {}
                None => {
                    voice::send_data(lan, &vr, &pkt);
                }
            }
        }
        dispatch_calls(reply_calls);
        OdinError::Success
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_room_send_loopback_rpc(room: *mut OdinRoom, json_ptr: *const c_char) -> OdinError {
        if !active() {
            fwd!(odin_room_send_loopback_rpc, unsafe extern "C" fn(*mut OdinRoom, *const c_char) -> OdinError, room, json_ptr);
            return OdinError::InitializationFailed;
        }
        if room.is_null() || json_ptr.is_null() {
            return err(OdinError::ArgumentNull, "room or json is null");
        }
        // SAFETY: `json_ptr` was verified non-null above; `read_cstr` bounds the read.
        let Some(raw) = (unsafe { read_cstr(json_ptr) }) else {
            return err(OdinError::ArgumentInvalidString, "invalid UTF-8");
        };
        // SAFETY: `room` was verified non-null above and created by `odin_room_create`.
        let id = unsafe { (*room).id };
        let call = {
            let s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
            let Some(r) = s.rooms.get(&id) else {
                return err(OdinError::ArgumentInvalidHandle, "invalid room handle");
            };
            r.callbacks.on_rpc.map(|cb| PendingV2Call::Rpc {
                room_ptr: r.ptr,
                cb,
                user_data: r.callbacks.user_data,
                json: to_cstring(&raw),
            })
        };
        if let Some(c) = call {
            dispatch_calls(vec![c]);
        }
        OdinError::Success
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_room_send_datagram(
        room: *mut OdinRoom,
        bytes: *const u8,
        bytes_length: u32,
    ) -> OdinError {
        if !active() {
            fwd!(odin_room_send_datagram, unsafe extern "C" fn(*mut OdinRoom, *const u8, u32) -> OdinError, room, bytes, bytes_length);
            return OdinError::InitializationFailed;
        }
        if room.is_null() || (bytes_length > 0 && bytes.is_null()) {
            return err(OdinError::ArgumentNull, "room or bytes is null");
        }
        let len = bytes_length as usize;
        if len > MAX_DATAGRAM_LEN {
            return err(OdinError::ArgumentTooLarge, "datagram exceeds maximum length");
        }
        let raw_slice: &[u8] = if len == 0 {
            &[]
        } else {
            if !crate::sys::read::readable(bytes as usize, len) {
                return err(OdinError::ArgumentNull, "bytes buffer is not readable");
            }
            // SAFETY: `bytes` is non-null, readable for `len`, and `len <= MAX_DATAGRAM_LEN`.
            unsafe { std::slice::from_raw_parts(bytes, len) }
        };
        let channel_mask = unpack_v2_audio_datagram(raw_slice).map_or(1, |d| d.channel_mask);

        // SAFETY: `room` was verified non-null above and created by `odin_room_create`.
        let id = unsafe { (*room).id };
        // Hold DISPATCH_LOCK across cipher access so `odin_room_free` / `odin_shutdown`
        // cannot free `cipher_ptr` concurrently. Acquired before `STATE` to preserve
        // lock ordering.
        let _dispatch = (!IN_DISPATCH.get()).then(|| crate::sys::lock(&DISPATCH_LOCK));
        let lan = net::lan();
        let (vr, ssrc_id, cipher_ptr) = {
            let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
            let Some(r) = s.rooms.get_mut(&id) else {
                return err(OdinError::ArgumentInvalidHandle, "invalid room handle");
            };
            if r.closed {
                return err(OdinError::Closed, "room is closed");
            }
            r.stats.udp_tx_datagrams = r.stats.udp_tx_datagrams.saturating_add(1);
            r.stats.udp_tx_bytes = r.stats.udp_tx_bytes.saturating_add(len as u64);
            (
                lan.is_some().then(|| r.voice_room.clone()),
                r.ssrc_id,
                r.cipher_ptr,
            )
        };

        let encrypted: Option<Vec<u8>> = if cipher_ptr != 0 {
            let cp = cipher_ptr as *mut OdinCipher;
            if !readable_ptr(cp) {
                return err(OdinError::ArgumentInvalidCipher, "cipher is unreadable");
            }
            // SAFETY: `cp` was verified non-null and readable for `size_of::<OdinCipher>()`.
            let cipher = unsafe { cp.read_unaligned() };
            if let Some(enc) = cipher.encrypt_datagram {
                let extra = cipher.additional_capacity_datagram as usize;
                let max_cap = MAX_DATAGRAM_LEN.saturating_add(4096);
                let Some(cap) = raw_slice.len().checked_add(extra) else {
                    return err(OdinError::ArgumentInvalidCipher, "cipher capacity overflow");
                };
                if cap > max_cap || u32::try_from(cap).is_err() {
                    return err(
                        OdinError::ArgumentInvalidCipher,
                        "cipher additional capacity exceeds limit",
                    );
                }
                let mut out = vec![0u8; cap.max(1)];
                // SAFETY: `cp`, `raw_slice`, and `out` are valid for the call and lengths match their capacities.
                let n = unsafe {
                    enc(
                        cp,
                        raw_slice.as_ptr(),
                        raw_slice.len() as u32,
                        out.as_mut_ptr(),
                        out.len() as u32,
                    )
                };
                if n < 0 || (n as usize) > out.len() {
                    return err(OdinError::ArgumentInvalidCipher, "cipher encryption failed");
                }
                out.truncate(n as usize);
                Some(out)
            } else {
                None
            }
        } else {
            None
        };

        if let Some(lan) = lan
            && let Some(vr) = vr
        {
            let wire_payload = encrypted.as_deref().unwrap_or(raw_slice);
            let pkt = encode_v2_datagram(channel_mask, ssrc_id, wire_payload);
            voice::send_data(lan, &vr, &pkt);
        }
        OdinError::Success
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_room_free(room: *mut OdinRoom) {
        if !active() {
            fwd!(odin_room_free, unsafe extern "C" fn(*mut OdinRoom), room);
            return;
        }
        if room.is_null() {
            return;
        }
        // SAFETY: Forwarding non-null `room` to `odin_room_close` before freeing its resources.
        unsafe { odin_room_close(room) };
        // SAFETY: `room` was verified non-null above and created by `odin_room_create`.
        let id = unsafe { (*room).id };
        let (cipher_ptr, sockets_to_free, deferred) = {
            let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
            if !s.rooms.get(&id).is_some_and(|r| r.ptr == room as usize) {
                return;
            }
            let Some(removed) = s.rooms.remove(&id) else {
                return;
            };
            let cp = removed.cipher_ptr;
            let sock_ids: Vec<usize> = s
                .sockets
                .iter()
                .filter_map(|(&sid, sk)| (sk.room_id == id).then_some(sid))
                .collect();
            let mut ptrs = Vec::new();
            for sid in sock_ids {
                if let Some(sk) = s.sockets.remove(&sid) {
                    ptrs.push(sk.ptr);
                }
            }
            s.inbound_sockets.retain(|&(rid, _, _), _| rid != id);
            if IN_DISPATCH.get() {
                s.deferred_frees.push(DeferredFree {
                    cipher_ptr: cp,
                    sockets: ptrs,
                    room_ptr: room as usize,
                });
                (0, Vec::new(), true)
            } else {
                (cp, ptrs, false)
            }
        };
        if !deferred {
            let _drain = crate::sys::lock(&DISPATCH_LOCK);
            drop(_drain);
            free_v2_resources(cipher_ptr, sockets_to_free, room as usize);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unencrypted_datagram_slice_matches_owned() {
        let cases: &[&[u8]] = &[&[], b"\x01\x02\x03\x04", b"hello-datagram"];
        for &raw_slice in cases {
            let owned = raw_slice.to_vec();
            let mask_borrowed = unpack_v2_audio_datagram(raw_slice).map_or(1, |d| d.channel_mask);
            let mask_owned = unpack_v2_audio_datagram(&owned).map_or(1, |d| d.channel_mask);
            assert_eq!(mask_borrowed, mask_owned);
            let encrypted: Option<Vec<u8>> = None;
            let wire_payload = encrypted.as_deref().unwrap_or(raw_slice);
            assert_eq!(
                encode_v2_datagram(mask_borrowed, 42, wire_payload),
                encode_v2_datagram(mask_owned, 42, &owned)
            );
        }
    }

    #[test]
    fn encode_user_data_before_move_preserves_bytes() {
        for tag in [wire::PEER_USER_DATA, wire::ROOM_USER_DATA] {
            let ud = b"room-state-payload".to_vec();
            let expected_data = ud.clone();
            let expected_pkt = encode_tagged(tag, &expected_data, MAX_USER_DATA);

            let pkt = encode_tagged(tag, &ud, MAX_USER_DATA);
            let stored = ud;

            assert_eq!(stored, expected_data);
            assert_eq!(pkt, expected_pkt);
        }
    }
}
