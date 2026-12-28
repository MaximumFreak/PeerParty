//! ODIN Voice 2.x C ABI stand-in (`odin_initialize` / `odin_v2.h`, 63 exports).

use std::ffi::{CString, c_char, c_void};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use peerparty_core::sync::traced::Mutex;
use peerparty_core::{Lan, PeerId};
use peerparty_hook_rt::util::{encoding, json};

use crate::net::{self, Front};
use crate::voice::{self, RoomEvent};

use super::state::{
    MAX_MSG_LEN, MAX_USER_DATA, decode_hello, decode_position, decode_v2_datagram,
    decode_v2_socket_data, decode_v2_socket_reset, encode_hello, peer_id_u32, wire, write_c_string,
};
use super::x64::read_cstr;

// ---- Forwarders for inactive mode ----

macro_rules! fwd {
    ($name:ident, $ty:ty, $($arg:expr),*) => {{
        let f = real(stringify!($name));
        if f != 0 {
            // SAFETY: `f` is the resolved address of the real SDK export matching `$name` with signature `$ty`.
            return unsafe { std::mem::transmute::<usize, $ty>(f)($($arg),*) };
        }
    }};
}

mod codec;
mod misc;
mod pipeline;
mod room;
mod types;

pub use types::*;

static STATE: LazyLock<Mutex<V2State>> =
    LazyLock::new(|| Mutex::new("voice.odin.v2.state", V2State::default()));

/// Serializes out-of-lock callback dispatch against `odin_room_free` / `odin_shutdown`
/// so freed `OdinRoom` / `OdinSocket` / `OdinCipher` pointers are never dereferenced
/// concurrently. Never acquired while holding `STATE`.
static DISPATCH_LOCK: LazyLock<Mutex<()>> =
    LazyLock::new(|| Mutex::new("voice.odin.v2.dispatch", ()));

thread_local! {
    static IN_DISPATCH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn free_v2_resources(cipher_ptr: usize, sockets: Vec<usize>, room_ptr: usize) {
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

use super::x64::to_cstring;

fn dispatch_calls(calls: Vec<PendingV2Call>) {
    if calls.is_empty() {
        return;
    }
    let _guard = if IN_DISPATCH.get() {
        None
    } else {
        Some(crate::voice::lock_sdk(
            &DISPATCH_LOCK,
            "voice.odin.v2.dispatch",
        ))
    };
    let prev = IN_DISPATCH.replace(true);

    for call in calls {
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

    IN_DISPATCH.set(prev);
    if !prev {
        let to_free = {
            let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
            std::mem::take(&mut s.deferred_frees)
        };
        for item in to_free {
            free_v2_resources(item.cipher_ptr, item.sockets, item.room_ptr);
        }
    }
}

fn rpc_notification(method: &str, params: json::Json) -> CString {
    let s = json::Json::obj(vec![
        ("jsonrpc", json::Json::str("2.0")),
        ("method", json::Json::str(method)),
        ("params", params),
    ])
    .to_string();
    to_cstring(&s)
}

fn start_pump_thread(stop: Arc<AtomicBool>) -> Option<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("peerparty-odin-v2".into())
        .spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                if let Some(lan) = net::lan() {
                    pump_once(lan);
                }
                net::wait_events(Front::Odin, Duration::from_millis(15));
            }
        })
        .ok()
}

const MAX_INBOUND_SOCKETS_PER_PEER: usize = 64;
const MAX_INBOUND_SOCKETS_PER_ROOM: usize = 256;

