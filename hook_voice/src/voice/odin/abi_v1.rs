//! ODIN Voice 1.x C ABI stand-in (`odin_startup` / `odin_v1.h`, 44 exports).

use std::collections::{HashMap, VecDeque};
use std::ffi::{CString, c_char, c_void};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use peerparty_core::sync::traced::Mutex;
use peerparty_core::{Lan, PeerId};
use peerparty_hook_rt::util::json;

use crate::log;
use crate::net::{self, Front};
use crate::voice::{self, Frame, RoomEvent};

use super::state::{
    self, MAX_MSG_LEN, MAX_RING_SAMPLES, MAX_USER_DATA, access_key_id, access_key_public,
    access_key_secret, convert_interleaved_f32, decode_hello, decode_position, encode_hello,
    encode_position, encode_tagged, f32_to_i16, generate_access_key, i16_to_f32, in_proximity_2d,
    parse_auth, peer_id_u32, peer_id_u64, push_ring, rms_dbfs, sign_local_jwt, voice_room_name,
    wire, write_c_string,
};
use super::x64::{active, real};

pub type OdinReturnCode = u32;
pub type OdinRoomHandle = usize;
pub type OdinMediaStreamHandle = usize;
pub type OdinResamplerHandle = usize;

const OK: OdinReturnCode = 0;
const ERR_FLAG: OdinReturnCode = 1 << 29;
const ERR_NOT_INITIALIZED: OdinReturnCode = ERR_FLAG | 1;
const ERR_INVALID_HANDLE: OdinReturnCode = ERR_FLAG | 2;
const ERR_INVALID_ARGUMENT: OdinReturnCode = ERR_FLAG | 3;
const ERR_BUFFER_TOO_SMALL: OdinReturnCode = ERR_FLAG | 4;
const ERR_ALREADY_ADDED: OdinReturnCode = ERR_FLAG | 5;
const ERR_UNSUPPORTED: OdinReturnCode = ERR_FLAG | 6;

const DEFAULT_RATE: u32 = 48_000;
const DEFAULT_CHANNELS: u8 = 2;
const MAX_TARGET_PEERS: usize = 1024;
const MAX_MIX_STREAMS: usize = 1024;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code, reason = "mirrors vendor C ABI declarations")]
pub enum OdinMediaStreamType {
    Audio = 0,
    Video = 1,
    Invalid = 2,
}

impl crate::sys::ffi::FfiDefault for OdinMediaStreamType {
    fn ffi_default() -> Self {
        Self::Invalid
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code, reason = "mirrors vendor C ABI declarations")]
pub enum OdinNoiseSuppressionLevel {
    None = 0,
    Low = 1,
    Moderate = 2,
    High = 3,
    VeryHigh = 4,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OdinRoomConnectionState {
    Connecting = 0,
    Connected = 1,
    Disconnecting = 2,
    Disconnected = 3,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code, reason = "mirrors vendor C ABI declarations")]
pub enum OdinRoomConnectionStateChangeReason {
    ClientRequested = 0,
    ServerRequested = 1,
    ConnectionLost = 2,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code, reason = "mirrors vendor C ABI declarations")]
pub enum OdinTokenAudience {
    None = 0,
    Gateway = 1,
    Sfu = 2,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code, reason = "mirrors vendor C ABI declarations")]
