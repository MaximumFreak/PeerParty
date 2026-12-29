//! Runtime lifecycle and room exports for ODIN Voice 1.x.

use std::collections::HashMap;
use std::ffi::{c_char, c_void};
use std::sync::atomic::Ordering;

use crate::log;
use crate::net;
use crate::voice;

use super::super::state::{
    self, MAX_MSG_LEN, MAX_USER_DATA, encode_hello, encode_position, encode_tagged, parse_auth,
    peer_id_u32, peer_id_u64, voice_room_name, wire, write_c_string,
};
use super::super::x64::{active, real};
use super::types::{
    CallbackSlot, DEFAULT_CHANNELS, DEFAULT_RATE, ERR_ALREADY_ADDED, ERR_BUFFER_TOO_SMALL,
    ERR_INVALID_ARGUMENT, ERR_INVALID_HANDLE, ERR_NOT_INITIALIZED, EventCallback, MAX_ROOMS,
    MAX_TARGET_PEERS, OK, OdinApmConfig, OdinAudioStreamConfig, OdinConnectionStats,
    OdinMediaStreamHandle, OdinReturnCode, OdinRoomConnectionState,
    OdinRoomConnectionStateChangeReason, OdinRoomHandle, OdinUserDataTarget, OwnedEvent, RoomState,
};
use super::{
    STATE, dispatch_events, do_startup, error_text, in_dispatch, read_cstr, to_cstring,
    wait_for_dispatch,
};

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_error_format(error: OdinReturnCode, buf: *mut c_char, buf_len: usize) -> usize {
        if !active() {
            fwd!(odin_error_format, unsafe extern "C" fn(OdinReturnCode, *mut c_char, usize) -> usize, error, buf, buf_len);
            return 0;
        }
        let msg = error_text(error);
        if buf.is_null() {
            return msg.len() + 1;
        }
        match write_c_string(msg, buf as *mut u8, buf_len) {
            Ok(n) => n,
            Err(req) => req,
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_is_error(code: OdinReturnCode) -> bool {
        if !active() {
            fwd!(odin_is_error, unsafe extern "C" fn(OdinReturnCode) -> bool, code);
        }
        (code >> 29) > 0
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_startup(version: *const c_char) -> bool {
        if !active() {
            fwd!(odin_startup, unsafe extern "C" fn(*const c_char) -> bool, version);
            return false;
        }
        // SAFETY: `version` is passed by the host as a NUL-terminated C string or null; `read_cstr` checks null and bounds.
        let _ = unsafe { read_cstr(version) };
        do_startup(OdinAudioStreamConfig {
            sample_rate: DEFAULT_RATE,
            channel_count: DEFAULT_CHANNELS,
        })
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_startup_ex(version: *const c_char, output_config: OdinAudioStreamConfig) -> bool {
        if !active() {
            fwd!(odin_startup_ex, unsafe extern "C" fn(*const c_char, OdinAudioStreamConfig) -> bool, version, output_config);
            return false;
        }
        // SAFETY: `version` is passed by the host as a NUL-terminated C string or null; `read_cstr` checks null and bounds.
        let _ = unsafe { read_cstr(version) };
        do_startup(output_config)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_shutdown() {
        if !active() {
            fwd!(odin_shutdown, unsafe extern "C" fn(), );
            return;
        }
        let rooms_to_leave: Vec<String>;
        let pump_thread: Option<std::thread::JoinHandle<()>>;
        {
            let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
            if s.ref_count == 0 {
                return;
            }
            s.ref_count -= 1;
            if s.ref_count > 0 {
                return;
            }
            if let Some(stop) = s.pump_stop.take() {
                stop.store(true, Ordering::Relaxed);
            }
            pump_thread = s.pump_thread.take();
            rooms_to_leave = s
                .rooms
                .values()
                .filter(|r| r.joined)
                .map(|r| r.voice_room.clone())
                .collect();
            s.rooms.clear();
            s.streams.clear();
            s.resamplers.clear();
        }
        if let Some(handle) = pump_thread
            && !in_dispatch()
            && handle.thread().id() != std::thread::current().id()
        {
            let _ = handle.join();
        }
        wait_for_dispatch();
        if let Some(lan) = net::lan() {
            for r in rooms_to_leave {
                voice::leave(lan, &r);
            }
        }
        log!("odin(v1): runtime shut down");
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_room_create() -> OdinRoomHandle {
        if !active() {
            fwd!(odin_room_create, unsafe extern "C" fn() -> OdinRoomHandle, );
            return 0;
        }
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
        if s.ref_count == 0 || s.rooms.len() >= MAX_ROOMS {
            return 0;
        }
        let handle = s.next_room;
        s.next_room = s.next_room.wrapping_add(1).max(1);
        let own_peer_id = net::lan().map_or(1, |lan| peer_id_u64(lan.me()));
        s.rooms.insert(
            handle,
            RoomState {
                joined: false,
                room_id: String::new(),
                voice_room: String::new(),
                customer: state::DEFAULT_CUSTOMER.to_string(),
                own_peer_id,
                own_user_id: String::new(),
                own_user_data: Vec::new(),
                room_user_data: Vec::new(),
                position_scale: 1.0,
                own_pos: None,
                callback: None,
                peers: HashMap::new(),
                stats: OdinConnectionStats {
                    cwnd: 65_536,
                    rtt: 1.0,
                    ..OdinConnectionStats::default()
                },
            },
        );
        handle
    }
}

pub(super) fn close_room_inner(room: OdinRoomHandle) -> OdinReturnCode {
    let (voice_room, pending) = {
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
        let Some(r) = s.rooms.get_mut(&room) else {
            return ERR_INVALID_HANDLE;
        };
        let vr = if r.joined {
            r.joined = false;
            Some(r.voice_room.clone())
        } else {
            None
        };
        let mut evs = Vec::new();
        if let Some(cb) = r.callback
            && vr.is_some()
        {
            evs.push((
                room,
                cb,
                OwnedEvent::RoomConnectionStateChanged {
                    state: OdinRoomConnectionState::Disconnecting,
                    reason: OdinRoomConnectionStateChangeReason::ClientRequested,
                },
            ));
            evs.push((
                room,
                cb,
                OwnedEvent::RoomConnectionStateChanged {
                    state: OdinRoomConnectionState::Disconnected,
                    reason: OdinRoomConnectionStateChangeReason::ClientRequested,
                },
            ));
        }
        let to_remove: Vec<OdinMediaStreamHandle> =
            r.peers.values().filter_map(|p| p.media_handle).collect();
        r.peers.clear();
        for mh in to_remove {
            s.streams.remove(&mh);
        }
        (vr, evs)
    };
    if let (Some(lan), Some(vr)) = (net::lan(), voice_room) {
        voice::leave(lan, &vr);
    }
    if pending.is_empty() {
        wait_for_dispatch();
    } else {
        dispatch_events(pending);
    }
    OK
}

pub(super) fn destroy_room_inner(room: OdinRoomHandle) -> OdinReturnCode {
    let _ = close_room_inner(room);
    let res = {
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
        if s.rooms.remove(&room).is_some() {
            for stream in s.streams.values_mut() {
                if stream.room_handle == Some(room) {
                    stream.room_handle = None;
                }
            }
            OK
        } else {
            ERR_INVALID_HANDLE
        }
    };
    if res == OK {
        wait_for_dispatch();
    }
    res
}

pub(super) fn set_event_callback_inner(
    room: OdinRoomHandle,
    callback: Option<EventCallback>,
    extra_data: *mut c_void,
) -> OdinReturnCode {
    {
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
        let Some(r) = s.rooms.get_mut(&room) else {
            return ERR_INVALID_HANDLE;
        };
        r.callback = callback.map(|func| CallbackSlot {
            func,
            extra: extra_data as usize,
        });
    }
    wait_for_dispatch();
    OK
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_room_close(room: OdinRoomHandle) -> OdinReturnCode {
        if !active() {
            fwd!(odin_room_close, unsafe extern "C" fn(OdinRoomHandle) -> OdinReturnCode, room);
            return ERR_NOT_INITIALIZED;
        }
        close_room_inner(room)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_room_destroy(room: OdinRoomHandle) -> OdinReturnCode {
        if !active() {
            fwd!(odin_room_destroy, unsafe extern "C" fn(OdinRoomHandle) -> OdinReturnCode, room);
            return ERR_NOT_INITIALIZED;
        }
        destroy_room_inner(room)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_room_set_event_callback(
        room: OdinRoomHandle,
        callback: Option<EventCallback>,
        extra_data: *mut c_void,
    ) -> OdinReturnCode {
        if !active() {
            fwd!(
                odin_room_set_event_callback,
                unsafe extern "C" fn(OdinRoomHandle, Option<EventCallback>, *mut c_void) -> OdinReturnCode,
                room,
                callback,
                extra_data
            );
            return ERR_NOT_INITIALIZED;
        }
        set_event_callback_inner(room, callback, extra_data)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_room_set_position_scale(room: OdinRoomHandle, scale: f32) -> OdinReturnCode {
        if !active() {
            fwd!(odin_room_set_position_scale, unsafe extern "C" fn(OdinRoomHandle, f32) -> OdinReturnCode, room, scale);
            return ERR_NOT_INITIALIZED;
        }
        if !scale.is_finite() || scale < 0.0 {
            return ERR_INVALID_ARGUMENT;
        }
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
        let Some(r) = s.rooms.get_mut(&room) else {
            return ERR_INVALID_HANDLE;
        };
        r.position_scale = scale;
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_room_join(room: OdinRoomHandle, url: *const c_char, token: *const c_char) -> OdinReturnCode {
        if !active() {
            fwd!(odin_room_join, unsafe extern "C" fn(OdinRoomHandle, *const c_char, *const c_char) -> OdinReturnCode, room, url, token);
            return ERR_NOT_INITIALIZED;
        }
        // SAFETY: `url` is a host-provided C string or null; `read_cstr` checks null and bounds.
        let _gateway = unsafe { read_cstr(url) };
        // SAFETY: `token` is a host-provided C string or null; `read_cstr` checks null and bounds.
        let Some(token_str) = (unsafe { read_cstr(token) }) else {
            return ERR_INVALID_ARGUMENT;
        };
        let fallback_user = net::lan().map_or_else(|| "player".to_string(), |l| format!("peer-{}", peer_id_u32(l.me())));
        let parsed = parse_auth(&token_str, &fallback_user);
        let vr = voice_room_name(&parsed.room_id);

        let (old_vr, hello_msg, pending) = {
            let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
            let mut stale_streams = Vec::new();
            let (old_vr, hello, evs) = {
                let Some(r) = s.rooms.get_mut(&room) else {
                    return ERR_INVALID_HANDLE;
                };
                let old_vr = if r.joined && r.voice_room != vr {
                    for rp in r.peers.values() {
                        if let Some(mh) = rp.media_handle {
                            stale_streams.push(mh);
                        }
                    }
                    r.peers.clear();
                    Some(r.voice_room.clone())
                } else {
                    None
                };
                r.room_id = parsed.room_id.clone();
                r.voice_room = vr.clone();
                r.customer = parsed.customer.clone();
                r.own_user_id = parsed.user_id.clone();
                if let Some(ud) = parsed.initial_user_data {
                    r.own_user_data = ud;
                }
                r.joined = true;
                let pos = r.own_pos.map(|[x, y]| [x, y, 0.0]);
                let hello =
                    encode_hello(r.own_peer_id as u32, &r.own_user_id, &r.own_user_data, pos);
                let mut evs = Vec::new();
                if let Some(cb) = r.callback {
                    evs.push((
                        room,
                        cb,
                        OwnedEvent::RoomConnectionStateChanged {
                            state: OdinRoomConnectionState::Connecting,
                            reason: OdinRoomConnectionStateChangeReason::ClientRequested,
                        },
                    ));
                    evs.push((
                        room,
                        cb,
                        OwnedEvent::RoomConnectionStateChanged {
                            state: OdinRoomConnectionState::Connected,
                            reason: OdinRoomConnectionStateChangeReason::ClientRequested,
                        },
                    ));
                    evs.push((
                        room,
                        cb,
                        OwnedEvent::Joined {
                            room_id: to_cstring(&r.room_id),
                            room_user_data: r.room_user_data.clone(),
                            customer: to_cstring(&r.customer),
                            own_peer_id: r.own_peer_id,
                            own_user_id: to_cstring(&r.own_user_id),
                        },
                    ));
                }
                (old_vr, hello, evs)
            };
            for mh in stale_streams {
                s.streams.remove(&mh);
            }
            (old_vr, hello, evs)
        };

        if let Some(lan) = net::lan() {
            if let Some(prev) = old_vr {
                voice::leave(lan, &prev);
            }
            voice::join(lan, &vr, false, false);
            voice::send_data(lan, &vr, &hello_msg);
        }
        log!("odin(v1): joined room '{}' as '{}'", parsed.room_id, parsed.user_id);
        dispatch_events(pending);
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_room_id(room: OdinRoomHandle, out_id: *mut c_char, out_id_len: usize) -> OdinReturnCode {
        if !active() {
            fwd!(odin_room_id, unsafe extern "C" fn(OdinRoomHandle, *mut c_char, usize) -> OdinReturnCode, room, out_id, out_id_len);
            return ERR_NOT_INITIALIZED;
        }
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
        let Some(r) = s.rooms.get(&room) else {
            return ERR_INVALID_HANDLE;
        };
        match write_c_string(&r.room_id, out_id as *mut u8, out_id_len) {
            Ok(n) => n as OdinReturnCode,
            Err(_) => ERR_BUFFER_TOO_SMALL,
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_room_customer(room: OdinRoomHandle, out_customer: *mut c_char, out_customer_len: usize) -> OdinReturnCode {
        if !active() {
            fwd!(odin_room_customer, unsafe extern "C" fn(OdinRoomHandle, *mut c_char, usize) -> OdinReturnCode, room, out_customer, out_customer_len);
            return ERR_NOT_INITIALIZED;
        }
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
        let Some(r) = s.rooms.get(&room) else {
            return ERR_INVALID_HANDLE;
        };
        match write_c_string(&r.customer, out_customer as *mut u8, out_customer_len) {
            Ok(n) => n as OdinReturnCode,
            Err(_) => ERR_BUFFER_TOO_SMALL,
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_room_peer_id(room: OdinRoomHandle, out_peer_id: *mut u64) -> OdinReturnCode {
        if !active() {
            fwd!(odin_room_peer_id, unsafe extern "C" fn(OdinRoomHandle, *mut u64) -> OdinReturnCode, room, out_peer_id);
            return ERR_NOT_INITIALIZED;
        }
        if out_peer_id.is_null() || !crate::sys::win::writable(out_peer_id as usize, size_of::<u64>()) {
            return ERR_INVALID_ARGUMENT;
        }
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
        let Some(r) = s.rooms.get(&room) else {
            return ERR_INVALID_HANDLE;
        };
        // SAFETY: `out_peer_id` was verified non-null and writable for `size_of::<u64>()` bytes.
        unsafe { out_peer_id.write_unaligned(r.own_peer_id) };
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_room_connection_stats(room: OdinRoomHandle, stats: *mut OdinConnectionStats) -> OdinReturnCode {
        if !active() {
            fwd!(odin_room_connection_stats, unsafe extern "C" fn(OdinRoomHandle, *mut OdinConnectionStats) -> OdinReturnCode, room, stats);
            return ERR_NOT_INITIALIZED;
        }
        if stats.is_null() || !crate::sys::win::writable(stats as usize, size_of::<OdinConnectionStats>()) {
            return ERR_INVALID_ARGUMENT;
        }
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
        let Some(r) = s.rooms.get(&room) else {
            return ERR_INVALID_HANDLE;
        };
        // SAFETY: `stats` was verified non-null and writable for `size_of::<OdinConnectionStats>()` bytes.
        unsafe { stats.write_unaligned(r.stats) };
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_room_update_user_data(
        room: OdinRoomHandle,
        target: OdinUserDataTarget,
        user_data: *const u8,
        user_data_length: usize,
    ) -> OdinReturnCode {
        if !active() {
            fwd!(
                odin_room_update_user_data,
                unsafe extern "C" fn(OdinRoomHandle, OdinUserDataTarget, *const u8, usize) -> OdinReturnCode,
                room,
                target,
                user_data,
                user_data_length
            );
            return ERR_NOT_INITIALIZED;
        }
        if user_data_length > 0 && user_data.is_null() {
            return ERR_INVALID_ARGUMENT;
        }
        if user_data_length > MAX_USER_DATA {
            return ERR_INVALID_ARGUMENT;
        }
        if user_data_length > 0 && !crate::sys::read::readable(user_data as usize, user_data_length) {
            return ERR_INVALID_ARGUMENT;
        }
        let data = if user_data_length == 0 {
            Vec::new()
        } else {
            // SAFETY: `user_data` was verified non-null and readable for `user_data_length` bytes.
            unsafe { std::slice::from_raw_parts(user_data, user_data_length) }.to_vec()
        };
        let to_send = {
            let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
            let Some(r) = s.rooms.get_mut(&room) else {
                return ERR_INVALID_HANDLE;
            };
            let tag = match target {
                OdinUserDataTarget::Peer => wire::PEER_USER_DATA,
                OdinUserDataTarget::Room => wire::ROOM_USER_DATA,
            };
            let plan = r
                .joined
                .then(|| (r.voice_room.clone(), encode_tagged(tag, &data, MAX_USER_DATA)));
            match target {
                OdinUserDataTarget::Peer => r.own_user_data = data,
                OdinUserDataTarget::Room => r.room_user_data = data,
            }
            plan
        };
        if let (Some(lan), Some((vr, pkt))) = (net::lan(), to_send) {
            voice::send_data(lan, &vr, &pkt);
        }
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_room_update_position(room: OdinRoomHandle, x: f32, y: f32) -> OdinReturnCode {
        if !active() {
            fwd!(odin_room_update_position, unsafe extern "C" fn(OdinRoomHandle, f32, f32) -> OdinReturnCode, room, x, y);
            return ERR_NOT_INITIALIZED;
        }
        if !x.is_finite() || !y.is_finite() {
            return ERR_INVALID_ARGUMENT;
        }
        let to_send = {
            let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
            let Some(r) = s.rooms.get_mut(&room) else {
                return ERR_INVALID_HANDLE;
            };
            r.own_pos = Some([x, y]);
            if r.joined {
                Some((r.voice_room.clone(), encode_position([x, y, 0.0])))
            } else {
                None
            }
        };
        if let (Some(lan), Some((vr, pkt))) = (net::lan(), to_send) {
            voice::send_data(lan, &vr, &pkt);
        }
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_room_send_message(
        room: OdinRoomHandle,
        peer_id_list: *const u64,
        peer_id_list_size: usize,
        data: *const u8,
        data_length: usize,
    ) -> OdinReturnCode {
        if !active() {
            fwd!(
                odin_room_send_message,
                unsafe extern "C" fn(OdinRoomHandle, *const u64, usize, *const u8, usize) -> OdinReturnCode,
                room,
                peer_id_list,
                peer_id_list_size,
                data,
                data_length
            );
            return ERR_NOT_INITIALIZED;
        }
        if data_length > MAX_MSG_LEN {
            return ERR_INVALID_ARGUMENT;
        }
        let payload: &[u8] = if data_length == 0 {
            &[]
        } else if !crate::sys::read::readable(data as usize, data_length) {
            return ERR_INVALID_ARGUMENT;
        } else {
            // SAFETY: `data` was verified readable for `data_length <= MAX_MSG_LEN` bytes above.
            let Some(bytes) =
                (unsafe { crate::sys::ffi::bounded_slice(data, data_length, MAX_MSG_LEN) })
            else {
                return ERR_INVALID_ARGUMENT;
            };
            bytes
        };
        let target_ids: Option<&[u64]> = if !peer_id_list.is_null() && peer_id_list_size > 0 {
            let Some(bytes) = peer_id_list_size.checked_mul(size_of::<u64>()) else {
                return ERR_INVALID_ARGUMENT;
            };
            if peer_id_list_size > MAX_TARGET_PEERS
                || !crate::sys::read::readable(peer_id_list as usize, bytes)
            {
                return ERR_INVALID_ARGUMENT;
            }
            // SAFETY: `peer_id_list` was verified readable for `peer_id_list_size <= MAX_TARGET_PEERS` `u64` elements above.
            let Some(ids) = (unsafe {
                crate::sys::ffi::bounded_slice(peer_id_list, peer_id_list_size, MAX_TARGET_PEERS)
            }) else {
                return ERR_INVALID_ARGUMENT;
            };
            Some(ids)
        } else {
            None
        };

        let send_plan = {
            let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
            let Some(r) = s.rooms.get_mut(&room) else {
                return ERR_INVALID_HANDLE;
            };
            if !r.joined {
                return OK;
            }
            r.stats.udp_tx_datagrams = r.stats.udp_tx_datagrams.saturating_add(1);
            r.stats.udp_tx_bytes = r.stats.udp_tx_bytes.saturating_add(payload.len() as u64);
            let peers = target_ids.map(|ids| {
                r.peers
                    .values()
                    .filter(|rp| ids.contains(&rp.odin_id))
                    .map(|rp| rp.lan_peer)
                    .collect::<Vec<_>>()
            });
            (r.voice_room.clone(), peers, encode_tagged(wire::MESSAGE, payload, MAX_MSG_LEN))
        };

        if let Some(lan) = net::lan() {
            let (vr, peers, pkt) = send_plan;
            match peers {
                Some(list) if !list.is_empty() => {
                    voice::send_data_to(lan, &vr, &list, &pkt);
                }
                Some(_) => {}
                None => {
                    voice::send_data(lan, &vr, &pkt);
                }
            }
        }
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_room_add_media(room: OdinRoomHandle, media: OdinMediaStreamHandle) -> OdinReturnCode {
        if !active() {
            fwd!(odin_room_add_media, unsafe extern "C" fn(OdinRoomHandle, OdinMediaStreamHandle) -> OdinReturnCode, room, media);
            return ERR_NOT_INITIALIZED;
        }
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
        let Some(own_peer_id) = s.rooms.get(&room).map(|r| r.own_peer_id) else {
            return ERR_INVALID_HANDLE;
        };
        let Some(stream) = s.streams.get_mut(&media) else {
            return ERR_INVALID_HANDLE;
        };
        if !stream.is_input {
            return ERR_INVALID_ARGUMENT;
        }
        if stream.room_handle.is_some() {
            return ERR_ALREADY_ADDED;
        }
        stream.room_handle = Some(room);
        stream.peer_id = own_peer_id;
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_room_configure_apm(room: OdinRoomHandle, config: OdinApmConfig) -> OdinReturnCode {
        if !active() {
            fwd!(odin_room_configure_apm, unsafe extern "C" fn(OdinRoomHandle, OdinApmConfig) -> OdinReturnCode, room, config);
            return ERR_NOT_INITIALIZED;
        }
        let _ = config;
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
        if s.rooms.contains_key(&room) {
            OK
        } else {
            ERR_INVALID_HANDLE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_user_data_encode_before_move_matches_clone() {
        for (tag, joined) in [
            (wire::PEER_USER_DATA, true),
            (wire::PEER_USER_DATA, false),
            (wire::ROOM_USER_DATA, true),
            (wire::ROOM_USER_DATA, false),
        ] {
            let data = b"peer-meta".to_vec();
            let expected_data = data.clone();
            let expected_pkt = joined.then(|| encode_tagged(tag, &expected_data, MAX_USER_DATA));

            let pkt = joined.then(|| encode_tagged(tag, &data, MAX_USER_DATA));
            let stored = data;

            assert_eq!(stored, expected_data);
            assert_eq!(pkt, expected_pkt);
        }
    }

    #[test]
    fn send_message_borrowed_slice_matches_owned() {
        let payloads: &[&[u8]] = &[&[], b"msg-body"];
        for &payload in payloads {
            let owned = payload.to_vec();
            assert_eq!(
                encode_tagged(wire::MESSAGE, payload, MAX_MSG_LEN),
                encode_tagged(wire::MESSAGE, &owned, MAX_MSG_LEN)
            );
        }
        let ids_arr = [10u64, 20u64, 30u64];
        let target_borrowed: Option<&[u64]> = Some(&ids_arr);
        let target_owned: Option<Vec<u64>> = Some(ids_arr.to_vec());
        let peer_ids = [5u64, 10u64, 25u64, 30u64];
        let matched_borrowed: Vec<u64> = peer_ids
            .into_iter()
            .filter(|id| target_borrowed.is_some_and(|ids| ids.contains(id)))
            .collect();
        let matched_owned: Vec<u64> = peer_ids
            .into_iter()
            .filter(|id| target_owned.as_ref().is_some_and(|ids| ids.contains(id)))
            .collect();
        assert_eq!(matched_borrowed, matched_owned);
        assert_eq!(matched_borrowed, vec![10, 30]);
    }
}