fn handle_socket_data(
    s: &mut V2State,
    rid: usize,
    peer: PeerId,
    bytes: &[u8],
    calls: &mut Vec<PendingV2Call>,
) {
    let Some((kind_byte, label, priority, payload)) = decode_v2_socket_data(bytes) else {
        return;
    };
    let room_meta = s.rooms.get(&rid).map(|r| {
        let odin_id = r
            .peers
            .get(&peer)
            .map_or_else(|| peer_id_u32(peer), |rp| rp.odin_id);
        (r.ptr, odin_id, r.callbacks)
    });
    let Some((room_ptr, odin_id, cbs)) = room_meta else {
        return;
    };
    let Some(on_socket) = cbs.on_socket else {
        return;
    };
    let key = (rid, odin_id, label);
    let sock_ptr = if let Some(&existing_id) = s.inbound_sockets.get(&key)
        && let Some(sk) = s.sockets.get(&existing_id)
    {
        sk.ptr
    } else {
        let (mut room_count, mut peer_count) = (0usize, 0usize);
        for &(k_rid, k_peer, _) in s.inbound_sockets.keys() {
            if k_rid == rid {
                room_count += 1;
                if k_peer == odin_id {
                    peer_count += 1;
                }
            }
        }
        if peer_count >= MAX_INBOUND_SOCKETS_PER_PEER || room_count >= MAX_INBOUND_SOCKETS_PER_ROOM
        {
            crate::log::throttled_key(("odin v2 inbound socket cap", &odin_id), 10, |n| {
                crate::log!(
                    "odin(v2): dropping inbound socket label={label} peer={odin_id} room={rid} (peer={peer_count}/{MAX_INBOUND_SOCKETS_PER_PEER}, room={room_count}/{MAX_INBOUND_SOCKETS_PER_ROOM}) n={n}"
                );
            });
            return;
        }
        let sid = s.alloc_id();
        let raw_sock = Box::into_raw(Box::new(OdinSocket { id: sid })) as usize;
        let kind = if kind_byte == 1 {
            OdinSocketKind::Unreliable
        } else {
            OdinSocketKind::Reliable
        };
        s.sockets.insert(
            sid,
            SocketState {
                ptr: raw_sock,
                room_id: rid,
                room_ptr,
                kind,
                is_inbound: true,
                remote_peer_id: odin_id,
                label,
                priority,
                send_closed: false,
            },
        );
        s.inbound_sockets.insert(key, sid);
        raw_sock
    };
    calls.push(PendingV2Call::Socket {
        socket_ptr: sock_ptr,
        cb: on_socket,
        user_data: cbs.user_data,
        bytes: payload.to_vec(),
    });
}