pub enum OdinUserDataTarget {
    Peer = 0,
    Room = 1,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OdinAudioStreamConfig {
    pub sample_rate: u32,
    pub channel_count: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OdinEventTag {
    Joined = 0,
    PeerJoined = 1,
    PeerLeft = 2,
    PeerUserDataChanged = 3,
    MediaAdded = 4,
    MediaRemoved = 5,
    MediaActiveStateChanged = 6,
    RoomUserDataChanged = 7,
    RoomConnectionStateChanged = 8,
    MessageReceived = 9,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OdinEventJoinedData {
    pub room_id: *const c_char,
    pub room_id_len: usize,
    pub room_user_data: *const u8,
    pub room_user_data_len: usize,
    pub customer: *const c_char,
    pub customer_len: usize,
    pub own_peer_id: u64,
    pub own_user_id: *const c_char,
    pub own_user_id_len: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OdinEventPeerJoinedData {
    pub peer_id: u64,
    pub peer_user_data: *const u8,
    pub peer_user_data_len: usize,
    pub user_id: *const c_char,
    pub user_id_len: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OdinEventPeerLeftData {
    pub peer_id: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OdinEventPeerUserDataChangedData {
    pub peer_id: u64,
    pub peer_user_data: *const u8,
    pub peer_user_data_len: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OdinEventMediaAddedData {
    pub peer_id: u64,
    pub media_handle: OdinMediaStreamHandle,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OdinEventMediaRemovedData {
    pub peer_id: u64,
    pub media_handle: OdinMediaStreamHandle,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OdinEventMediaActiveStateChangedData {
    pub peer_id: u64,
    pub media_handle: OdinMediaStreamHandle,
    pub active: bool,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OdinEventRoomUserDataChangedData {
    pub room_user_data: *const u8,
    pub room_user_data_len: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OdinEventRoomConnectionStateChangedData {
    pub state: OdinRoomConnectionState,
    pub reason: OdinRoomConnectionStateChangeReason,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OdinEventMessageReceivedData {
    pub peer_id: u64,
    pub data: *const u8,
    pub data_len: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union OdinEventUnion {
    pub joined: OdinEventJoinedData,
    pub peer_joined: OdinEventPeerJoinedData,
    pub peer_left: OdinEventPeerLeftData,
    pub peer_user_data_changed: OdinEventPeerUserDataChangedData,
    pub media_added: OdinEventMediaAddedData,
    pub media_removed: OdinEventMediaRemovedData,
    pub media_active_state_changed: OdinEventMediaActiveStateChangedData,
    pub room_user_data_changed: OdinEventRoomUserDataChangedData,
    pub room_connection_state_changed: OdinEventRoomConnectionStateChangedData,
    pub message_received: OdinEventMessageReceivedData,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OdinEvent {
    pub tag: OdinEventTag,
    pub data: OdinEventUnion,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct OdinConnectionStats {
    pub udp_tx_datagrams: u64,
    pub udp_tx_acks: u64,
    pub udp_tx_bytes: u64,
    pub udp_rx_datagrams: u64,
    pub udp_rx_acks: u64,
    pub udp_rx_bytes: u64,
    pub cwnd: u64,
    pub congestion_events: u64,
    pub rtt: f32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OdinApmConfig {
    pub voice_activity_detection: bool,
    pub voice_activity_detection_attack_probability: f32,
    pub voice_activity_detection_release_probability: f32,
    pub volume_gate: bool,
    pub volume_gate_attack_loudness: f32,
    pub volume_gate_release_loudness: f32,
    pub echo_canceller: bool,
    pub high_pass_filter: bool,
    pub pre_amplifier: bool,
    pub noise_suppression_level: OdinNoiseSuppressionLevel,
    pub transient_suppressor: bool,
    pub gain_controller: bool,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct OdinAudioStreamStats {
    pub packets_total: u32,
    pub packets_processed: u32,
    pub packets_arrived_too_early: u32,
    pub packets_arrived_too_late: u32,
    pub packets_dropped: u32,
    pub packets_invalid: u32,
    pub packets_repeated: u32,
    pub packets_lost: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OdinTokenOptions {
    pub customer: *const c_char,
    pub audience: OdinTokenAudience,
    pub lifetime: u64,
}

#[repr(C)]
pub struct OdinTokenGenerator {
    access_key: String,
}

type EventCallback = unsafe extern "C" fn(OdinRoomHandle, *const OdinEvent, *mut c_void);

#[derive(Clone, Copy)]
struct CallbackSlot {
    func: EventCallback,
    extra: usize,
}

struct RemotePeer {
    lan_peer: PeerId,
    odin_id: u64,
    user_data: Vec<u8>,
    pos: Option<[f32; 2]>,
    media_handle: Option<OdinMediaStreamHandle>,
    active: bool,
}

struct RoomState {
    joined: bool,
    room_id: String,
    voice_room: String,
    customer: String,
    own_peer_id: u64,
    own_user_id: String,
    own_user_data: Vec<u8>,
    room_user_data: Vec<u8>,
    position_scale: f32,
    own_pos: Option<[f32; 2]>,
    callback: Option<CallbackSlot>,
    peers: HashMap<PeerId, RemotePeer>,
    stats: OdinConnectionStats,
}

struct MediaStream {
    media_id: u16,
    peer_id: u64,
    room_handle: Option<OdinRoomHandle>,
    is_input: bool,
    sample_rate: u32,
    channel_count: u8,
    ring: VecDeque<f32>,
    stats: OdinAudioStreamStats,
    active: bool,
}

struct ResamplerState {
    from_rate: u32,
    to_rate: u32,
    channels: usize,
}

struct V1State {
    ref_count: usize,
    output_rate: u32,
    output_channels: u8,
    next_room: OdinRoomHandle,
    next_stream: OdinMediaStreamHandle,
    next_media_id: u16,
    next_resampler: OdinResamplerHandle,
    rooms: HashMap<OdinRoomHandle, RoomState>,
    streams: HashMap<OdinMediaStreamHandle, MediaStream>,
    resamplers: HashMap<OdinResamplerHandle, ResamplerState>,
    pump_stop: Option<Arc<AtomicBool>>,
    pump_thread: Option<std::thread::JoinHandle<()>>,
}

impl Default for V1State {
    fn default() -> Self {
        Self {
            ref_count: 0,
            output_rate: DEFAULT_RATE,
            output_channels: DEFAULT_CHANNELS,
            next_room: 1,
            next_stream: 1,
            next_media_id: 1,
            next_resampler: 1,
            rooms: HashMap::new(),
            streams: HashMap::new(),
            resamplers: HashMap::new(),
            pump_stop: None,
            pump_thread: None,
        }
    }
}

static STATE: LazyLock<Mutex<V1State>> =
    LazyLock::new(|| Mutex::new("voice.odin.v1.state", V1State::default()));

enum OwnedEvent {
    Joined {
        room_id: CString,
        room_user_data: Vec<u8>,
        customer: CString,
        own_peer_id: u64,
        own_user_id: CString,
    },
    PeerJoined {
        peer_id: u64,
        peer_user_data: Vec<u8>,
        user_id: CString,
    },
    PeerLeft {
        peer_id: u64,
    },
    PeerUserDataChanged {
        peer_id: u64,
        peer_user_data: Vec<u8>,
    },
    MediaAdded {
        peer_id: u64,
        media_handle: OdinMediaStreamHandle,
    },
    MediaRemoved {
        peer_id: u64,
        media_handle: OdinMediaStreamHandle,
    },
    MediaActiveStateChanged {
        peer_id: u64,
        media_handle: OdinMediaStreamHandle,
        active: bool,
    },
    RoomUserDataChanged {
        room_user_data: Vec<u8>,
    },
    RoomConnectionStateChanged {
        state: OdinRoomConnectionState,
        reason: OdinRoomConnectionStateChangeReason,
    },
    MessageReceived {
        peer_id: u64,
        data: Vec<u8>,
    },
}

fn to_cstring(s: &str) -> CString {
    let clean: String = s.chars().filter(|&c| c != '\0').collect();
    CString::new(clean).unwrap_or_default()
}

fn dispatch_events(pending: Vec<(OdinRoomHandle, CallbackSlot, OwnedEvent)>) {
    for (handle, cb, ev) in pending {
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
                unsafe { (cb.func)(handle, &raw, extra) };
            }
            OwnedEvent::PeerLeft { peer_id } => {
                let raw = OdinEvent {
                    tag: OdinEventTag::PeerLeft,
                    data: OdinEventUnion {
                        peer_left: OdinEventPeerLeftData { peer_id },
                    },
                };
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
                std::thread::sleep(Duration::from_millis(15));
            }
        })
        .ok()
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
            let Some((voice_room, joined)) = s
                .rooms
                .get(&handle)
                .map(|r| (r.voice_room.clone(), r.joined))
            else {
                continue;
            };
            if !joined {
                continue;
            }
            let events = voice::take(&voice_room);
            for ev in events {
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
                            hellos.push((voice_room.clone(), peer, msg));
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
                        let Some(&tag) = bytes.first() else {
                            continue;
                        };
                        match tag {
                            wire::HELLO => {
                                let Some(hello) = decode_hello(&bytes) else {
                                    continue;
                                };
                                let odin_id = u64::from(hello.peer_id);
                                let already = s
                                    .rooms
                                    .get(&handle)
                                    .is_some_and(|r| r.peers.contains_key(&peer));
                                if !already {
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
                                        room.peers.insert(
                                            peer,
                                            RemotePeer {
                                                lan_peer: peer,
                                                odin_id,
                                                user_data: hello.user_data.clone(),
                                                pos,
                                                media_handle: Some(mh),
                                                active: false,
                                            },
                                        );
                                        if let Some(cb) = cb {
                                            pending.push((
                                                handle,
                                                cb,
                                                OwnedEvent::PeerJoined {
                                                    peer_id: odin_id,
                                                    peer_user_data: hello.user_data,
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
                            }
                            wire::PEER_USER_DATA => {
                                let payload = bytes[1..]
                                    .iter()
                                    .copied()
                                    .take(MAX_USER_DATA)
                                    .collect::<Vec<_>>();
                                if let Some(room) = s.rooms.get_mut(&handle) {
                                    let cb = room.callback;
                                    if let Some(rp) = room.peers.get_mut(&peer) {
                                        rp.user_data = payload.clone();
                                        if let Some(cb) = cb {
                                            pending.push((
                                                handle,
                                                cb,
                                                OwnedEvent::PeerUserDataChanged {
                                                    peer_id: rp.odin_id,
                                                    peer_user_data: payload,
                                                },
                                            ));
                                        }
                                    }
                                }
                            }
                            wire::ROOM_USER_DATA => {
                                let payload = bytes[1..]
                                    .iter()
                                    .copied()
                                    .take(MAX_USER_DATA)
                                    .collect::<Vec<_>>();
                                if let Some(room) = s.rooms.get_mut(&handle) {
                                    room.room_user_data = payload.clone();
                                    if let Some(cb) = room.callback {
                                        pending.push((
                                            handle,
                                            cb,
                                            OwnedEvent::RoomUserDataChanged {
                                                room_user_data: payload,
                                            },
                                        ));
                                    }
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
                                let payload = bytes[1..]
                                    .iter()
                                    .copied()
                                    .take(MAX_MSG_LEN)
                                    .collect::<Vec<_>>();
                                if let Some(room) = s.rooms.get_mut(&handle) {
                                    room.stats.udp_rx_datagrams =
                                        room.stats.udp_rx_datagrams.saturating_add(1);
                                    room.stats.udp_rx_bytes = room
                                        .stats
                                        .udp_rx_bytes
                                        .saturating_add(payload.len() as u64);
                                    let odin_id = room
                                        .peers
                                        .get(&peer)
                                        .map_or_else(|| peer_id_u64(peer), |rp| rp.odin_id);
                                    if let Some(cb) = room.callback {
                                        pending.push((
                                            handle,
                                            cb,
                                            OwnedEvent::MessageReceived {
                                                peer_id: odin_id,
                                                data: payload,
                                            },
                                        ));
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    RoomEvent::Audio(peer, frame) => {
                        let maybe_media = s.rooms.get_mut(&handle).and_then(|room| {
                            room.stats.udp_rx_datagrams =
                                room.stats.udp_rx_datagrams.saturating_add(1);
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
                                stream.stats.packets_total =
                                    stream.stats.packets_total.saturating_add(1);
                                stream.stats.packets_processed =
                                    stream.stats.packets_processed.saturating_add(1);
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
                    RoomEvent::Speaking(peer, speaking) => {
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
                }
            }
        }
    }

    for (voice_room, peer, msg) in hellos {
        voice::send_data_to(lan, &voice_room, &[peer], &msg);
    }
    dispatch_events(pending);
}

unsafe fn read_cstr(ptr: *const c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    crate::sys::read::utf8(ptr as usize, MAX_USER_DATA)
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

// ---- Forwarders for inactive mode ----

macro_rules! fwd {
    ($name:ident, $ty:ty, $($arg:expr),*) => {{
        let f = real(stringify!($name));
        if f != 0 {
            return unsafe { std::mem::transmute::<usize, $ty>(f)($($arg),*) };
        }
    }};
}

// ---- Exported C functions (44 exports from odin_v1.h) ----

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_error_format(error: OdinReturnCode, buf: *mut c_char, buf_len: usize) -> usize {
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
    unsafe extern "C" fn odin_is_error(code: OdinReturnCode) -> bool {
        if !active() {
            fwd!(odin_is_error, unsafe extern "C" fn(OdinReturnCode) -> bool, code);
        }
        (code >> 29) > 0
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_startup(version: *const c_char) -> bool {
        if !active() {
            fwd!(odin_startup, unsafe extern "C" fn(*const c_char) -> bool, version);
            return false;
        }
        let _ = unsafe { read_cstr(version) };
        do_startup(OdinAudioStreamConfig {
            sample_rate: DEFAULT_RATE,
            channel_count: DEFAULT_CHANNELS,
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_startup_ex(version: *const c_char, output_config: OdinAudioStreamConfig) -> bool {
        if !active() {
            fwd!(odin_startup_ex, unsafe extern "C" fn(*const c_char, OdinAudioStreamConfig) -> bool, version, output_config);
            return false;
        }
        let _ = unsafe { read_cstr(version) };
        do_startup(output_config)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_shutdown() {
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
            && handle.thread().id() != std::thread::current().id()
        {
            let _ = handle.join();
        }
        if let Some(lan) = net::lan() {
            for r in rooms_to_leave {
                voice::leave(lan, &r);
            }
        }
        log!("odin(v1): runtime shut down");
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_room_create() -> OdinRoomHandle {
        if !active() {
            fwd!(odin_room_create, unsafe extern "C" fn() -> OdinRoomHandle, );
            return 0;
        }
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
        if s.ref_count == 0 {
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

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_room_close(room: OdinRoomHandle) -> OdinReturnCode {
        if !active() {
            fwd!(odin_room_close, unsafe extern "C" fn(OdinRoomHandle) -> OdinReturnCode, room);
            return ERR_NOT_INITIALIZED;
        }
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
            let to_remove: Vec<OdinMediaStreamHandle> = r
                .peers
                .values()
                .filter_map(|p| p.media_handle)
                .collect();
            r.peers.clear();
            for mh in to_remove {
                s.streams.remove(&mh);
            }
            (vr, evs)
        };
        if let (Some(lan), Some(vr)) = (net::lan(), voice_room) {
            voice::leave(lan, &vr);
        }
        dispatch_events(pending);
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_room_destroy(room: OdinRoomHandle) -> OdinReturnCode {
        if !active() {
            fwd!(odin_room_destroy, unsafe extern "C" fn(OdinRoomHandle) -> OdinReturnCode, room);
            return ERR_NOT_INITIALIZED;
        }
        let _ = unsafe { odin_room_close(room) };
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
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_room_set_event_callback(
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
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
        let Some(r) = s.rooms.get_mut(&room) else {
            return ERR_INVALID_HANDLE;
        };
        r.callback = callback.map(|func| CallbackSlot {
            func,
            extra: extra_data as usize,
        });
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_room_set_position_scale(room: OdinRoomHandle, scale: f32) -> OdinReturnCode {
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
    unsafe extern "C" fn odin_room_join(room: OdinRoomHandle, url: *const c_char, token: *const c_char) -> OdinReturnCode {
        if !active() {
            fwd!(odin_room_join, unsafe extern "C" fn(OdinRoomHandle, *const c_char, *const c_char) -> OdinReturnCode, room, url, token);
            return ERR_NOT_INITIALIZED;
        }
        let _gateway = unsafe { read_cstr(url) };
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
    unsafe extern "C" fn odin_room_id(room: OdinRoomHandle, out_id: *mut c_char, out_id_len: usize) -> OdinReturnCode {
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
    unsafe extern "C" fn odin_room_customer(room: OdinRoomHandle, out_customer: *mut c_char, out_customer_len: usize) -> OdinReturnCode {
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
    unsafe extern "C" fn odin_room_peer_id(room: OdinRoomHandle, out_peer_id: *mut u64) -> OdinReturnCode {
        if !active() {
            fwd!(odin_room_peer_id, unsafe extern "C" fn(OdinRoomHandle, *mut u64) -> OdinReturnCode, room, out_peer_id);
            return ERR_NOT_INITIALIZED;
        }
        if out_peer_id.is_null() {
            return ERR_INVALID_ARGUMENT;
        }
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
        let Some(r) = s.rooms.get(&room) else {
            return ERR_INVALID_HANDLE;
        };
        unsafe { out_peer_id.write(r.own_peer_id) };
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_room_connection_stats(room: OdinRoomHandle, stats: *mut OdinConnectionStats) -> OdinReturnCode {
        if !active() {
            fwd!(odin_room_connection_stats, unsafe extern "C" fn(OdinRoomHandle, *mut OdinConnectionStats) -> OdinReturnCode, room, stats);
            return ERR_NOT_INITIALIZED;
        }
        if stats.is_null() {
            return ERR_INVALID_ARGUMENT;
        }
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
        let Some(r) = s.rooms.get(&room) else {
            return ERR_INVALID_HANDLE;
        };
        unsafe { stats.write(r.stats) };
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_room_update_user_data(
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
        let data = if user_data_length == 0 {
            Vec::new()
        } else {
            unsafe { std::slice::from_raw_parts(user_data, user_data_length) }.to_vec()
        };
        let to_send = {
            let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
            let Some(r) = s.rooms.get_mut(&room) else {
                return ERR_INVALID_HANDLE;
            };
            let tag = match target {
                OdinUserDataTarget::Peer => {
                    r.own_user_data = data.clone();
                    wire::PEER_USER_DATA
                }
                OdinUserDataTarget::Room => {
                    r.room_user_data = data.clone();
                    wire::ROOM_USER_DATA
                }
            };
            if r.joined {
                Some((r.voice_room.clone(), encode_tagged(tag, &data, MAX_USER_DATA)))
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
    unsafe extern "C" fn odin_room_update_position(room: OdinRoomHandle, x: f32, y: f32) -> OdinReturnCode {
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
    unsafe extern "C" fn odin_room_send_message(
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
        let payload = if data_length == 0 {
            Vec::new()
        } else if !crate::sys::read::readable(data as usize, data_length) {
            return ERR_INVALID_ARGUMENT;
        } else {
            let Some(bytes) =
                (unsafe { crate::sys::ffi::bounded_slice(data, data_length, MAX_MSG_LEN) })
            else {
                return ERR_INVALID_ARGUMENT;
            };
            bytes.to_vec()
        };
        let target_ids: Option<Vec<u64>> = if !peer_id_list.is_null() && peer_id_list_size > 0 {
            let Some(bytes) = peer_id_list_size.checked_mul(size_of::<u64>()) else {
                return ERR_INVALID_ARGUMENT;
            };
            if peer_id_list_size > MAX_TARGET_PEERS
                || !crate::sys::read::readable(peer_id_list as usize, bytes)
            {
                return ERR_INVALID_ARGUMENT;
            }
            let Some(ids) = (unsafe {
                crate::sys::ffi::bounded_slice(peer_id_list, peer_id_list_size, MAX_TARGET_PEERS)
            }) else {
                return ERR_INVALID_ARGUMENT;
            };
            Some(ids.to_vec())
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
            (r.voice_room.clone(), peers, encode_tagged(wire::MESSAGE, &payload, MAX_MSG_LEN))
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
    unsafe extern "C" fn odin_room_add_media(room: OdinRoomHandle, media: OdinMediaStreamHandle) -> OdinReturnCode {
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
    unsafe extern "C" fn odin_room_configure_apm(room: OdinRoomHandle, config: OdinApmConfig) -> OdinReturnCode {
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

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_audio_stream_create(config: OdinAudioStreamConfig) -> OdinMediaStreamHandle {
        if !active() {
            fwd!(odin_audio_stream_create, unsafe extern "C" fn(OdinAudioStreamConfig) -> OdinMediaStreamHandle, config);
            return 0;
        }
        if !(8_000..=192_000).contains(&config.sample_rate) || !(1..=2).contains(&config.channel_count) {
            return 0;
        }
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
        if s.ref_count == 0 {
            return 0;
        }
        let handle = s.next_stream;
        s.next_stream = s.next_stream.wrapping_add(1).max(1);
        let mid = s.next_media_id;
        s.next_media_id = s.next_media_id.wrapping_add(1).max(1);
        s.streams.insert(
            handle,
            MediaStream {
                media_id: mid,
                peer_id: 0,
                room_handle: None,
                is_input: true,
                sample_rate: config.sample_rate,
                channel_count: config.channel_count,
                ring: VecDeque::new(),
                stats: OdinAudioStreamStats::default(),
                active: false,
            },
        );
        handle
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_video_stream_create() -> OdinMediaStreamHandle {
        if !active() {
            fwd!(odin_video_stream_create, unsafe extern "C" fn() -> OdinMediaStreamHandle, );
        }
        0
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_media_stream_destroy(stream: OdinMediaStreamHandle) -> OdinReturnCode {
        if !active() {
            fwd!(odin_media_stream_destroy, unsafe extern "C" fn(OdinMediaStreamHandle) -> OdinReturnCode, stream);
            return ERR_NOT_INITIALIZED;
        }
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
        if s.streams.remove(&stream).is_some() {
            OK
        } else {
            ERR_INVALID_HANDLE
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_media_stream_media_id(stream: OdinMediaStreamHandle, out_media_id: *mut u16) -> OdinReturnCode {
        if !active() {
            fwd!(odin_media_stream_media_id, unsafe extern "C" fn(OdinMediaStreamHandle, *mut u16) -> OdinReturnCode, stream, out_media_id);
            return ERR_NOT_INITIALIZED;
        }
        if out_media_id.is_null() {
            return ERR_INVALID_ARGUMENT;
        }
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
        let Some(st) = s.streams.get(&stream) else {
            return ERR_INVALID_HANDLE;
        };
        unsafe { out_media_id.write(st.media_id) };
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_media_stream_peer_id(stream: OdinMediaStreamHandle, out_peer_id: *mut u64) -> OdinReturnCode {
        if !active() {
            fwd!(odin_media_stream_peer_id, unsafe extern "C" fn(OdinMediaStreamHandle, *mut u64) -> OdinReturnCode, stream, out_peer_id);
            return ERR_NOT_INITIALIZED;
        }
        if out_peer_id.is_null() {
            return ERR_INVALID_ARGUMENT;
        }
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
        let Some(st) = s.streams.get(&stream) else {
            return ERR_INVALID_HANDLE;
        };
        unsafe { out_peer_id.write(st.peer_id) };
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_media_stream_type(stream: OdinMediaStreamHandle) -> OdinMediaStreamType {
        if !active() {
            fwd!(odin_media_stream_type, unsafe extern "C" fn(OdinMediaStreamHandle) -> OdinMediaStreamType, stream);
            return OdinMediaStreamType::Invalid;
        }
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
        if s.streams.contains_key(&stream) {
            OdinMediaStreamType::Audio
        } else {
            OdinMediaStreamType::Invalid
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_audio_push_data(stream: OdinMediaStreamHandle, buf: *const f32, buf_len: usize) -> OdinReturnCode {
        if !active() {
            fwd!(odin_audio_push_data, unsafe extern "C" fn(OdinMediaStreamHandle, *const f32, usize) -> OdinReturnCode, stream, buf, buf_len);
            return ERR_NOT_INITIALIZED;
        }
        if buf_len == 0 {
            return OK;
        }
        if buf.is_null() || buf_len > MAX_RING_SAMPLES {
            return ERR_INVALID_ARGUMENT;
        }
        let samples = unsafe { std::slice::from_raw_parts(buf, buf_len) };
        let send_info = {
            let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
            let Some(st) = s.streams.get_mut(&stream) else {
                return ERR_INVALID_HANDLE;
            };
            if !st.is_input {
                return ERR_INVALID_ARGUMENT;
            }
            let rate = st.sample_rate;
            let ch = u32::from(st.channel_count);
            let speaking = rms_dbfs(samples) > -65.0;
            st.active = speaking;
            let room_handle = st.room_handle;
            room_handle.and_then(|rh| {
                let r = s.rooms.get_mut(&rh)?;
                if !r.joined {
                    return None;
                }
                r.stats.udp_tx_datagrams = r.stats.udp_tx_datagrams.saturating_add(1);
                r.stats.udp_tx_bytes = r.stats.udp_tx_bytes.saturating_add((buf_len * 2) as u64);
                Some((r.voice_room.clone(), rate, ch))
            })
        };
        if let (Some(lan), Some((vr, rate, ch))) = (net::lan(), send_info) {
            let frame = Frame {
                rate,
                channels: ch,
                samples: f32_to_i16(samples),
            };
            voice::send_audio(lan, &vr, &frame);
        }
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_audio_read_data(stream: OdinMediaStreamHandle, out_buffer: *mut f32, out_buffer_len: usize) -> OdinReturnCode {
        if !active() {
            fwd!(odin_audio_read_data, unsafe extern "C" fn(OdinMediaStreamHandle, *mut f32, usize) -> OdinReturnCode, stream, out_buffer, out_buffer_len);
            return ERR_NOT_INITIALIZED;
        }
        if out_buffer_len == 0 {
            return 0;
        }
        let Some(out_bytes) = out_buffer_len.checked_mul(size_of::<f32>()) else {
            return ERR_INVALID_ARGUMENT;
        };
        if out_buffer_len > MAX_RING_SAMPLES
            || !crate::sys::win::writable(out_buffer as usize, out_bytes)
        {
            return ERR_INVALID_ARGUMENT;
        }
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
        let Some(st) = s.streams.get_mut(&stream) else {
            return ERR_INVALID_HANDLE;
        };
        let Some(out) = (unsafe {
            crate::sys::ffi::bounded_slice_mut(out_buffer, out_buffer_len, MAX_RING_SAMPLES)
        }) else {
            return ERR_INVALID_ARGUMENT;
        };
        let n = st.ring.len().min(out_buffer_len);
        for slot in &mut out[..n] {
            *slot = st.ring.pop_front().unwrap_or(0.0);
        }
        for slot in &mut out[n..] {
            *slot = 0.0;
        }
        n as OdinReturnCode
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_audio_reset(stream: OdinMediaStreamHandle) -> OdinReturnCode {
        if !active() {
            fwd!(odin_audio_reset, unsafe extern "C" fn(OdinMediaStreamHandle) -> OdinReturnCode, stream);
            return ERR_NOT_INITIALIZED;
        }
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
        let Some(st) = s.streams.get_mut(&stream) else {
            return ERR_INVALID_HANDLE;
        };
        st.ring.clear();
        st.active = false;
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_audio_stats(stream: OdinMediaStreamHandle, stats: *mut OdinAudioStreamStats) -> OdinReturnCode {
        if !active() {
            fwd!(odin_audio_stats, unsafe extern "C" fn(OdinMediaStreamHandle, *mut OdinAudioStreamStats) -> OdinReturnCode, stream, stats);
            return ERR_NOT_INITIALIZED;
        }
        if stats.is_null() {
            return ERR_INVALID_ARGUMENT;
        }
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
        let Some(st) = s.streams.get(&stream) else {
            return ERR_INVALID_HANDLE;
        };
        unsafe { stats.write(st.stats) };
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_audio_mix_streams(
        room: OdinRoomHandle,
        streams: *const OdinMediaStreamHandle,
        stream_count: usize,
        out_buffer: *mut f32,
        out_buffer_len: usize,
    ) -> OdinReturnCode {
        if !active() {
            fwd!(
                odin_audio_mix_streams,
                unsafe extern "C" fn(OdinRoomHandle, *const OdinMediaStreamHandle, usize, *mut f32, usize) -> OdinReturnCode,
                room,
                streams,
                stream_count,
                out_buffer,
                out_buffer_len
            );
            return ERR_NOT_INITIALIZED;
        }
        let _ = room;
        if out_buffer_len == 0 {
            return 0;
        }
        let Some(out_bytes) = out_buffer_len.checked_mul(size_of::<f32>()) else {
            return ERR_INVALID_ARGUMENT;
        };
        if out_buffer_len > MAX_RING_SAMPLES
            || !crate::sys::win::writable(out_buffer as usize, out_bytes)
        {
            return ERR_INVALID_ARGUMENT;
        }
        let Some(out) = (unsafe {
            crate::sys::ffi::bounded_slice_mut(out_buffer, out_buffer_len, MAX_RING_SAMPLES)
        }) else {
            return ERR_INVALID_ARGUMENT;
        };
        if stream_count == 0 {
            out.fill(0.0);
            return 0;
        }
        let Some(streams_bytes) = stream_count.checked_mul(size_of::<OdinMediaStreamHandle>())
        else {
            return ERR_INVALID_ARGUMENT;
        };
        if stream_count > MAX_MIX_STREAMS
            || !crate::sys::read::readable(streams as usize, streams_bytes)
        {
            return ERR_INVALID_ARGUMENT;
        }
        let Some(handles) =
            (unsafe { crate::sys::ffi::bounded_slice(streams, stream_count, MAX_MIX_STREAMS) })
        else {
            return ERR_INVALID_ARGUMENT;
        };
        out.fill(0.0);
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
        let mut max_read = 0usize;
        for &h in handles {
            if let Some(st) = s.streams.get_mut(&h) {
                let n = st.ring.len().min(out_buffer_len);
                if n > max_read {
                    max_read = n;
                }
                for slot in &mut out[..n] {
                    *slot = (*slot + st.ring.pop_front().unwrap_or(0.0)).clamp(-1.0, 1.0);
                }
            }
        }
        max_read as OdinReturnCode
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_audio_process_reverse(room: OdinRoomHandle, buffer: *mut f32, buffer_len: usize) -> OdinReturnCode {
        if !active() {
            fwd!(odin_audio_process_reverse, unsafe extern "C" fn(OdinRoomHandle, *mut f32, usize) -> OdinReturnCode, room, buffer, buffer_len);
            return ERR_NOT_INITIALIZED;
        }
        let _ = (buffer, buffer_len);
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
        if s.rooms.contains_key(&room) {
            OK
        } else {
            ERR_INVALID_HANDLE
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_audio_set_stream_delay(room: OdinRoomHandle, delay_ms: u64) -> OdinReturnCode {
        if !active() {
            fwd!(odin_audio_set_stream_delay, unsafe extern "C" fn(OdinRoomHandle, u64) -> OdinReturnCode, room, delay_ms);
            return ERR_NOT_INITIALIZED;
        }
        let _ = delay_ms;
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
        if s.rooms.contains_key(&room) {
            OK
        } else {
            ERR_INVALID_HANDLE
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_resampler_create(from_rate: u32, to_rate: u32, channel_count: u16) -> OdinResamplerHandle {
        if !active() {
            fwd!(odin_resampler_create, unsafe extern "C" fn(u32, u32, u16) -> OdinResamplerHandle, from_rate, to_rate, channel_count);
            return 0;
        }
        if !(8_000..=192_000).contains(&from_rate) || !(8_000..=192_000).contains(&to_rate) || !(1..=2).contains(&channel_count) {
            return 0;
        }
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
        let handle = s.next_resampler;
        s.next_resampler = s.next_resampler.wrapping_add(1).max(1);
        s.resamplers.insert(
            handle,
            ResamplerState {
                from_rate,
                to_rate,
                channels: usize::from(channel_count),
            },
        );
        handle
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_resampler_process(
        resampler: OdinResamplerHandle,
        input: *const f32,
        input_len: usize,
        output: *mut f32,
        output_capacity: *mut usize,
    ) -> OdinReturnCode {
        if !active() {
            fwd!(
                odin_resampler_process,
                unsafe extern "C" fn(OdinResamplerHandle, *const f32, usize, *mut f32, *mut usize) -> OdinReturnCode,
                resampler,
                input,
                input_len,
                output,
                output_capacity
            );
            return ERR_NOT_INITIALIZED;
        }
        if output_capacity.is_null() {
            return ERR_INVALID_ARGUMENT;
        }
        let in_slice = if input_len == 0 {
            &[]
        } else {
            let Some(in_bytes) = input_len.checked_mul(size_of::<f32>()) else {
                return ERR_INVALID_ARGUMENT;
            };
            if input_len > MAX_RING_SAMPLES
                || !crate::sys::read::readable(input as usize, in_bytes)
            {
                return ERR_INVALID_ARGUMENT;
            }
            let Some(s) =
                (unsafe { crate::sys::ffi::bounded_slice(input, input_len, MAX_RING_SAMPLES) })
            else {
                return ERR_INVALID_ARGUMENT;
            };
            s
        };
        let cfg = {
            let s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
            let Some(r) = s.resamplers.get(&resampler) else {
                return ERR_INVALID_HANDLE;
            };
            (r.from_rate, r.to_rate, r.channels)
        };
        let resampled = convert_interleaved_f32(in_slice, cfg.0, cfg.2, cfg.1, cfg.2);
        let cap = unsafe { *output_capacity };
        if output.is_null() || cap < resampled.len() {
            unsafe { output_capacity.write(resampled.len()) };
            return ERR_BUFFER_TOO_SMALL;
        }
        unsafe {
            std::ptr::copy_nonoverlapping(resampled.as_ptr(), output, resampled.len());
            output_capacity.write(resampled.len());
        }
        resampled.len() as OdinReturnCode
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_resampler_destroy(resampler: OdinResamplerHandle) -> OdinReturnCode {
        if !active() {
            fwd!(odin_resampler_destroy, unsafe extern "C" fn(OdinResamplerHandle) -> OdinReturnCode, resampler);
            return ERR_NOT_INITIALIZED;
        }
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v1.state");
        if s.resamplers.remove(&resampler).is_some() {
            OK
        } else {
            ERR_INVALID_HANDLE
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_access_key_generate(buf: *mut c_char, buf_len: usize) -> OdinReturnCode {
        if !active() {
            fwd!(odin_access_key_generate, unsafe extern "C" fn(*mut c_char, usize) -> OdinReturnCode, buf, buf_len);
            return ERR_NOT_INITIALIZED;
        }
        let key = generate_access_key();
        match write_c_string(&key, buf as *mut u8, buf_len) {
            Ok(n) => n as OdinReturnCode,
            Err(_) => ERR_BUFFER_TOO_SMALL,
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_access_key_id(access_key: *const c_char, out_key_id: *mut c_char, out_key_id_len: usize) -> OdinReturnCode {
        if !active() {
            fwd!(odin_access_key_id, unsafe extern "C" fn(*const c_char, *mut c_char, usize) -> OdinReturnCode, access_key, out_key_id, out_key_id_len);
            return ERR_NOT_INITIALIZED;
        }
        let Some(key) = (unsafe { read_cstr(access_key) }) else {
            return ERR_INVALID_ARGUMENT;
        };
        let kid = access_key_id(&key);
        match write_c_string(&kid, out_key_id as *mut u8, out_key_id_len) {
            Ok(n) => n as OdinReturnCode,
            Err(_) => ERR_BUFFER_TOO_SMALL,
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_access_key_public_key(access_key: *const c_char, out_public_key: *mut c_char, out_public_key_len: usize) -> OdinReturnCode {
        if !active() {
            fwd!(odin_access_key_public_key, unsafe extern "C" fn(*const c_char, *mut c_char, usize) -> OdinReturnCode, access_key, out_public_key, out_public_key_len);
            return ERR_NOT_INITIALIZED;
        }
        let Some(key) = (unsafe { read_cstr(access_key) }) else {
            return ERR_INVALID_ARGUMENT;
        };
        let pk = access_key_public(&key);
        match write_c_string(&pk, out_public_key as *mut u8, out_public_key_len) {
            Ok(n) => n as OdinReturnCode,
            Err(_) => ERR_BUFFER_TOO_SMALL,
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_access_key_secret_key(access_key: *const c_char, out_secret_key: *mut c_char, out_secret_key_len: usize) -> OdinReturnCode {
        if !active() {
            fwd!(odin_access_key_secret_key, unsafe extern "C" fn(*const c_char, *mut c_char, usize) -> OdinReturnCode, access_key, out_secret_key, out_secret_key_len);
            return ERR_NOT_INITIALIZED;
        }
        let Some(key) = (unsafe { read_cstr(access_key) }) else {
            return ERR_INVALID_ARGUMENT;
        };
        let sk = access_key_secret(&key);
        match write_c_string(&sk, out_secret_key as *mut u8, out_secret_key_len) {
            Ok(n) => n as OdinReturnCode,
            Err(_) => ERR_BUFFER_TOO_SMALL,
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_token_generator_create(access_key: *const c_char) -> *mut OdinTokenGenerator {
        if !active() {
            fwd!(odin_token_generator_create, unsafe extern "C" fn(*const c_char) -> *mut OdinTokenGenerator, access_key);
            return std::ptr::null_mut();
        }
        let key = unsafe { read_cstr(access_key) }
            .filter(|s| !s.is_empty())
            .unwrap_or_else(generate_access_key);
        Box::into_raw(Box::new(OdinTokenGenerator { access_key: key }))
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_token_generator_destroy(generator: *mut OdinTokenGenerator) {
        if !active() {
            fwd!(odin_token_generator_destroy, unsafe extern "C" fn(*mut OdinTokenGenerator), generator);
            return;
        }
        if !generator.is_null() {
            drop(unsafe { Box::from_raw(generator) });
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_token_generator_create_token(
        generator: *mut OdinTokenGenerator,
        room_id: *const c_char,
        user_id: *const c_char,
        out_token: *mut c_char,
        out_token_len: usize,
    ) -> OdinReturnCode {
        if !active() {
            fwd!(
                odin_token_generator_create_token,
                unsafe extern "C" fn(*mut OdinTokenGenerator, *const c_char, *const c_char, *mut c_char, usize) -> OdinReturnCode,
                generator,
                room_id,
                user_id,
                out_token,
                out_token_len
            );
            return ERR_NOT_INITIALIZED;
        }
        unsafe {
            odin_token_generator_create_token_ex(
                generator,
                room_id,
                user_id,
                std::ptr::null(),
                out_token,
                out_token_len,
            )
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_token_generator_create_token_ex(
        generator: *mut OdinTokenGenerator,
        room_id: *const c_char,
        user_id: *const c_char,
        options: *const OdinTokenOptions,
        out_token: *mut c_char,
        out_token_len: usize,
    ) -> OdinReturnCode {
        if !active() {
            fwd!(
                odin_token_generator_create_token_ex,
                unsafe extern "C" fn(*mut OdinTokenGenerator, *const c_char, *const c_char, *const OdinTokenOptions, *mut c_char, usize) -> OdinReturnCode,
                generator,
                room_id,
                user_id,
                options,
                out_token,
                out_token_len
            );
            return ERR_NOT_INITIALIZED;
        }
        if generator.is_null() {
            return ERR_INVALID_ARGUMENT;
        }
        let Some(rid) = (unsafe { read_cstr(room_id) }) else {
            return ERR_INVALID_ARGUMENT;
        };
        let uid = unsafe { read_cstr(user_id) }.unwrap_or_default();
        let mut pairs = vec![
            ("rid", json::Json::str(rid)),
            ("uid", json::Json::str(uid)),
        ];
        if !options.is_null() {
            let opt = unsafe { &*options };
            if let Some(c) = unsafe { read_cstr(opt.customer) }
                && !c.is_empty()
            {
                pairs.push(("cid", json::Json::str(c)));
            }
            let aud = match opt.audience {
                OdinTokenAudience::Gateway => Some("gateway"),
                OdinTokenAudience::Sfu => Some("sfu"),
                OdinTokenAudience::None => None,
            };
            if let Some(a) = aud {
                pairs.push(("aud", json::Json::str(a)));
            }
            if opt.lifetime > 0 {
                pairs.push(("exp", json::Json::u64(opt.lifetime)));
            }
        }
        let payload = json::Json::obj(pairs).to_string();
        let key = unsafe { &(*generator).access_key };
        let jwt = sign_local_jwt(key, &payload);
        match write_c_string(&jwt, out_token as *mut u8, out_token_len) {
            Ok(n) => n as OdinReturnCode,
            Err(_) => ERR_BUFFER_TOO_SMALL,
        }
    }
}

pub fn resolve(name: &str) -> Option<usize> {
    match name {
        "odin_error_format" => Some(odin_error_format as *const () as usize),
        "odin_is_error" => Some(odin_is_error as *const () as usize),
        "odin_startup" => Some(odin_startup as *const () as usize),
        "odin_startup_ex" => Some(odin_startup_ex as *const () as usize),
        "odin_shutdown" => Some(odin_shutdown as *const () as usize),
        "odin_room_create" => Some(odin_room_create as *const () as usize),
        "odin_room_close" => Some(odin_room_close as *const () as usize),
        "odin_room_destroy" => Some(odin_room_destroy as *const () as usize),
        "odin_room_set_event_callback" => Some(odin_room_set_event_callback as *const () as usize),
        "odin_room_set_position_scale" => Some(odin_room_set_position_scale as *const () as usize),
        "odin_room_join" => Some(odin_room_join as *const () as usize),
        "odin_room_id" => Some(odin_room_id as *const () as usize),
        "odin_room_customer" => Some(odin_room_customer as *const () as usize),
        "odin_room_peer_id" => Some(odin_room_peer_id as *const () as usize),
        "odin_room_connection_stats" => Some(odin_room_connection_stats as *const () as usize),
        "odin_room_update_user_data" => Some(odin_room_update_user_data as *const () as usize),
        "odin_room_update_position" => Some(odin_room_update_position as *const () as usize),
        "odin_room_send_message" => Some(odin_room_send_message as *const () as usize),
        "odin_room_add_media" => Some(odin_room_add_media as *const () as usize),
        "odin_room_configure_apm" => Some(odin_room_configure_apm as *const () as usize),
        "odin_audio_stream_create" => Some(odin_audio_stream_create as *const () as usize),
        "odin_video_stream_create" => Some(odin_video_stream_create as *const () as usize),
        "odin_media_stream_destroy" => Some(odin_media_stream_destroy as *const () as usize),
        "odin_media_stream_media_id" => Some(odin_media_stream_media_id as *const () as usize),
        "odin_media_stream_peer_id" => Some(odin_media_stream_peer_id as *const () as usize),
        "odin_media_stream_type" => Some(odin_media_stream_type as *const () as usize),
        "odin_audio_push_data" => Some(odin_audio_push_data as *const () as usize),
        "odin_audio_read_data" => Some(odin_audio_read_data as *const () as usize),
        "odin_audio_reset" => Some(odin_audio_reset as *const () as usize),
        "odin_audio_stats" => Some(odin_audio_stats as *const () as usize),
        "odin_audio_mix_streams" => Some(odin_audio_mix_streams as *const () as usize),
        "odin_audio_process_reverse" => Some(odin_audio_process_reverse as *const () as usize),
        "odin_audio_set_stream_delay" => Some(odin_audio_set_stream_delay as *const () as usize),
        "odin_resampler_create" => Some(odin_resampler_create as *const () as usize),
        "odin_resampler_process" => Some(odin_resampler_process as *const () as usize),
        "odin_resampler_destroy" => Some(odin_resampler_destroy as *const () as usize),
        "odin_access_key_generate" => Some(odin_access_key_generate as *const () as usize),
        "odin_access_key_id" => Some(odin_access_key_id as *const () as usize),
        "odin_access_key_public_key" => Some(odin_access_key_public_key as *const () as usize),
        "odin_access_key_secret_key" => Some(odin_access_key_secret_key as *const () as usize),
        "odin_token_generator_create" => Some(odin_token_generator_create as *const () as usize),
        "odin_token_generator_destroy" => Some(odin_token_generator_destroy as *const () as usize),
        "odin_token_generator_create_token" => {
            Some(odin_token_generator_create_token as *const () as usize)
        }
        "odin_token_generator_create_token_ex" => {
            Some(odin_token_generator_create_token_ex as *const () as usize)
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
}
