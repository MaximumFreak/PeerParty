//! ODIN Voice 1.x C ABI stand-in (`odin_startup` / `odin_v1.h`, 44 exports).

use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use peerparty_core::sync::traced::Mutex;
use peerparty_core::{Lan, PeerId};

use crate::log;
use crate::net::{self, Front};
use crate::voice::{self, Frame, RoomEvent};

use super::state::{
    MAX_MSG_LEN, MAX_RING_SAMPLES, MAX_USER_DATA, convert_interleaved_f32, decode_hello,
    decode_position, encode_hello, i16_to_f32, in_proximity_2d, peer_id_u64, push_ring, wire,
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

mod media;
mod room;
mod types;

#[cfg(test)]
use types::RoomState;
use types::{
    CallbackSlot, DEFAULT_CHANNELS, DEFAULT_RATE, ERR_ALREADY_ADDED, ERR_BUFFER_TOO_SMALL,
    ERR_INVALID_ARGUMENT, ERR_INVALID_HANDLE, ERR_NOT_INITIALIZED, ERR_UNSUPPORTED,
    MAX_PEERS_PER_ROOM, MAX_STREAMS, MediaStream, OK, OwnedEvent, RemotePeer, V1State,
};
pub use types::{
    OdinAudioStreamConfig, OdinAudioStreamStats, OdinEvent, OdinEventJoinedData,
    OdinEventMediaActiveStateChangedData, OdinEventMediaAddedData, OdinEventMediaRemovedData,
    OdinEventMessageReceivedData, OdinEventPeerJoinedData, OdinEventPeerLeftData,
    OdinEventPeerUserDataChangedData, OdinEventRoomConnectionStateChangedData,
    OdinEventRoomUserDataChangedData, OdinEventTag, OdinEventUnion, OdinReturnCode, OdinRoomHandle,
};
#[cfg(test)]
pub use types::{OdinConnectionStats, OdinRoomConnectionState, OdinUserDataTarget};

static STATE: LazyLock<Mutex<V1State>> =
    LazyLock::new(|| Mutex::new("voice.odin.v1.state", V1State::default()));

/// Serializes out-of-lock callback dispatch against `odin_room_destroy`,
/// `odin_room_close`, `odin_room_set_event_callback`, and `odin_shutdown` so
/// freed host `extra_data` pointers are never dereferenced concurrently.
/// Never acquired while holding `STATE`.
static DISPATCH_LOCK: LazyLock<Mutex<()>> =
    LazyLock::new(|| Mutex::new("voice.odin.v1.dispatch", ()));

thread_local! {
    static IN_DISPATCH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

struct InDispatchGuard(bool);

impl InDispatchGuard {
    fn enter() -> Self {
        Self(IN_DISPATCH.replace(true))
    }
}

impl Drop for InDispatchGuard {
    fn drop(&mut self) {
        IN_DISPATCH.set(self.0);
    }
}

/// Waits for any in-flight `dispatch_events` call on another thread to finish
/// before returning from teardown. Skipped when called re-entrantly from a
/// callback. Must never be called while holding `STATE`.
///
/// Uses `crate::sys::lock` (not `lock_sdk`) so holding `DISPATCH_LOCK` across
/// an untrusted host callback does not trip `lock_order`'s same-rank
/// `SdkState` reentrancy check when the callback invokes `odin_*` APIs.
pub(super) fn wait_for_dispatch() {
    if !IN_DISPATCH.get() {
        let _guard = crate::sys::lock(&DISPATCH_LOCK);
    }
}

pub(super) fn in_dispatch() -> bool {
    IN_DISPATCH.get()
}

fn callback_is_live(handle: OdinRoomHandle, cb: CallbackSlot) -> bool {
    let s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
    s.rooms
        .get(&handle)
        .and_then(|r| r.callback)
        .is_some_and(|cur| std::ptr::fn_addr_eq(cur.func, cb.func) && cur.extra == cb.extra)
}

use super::x64::to_cstring;

fn dispatch_events(pending: Vec<(OdinRoomHandle, CallbackSlot, OwnedEvent)>) {
    if pending.is_empty() {
        return;
    }
    let _lock = if IN_DISPATCH.get() {
        None
    } else {
        Some(crate::sys::lock(&DISPATCH_LOCK))
    };
    let _in_dispatch = InDispatchGuard::enter();
    for (handle, cb, ev) in pending {
        if !callback_is_live(handle, cb) {
            continue;
        }
        let extra = cb.extra as *mut c_void;
        match ev {
            OwnedEvent::Joined {
                room_id,
                room_user_data,
                customer,
                own_peer_id,
                own_user_id,
            } => {
                let raw = OdinEvent {
                    tag: OdinEventTag::Joined,
                    data: OdinEventUnion {
                        joined: OdinEventJoinedData {
                            room_id: room_id.as_ptr(),
                            room_id_len: room_id.as_bytes().len(),
                            room_user_data: room_user_data.as_ptr(),
                            room_user_data_len: room_user_data.len(),
                            customer: customer.as_ptr(),
                            customer_len: customer.as_bytes().len(),
                            own_peer_id,
                            own_user_id: own_user_id.as_ptr(),
                            own_user_id_len: own_user_id.as_bytes().len(),
                        },
                    },
                };
                // SAFETY: `cb.func` is the host-registered room callback; `raw` and all owned buffers remain live for this call.
                unsafe { (cb.func)(handle, &raw, extra) };
            }
            OwnedEvent::PeerJoined {
                peer_id,
                peer_user_data,
                user_id,
            } => {
                let raw = OdinEvent {
                    tag: OdinEventTag::PeerJoined,
                    data: OdinEventUnion {
                        peer_joined: OdinEventPeerJoinedData {
                            peer_id,
                            peer_user_data: peer_user_data.as_ptr(),
                            peer_user_data_len: peer_user_data.len(),
                            user_id: user_id.as_ptr(),
                            user_id_len: user_id.as_bytes().len(),
                        },
                    },
                };
                // SAFETY: `cb.func` is the host-registered room callback; `raw` and all owned buffers remain live for this call.
                unsafe { (cb.func)(handle, &raw, extra) };
            }
            OwnedEvent::PeerLeft { peer_id } => {
                let raw = OdinEvent {
                    tag: OdinEventTag::PeerLeft,
                    data: OdinEventUnion {
                        peer_left: OdinEventPeerLeftData { peer_id },
                    },
                };
                // SAFETY: `cb.func` is the host-registered room callback; `raw` lives on the stack for this call.
                unsafe { (cb.func)(handle, &raw, extra) };
            }
            OwnedEvent::PeerUserDataChanged {
                peer_id,
                peer_user_data,
            } => {
                let raw = OdinEvent {
                    tag: OdinEventTag::PeerUserDataChanged,
                    data: OdinEventUnion {
                        peer_user_data_changed: OdinEventPeerUserDataChangedData {
                            peer_id,
                            peer_user_data: peer_user_data.as_ptr(),
                            peer_user_data_len: peer_user_data.len(),
                        },
                    },
                };
                // SAFETY: `cb.func` is the host-registered room callback; `raw` and `peer_user_data` remain live for this call.
                unsafe { (cb.func)(handle, &raw, extra) };
            }
            OwnedEvent::MediaAdded {
                peer_id,
                media_handle,
            } => {
                let raw = OdinEvent {
                    tag: OdinEventTag::MediaAdded,
                    data: OdinEventUnion {
                        media_added: OdinEventMediaAddedData {
                            peer_id,
                            media_handle,
                        },
                    },
                };
                // SAFETY: `cb.func` is the host-registered room callback; `raw` lives on the stack for this call.
                unsafe { (cb.func)(handle, &raw, extra) };
            }
            OwnedEvent::MediaRemoved {
                peer_id,
                media_handle,
            } => {
                let raw = OdinEvent {
                    tag: OdinEventTag::MediaRemoved,
                    data: OdinEventUnion {
                        media_removed: OdinEventMediaRemovedData {
                            peer_id,
                            media_handle,
                        },
                    },
                };
                // SAFETY: `cb.func` is the host-registered room callback; `raw` lives on the stack for this call.
                unsafe { (cb.func)(handle, &raw, extra) };
            }
            OwnedEvent::MediaActiveStateChanged {
                peer_id,
                media_handle,
                active,
            } => {
                let raw = OdinEvent {
                    tag: OdinEventTag::MediaActiveStateChanged,
                    data: OdinEventUnion {
                        media_active_state_changed: OdinEventMediaActiveStateChangedData {
                            peer_id,
                            media_handle,
                            active,
                        },
                    },
                };
                // SAFETY: `cb.func` is the host-registered room callback; `raw` lives on the stack for this call.
                unsafe { (cb.func)(handle, &raw, extra) };
            }
            OwnedEvent::RoomUserDataChanged { room_user_data } => {
                let raw = OdinEvent {
                    tag: OdinEventTag::RoomUserDataChanged,
                    data: OdinEventUnion {
                        room_user_data_changed: OdinEventRoomUserDataChangedData {
                            room_user_data: room_user_data.as_ptr(),
                            room_user_data_len: room_user_data.len(),
                        },
                    },
                };
                // SAFETY: `cb.func` is the host-registered room callback; `raw` and `room_user_data` remain live for this call.
                unsafe { (cb.func)(handle, &raw, extra) };
            }
            OwnedEvent::RoomConnectionStateChanged { state, reason } => {
                let raw =
                    OdinEvent {
                        tag: OdinEventTag::RoomConnectionStateChanged,
                        data: OdinEventUnion {
                            room_connection_state_changed:
                                OdinEventRoomConnectionStateChangedData { state, reason },
                        },
                    };
                // SAFETY: `cb.func` is the host-registered room callback; `raw` lives on the stack for this call.
                unsafe { (cb.func)(handle, &raw, extra) };
            }
            OwnedEvent::MessageReceived { peer_id, data } => {
                let raw = OdinEvent {
                    tag: OdinEventTag::MessageReceived,
                    data: OdinEventUnion {
                        message_received: OdinEventMessageReceivedData {
                            peer_id,
                            data: data.as_ptr(),
                            data_len: data.len(),
                        },
                    },
                };
                // SAFETY: `cb.func` is the host-registered room callback; `raw` and `data` remain live for this call.
                unsafe { (cb.func)(handle, &raw, extra) };
            }
        }
    }
}

fn start_pump_thread(stop: Arc<AtomicBool>) -> Option<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("peerparty-odin-v1".into())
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

fn handle_room_data(
    s: &mut V1State,
    handle: OdinRoomHandle,
    peer: PeerId,
    bytes: Vec<u8>,
    output_rate: u32,
    output_channels: u8,
    pending: &mut Vec<(OdinRoomHandle, CallbackSlot, OwnedEvent)>,
) {
    let Some(&tag) = bytes.first() else {
        return;
    };
    match tag {
        wire::HELLO => {
            let Some(hello) = decode_hello(&bytes) else {
                return;
            };
            let odin_id = u64::from(hello.peer_id);
            let Some(room) = s.rooms.get(&handle) else {
                return;
            };
            if room.peers.contains_key(&peer)
                || room.peers.len() >= MAX_PEERS_PER_ROOM
                || s.streams.len() >= MAX_STREAMS
            {
                return;
            }
            let mh = s.next_stream;
            s.next_stream = s.next_stream.wrapping_add(1).max(1);
            let mid = s.next_media_id;
            s.next_media_id = s.next_media_id.wrapping_add(1).max(1);
            s.streams.insert(
                mh,
                MediaStream {
                    media_id: mid,
                    peer_id: odin_id,
                    room_handle: Some(handle),
                    is_input: false,
                    sample_rate: output_rate,
                    channel_count: output_channels,
                    ring: VecDeque::new(),
                    stats: OdinAudioStreamStats::default(),
                    active: false,
                },
            );
            let pos = hello.pos.map(|[x, y, _]| [x, y]);
            if let Some(room) = s.rooms.get_mut(&handle) {
                let cb = room.callback;
                let (user_data, event_user_data) = if cb.is_some() {
                    (hello.user_data.clone(), Some(hello.user_data))
                } else {
                    (hello.user_data, None)
                };
                room.peers.insert(
                    peer,
                    RemotePeer {
                        lan_peer: peer,
                        odin_id,
                        user_data,
                        pos,
                        media_handle: Some(mh),
                        active: false,
                    },
                );
                if let (Some(cb), Some(peer_user_data)) = (cb, event_user_data) {
                    pending.push((
                        handle,
                        cb,
                        OwnedEvent::PeerJoined {
                            peer_id: odin_id,
                            peer_user_data,
                            user_id: to_cstring(&hello.user_id),
                        },
                    ));
                    pending.push((
                        handle,
                        cb,
                        OwnedEvent::MediaAdded {
                            peer_id: odin_id,
                            media_handle: mh,
                        },
                    ));
                }
            }
        }
        wire::PEER_USER_DATA => {
            let Some(room) = s.rooms.get_mut(&handle) else {
                return;
            };
            let cb = room.callback;
            if let Some(rp) = room.peers.get_mut(&peer) {
                let payload = bytes
                    .get(1..bytes.len().min(1 + MAX_USER_DATA))
                    .unwrap_or(&[])
                    .to_vec();
                if let Some(cb) = cb {
                    rp.user_data = payload.clone();
                    pending.push((
                        handle,
                        cb,
                        OwnedEvent::PeerUserDataChanged {
                            peer_id: rp.odin_id,
                            peer_user_data: payload,
                        },
                    ));
                } else {
                    rp.user_data = payload;
                }
            }
        }
        wire::ROOM_USER_DATA => {
            let Some(room) = s.rooms.get_mut(&handle) else {
                return;
            };
            let payload = bytes
                .get(1..bytes.len().min(1 + MAX_USER_DATA))
                .unwrap_or(&[])
                .to_vec();
            if let Some(cb) = room.callback {
                room.room_user_data = payload.clone();
                pending.push((
                    handle,
                    cb,
                    OwnedEvent::RoomUserDataChanged {
                        room_user_data: payload,
                    },
                ));
            } else {
                room.room_user_data = payload;
            }
        }
        wire::POSITION => {
            if let Some(pos) = decode_position(&bytes)
                && let Some(room) = s.rooms.get_mut(&handle)
                && let Some(rp) = room.peers.get_mut(&peer)
            {
                rp.pos = Some([pos[0], pos[1]]);
            }
        }
        wire::MESSAGE => {
            let Some(room) = s.rooms.get_mut(&handle) else {
                return;
            };
            let payload = bytes
                .get(1..bytes.len().min(1 + MAX_MSG_LEN))
                .unwrap_or(&[]);
            room.stats.udp_rx_datagrams = room.stats.udp_rx_datagrams.saturating_add(1);
            room.stats.udp_rx_bytes = room.stats.udp_rx_bytes.saturating_add(payload.len() as u64);
            if let Some(cb) = room.callback {
                let odin_id = room
                    .peers
                    .get(&peer)
                    .map_or_else(|| peer_id_u64(peer), |rp| rp.odin_id);
                pending.push((
                    handle,
                    cb,
                    OwnedEvent::MessageReceived {
                        peer_id: odin_id,
                        data: payload.to_vec(),
                    },
                ));
            }
        }
        _ => {}
    }
}

fn handle_room_audio(
    s: &mut V1State,
    handle: OdinRoomHandle,
    peer: PeerId,
    frame: Frame,
    output_rate: u32,
    output_channels: u8,
    pending: &mut Vec<(OdinRoomHandle, CallbackSlot, OwnedEvent)>,
) {
    let maybe_media = s.rooms.get_mut(&handle).and_then(|room| {
        room.stats.udp_rx_datagrams = room.stats.udp_rx_datagrams.saturating_add(1);
        room.stats.udp_rx_bytes = room
            .stats
            .udp_rx_bytes
            .saturating_add((frame.samples.len() * 2) as u64);
        let scale = room.position_scale;
        let own_pos = room.own_pos;
        let rp = room.peers.get(&peer)?;
        if !in_proximity_2d(own_pos, rp.pos, scale) {
            return None;
        }
        Some((rp.odin_id, rp.media_handle?, room.callback))
    });
    if let Some((odin_id, mh, cb)) = maybe_media {
        let f32_in = i16_to_f32(&frame.samples);
        let converted = convert_interleaved_f32(
            &f32_in,
            frame.rate,
            frame.channels.max(1) as usize,
            output_rate,
            output_channels.max(1) as usize,
        );
        let became_active = if let Some(stream) = s.streams.get_mut(&mh) {
            push_ring(&mut stream.ring, &converted, MAX_RING_SAMPLES);
            stream.stats.packets_total = stream.stats.packets_total.saturating_add(1);
            stream.stats.packets_processed = stream.stats.packets_processed.saturating_add(1);
            let was = stream.active;
            stream.active = true;
            !was
        } else {
            false
        };
        if became_active && let Some(cb) = cb {
            pending.push((
                handle,
                cb,
                OwnedEvent::MediaActiveStateChanged {
                    peer_id: odin_id,
                    media_handle: mh,
                    active: true,
                },
            ));
        }
    }
}

fn handle_room_speaking(
    s: &mut V1State,
    handle: OdinRoomHandle,
    peer: PeerId,
    speaking: bool,
    pending: &mut Vec<(OdinRoomHandle, CallbackSlot, OwnedEvent)>,
) {
    let info = s.rooms.get_mut(&handle).and_then(|room| {
        let cb = room.callback;
        let rp = room.peers.get_mut(&peer)?;
        if rp.active == speaking {
            return None;
        }
        rp.active = speaking;
        Some((rp.odin_id, rp.media_handle?, cb))
    });
    if let Some((odin_id, mh, cb)) = info {
        if let Some(stream) = s.streams.get_mut(&mh) {
            stream.active = speaking;
        }
        if let Some(cb) = cb {
            pending.push((
                handle,
                cb,
                OwnedEvent::MediaActiveStateChanged {
                    peer_id: odin_id,
                    media_handle: mh,
                    active: speaking,
                },
            ));
        }
    }
}

fn handle_room_event(
    s: &mut V1State,
    handle: OdinRoomHandle,
    voice_room: &str,
    ev: RoomEvent,
    (output_rate, output_channels): (u32, u8),
    pending: &mut Vec<(OdinRoomHandle, CallbackSlot, OwnedEvent)>,
    hellos: &mut Vec<(String, PeerId, Vec<u8>)>,
) {
    match ev {
        RoomEvent::Joined(peer) => {
            if let Some(room) = s.rooms.get(&handle) {
                let pos = room.own_pos.map(|[x, y]| [x, y, 0.0]);
                let msg = encode_hello(
                    room.own_peer_id as u32,
                    &room.own_user_id,
                    &room.own_user_data,
                    pos,
                );
                hellos.push((voice_room.to_string(), peer, msg));
            }
        }
        RoomEvent::Left(peer) => {
            let removed = s
                .rooms
                .get_mut(&handle)
                .and_then(|r| r.peers.remove(&peer).map(|p| (p, r.callback)));
            if let Some((rp, cb)) = removed {
                if let Some(mh) = rp.media_handle {
                    s.streams.remove(&mh);
                    if let Some(cb) = cb {
                        pending.push((
                            handle,
                            cb,
                            OwnedEvent::MediaRemoved {
                                peer_id: rp.odin_id,
                                media_handle: mh,
                            },
                        ));
                    }
                }
                if let Some(cb) = cb {
                    pending.push((
                        handle,
                        cb,
                        OwnedEvent::PeerLeft {
                            peer_id: rp.odin_id,
                        },
                    ));
                }
            }
        }
        RoomEvent::Data(peer, bytes) => {
            handle_room_data(
                s,
                handle,
                peer,
                bytes,
                output_rate,
                output_channels,
                pending,
            );
        }
        RoomEvent::Audio(peer, frame) => {
            handle_room_audio(
                s,
                handle,
                peer,
                frame,
                output_rate,
                output_channels,
                pending,
            );
        }
        RoomEvent::Speaking(peer, speaking) => {
            handle_room_speaking(s, handle, peer, speaking, pending);
        }
    }
}

fn pump_once(lan: &Lan) {
    for ev in net::take(Front::Odin) {
        voice::on_event(lan, &ev);
    }
    voice::pump(lan);

    let mut pending: Vec<(OdinRoomHandle, CallbackSlot, OwnedEvent)> = Vec::new();
    let mut hellos: Vec<(String, PeerId, Vec<u8>)> = Vec::new();

    {
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
        if s.ref_count == 0 {
            return;
        }
        let output_rate = s.output_rate;
        let output_channels = s.output_channels;
        let handles: Vec<OdinRoomHandle> = s.rooms.keys().copied().collect();

        for handle in handles {
            let Some(voice_room) = s
                .rooms
                .get(&handle)
                .filter(|r| r.joined)
                .map(|r| r.voice_room.clone())
            else {
                continue;
            };
            for ev in voice::take(&voice_room) {
                handle_room_event(
                    &mut s,
                    handle,
                    &voice_room,
                    ev,
                    (output_rate, output_channels),
                    &mut pending,
                    &mut hellos,
                );
            }
        }
    }

    for (voice_room, peer, msg) in hellos {
        voice::send_data_to(lan, &voice_room, &[peer], &msg);
    }
    dispatch_events(pending);
}

fn error_text(code: OdinReturnCode) -> &'static str {
    match code {
        OK => "ok",
        ERR_NOT_INITIALIZED => "ODIN runtime not initialized",
        ERR_INVALID_HANDLE => "invalid ODIN handle",
        ERR_INVALID_ARGUMENT => "invalid argument",
        ERR_BUFFER_TOO_SMALL => "buffer too small",
        ERR_ALREADY_ADDED => "media stream already added to a room",
        ERR_UNSUPPORTED => "unsupported operation",
        _ if (code >> 29) > 0 => "ODIN error",
        _ => "ok",
    }
}

fn do_startup(config: OdinAudioStreamConfig) -> bool {
    let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
    if s.ref_count == 0 {
        s.output_rate = if (8_000..=192_000).contains(&config.sample_rate) {
            config.sample_rate
        } else {
            DEFAULT_RATE
        };
        s.output_channels = if (1..=2).contains(&config.channel_count) {
            config.channel_count
        } else {
            DEFAULT_CHANNELS
        };
        net::subscribe(Front::Odin);
        let stop = Arc::new(AtomicBool::new(false));
        s.pump_stop = Some(stop.clone());
        s.pump_thread = start_pump_thread(stop);
        log!(
            "odin(v1): runtime started ({} Hz, {} ch)",
            s.output_rate,
            s.output_channels
        );
    }
    s.ref_count = s.ref_count.saturating_add(1);
    true
}

pub fn resolve(name: &str) -> Option<usize> {
    match name {
        "odin_error_format" => Some(room::odin_error_format as *const () as usize),
        "odin_is_error" => Some(room::odin_is_error as *const () as usize),
        "odin_startup" => Some(room::odin_startup as *const () as usize),
        "odin_startup_ex" => Some(room::odin_startup_ex as *const () as usize),
        "odin_shutdown" => Some(room::odin_shutdown as *const () as usize),
        "odin_room_create" => Some(room::odin_room_create as *const () as usize),
        "odin_room_close" => Some(room::odin_room_close as *const () as usize),
        "odin_room_destroy" => Some(room::odin_room_destroy as *const () as usize),
        "odin_room_set_event_callback" => {
            Some(room::odin_room_set_event_callback as *const () as usize)
        }
        "odin_room_set_position_scale" => {
            Some(room::odin_room_set_position_scale as *const () as usize)
        }
        "odin_room_join" => Some(room::odin_room_join as *const () as usize),
        "odin_room_id" => Some(room::odin_room_id as *const () as usize),
        "odin_room_customer" => Some(room::odin_room_customer as *const () as usize),
        "odin_room_peer_id" => Some(room::odin_room_peer_id as *const () as usize),
        "odin_room_connection_stats" => {
            Some(room::odin_room_connection_stats as *const () as usize)
        }
        "odin_room_update_user_data" => {
            Some(room::odin_room_update_user_data as *const () as usize)
        }
        "odin_room_update_position" => Some(room::odin_room_update_position as *const () as usize),
        "odin_room_send_message" => Some(room::odin_room_send_message as *const () as usize),
        "odin_room_add_media" => Some(room::odin_room_add_media as *const () as usize),
        "odin_room_configure_apm" => Some(room::odin_room_configure_apm as *const () as usize),
        "odin_audio_stream_create" => Some(media::odin_audio_stream_create as *const () as usize),
        "odin_video_stream_create" => Some(media::odin_video_stream_create as *const () as usize),
        "odin_media_stream_destroy" => Some(media::odin_media_stream_destroy as *const () as usize),
        "odin_media_stream_media_id" => {
            Some(media::odin_media_stream_media_id as *const () as usize)
        }
        "odin_media_stream_peer_id" => Some(media::odin_media_stream_peer_id as *const () as usize),
        "odin_media_stream_type" => Some(media::odin_media_stream_type as *const () as usize),
        "odin_audio_push_data" => Some(media::odin_audio_push_data as *const () as usize),
        "odin_audio_read_data" => Some(media::odin_audio_read_data as *const () as usize),
        "odin_audio_reset" => Some(media::odin_audio_reset as *const () as usize),
        "odin_audio_stats" => Some(media::odin_audio_stats as *const () as usize),
        "odin_audio_mix_streams" => Some(media::odin_audio_mix_streams as *const () as usize),
        "odin_audio_process_reverse" => {
            Some(media::odin_audio_process_reverse as *const () as usize)
        }
        "odin_audio_set_stream_delay" => {
            Some(media::odin_audio_set_stream_delay as *const () as usize)
        }
        "odin_resampler_create" => Some(media::odin_resampler_create as *const () as usize),
        "odin_resampler_process" => Some(media::odin_resampler_process as *const () as usize),
        "odin_resampler_destroy" => Some(media::odin_resampler_destroy as *const () as usize),
        "odin_access_key_generate" => Some(media::odin_access_key_generate as *const () as usize),
        "odin_access_key_id" => Some(media::odin_access_key_id as *const () as usize),
        "odin_access_key_public_key" => {
            Some(media::odin_access_key_public_key as *const () as usize)
        }
        "odin_access_key_secret_key" => {
            Some(media::odin_access_key_secret_key as *const () as usize)
        }
        "odin_token_generator_create" => {
            Some(media::odin_token_generator_create as *const () as usize)
        }
        "odin_token_generator_destroy" => {
            Some(media::odin_token_generator_destroy as *const () as usize)
        }
        "odin_token_generator_create_token" => {
            Some(media::odin_token_generator_create_token as *const () as usize)
        }
        "odin_token_generator_create_token_ex" => {
            Some(media::odin_token_generator_create_token_ex as *const () as usize)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v1_abi_sizes_and_discriminants_match_header() {
        assert_eq!(OdinEventTag::Joined as i32, 0);
        assert_eq!(OdinEventTag::MessageReceived as i32, 9);
        assert_eq!(OdinRoomConnectionState::Disconnected as i32, 3);
        assert_eq!(OdinUserDataTarget::Room as i32, 1);
        assert_eq!(std::mem::size_of::<OdinAudioStreamConfig>(), 8);
        assert_eq!(std::mem::size_of::<OdinConnectionStats>(), 72);
        assert_eq!(std::mem::size_of::<OdinAudioStreamStats>(), 32);
        const {
            assert!(OK >> 29 == 0);
            assert!((ERR_INVALID_HANDLE >> 29) > 0);
        }
        assert!(resolve("odin_startup").is_some());
        assert!(resolve("odin_room_join").is_some());
        assert!(resolve("odin_token_generator_create_token_ex").is_some());
        assert!(resolve("odin_nonexistent").is_none());
    }

    #[test]
    fn hello_for_missing_room_does_not_leak_stream() {
        let mut s = V1State::default();
        let peer = PeerId([9; 16]);
        let hello = encode_hello(42, "u1", b"d", None);
        let mut pending = Vec::new();
        handle_room_data(&mut s, 999, peer, hello, 48_000, 2, &mut pending);
        assert!(s.streams.is_empty());
        assert!(pending.is_empty());
    }

    #[test]
    fn teardown_waits_for_inflight_dispatch_and_allows_reentrancy() {
        use std::sync::mpsc;

        // Serialize concurrent runs of this test against the global `DISPATCH_LOCK`.
        static TEST_SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());

        let room_handle: OdinRoomHandle = 0x7001_0001;
        {
            let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
            s.rooms.insert(
                room_handle,
                RoomState {
                    joined: false,
                    room_id: "r".into(),
                    voice_room: "vr".into(),
                    customer: "c".into(),
                    own_peer_id: 1,
                    own_user_id: "u".into(),
                    own_user_data: Vec::new(),
                    room_user_data: Vec::new(),
                    position_scale: 1.0,
                    own_pos: None,
                    callback: None,
                    peers: std::collections::HashMap::new(),
                    stats: OdinConnectionStats::default(),
                },
            );
        }

        struct Ctx {
            entered: mpsc::Sender<()>,
            release: mpsc::Receiver<()>,
            finished: Arc<AtomicBool>,
            reentrant_ok: Arc<AtomicBool>,
            room: OdinRoomHandle,
        }

        unsafe extern "C" fn blocking_cb(
            _room: OdinRoomHandle,
            _event: *const OdinEvent,
            extra: *mut c_void,
        ) {
            // SAFETY: `extra` points to the live `Ctx` allocated for this test invocation.
            let ctx = unsafe { &*(extra as *const Ctx) };
            let _ = ctx.entered.send(());
            let _ = ctx.release.recv();
            // Re-entrant callback update and room destroy must not deadlock.
            let r1 = room::set_event_callback_inner(ctx.room, None, std::ptr::null_mut());
            let r2 = room::destroy_room_inner(ctx.room);
            ctx.reentrant_ok
                .store(r1 == OK && r2 == OK, Ordering::SeqCst);
            ctx.finished.store(true, Ordering::SeqCst);
        }

        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let finished = Arc::new(AtomicBool::new(false));
        let reentrant_ok = Arc::new(AtomicBool::new(false));
        let ctx = Box::new(Ctx {
            entered: entered_tx,
            release: release_rx,
            finished: finished.clone(),
            reentrant_ok: reentrant_ok.clone(),
            room: room_handle,
        });
        let ctx_ptr = Box::into_raw(ctx);
        {
            let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
            if let Some(r) = s.rooms.get_mut(&room_handle) {
                r.callback = Some(CallbackSlot {
                    func: blocking_cb,
                    extra: ctx_ptr as usize,
                });
            }
        }

        let cb_thread = std::thread::spawn({
            let extra = ctx_ptr as usize;
            move || {
                dispatch_events(vec![(
                    room_handle,
                    CallbackSlot {
                        func: blocking_cb,
                        extra,
                    },
                    OwnedEvent::PeerLeft { peer_id: 7 },
                )]);
            }
        });

        entered_rx.recv().expect("callback entered");
        let teardown_done = Arc::new(AtomicBool::new(false));
        let teardown_thread = std::thread::spawn({
            let teardown_done = teardown_done.clone();
            move || {
                wait_for_dispatch();
                teardown_done.store(true, Ordering::SeqCst);
            }
        });

        // Give the teardown thread a chance to hit `DISPATCH_LOCK` while callback is blocked.
        std::thread::sleep(Duration::from_millis(50));
        assert!(
            !teardown_done.load(Ordering::SeqCst),
            "teardown returned while callback was still in flight"
        );
        assert!(!finished.load(Ordering::SeqCst));

        release_tx.send(()).expect("release callback");
        cb_thread.join().expect("callback thread");
        teardown_thread.join().expect("teardown thread");

        assert!(finished.load(Ordering::SeqCst));
        assert!(reentrant_ok.load(Ordering::SeqCst));
        assert!(teardown_done.load(Ordering::SeqCst));
        assert!(!IN_DISPATCH.get());

        // SAFETY: `cb_thread` has joined, so nothing else references `ctx_ptr`.
        drop(unsafe { Box::from_raw(ctx_ptr) });
    }

    #[test]
    fn dispatch_events_skips_stale_cleared_callback() {
        unsafe extern "C" fn should_not_run(
            _room: OdinRoomHandle,
            _event: *const OdinEvent,
            extra: *mut c_void,
        ) {
            // SAFETY: `extra` points to the live `AtomicBool` on the caller's stack.
            let called = unsafe { &*(extra as *const AtomicBool) };
            called.store(true, Ordering::SeqCst);
        }

        let called = AtomicBool::new(false);
        let stale_room: OdinRoomHandle = 0x7001_0002;
        dispatch_events(vec![(
            stale_room,
            CallbackSlot {
                func: should_not_run,
                extra: (&called as *const AtomicBool) as usize,
            },
            OwnedEvent::PeerLeft { peer_id: 9 },
        )]);
        assert!(!called.load(Ordering::SeqCst));
    }
}