fn handle_room_data(
    s: &mut V2State,
    rid: usize,
    peer: PeerId,
    bytes: &[u8],
    calls: &mut Vec<PendingV2Call>,
) {
    let Some(&tag) = bytes.first() else {
        return;
    };
    match tag {
        wire::HELLO => {
            let Some(hello) = decode_hello(bytes) else {
                return;
            };
            if let Some(r) = s.rooms.get_mut(&rid)
                && !r.peers.contains_key(&peer)
            {
                if r.peers.len() >= MAX_PEERS_PER_ROOM {
                    return;
                }
                let ud_b64 = encoding::base64(&hello.user_data);
                r.peers.insert(
                    peer,
                    RemotePeerV2 {
                        lan_peer: peer,
                        odin_id: hello.peer_id,
                        user_id: hello.user_id.clone(),
                    },
                );
                if let Some(on_rpc) = r.callbacks.on_rpc {
                    calls.push(PendingV2Call::Rpc {
                        room_ptr: r.ptr,
                        cb: on_rpc,
                        user_data: r.callbacks.user_data,
                        json: rpc_notification(
                            "PeerJoined",
                            json::Json::obj(vec![
                                ("peer_id", json::Json::u64(u64::from(hello.peer_id))),
                                ("user_id", json::Json::str(hello.user_id)),
                                ("user_data", json::Json::str(ud_b64)),
                            ]),
                        ),
                    });
                }
            }
        }
        wire::PEER_USER_DATA => {
            let payload: Vec<u8> = bytes[1..].iter().copied().take(MAX_USER_DATA).collect();
            if let Some(r) = s.rooms.get(&rid)
                && let Some(rp) = r.peers.get(&peer)
            {
                let odin_id = rp.odin_id;
                if let Some(on_rpc) = r.callbacks.on_rpc {
                    calls.push(PendingV2Call::Rpc {
                        room_ptr: r.ptr,
                        cb: on_rpc,
                        user_data: r.callbacks.user_data,
                        json: rpc_notification(
                            "PeerUserDataChanged",
                            json::Json::obj(vec![
                                ("peer_id", json::Json::u64(u64::from(odin_id))),
                                ("user_data", json::Json::str(encoding::base64(&payload))),
                            ]),
                        ),
                    });
                }
            }
        }
        wire::ROOM_USER_DATA => {
            let payload: Vec<u8> = bytes[1..].iter().copied().take(MAX_USER_DATA).collect();
            if let Some(r) = s.rooms.get_mut(&rid) {
                r.room_user_data = payload.clone();
                if let Some(on_rpc) = r.callbacks.on_rpc {
                    calls.push(PendingV2Call::Rpc {
                        room_ptr: r.ptr,
                        cb: on_rpc,
                        user_data: r.callbacks.user_data,
                        json: rpc_notification(
                            "RoomUserDataChanged",
                            json::Json::obj(vec![(
                                "user_data",
                                json::Json::str(encoding::base64(&payload)),
                            )]),
                        ),
                    });
                }
            }
        }
        wire::POSITION => {
            let _ = decode_position(bytes);
        }
        wire::MESSAGE => {
            let payload: Vec<u8> = bytes[1..].iter().copied().take(MAX_MSG_LEN).collect();
            if let Some(r) = s.rooms.get_mut(&rid) {
                let odin_id = r
                    .peers
                    .get(&peer)
                    .map_or_else(|| peer_id_u32(peer), |rp| rp.odin_id);
                if let Some(on_rpc) = r.callbacks.on_rpc {
                    calls.push(PendingV2Call::Rpc {
                        room_ptr: r.ptr,
                        cb: on_rpc,
                        user_data: r.callbacks.user_data,
                        json: rpc_notification(
                            "MessageReceived",
                            json::Json::obj(vec![
                                ("sender_peer_id", json::Json::u64(u64::from(odin_id))),
                                ("message", json::Json::str(encoding::base64(&payload))),
                            ]),
                        ),
                    });
                }
            }
        }
        wire::V2_DATAGRAM => {
            if let Some((channel_mask, ssrc_id, payload)) = decode_v2_datagram(bytes)
                && let Some(r) = s.rooms.get_mut(&rid)
            {
                r.stats.udp_rx_datagrams = r.stats.udp_rx_datagrams.saturating_add(1);
                r.stats.udp_rx_bytes = r.stats.udp_rx_bytes.saturating_add(payload.len() as u64);
                let odin_id = r
                    .peers
                    .get(&peer)
                    .map_or_else(|| peer_id_u32(peer), |rp| rp.odin_id);
                if let Some(on_datagram) = r.callbacks.on_datagram {
                    calls.push(PendingV2Call::Datagram {
                        room_ptr: r.ptr,
                        cb: on_datagram,
                        user_data: r.callbacks.user_data,
                        props: OdinDatagramProperties {
                            peer_id: odin_id,
                            channel_mask,
                            ssrc_id,
                            reserved: [0; 4],
                        },
                        bytes: payload.to_vec(),
                        cipher_ptr: r.cipher_ptr,
                    });
                }
            }
        }
        wire::V2_SOCKET_DATA => handle_socket_data(s, rid, peer, bytes, calls),
        wire::V2_SOCKET_RESET => {
            if let Some(label) = decode_v2_socket_reset(bytes) {
                let odin_id = s.rooms.get(&rid).map(|r| {
                    r.peers
                        .get(&peer)
                        .map_or_else(|| peer_id_u32(peer), |rp| rp.odin_id)
                });
                if let Some(odin_id) = odin_id
                    && let Some(&sid) = s.inbound_sockets.get(&(rid, odin_id, label))
                    && let Some(sk) = s.sockets.get_mut(&sid)
                {
                    sk.send_closed = true;
                }
            }
        }
        wire::V2_RPC => {
            if let Ok(text) = std::str::from_utf8(&bytes[1..])
                && let Some(r) = s.rooms.get(&rid)
                && let Some(on_rpc) = r.callbacks.on_rpc
            {
                calls.push(PendingV2Call::Rpc {
                    room_ptr: r.ptr,
                    cb: on_rpc,
                    user_data: r.callbacks.user_data,
                    json: to_cstring(text),
                });
            }
        }
        _ => {}
    }
}

fn handle_room_event(
    s: &mut V2State,
    rid: usize,
    voice_room: &str,
    ev: RoomEvent,
    hellos: &mut Vec<(String, PeerId, Vec<u8>)>,
    calls: &mut Vec<PendingV2Call>,
) {
    match ev {
        RoomEvent::Joined(peer) => {
            if let Some(r) = s.rooms.get(&rid) {
                let msg = encode_hello(
                    r.own_peer_id,
                    &r.own_user_id,
                    &r.own_user_data,
                    Some(r.own_pos),
                );
                hellos.push((voice_room.to_string(), peer, msg));
            }
        }
        RoomEvent::Left(peer) => {
            let removed = s.rooms.get_mut(&rid).and_then(|r| {
                r.peers
                    .remove(&peer)
                    .map(|p| (p.odin_id, r.ptr, r.callbacks))
            });
            if let Some((odin_id, room_ptr, cbs)) = removed
                && let Some(on_rpc) = cbs.on_rpc
            {
                calls.push(PendingV2Call::Rpc {
                    room_ptr,
                    cb: on_rpc,
                    user_data: cbs.user_data,
                    json: rpc_notification(
                        "PeerLeft",
                        json::Json::obj(vec![("peer_id", json::Json::u64(u64::from(odin_id)))]),
                    ),
                });
            }
        }
        RoomEvent::Data(peer, bytes) => handle_room_data(s, rid, peer, &bytes, calls),
        RoomEvent::Audio(_, _) | RoomEvent::Speaking(_, _) => {}
    }
}

fn pump_once(lan: &Lan) {
    for ev in net::take(Front::Odin) {
        voice::on_event(lan, &ev);
    }
    voice::pump(lan);

    let mut calls: Vec<PendingV2Call> = Vec::new();
    let mut hellos: Vec<(String, PeerId, Vec<u8>)> = Vec::new();

    {
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        if !s.initialized {
            return;
        }
        let room_ids: Vec<usize> = s.rooms.keys().copied().collect();
        for rid in room_ids {
            let Some((voice_room, closed)) =
                s.rooms.get(&rid).map(|r| (r.voice_room.clone(), r.closed))
            else {
                continue;
            };
            if closed {
                continue;
            }
            for ev in voice::take(&voice_room) {
                handle_room_event(&mut s, rid, &voice_room, ev, &mut hellos, &mut calls);
            }
        }
    }

    for (voice_room, peer, msg) in hellos {
        voice::send_data_to(lan, &voice_room, &[peer], &msg);
    }
    dispatch_calls(calls);
}

fn write_u32_c_string(text: &str, out: *mut c_char, out_len: *mut u32) -> OdinError {
    if !writable_ptr(out_len) {
        return err(
            OdinError::ArgumentNull,
            "length pointer is null or unwritable",
        );
    }
    // SAFETY: `out_len` was checked non-null and writable for `size_of::<u32>()` bytes.
    let cap = unsafe { out_len.read_unaligned() } as usize;
    match write_c_string(text, out as *mut u8, cap) {
        Ok(written) => {
            // SAFETY: `out_len` was checked non-null and writable for `size_of::<u32>()` bytes.
            unsafe { out_len.write_unaligned(written as u32) };
            OdinError::Success
        }
        Err(required) => {
            // SAFETY: `out_len` was checked non-null and writable for `size_of::<u32>()` bytes.
            unsafe { out_len.write_unaligned(required as u32) };
            err(OdinError::ArgumentTooSmall, "output buffer too small")
        }
    }
}

/// Acquires `DISPATCH_LOCK` (when not already dispatching on this thread), sets `IN_DISPATCH`,
/// and drains `deferred_frees` on exit so re-entrant `odin_*_free` calls never self-deadlock.
fn with_dispatch<R>(f: impl FnOnce() -> R) -> R {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            IN_DISPATCH.set(self.0);
            if !self.0 {
                let to_free = {
                    let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
                    std::mem::take(&mut s.deferred_frees)
                };
                for item in to_free {
                    free_v2_resources(item.cipher_ptr, item.sockets, item.room_ptr);
                }
            }
        }
    }
    let prev = IN_DISPATCH.get();
    let _lock = (!prev).then(|| crate::voice::lock_sdk(&DISPATCH_LOCK, "voice.odin.v2.dispatch"));
    IN_DISPATCH.set(true);
    let _restore = Restore(prev);
    f()
}

/// # Safety
///
/// `pipe_ptr` and `handle` must come from `Box::into_raw` after removal from `STATE`.
unsafe fn drain_and_free<T>(pipe_ptr: usize, handle: *mut T) {
    if !IN_DISPATCH.get() {
        drop(crate::voice::lock_sdk(
            &DISPATCH_LOCK,
            "voice.odin.v2.dispatch",
        ));
    }
    // SAFETY: Caller removed both pointers from `STATE` and verified ownership.
    unsafe {
        drop(Box::from_raw(pipe_ptr as *mut OdinPipeline));
        drop(Box::from_raw(handle));
    }
}

pub fn resolve(name: &str) -> Option<usize> {
    match name {
        "odin_initialize" => Some(room::odin_initialize as *const () as usize),
        "odin_shutdown" => Some(room::odin_shutdown as *const () as usize),
        "odin_error_get_last_error" => Some(room::odin_error_get_last_error as *const () as usize),
        "odin_error_reset_last_error" => {
            Some(room::odin_error_reset_last_error as *const () as usize)
        }
        "odin_room_create" => Some(room::odin_room_create as *const () as usize),
        "odin_room_close" => Some(room::odin_room_close as *const () as usize),
        "odin_room_get_name" => Some(room::odin_room_get_name as *const () as usize),
        "odin_room_get_connection_id" => {
            Some(room::odin_room_get_connection_id as *const () as usize)
        }
        "odin_room_get_connection_stats" => {
            Some(room::odin_room_get_connection_stats as *const () as usize)
        }
        "odin_room_resend_user_data" => {
            Some(room::odin_room_resend_user_data as *const () as usize)
        }
        "odin_room_send_rpc" => Some(room::odin_room_send_rpc as *const () as usize),
        "odin_room_send_loopback_rpc" => {
            Some(room::odin_room_send_loopback_rpc as *const () as usize)
        }
        "odin_room_send_datagram" => Some(room::odin_room_send_datagram as *const () as usize),
        "odin_room_free" => Some(room::odin_room_free as *const () as usize),
        "odin_decoder_create" => Some(codec::odin_decoder_create as *const () as usize),
        "odin_decoder_get_pipeline" => Some(codec::odin_decoder_get_pipeline as *const () as usize),
        "odin_decoder_push" => Some(codec::odin_decoder_push as *const () as usize),
        "odin_decoder_pop" => Some(codec::odin_decoder_pop as *const () as usize),
        "odin_decoder_get_stats" => Some(codec::odin_decoder_get_stats as *const () as usize),
        "odin_decoder_get_active_channels" => {
            Some(codec::odin_decoder_get_active_channels as *const () as usize)
        }
        "odin_decoder_get_positions" => {
            Some(codec::odin_decoder_get_positions as *const () as usize)
        }
        "odin_decoder_is_silent" => Some(codec::odin_decoder_is_silent as *const () as usize),
        "odin_decoder_set_event_callback" => {
            Some(codec::odin_decoder_set_event_callback as *const () as usize)
        }
        "odin_decoder_free" => Some(codec::odin_decoder_free as *const () as usize),
        "odin_encoder_create" => Some(codec::odin_encoder_create as *const () as usize),
        "odin_encoder_create_ex" => Some(codec::odin_encoder_create_ex as *const () as usize),
        "odin_encoder_get_pipeline" => Some(codec::odin_encoder_get_pipeline as *const () as usize),
        "odin_encoder_push" => Some(codec::odin_encoder_push as *const () as usize),
        "odin_encoder_pop" => Some(codec::odin_encoder_pop as *const () as usize),
        "odin_encoder_set_position" => Some(codec::odin_encoder_set_position as *const () as usize),
        "odin_encoder_clear_position" => {
            Some(codec::odin_encoder_clear_position as *const () as usize)
        }
        "odin_encoder_is_silent" => Some(codec::odin_encoder_is_silent as *const () as usize),
        "odin_encoder_set_event_callback" => {
            Some(codec::odin_encoder_set_event_callback as *const () as usize)
        }
        "odin_encoder_free" => Some(codec::odin_encoder_free as *const () as usize),
        "odin_pipeline_insert_vad_effect" => {
            Some(pipeline::odin_pipeline_insert_vad_effect as *const () as usize)
        }
        "odin_pipeline_get_vad_config" => {
            Some(pipeline::odin_pipeline_get_vad_config as *const () as usize)
        }
        "odin_pipeline_set_vad_config" => {
            Some(pipeline::odin_pipeline_set_vad_config as *const () as usize)
        }
        "odin_pipeline_insert_apm_effect" => {
            Some(pipeline::odin_pipeline_insert_apm_effect as *const () as usize)
        }
        "odin_pipeline_get_apm_config" => {
            Some(pipeline::odin_pipeline_get_apm_config as *const () as usize)
        }
        "odin_pipeline_set_apm_config" => {
            Some(pipeline::odin_pipeline_set_apm_config as *const () as usize)
        }
        "odin_pipeline_update_apm_playback" => {
            Some(pipeline::odin_pipeline_update_apm_playback as *const () as usize)
        }
        "odin_pipeline_insert_vi_effect" => {
            Some(pipeline::odin_pipeline_insert_vi_effect as *const () as usize)
        }
        "odin_pipeline_get_vi_config" => {
            Some(pipeline::odin_pipeline_get_vi_config as *const () as usize)
        }
        "odin_pipeline_set_vi_config" => {
            Some(pipeline::odin_pipeline_set_vi_config as *const () as usize)
        }
        "odin_pipeline_insert_custom_effect" => {
            Some(pipeline::odin_pipeline_insert_custom_effect as *const () as usize)
        }
        "odin_pipeline_get_effect_id" => {
            Some(pipeline::odin_pipeline_get_effect_id as *const () as usize)
        }
        "odin_pipeline_get_effect_index" => {
            Some(pipeline::odin_pipeline_get_effect_index as *const () as usize)
        }
        "odin_pipeline_get_effect_type" => {
            Some(pipeline::odin_pipeline_get_effect_type as *const () as usize)
        }
        "odin_pipeline_get_effect_count" => {
            Some(pipeline::odin_pipeline_get_effect_count as *const () as usize)
        }
        "odin_pipeline_move_effect" => {
            Some(pipeline::odin_pipeline_move_effect as *const () as usize)
        }
        "odin_pipeline_remove_effect" => {
            Some(pipeline::odin_pipeline_remove_effect as *const () as usize)
        }
        "odin_socket_create" => Some(misc::odin_socket_create as *const () as usize),
        "odin_socket_info" => Some(misc::odin_socket_info as *const () as usize),
        "odin_socket_send" => Some(misc::odin_socket_send as *const () as usize),
        "odin_socket_reset" => Some(misc::odin_socket_reset as *const () as usize),
        "odin_token_generator_create" => {
            Some(misc::odin_token_generator_create as *const () as usize)
        }
        "odin_token_generator_free" => Some(misc::odin_token_generator_free as *const () as usize),
        "odin_token_generator_get_access_key" => {
            Some(misc::odin_token_generator_get_access_key as *const () as usize)
        }
        "odin_token_generator_get_key_id" => {
            Some(misc::odin_token_generator_get_key_id as *const () as usize)
        }
        "odin_token_generator_get_public_key" => {
            Some(misc::odin_token_generator_get_public_key as *const () as usize)
        }
        "odin_token_generator_sign" => Some(misc::odin_token_generator_sign as *const () as usize),
        "odin_debug_dump_state" => Some(misc::odin_debug_dump_state as *const () as usize),
        "odin_debug_set_logging_hook" => {
            Some(misc::odin_debug_set_logging_hook as *const () as usize)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    #[test]
    fn v2_abi_sizes_discriminants_and_datagram_round_trip() {
        assert_eq!(OdinError::Success as i32, 0);
        assert_eq!(OdinError::NoData as i32, 1);
        assert_eq!(OdinError::ArgumentNull as i32, -11);
        assert_eq!(OdinError::AudioVoiceIsolationFailed as i32, -46);
        assert_eq!(OdinAudioEvents::IsSilentChanged as i32, 1);
        assert_eq!(OdinAudioEvents::PositionsChanged as i32, 2);
        assert_eq!(OdinAudioEvents::All as i32, -1);
        assert_eq!(std::mem::size_of::<OdinDatagramProperties>(), 40);
        assert_eq!(std::mem::size_of::<OdinConnectionStats>(), 40);
        assert_eq!(std::mem::size_of::<OdinDecoderStats>(), 32);
        assert_eq!(std::mem::size_of::<OdinPosition>(), 12);
        assert_eq!(std::mem::size_of::<OdinSocketInfo>(), 32);

        let mut positions = BTreeMap::new();
        positions.insert(
            0b01,
            OdinPosition {
                x: 1.0,
                y: 2.0,
                z: 3.0,
            },
        );
        positions.insert(
            0b10,
            OdinPosition {
                x: -4.0,
                y: 5.5,
                z: 0.0,
            },
        );
        let packed = pack_v2_audio_datagram(7, 0b11, 1, &positions, true, b"fake-opus");
        let unpacked = unpack_v2_audio_datagram(&packed).expect("valid datagram");
        assert_eq!(unpacked.channel_mask, 0b11);
        assert_eq!(unpacked.channels, 1);
        assert!(unpacked.is_opus);
        assert_eq!(unpacked.positions.len(), 2);
        assert_eq!(unpacked.payload, b"fake-opus");
        assert!(unpack_v2_audio_datagram(b"BAD!").is_none());

        assert!(resolve("odin_initialize").is_some());
        assert!(resolve("odin_room_create").is_some());
        assert!(resolve("odin_encoder_create_ex").is_some());
        assert!(resolve("odin_pipeline_insert_vi_effect").is_some());
        assert!(resolve("odin_socket_create").is_some());
        assert!(resolve("odin_debug_dump_state").is_some());
        assert!(resolve("odin_startup").is_none());
    }

    extern "C" fn noop_on_socket(
        _sock: *mut OdinSocket,
        _data: *const u8,
        _len: u32,
        _ud: *mut c_void,
    ) {
    }

    #[test]
    fn inbound_sockets_are_capped_per_peer_and_per_room() {
        let mut s = V2State::default();
        let rid = s.alloc_id();
        s.rooms.insert(
            rid,
            RoomV2 {
                ptr: 0x1000,
                closed: false,
                room_name: "cap-room".to_string(),
                voice_room: "odin:cap-room".to_string(),
                connection_id: 1,
                own_peer_id: 1,
                own_user_id: "me".to_string(),
                own_user_data: Vec::new(),
                room_user_data: Vec::new(),
                own_pos: [0.0; 3],
                callbacks: RoomCallbacks {
                    on_datagram: None,
                    on_rpc: None,
                    on_socket: Some(noop_on_socket),
                    user_data: 0,
                },
                cipher_ptr: 0,
                peers: std::collections::HashMap::new(),
                stats: OdinConnectionStats::default(),
                ssrc_id: 1,
            },
        );

        let peer0 = PeerId([1; 16]);
        let mut calls = Vec::new();
        for label in 0..(MAX_INBOUND_SOCKETS_PER_PEER as i32 + 10) {
            let pkt = super::super::state::encode_v2_socket_data(1, label, 0, b"hi");
            handle_socket_data(&mut s, rid, peer0, &pkt, &mut calls);
        }
        assert_eq!(s.inbound_sockets.len(), MAX_INBOUND_SOCKETS_PER_PEER);
        assert_eq!(s.sockets.len(), MAX_INBOUND_SOCKETS_PER_PEER);
        assert_eq!(calls.len(), MAX_INBOUND_SOCKETS_PER_PEER);

        // Existing socket label still dispatches after reaching the per-peer cap.
        let reuse = super::super::state::encode_v2_socket_data(1, 0, 0, b"again");
        handle_socket_data(&mut s, rid, peer0, &reuse, &mut calls);
        assert_eq!(calls.len(), MAX_INBOUND_SOCKETS_PER_PEER + 1);
        assert_eq!(s.inbound_sockets.len(), MAX_INBOUND_SOCKETS_PER_PEER);

        // Distinct peers fill up to MAX_INBOUND_SOCKETS_PER_ROOM, then stop.
        let extra_peers = (MAX_INBOUND_SOCKETS_PER_ROOM / MAX_INBOUND_SOCKETS_PER_PEER) + 1;
        for p in 2u8..=(extra_peers as u8 + 1) {
            let peer = PeerId([p; 16]);
            for label in 0..(MAX_INBOUND_SOCKETS_PER_PEER as i32) {
                let pkt = super::super::state::encode_v2_socket_data(1, label, 0, b"hi");
                handle_socket_data(&mut s, rid, peer, &pkt, &mut calls);
            }
        }
        assert_eq!(s.inbound_sockets.len(), MAX_INBOUND_SOCKETS_PER_ROOM);
        assert_eq!(s.sockets.len(), MAX_INBOUND_SOCKETS_PER_ROOM);

        let ptrs: Vec<usize> = s.sockets.drain().map(|(_, sk)| sk.ptr).collect();
        s.inbound_sockets.clear();
        free_v2_resources(0, ptrs, 0);
    }

    #[test]
    fn v2_handle_caps_reject_excess_rooms_codecs_and_outbound_sockets() {
        let mut s = V2State::default();
        assert!(s.can_add_room());
        assert!(s.can_add_decoder());
        assert!(s.can_add_encoder());
        assert!(s.can_add_outbound_socket());

        for _ in 0..MAX_ROOMS {
            assert!(s.can_add_room());
            let id = s.alloc_id();
            s.rooms.insert(
                id,
                RoomV2 {
                    ptr: 0x1000 + id,
                    closed: false,
                    room_name: "cap-room".to_string(),
                    voice_room: "odin:cap-room".to_string(),
                    connection_id: 1,
                    own_peer_id: 1,
                    own_user_id: "me".to_string(),
                    own_user_data: Vec::new(),
                    room_user_data: Vec::new(),
                    own_pos: [0.0; 3],
                    callbacks: RoomCallbacks {
                        on_datagram: None,
                        on_rpc: None,
                        on_socket: None,
                        user_data: 0,
                    },
                    cipher_ptr: 0,
                    peers: std::collections::HashMap::new(),
                    stats: OdinConnectionStats::default(),
                    ssrc_id: 1,
                },
            );
        }
        assert!(!s.can_add_room());

        for _ in 0..MAX_CODECS {
            assert!(s.can_add_decoder());
            let id = s.alloc_id();
            s.decoders.insert(
                id,
                DecoderState {
                    ptr: 0x2000 + id,
                    pipeline_ptr: 0,
                    sample_rate: 48_000,
                    channels: 1,
                    pcm_out: std::collections::VecDeque::new(),
                    active_channels: 0,
                    positions: std::collections::BTreeMap::new(),
                    is_silent: true,
                    stats: OdinDecoderStats::default(),
                    event_filter: 0,
                    event_cb: None,
                    opus: None,
                },
            );

            assert!(s.can_add_encoder());
            let eid = s.alloc_id();
            s.encoders.insert(
                eid,
                EncoderState {
                    ptr: 0x3000 + eid,
                    pipeline_ptr: 0,
                    peer_id: 1,
                    sample_rate: 48_000,
                    channels: 1,
                    pcm_acc: std::collections::VecDeque::new(),
                    out_queue: std::collections::VecDeque::new(),
                    positions: std::collections::BTreeMap::new(),
                    is_silent: true,
                    event_filter: 0,
                    event_cb: None,
                    opus: None,
                },
            );
        }
        assert!(!s.can_add_decoder());
        assert!(!s.can_add_encoder());

        // Inbound sockets do not count against MAX_OUTBOUND_SOCKETS.
        for i in 0..16 {
            let id = s.alloc_id();
            s.sockets.insert(
                id,
                SocketState {
                    ptr: 0x4000 + id,
                    room_id: 1,
                    room_ptr: 0x1001,
                    kind: OdinSocketKind::Reliable,
                    is_inbound: true,
                    remote_peer_id: 1,
                    label: i,
                    priority: 0,
                    send_closed: false,
                },
            );
        }
        assert!(s.can_add_outbound_socket());

        for i in 0..MAX_OUTBOUND_SOCKETS {
            assert!(s.can_add_outbound_socket());
            let id = s.alloc_id();
            s.sockets.insert(
                id,
                SocketState {
                    ptr: 0x5000 + id,
                    room_id: 1,
                    room_ptr: 0x1001,
                    kind: OdinSocketKind::Reliable,
                    is_inbound: false,
                    remote_peer_id: 1,
                    label: i as i32,
                    priority: 0,
                    send_closed: false,
                },
            );
        }
        assert!(!s.can_add_outbound_socket());
    }
}
